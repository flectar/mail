//! Importing mail into the server of an IMAP, JMAP, Gmail or Exchange
//! account. Each message is uploaded to a folder there, by IMAP APPEND, JMAP
//! Email/import, a Gmail import or an EWS CreateItem, with its date and its
//! read and starred states, and the account's sync then brings it into the
//! app like any other mail.
//!
//! The mail always goes into a folder of its own, created where needed, so
//! it never mixes with the account's Inbox or Sent. A message the account
//! already has, here or in the server's folder, is skipped, so an upload
//! that stopped part way can be run again.

use super::state::Recorded;
use super::write::{Incoming, Item, READ_AHEAD, folder_name, read_folders};
use super::{MailImportProgress, MailImportReport, MailSource, SourceFolder};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{AccountConfig, MailProtocol, roles};
use crate::sync::engine::SyncCmd;
use crate::{imap, jmap, queue, sync};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// Retries of a message whose upload failed for want of a connection.
const RETRIES: u32 = 4;

/// Mail to upload, from [`crate::Core::import_mail`].
pub(super) struct Upload {
    pub(super) account_id: i64,
    pub(super) protocol: MailProtocol,
    pub(super) source: MailSource,
    pub(super) chosen: Vec<usize>,
    /// The folder the source's folders go in, and its messages chosen one
    /// by one.
    pub(super) parent_folder: String,
}

/// A folder uploaded mail goes into.
#[derive(Debug, Clone)]
struct Target {
    folder_id: i64,
    path: String,
    jmap_id: Option<String>,
    /// Its id on an Exchange server.
    ews_id: Option<String>,
    /// The Gmail labels that put a message in it; none for Archive.
    gmail_labels: Option<Vec<String>>,
}

/// What became of one message.
enum Outcome {
    Uploaded,
    /// The account already has it.
    Present,
    /// The server refused it, for the reason given.
    Refused(String),
}

/// Connections a run of transfers uploads over, one per account, kept
/// until the run ends.
#[derive(Default)]
pub(crate) struct Uploads {
    remotes: HashMap<i64, (AccountConfig, Remote)>,
}

/// What became of a message [`crate::Core::upload_to_folder`] uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Uploaded {
    Copied,
    /// The account has it already.
    Present,
    /// The server refused it, for the reason given.
    Refused(String),
}

/// The upload's connection to the server, made when first needed. The
/// JMAP, Gmail and Exchange connections are boxed, as they are much larger
/// than an IMAP one.
enum Remote {
    Imap {
        session: Option<imap::Session>,
        selected: Option<i64>,
        /// Each folder's next UID before anything was uploaded to it.
        first_uids: HashMap<i64, i64>,
    },
    Jmap {
        client: Option<Box<jmap::client::ConnectedClient>>,
    },
    Gmail {
        uploader: Box<sync::gmail::Uploader>,
        /// Insert the mail as it is, as IMAP APPEND does, rather than
        /// import it like mail that arrives.
        insert: bool,
    },
    Exchange {
        client: Option<Box<crate::exchange::Client>>,
    },
}

