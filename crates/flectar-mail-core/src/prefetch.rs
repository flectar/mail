//! Attachments downloaded ahead of time for the accounts set to download
//! everything (#253), so they open without a connection: one at a time, the
//! newest mail first, inside each account's mail history, while its server
//! doesn't ask to wait. A Gmail account's attachments only spend what its
//! quota leaves work in the background (see [`cost::BACKGROUND_MINUTE`]).

use crate::Core;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{AccountConfig, DownloadPolicy, MailProtocol, now_ms};
use crate::sync::gmail::cost;
use crate::sync::pacing::AccountPace;
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

/// An attachment that didn't download waits this long before another try.
const RETRY_AFTER_MS: i64 = 60 * 60 * 1000;
/// With nothing to download, look again this often.
const IDLE: Duration = Duration::from_secs(10 * 60);

/// What woke the loop.
enum Woken {
    Mail,
    Online,
    Closed,
}

impl Core {
    /// Long-lived loop: downloads the attachments the accounts set to
    /// download everything want, and waits for new mail, a change of the
    /// setting, or coming back online when there are none.
    pub(crate) async fn prefetch_loop(&self) {
        use tokio::sync::broadcast::error::RecvError;
        let mut events = self.bus.subscribe();
        // Attachments that failed, until when they wait.
        let mut failed = HashMap::<i64, i64>::new();
        loop {
            let now = now_ms();
            failed.retain(|_, until| *until > now);
            let mut held = false;
            let next = self.next_prefetch(&failed, &mut held).await;
            // Every check of mail says that the app is online.
            let waits = held || next.is_err() || !failed.is_empty();
            match next {
                Ok(Some((attachment_id, account_id))) => {
                    if let Err(error) = self.attachment_ahead(attachment_id, account_id).await {
                        tracing::debug!(attachment_id, %error, "an attachment didn't download ahead of time");
                        failed.insert(attachment_id, now + RETRY_AFTER_MS);
                        // The server refused the account's sign-in: its other
                        // attachments wait too, rather than each fail in turn.
                        // An IMAP sign-in noted that itself.
                        let pace = self.pace.account(account_id);
                        if matches!(error, CoreError::NeedsReauth | CoreError::Auth(_))
                            && !pace.waits_to_sign_in()
                        {
                            pace.sign_in_refused();
                        }
                    }
                    continue;
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "finding attachments to download failed"),
            }
            let woken = async {
                loop {
                    match events.recv().await {
                        Ok(CoreEvent::MailNew { .. } | CoreEvent::MailUpdated { .. }) => {
                            return Woken::Mail;
                        }
                        Ok(CoreEvent::NetworkState { online: true }) if waits => {
                            return Woken::Online;
                        }
                        Ok(_) => {}
                        Err(RecvError::Lagged(_)) => return Woken::Mail,
                        Err(RecvError::Closed) => return Woken::Closed,
                    }
                }
            };
            // A Gmail account whose quota had no room goes on once it has.
            let room = self.gmail_room_again().await;
            let room = async {
                match room {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = self.prefetch.notified() => {}
                () = tokio::time::sleep(IDLE) => {}
                () = room => {}
                woken = woken => match woken {
                    Woken::Mail => {}
                    // What failed without a connection gets another try.
                    Woken::Online => failed.clear(),
                    Woken::Closed => return,
                },
            }
        }
    }

    /// Downloads an attachment that nobody asked for. A JMAP server's keeps
    /// coming for as long as its data does, and what somebody opens waits
    /// behind it, so here it has the account's server timeout in all (#1701).
    pub(crate) async fn attachment_ahead(&self, attachment_id: i64, account_id: i64) -> Result<()> {
        let config = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?;
        let limit = config
            .filter(|config| config.mail_protocol == MailProtocol::Jmap)
            .map(|config| config.settings.connection.server_timeout());
        let download = self.get_attachment(attachment_id);
        match limit {
            // Its worker stops the download once nobody waits for it.
            Some(limit) => tokio::time::timeout(limit, download).await.map_err(|_| {
                CoreError::Network("the attachment took too long ahead of time".into())
            })?,
            None => download.await,
        }?;
        Ok(())
    }

    /// The attachment to download next, and its account: of the accounts set
    /// to download everything, whose servers don't ask to wait and didn't
    /// refuse their sign-in lately, the one of the newest mail inside its
    /// account's mail history, but those in `failed`. Sets `held` when an
    /// account was left out that may have its turn once it is reached.
    async fn next_prefetch(
        &self,
        failed: &HashMap<i64, i64>,
        held: &mut bool,
    ) -> Result<Option<(i64, i64)>> {
        // On a metered connection, when the device chose so, they wait.
        if self.metered.downloads_wait() {
            *held = true;
            return Ok(None);
        }
        let mut next = None::<(i64, i64, i64)>;
        for config in self.list_account_configs().await? {
            let everything = config.settings.download == DownloadPolicy::Everything
                && matches!(
                    config.mail_protocol,
                    MailProtocol::Imap | MailProtocol::Jmap | MailProtocol::Gmail
                );
            let pace = self.pace.account(config.id);
            if !everything {
                continue;
            }
            if pace.paused().is_some()
                || pace.waits_to_sign_in()
                || gmail_room(&config, &pace).is_some()
            {
                *held = true;
                continue;
            }
            let account_id = config.id;
            let since = config.settings.mail_history.cutoff_ms_at(now_ms());
            let skip = failed.keys().copied().collect::<Vec<_>>();
            let unsynced = config.settings.unsynced_folders;
            let candidate = self
                .db
                .read(move |conn| {
                    // Nor the mail of the folders the account doesn't sync.
                    let skip_folders = repo::folders::list(conn, Some(account_id))?
                        .into_iter()
                        .filter(|folder| !repo::folders::syncs(folder, &unsynced))
                        .map(|folder| folder.id)
                        .collect::<Vec<_>>();
                    repo::messages::next_attachment_to_prefetch(
                        conn,
                        account_id,
                        since,
                        DownloadPolicy::LARGEST_ATTACHMENT,
                        &skip,
                        &skip_folders,
                    )
                })
                .await?;
            if let Some((attachment_id, date)) = candidate
                && next.is_none_or(|(_, _, newest)| date > newest)
            {
                next = Some((attachment_id, account_id, date));
            }
        }
        Ok(next.map(|(attachment_id, account_id, _)| (attachment_id, account_id)))
    }

    /// The soonest a Gmail account set to download everything has room in
    /// its quota again, when one has none now.
    async fn gmail_room_again(&self) -> Option<Instant> {
        self.list_account_configs()
            .await
            .ok()?
            .iter()
            .filter(|config| config.settings.download == DownloadPolicy::Everything)
            .filter_map(|config| gmail_room(config, &self.pace.account(config.id)))
            .min()
    }
}

/// When a Gmail account's quota leaves room again for an attachment
/// downloaded ahead of time, if it has none now: each download counts against
/// the user's quota, and work in the background spends only its share.
fn gmail_room(config: &AccountConfig, pace: &AccountPace) -> Option<Instant> {
    if config.mail_protocol != MailProtocol::Gmail {
        return None;
    }
    let room = pace.room_at(cost::MESSAGES_ATTACHMENTS_GET, cost::BACKGROUND_MINUTE);
    (room > Instant::now()).then_some(room)
}

#[cfg(test)]
mod tests {
    use crate::models::DownloadPolicy;
    use crate::{Core, Paths, db};
    use std::collections::HashMap;

    async fn download_of(core: &Core, account_id: i64) -> DownloadPolicy {
        core.list_account_configs()
            .await
            .unwrap()
            .into_iter()
            .find(|config| config.id == account_id)
            .unwrap()
            .settings
            .download
    }

    /// The number of jobs of the mail store once none came for a while.
    #[cfg(desktop)]
    async fn jobs_at_rest(core: &Core) -> usize {
        let mut jobs = core.db.jobs();
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let now = core.db.jobs();
            if now == jobs {
                return now;
            }
            jobs = now;
        }
    }

    /// Every check of mail says that the app is online. That wakes the
    /// transfers and the downloads only when one of them waits for it.
    #[cfg(desktop)]
    #[tokio::test]
    async fn being_online_wakes_only_what_waits_for_it() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let online = crate::events::CoreEvent::NetworkState { online: true };
        let before = jobs_at_rest(&core).await;
        core.bus.emit(online.clone());
        assert_eq!(jobs_at_rest(&core).await, before);

        let later = crate::models::now_ms() + 60 * 60 * 1000;
        core.db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO mail_transfers (source_account_id, target_folder_id, is_move,
                                                 stage, seen, flagged, next_attempt_at, created_at)
                     VALUES (1, 1, 0, 'fetch', 0, 0, ?1, 0)",
                    [later],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        core.transfers.notify_one();
        jobs_at_rest(&core).await;
        let waits = || async {
            let waits = core.db.read(move |conn| {
                let waits =
                    "SELECT EXISTS (SELECT 1 FROM mail_transfers WHERE next_attempt_at = ?1)";
                Ok(conn.query_row(waits, [later], |row| row.get::<_, bool>(0))?)
            });
            waits.await.unwrap()
        };
        assert!(waits().await);
        core.bus.emit(online);
        jobs_at_rest(&core).await;
        assert!(!waits().await);
    }

    /// An IMAP or JMAP account chooses what it downloads, the attachments of
    /// one set to download everything come next, and other accounts keep what
    /// their providers give (#253).
    #[tokio::test]
    async fn an_account_set_to_download_everything_gets_its_attachments() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        // Mail of today, inside every mail history.
        let today = crate::models::now_ms();
        let attachment = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO messages (id, account_id, folder_id, subject, from_addr, date,
                                           is_read, is_draft, is_outgoing)
                     VALUES (10, 1, 1, 'Files', 'a@example.com', ?1, 1, 0, 0)",
                    [today],
                )?;
                conn.execute(
                    "INSERT INTO attachments (message_id, filename, size, imap_section)
                     VALUES (10, 'a.pdf', 10, '2')",
                    [],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();
        assert_eq!(download_of(&core, 1).await, DownloadPolicy::Messages);
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            None
        );

        core.set_account_download(1, DownloadPolicy::Everything)
            .await
            .unwrap();
        assert_eq!(download_of(&core, 1).await, DownloadPolicy::Everything);
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            Some((attachment, 1))
        );
        // One that failed waits.
        assert_eq!(
            core.next_prefetch(&HashMap::from([(attachment, i64::MAX)]), &mut false)
                .await
                .unwrap(),
            None
        );
        // So do all on a metered connection, when the device chose so.
        let metered = |metered| crate::connectivity::Report {
            metered: Some(metered),
            ..Default::default()
        };
        core.network_report(metered(true));
        let mut settings = core
            .db
            .read(|conn| db::repo::settings::get(conn))
            .await
            .unwrap();
        settings.pause_downloads_when_metered = true;
        core.set_settings(settings).await.unwrap();
        assert!(core.downloads_wait());
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            None
        );
        core.network_report(metered(false));
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            Some((attachment, 1))
        );
        // So do an account's after its server refused its sign-in, until one
        // works again or it gets new credentials.
        core.pace.account(1).sign_in_refused();
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            None
        );
        core.pace.account(1).signed_in();
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            Some((attachment, 1))
        );

        // A JMAP server sends each attachment as its blob.
        let blob = core
            .db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO attachments (message_id, filename, size, jmap_blob_id)
                     VALUES (10, 'b.pdf', 10, 'blob-b')",
                    [],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();
        core.set_account_download(1, DownloadPolicy::Everything)
            .await
            .unwrap();
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            Some((blob, 1))
        );

        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'pop3' WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(
            core.set_account_download(1, DownloadPolicy::Headers)
                .await
                .is_err()
        );
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            None
        );
    }

    /// A Gmail account set to download everything gets its attachments too,
    /// with what its quota leaves work in the background (#253).
    #[tokio::test]
    async fn a_gmail_account_downloads_attachments_within_its_quota_share() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let today = crate::models::now_ms();
        let attachment = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail' WHERE id = 1",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO messages (id, account_id, folder_id, subject, from_addr, date,
                                           is_read, is_draft, is_outgoing, gm_msgid)
                     VALUES (10, 1, 1, 'Files', 'a@example.com', ?1, 1, 0, 0, 'g10')",
                    [today],
                )?;
                conn.execute(
                    "INSERT INTO attachments (message_id, part_id, filename, size,
                                              provider_attachment_id)
                     VALUES (10, '1', 'a.pdf', 10, 'gmail-name')",
                    [],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();
        core.set_account_download(1, DownloadPolicy::Everything)
            .await
            .unwrap();
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            Some((attachment, 1))
        );
        assert_eq!(core.gmail_room_again().await, None);
        // Work in the background spent the account's share of this minute.
        core.pace
            .account(1)
            .spend(crate::sync::gmail::cost::BACKGROUND_MINUTE);
        assert_eq!(
            core.next_prefetch(&HashMap::new(), &mut false)
                .await
                .unwrap(),
            None
        );
        let room = core.gmail_room_again().await.expect("it waits for room");
        assert!(room > tokio::time::Instant::now());
    }
}