impl crate::Core {
    pub(super) async fn upload_mail(
        &self,
        upload: Upload,
        progress: &watch::Sender<MailImportProgress>,
        stop: Arc<AtomicBool>,
    ) -> Result<MailImportReport> {
        let Upload {
            account_id,
            protocol,
            source,
            chosen,
            parent_folder,
        } = upload;
        let config = self.folder_account_config(account_id).await?;
        let mut remote = match protocol {
            MailProtocol::Imap => Remote::Imap {
                session: None,
                selected: None,
                first_uids: HashMap::new(),
            },
            MailProtocol::Jmap => Remote::Jmap { client: None },
            MailProtocol::Gmail => Remote::Gmail {
                uploader: Box::new(sync::gmail::Uploader::new(self.sync_ctx(), config.clone())?),
                insert: false,
            },
            MailProtocol::Graph => {
                return Err(CoreError::Other(
                    "Importing existing messages into a Microsoft Graph mailbox isn't supported."
                        .into(),
                ));
            }
            MailProtocol::Exchange => Remote::Exchange { client: None },
            MailProtocol::Owa => return Err(crate::exchange::owa::read_only()),
            MailProtocol::Pop3 | MailProtocol::Local => {
                return Err(CoreError::Other(
                    "mail kept on this device is not uploaded".into(),
                ));
            }
        };
        // Folders made elsewhere since the account last synced are used,
        // not made again.
        match &mut remote {
            // Folders are made over connections of their own, so this one
            // ends first: some servers allow few at a time.
            Remote::Imap { .. } => {
                crate::net::timeouts::scope(config.settings.connection.server_timeout(), async {
                    let mut session = sync::engine::connect(&self.sync_ctx(), &config).await?;
                    let listed = sync::engine::discover_folders(
                        &self.sync_ctx(),
                        &config,
                        &mut session,
                        config.settings.subscribed_folders_only,
                    )
                    .await;
                    imap::logout(session).await;
                    listed
                })
                .await?;
            }
            Remote::Jmap { client } => {
                let client = self.jmap_client(&config, client).await?;
                jmap::sync::persist_session(&self.sync_ctx(), account_id, client).await?;
                jmap::sync::sync_mailboxes(&self.sync_ctx(), account_id, client).await?;
            }
            Remote::Gmail { uploader, .. } => uploader.refresh_labels().await?,
            Remote::Exchange { client } => {
                let client = self.exchange_client(&config, client).await?;
                crate::net::timeouts::scope(
                    config.settings.connection.server_timeout(),
                    sync::exchange::refresh_folders(&self.sync_ctx(), &config, client),
                )
                .await?;
            }
        }
        let targets = self
            .upload_targets(account_id, &source.folders, &chosen, &parent_folder)
            .await?;

        let total_bytes = chosen.iter().map(|index| source.folders[*index].size).sum();
        progress.send_replace(MailImportProgress {
            done_bytes: 0,
            total_bytes,
            imported: 0,
            folder: None,
        });
        let paths = chosen
            .iter()
            .map(|index| (*index, source.folders[*index].path.clone()))
            .collect::<HashMap<_, _>>();
        let mut report = MailImportReport {
            account_id,
            folders: chosen
                .iter()
                .filter_map(|index| targets.get(index).map(|target| target.folder_id))
                .fold(Vec::new(), |mut folders, folder_id| {
                    if !folders.contains(&folder_id) {
                        folders.push(folder_id);
                    }
                    folders
                }),
            ..MailImportReport::default()
        };

        let (sender, mut receiver) = mpsc::channel(READ_AHEAD);
        let reader = {
            let stop = stop.clone();
            tokio::task::spawn_blocking(move || read_folders(&source, &chosen, &sender, &stop))
        };
        let result: Result<()> = async {
            while let Some(item) = receiver.recv().await {
                let (folder, read) = match item {
                    Item::Message(message) => {
                        let folder = message.folder;
                        let read = message.read;
                        if let Some(target) = targets.get(&folder) {
                            match self
                                .upload_message(&config, &mut remote, &message, target)
                                .await?
                            {
                                Outcome::Uploaded => report.imported += 1,
                                Outcome::Present => report.already_present += 1,
                                Outcome::Refused(reason) => {
                                    report.refused += 1;
                                    report.refusal.get_or_insert(reason);
                                }
                            }
                        }
                        (folder, read)
                    }
                    Item::TooLarge { folder, read } => {
                        report.too_large += 1;
                        (folder, read)
                    }
                    Item::Unreadable {
                        folder,
                        error,
                        read,
                    } => {
                        let path = paths.get(&folder).cloned().unwrap_or_default();
                        if !report.unreadable.iter().any(|(known, _)| *known == path) {
                            report.unreadable.push((path, error));
                        }
                        (folder, read)
                    }
                };
                progress.send_modify(|progress| {
                    progress.done_bytes = read.min(progress.total_bytes);
                    progress.imported = report.imported;
                    progress.folder = Some(folder);
                });
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            Ok(())
        }
        .await;
        // The reader stops once nothing receives its messages.
        drop(receiver);
        let read = reader.await;
        let finished = self.finish_upload(account_id, &mut remote).await;
        result?;
        finished?;
        read.map_err(|error| CoreError::Other(format!("reading the mail failed: {error}")))?;
        report.stopped = stop.load(Ordering::Relaxed);
        Ok(report)
    }

    /// Uploads one message to a folder of an IMAP, JMAP, Gmail or Exchange
    /// account, with its date and its read and starred states, unless the
    /// account has it already. Gmail gets it inserted as it is, as IMAP
    /// APPEND keeps it, not delivered like arriving mail.
    pub(crate) async fn upload_to_folder(
        &self,
        uploads: &mut Uploads,
        folder_id: i64,
        raw: Vec<u8>,
        seen: bool,
        flagged: bool,
        date_ms: Option<i64>,
    ) -> Result<Uploaded> {
        let (folder, gmail_label, ews_id, protocol) = self
            .db
            .read(move |conn| {
                let folder = repo::folders::get(conn, folder_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
                let label =
                    repo::gmail::provider_label_for_folder(conn, folder.account_id, folder_id)?;
                let ews_id = repo::ews::folder_ews_id(conn, folder.account_id, folder_id)?;
                let protocol = repo::accounts::protocol(conn, folder.account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {}", folder.account_id)))?;
                Ok((folder, label, ews_id, protocol))
            })
            .await?;
        let (config, remote) = match uploads.remotes.entry(folder.account_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let config = self.folder_account_config(folder.account_id).await?;
                let remote = match protocol {
                    MailProtocol::Imap => Remote::Imap {
                        session: None,
                        selected: None,
                        first_uids: HashMap::new(),
                    },
                    MailProtocol::Jmap => Remote::Jmap { client: None },
                    MailProtocol::Gmail => Remote::Gmail {
                        uploader: Box::new(sync::gmail::Uploader::new(
                            self.sync_ctx(),
                            config.clone(),
                        )?),
                        insert: true,
                    },
                    MailProtocol::Graph => {
                        return Err(CoreError::Other(
                            "Importing existing messages into a Microsoft Graph mailbox isn't supported.".into(),
                        ));
                    }
                    MailProtocol::Exchange => Remote::Exchange { client: None },
                    MailProtocol::Owa => return Err(crate::exchange::owa::read_only()),
                    MailProtocol::Pop3 | MailProtocol::Local => {
                        return Err(CoreError::Other(
                            "mail kept on this device is not uploaded".into(),
                        ));
                    }
                };
                entry.insert((config, remote))
            }
        };
        // Gmail files mail by label, and archived mail has none.
        let gmail_labels = match folder.role.as_deref() {
            Some(roles::INBOX) => Some(vec!["INBOX".to_owned()]),
            Some(roles::SPAM) => Some(vec!["SPAM".to_owned()]),
            Some(roles::TRASH) => Some(vec!["TRASH".to_owned()]),
            Some(roles::ARCHIVE | roles::ALL) => Some(Vec::new()),
            _ => gmail_label.map(|label| vec![label]),
        };
        let target = Target {
            folder_id,
            path: folder.path,
            jmap_id: folder.jmap_id,
            ews_id,
            gmail_labels,
        };
        let message = Incoming {
            folder: 0,
            parsed: sync::ingest::parse_or_text(&raw),
            raw,
            stored_at: date_ms,
            recorded: Recorded {
                read: Some(seen),
                starred: flagged,
                deleted: false,
            },
            read: 0,
        };
        Ok(
            match self
                .upload_message(config, remote, &message, &target)
                .await?
            {
                Outcome::Uploaded => Uploaded::Copied,
                Outcome::Present => Uploaded::Present,
                Outcome::Refused(reason) => Uploaded::Refused(reason),
            },
        )
    }

    /// Ends a run of uploads: closes their connections, and has each
    /// account sync what it got.
    pub(crate) async fn finish_uploads(&self, uploads: Uploads) -> Result<()> {
        let mut failure = None;
        for (account_id, (_, mut remote)) in uploads.remotes {
            if let Err(error) = self.finish_upload(account_id, &mut remote).await {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// The folders the chosen source folders go into, created where they
    /// don't exist yet: a folder named `parent` at the top of the account,
    /// or in its Inbox where the top is closed, with the source's folders
    /// inside, and its messages chosen one by one in it.
    async fn upload_targets(
        &self,
        account_id: i64,
        folders: &[SourceFolder],
        chosen: &[usize],
        parent: &str,
    ) -> Result<HashMap<usize, Target>> {
        let account = self
            .db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
        let inbox = self
            .db
            .read(move |conn| repo::folders::by_role(conn, account_id, roles::INBOX))
            .await?
            .map(|folder| folder.id);
        let parent = folder_name(parent);
        let root = if account.can_create_top_level_mailbox {
            match self.ensure_folder(account_id, None, &parent).await {
                Ok(root) => root,
                // Some IMAP servers keep every folder in the Inbox.
                Err(error) if !retryable(&error) => match inbox {
                    Some(inbox) => {
                        tracing::info!(account_id, %error, "putting uploaded mail in the Inbox");
                        self.ensure_folder(account_id, Some(inbox), &parent).await?
                    }
                    None => return Err(error),
                },
                Err(error) => return Err(error),
            }
        } else {
            let inbox = inbox.ok_or_else(|| {
                CoreError::Other("the account has no folder that can hold new folders".into())
            })?;
            self.ensure_folder(account_id, Some(inbox), &parent).await?
        };

        let mut targets = HashMap::new();
        for &index in chosen {
            let folder = &folders[index];
            if !folder.has_messages() {
                continue;
            }
            let mut target = root;
            for name in &folder.path {
                target = self
                    .ensure_folder(account_id, Some(target), &folder_name(name))
                    .await?;
            }
            let row = self
                .db
                .read(move |conn| {
                    let folder = repo::folders::get(conn, target)?
                        .ok_or_else(|| CoreError::NotFound(format!("folder {target}")))?;
                    let label = repo::gmail::provider_label_for_folder(conn, account_id, target)?;
                    let ews_id = repo::ews::folder_ews_id(conn, account_id, target)?;
                    Ok((folder, label, ews_id))
                })
                .await?;
            let (folder, gmail_label, ews_id) = row;
            targets.insert(
                index,
                Target {
                    folder_id: folder.id,
                    path: folder.path,
                    jmap_id: folder.jmap_id,
                    ews_id,
                    gmail_labels: gmail_label.map(|label| vec![label]),
                },
            );
        }
        Ok(targets)
    }

    /// The folder `name` in `parent`, created if it doesn't exist. A name
    /// with the server's hierarchy separator gets `_` in its place.
    async fn ensure_folder(&self, account_id: i64, parent: Option<i64>, name: &str) -> Result<i64> {
        let separator = self
            .db
            .read(move |conn| {
                Ok(match parent {
                    Some(parent) => {
                        repo::folders::get(conn, parent)?.and_then(|folder| folder.delimiter)
                    }
                    None => repo::folders::list(conn, Some(account_id))?
                        .into_iter()
                        .find_map(|folder| folder.delimiter),
                })
            })
            .await?
            .filter(|separator| separator.len() == 1 && separator.as_str() != " ");
        let name = match separator {
            Some(separator) => name.replace(separator.as_str(), "_"),
            None => name.to_owned(),
        };
        if let Some(folder) = self.child_folder(account_id, parent, &name).await? {
            return Ok(folder);
        }
        self.create_folder_in(account_id, parent, name).await
    }

    async fn upload_message(
        &self,
        config: &AccountConfig,
        remote: &mut Remote,
        message: &Incoming,
        target: &Target,
    ) -> Result<Outcome> {
        let message_id = message
            .parsed
            .headers
            .message_id
            .as_deref()
            .map(|id| id.trim().trim_matches(['<', '>']).to_owned())
            .filter(|id| !id.is_empty());
        // Mail the account has, here, isn't uploaded again.
        if let Some(message_id) = message_id.clone() {
            let account_id = config.id;
            let known = self
                .db
                .read(move |conn| repo::messages::by_message_id(conn, account_id, &message_id))
                .await?;
            if known.is_some() {
                return Ok(Outcome::Present);
            }
        }
        // Before the server has the copy, which the account's sync may
        // fetch at once.
        let account_id = config.id;
        let stamp = message.parsed.headers.authentication_stamp.clone();
        self.db
            .write(move |conn| {
                repo::messages::note_copied_authentication_results(conn, account_id, stamp.as_ref())
            })
            .await?;
        let seen = message.recorded.read.unwrap_or(true);
        let flagged = message.recorded.starred;
        let date_ms = message.parsed.headers.date_ms.or(message.stored_at);

        let mut attempt = 0;
        loop {
            let result = match remote {
                Remote::Imap {
                    session,
                    selected,
                    first_uids,
                } => {
                    self.imap_upload(
                        config,
                        session,
                        selected,
                        first_uids,
                        message,
                        target,
                        message_id.as_deref(),
                        imap::AppendOptions {
                            seen,
                            flagged,
                            internal_date: date_ms
                                .and_then(chrono::DateTime::from_timestamp_millis),
                            ..Default::default()
                        },
                    )
                    .await
                }
                Remote::Jmap { client } => {
                    self.jmap_upload(
                        config,
                        client,
                        message,
                        target,
                        message_id.as_deref(),
                        seen,
                        flagged,
                        date_ms,
                    )
                    .await
                }
                Remote::Gmail { uploader, insert } => {
                    gmail_upload(
                        uploader,
                        *insert,
                        message,
                        target,
                        message_id.as_deref(),
                        seen,
                        flagged,
                    )
                    .await
                }
                Remote::Exchange { client } => {
                    self.exchange_upload(
                        config,
                        client,
                        message,
                        target,
                        message_id.as_deref(),
                        crate::exchange::changes::Saved {
                            read: seen,
                            flagged,
                            received_ms: date_ms,
                        },
                    )
                    .await
                }
            };
            match result {
                Err(error) if attempt < RETRIES && retryable(&error) => {
                    // A server that named a wait gets it, and one that asks
                    // for more than a minute ends the tries.
                    let named = match &error {
                        CoreError::RateLimited { retry_after, .. } => *retry_after,
                        _ => None,
                    };
                    if named.is_some_and(|wait| wait > Duration::from_secs(60)) {
                        return Err(error);
                    }
                    attempt += 1;
                    tracing::warn!(account_id = config.id, %error, attempt, "uploading a message failed; retrying");
                    match remote {
                        Remote::Imap {
                            session, selected, ..
                        } => {
                            *session = None;
                            *selected = None;
                        }
                        Remote::Jmap { client } => *client = None,
                        Remote::Gmail { .. } => {}
                        Remote::Exchange { client } => *client = None,
                    }
                    tokio::time::sleep(
                        Duration::from_secs(2u64.pow(attempt).min(60))
                            .max(named.unwrap_or_default()),
                    )
                    .await;
                }
                result => return result,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn imap_upload(
        &self,
        config: &AccountConfig,
        session: &mut Option<imap::Session>,
        selected: &mut Option<i64>,
        first_uids: &mut HashMap<i64, i64>,
        message: &Incoming,
        target: &Target,
        message_id: Option<&str>,
        options: imap::AppendOptions,
    ) -> Result<Outcome> {
        // As long as the account's server timeout says (#252).
        crate::net::timeouts::scope(
            config.settings.connection.server_timeout(),
            self.imap_upload_steps(
                config, session, selected, first_uids, message, target, message_id, options,
            ),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn imap_upload_steps(
        &self,
        config: &AccountConfig,
        session: &mut Option<imap::Session>,
        selected: &mut Option<i64>,
        first_uids: &mut HashMap<i64, i64>,
        message: &Incoming,
        target: &Target,
        message_id: Option<&str>,
        options: imap::AppendOptions,
    ) -> Result<Outcome> {
        if session.is_none() {
            *selected = None;
        }
        let session = self.imap_session(config, session).await?;
        if *selected != Some(target.folder_id) {
            // Whatever was open closes, also when this folder is refused
            // (RFC 9051 6.3.2).
            *selected = None;
            let folder = imap::select(session, &target.path).await?;
            *selected = Some(target.folder_id);
            if let std::collections::hash_map::Entry::Vacant(entry) =
                first_uids.entry(target.folder_id)
            {
                let next = match folder.uid_next {
                    Some(next) => next,
                    None => imap::uid_search_all(session)
                        .await?
                        .into_iter()
                        .max()
                        .map_or(1, |uid| i64::from(uid) + 1),
                };
                entry.insert(next);
            }
        }
        // A server that won't search can't show the message is there
        // already: it goes up, and importing it again may make a second copy.
        let present = match queue::uid_by_message_id(session, message_id).await {
            Ok(uid) => uid.is_some(),
            Err(CoreError::ImapRefused(reply)) => {
                tracing::warn!(
                    folder = %target.path,
                    %reply,
                    "import duplicate check refused"
                );
                false
            }
            Err(error) => return Err(error),
        };
        if present {
            return Ok(Outcome::Present);
        }
        match imap::append_message(session, &target.path, &message.raw, options).await {
            Ok(_) => Ok(Outcome::Uploaded),
            Err(CoreError::ImapRefused(reason)) => Ok(Outcome::Refused(reason)),
            Err(CoreError::Imap(reason)) if !queue::is_connection_failure(&reason) => {
                Ok(Outcome::Refused(reason))
            }
            Err(error) => Err(error),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn jmap_upload(
        &self,
        config: &AccountConfig,
        client: &mut Option<Box<jmap::client::ConnectedClient>>,
        message: &Incoming,
        target: &Target,
        message_id: Option<&str>,
        seen: bool,
        flagged: bool,
        date_ms: Option<i64>,
    ) -> Result<Outcome> {
        use jmap_client::email::import::EmailImportResponse;

        let mailbox = target
            .jmap_id
            .clone()
            .ok_or_else(|| CoreError::Jmap(format!("folder {} has no mailbox", target.path)))?;
        let client = self.jmap_client(config, client).await?;
        if let Some(message_id) = message_id {
            let filter = jmap_client::core::query::Filter::and([
                jmap_client::email::query::Filter::in_mailbox(mailbox.clone()),
                jmap_client::email::query::Filter::header(
                    "Message-ID",
                    Some(format!("<{message_id}>")),
                ),
            ]);
            let matches = client
                .email_query(filter)
                .await
                .map_err(jmap::client::map_error)?;
            if !matches.ids().is_empty() {
                return Ok(Outcome::Present);
            }
        }
        let limit = client
            .client
            .session()
            .core_capabilities()
            .map(|core| core.max_size_upload());
        if let Some(limit) = limit
            && message.raw.len() > limit
        {
            return Ok(Outcome::Refused(format!(
                "the server takes messages of up to {limit} bytes"
            )));
        }
        // A large message gets time to upload at 64 KiB/s.
        let usual = client.timeout;
        client.timeout = usual.max(Duration::from_secs(message.raw.len() as u64 / (64 * 1024)));
        let uploaded = client.upload(message.raw.clone(), "message/rfc822").await;
        client.timeout = usual;
        let blob_id = match uploaded {
            Ok(mut uploaded) => uploaded.take_blob_id(),
            Err(error) => {
                // The server's own failures fail the import; it refused only
                // what it answers for with a client error.
                let refused = match &error {
                    jmap_client::Error::Problem(problem)
                        if problem.status().is_none_or(|status| status < 500) =>
                    {
                        Some(jmap::client::shown(problem))
                    }
                    jmap_client::Error::Server(status) if status.starts_with("413") => {
                        Some(status.clone())
                    }
                    _ => None,
                };
                return match (jmap::client::map_error(error), refused) {
                    // That is about the account, and not about this message.
                    (error @ (CoreError::Auth(_) | CoreError::RateLimited { .. }), _)
                    | (error, None) => Err(error),
                    (_, Some(reason)) => Ok(Outcome::Refused(reason)),
                };
            }
        };
        let mut keywords = Vec::new();
        if seen {
            keywords.push("$seen");
        }
        if flagged {
            keywords.push("$flagged");
        }
        let mut request = client.request();
        let import = request
            .import_email()
            .account_id(&client.account_id)
            .email(blob_id)
            .mailbox_ids([mailbox])
            .keywords(keywords);
        if let Some(date_ms) = date_ms {
            import.received_at(date_ms.div_euclid(1000));
        }
        let create_id = import.create_id();
        let mut response = client
            .send_single::<EmailImportResponse>(request)
            .await
            .map_err(jmap::client::map_error)?;
        match response.created(&create_id) {
            Ok(_) => Ok(Outcome::Uploaded),
            Err(jmap_client::Error::Set(error)) => match error.error() {
                jmap_client::core::set::SetErrorType::AlreadyExists => Ok(Outcome::Present),
                _ => Ok(Outcome::Refused(error.to_string())),
            },
            Err(error) => Err(jmap::client::map_error(error)),
        }
    }

    async fn exchange_upload(
        &self,
        config: &AccountConfig,
        client: &mut Option<Box<crate::exchange::Client>>,
        message: &Incoming,
        target: &Target,
        message_id: Option<&str>,
        saved: crate::exchange::changes::Saved,
    ) -> Result<Outcome> {
        let folder = target.ews_id.clone().ok_or_else(|| {
            CoreError::Exchange(format!("folder {} is not on the server", target.path))
        })?;
        let client = self.exchange_client(config, client).await?;
        // As long as the account's server timeout says (#252).
        let uploaded = crate::net::timeouts::scope(
            config.settings.connection.server_timeout(),
            sync::exchange_actions::upload(client, &folder, &message.raw, message_id, saved),
        )
        .await?;
        Ok(match uploaded {
            sync::exchange_actions::Upload::Saved => Outcome::Uploaded,
            sync::exchange_actions::Upload::Present => Outcome::Present,
            sync::exchange_actions::Upload::Refused(reason) => Outcome::Refused(reason),
        })
    }

    /// The upload's Exchange client, made if it isn't.
    async fn exchange_client<'a>(
        &self,
        config: &AccountConfig,
        client: &'a mut Option<Box<crate::exchange::Client>>,
    ) -> Result<&'a crate::exchange::Client> {
        if client.is_none() {
            *client = Some(Box::new(
                sync::exchange::connect(&self.sync_ctx(), config).await?,
            ));
        }
        client
            .as_deref()
            .ok_or_else(|| CoreError::Exchange("no Exchange client".into()))
    }

    /// The upload's IMAP session, connected if it isn't.
    async fn imap_session<'a>(
        &self,
        config: &AccountConfig,
        session: &'a mut Option<imap::Session>,
    ) -> Result<&'a mut imap::Session> {
        if session.is_none() {
            *session = Some(sync::engine::connect(&self.sync_ctx(), config).await?);
        }
        session
            .as_mut()
            .ok_or_else(|| CoreError::Imap("no IMAP session".into()))
    }

    /// The upload's JMAP client, connected if it isn't.
    async fn jmap_client<'a>(
        &self,
        config: &AccountConfig,
        client: &'a mut Option<Box<jmap::client::ConnectedClient>>,
    ) -> Result<&'a mut jmap::client::ConnectedClient> {
        if client.is_none() {
            *client = Some(Box::new(
                jmap::client::connect_signed_in(&self.db, &self.credentials, config).await?,
            ));
        }
        client
            .as_deref_mut()
            .ok_or_else(|| CoreError::Jmap("no JMAP session".into()))
    }

    /// End the upload's connection, let IMAP sync fetch what was uploaded to
    /// folders it hadn't synced yet, and have the account sync it now.
    async fn finish_upload(&self, account_id: i64, remote: &mut Remote) -> Result<()> {
        if let Remote::Imap {
            session,
            first_uids,
            ..
        } = remote
        {
            if let Some(session) = session.take() {
                imap::logout(session).await;
            }
            let first_uids = first_uids.clone();
            self.db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    for (folder_id, next) in first_uids {
                        repo::folders::lower_last_seen_uid(&tx, folder_id, next - 1)?;
                        // Its earlier mail, if any, is history to fetch.
                        if let Some(folder) = repo::folders::get(&tx, folder_id)?
                            && folder.backfill_cursor.is_none()
                        {
                            repo::folders::set_backfill(&tx, folder_id, Some(next), next <= 1)?;
                        }
                    }
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        self.nudge(Some(account_id), || SyncCmd::SyncNow { complete: None })
            .await;
        Ok(())
    }
}

async fn gmail_upload(
    uploader: &sync::gmail::Uploader,
    insert: bool,
    message: &Incoming,
    target: &Target,
    message_id: Option<&str>,
    seen: bool,
    flagged: bool,
) -> Result<Outcome> {
    let labels = target
        .gmail_labels
        .as_ref()
        .ok_or_else(|| CoreError::Other(format!("folder {} has no Gmail label", target.path)))?;
    if let Some(message_id) = message_id
        && uploader.has_message(message_id).await?
    {
        return Ok(Outcome::Present);
    }
    let mut labels = labels.iter().map(String::as_str).collect::<Vec<_>>();
    if !seen {
        labels.push("UNREAD");
    }
    if flagged {
        labels.push("STARRED");
    }
    let uploaded = if insert {
        uploader.insert(&message.raw, &labels).await
    } else {
        uploader.import(&message.raw, &labels).await
    };
    match uploaded {
        Ok(()) => Ok(Outcome::Uploaded),
        Err(CoreError::Other(reason)) => Ok(Outcome::Refused(reason)),
        Err(error) => Err(error),
    }
}

/// Whether trying again could help: the connection failed, or the server
/// asked to slow down.
fn retryable(error: &CoreError) -> bool {
    match error {
        CoreError::Network(_)
        | CoreError::NotConnected(_)
        | CoreError::Offline
        | CoreError::RateLimited { .. } => true,
        CoreError::Imap(reason) | CoreError::Jmap(reason) => queue::is_connection_failure(reason),
        _ => false,
    }
}

#[cfg(test)]
#[path = "upload_tests.rs"]
mod tests;
