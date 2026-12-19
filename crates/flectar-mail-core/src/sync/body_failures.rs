//! Bodies the reader asked for that couldn't be downloaded (#1116).
//!
//! A failure is kept in memory only, until the user asks again: the reader
//! says the message couldn't be downloaded instead of loading forever, and
//! opening the message doesn't ask again by itself, so an open reader can't
//! retry in a loop while offline. The body's row goes back to `'none'` as
//! before, so the background download can still store it, and after a
//! restart opening the message asks again.

use super::engine::SyncCtx;
use crate::db::repo;
use crate::error::CoreError;
use crate::events::CoreEvent;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

/// Why a body couldn't be downloaded, as the reader says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BodyFailure {
    /// The server couldn't be reached: the device is offline, or the
    /// connection failed or timed out.
    Unreachable,
    /// The server was reached but didn't send the body.
    Failed,
}

impl BodyFailure {
    /// The failure an error of a body download stands for.
    pub fn of(error: &CoreError) -> Self {
        match error {
            CoreError::Offline | CoreError::Network(_) => Self::Unreachable,
            CoreError::Imap(reason) | CoreError::Jmap(reason)
                if crate::queue::is_connection_failure(reason) =>
            {
                Self::Unreachable
            }
            _ => Self::Failed,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Failed => "failed",
        }
    }
}

/// The bodies that failed to download since launch, by message.
#[derive(Debug, Default)]
pub struct BodyFailures(Mutex<HashMap<i64, (i64, BodyFailure)>>);

impl BodyFailures {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<i64, (i64, BodyFailure)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why the message's body couldn't be downloaded, if it couldn't.
    pub fn get(&self, message_id: i64) -> Option<BodyFailure> {
        self.map().get(&message_id).map(|(_, failure)| *failure)
    }

    fn record(&self, account_id: i64, message_id: i64, failure: BodyFailure) {
        self.map().insert(message_id, (account_id, failure));
    }

    /// Forget the message's failure, so that opening it asks again.
    pub fn forget(&self, message_id: i64) {
        self.map().remove(&message_id);
    }

    /// Forget the failures of an account, whose worker is replaced.
    pub fn forget_account(&self, account_id: i64) {
        self.map().retain(|_, (account, _)| *account != account_id);
    }
}

/// Release the claims of `failed` that are still open, record why each
/// failed, and tell the reader. A body stored meanwhile stays, with no
/// failure.
pub(crate) async fn release(ctx: &SyncCtx, account_id: i64, failed: Vec<(i64, BodyFailure)>) {
    if failed.is_empty() {
        return;
    }
    let failures = ctx.body_failures.clone();
    let released = ctx
        .db
        .write(move |conn| {
            let mut thread_ids = Vec::new();
            for (message_id, failure) in failed {
                if !repo::messages::cancel_body_fetch(conn, message_id)? {
                    continue;
                }
                // Recorded with the release, so a request can't claim the
                // body between them and ask again at once.
                failures.record(account_id, message_id, failure);
                let thread_id: Option<i64> = conn.query_row(
                    "SELECT thread_id FROM messages WHERE id = ?1",
                    [message_id],
                    |row| row.get(0),
                )?;
                thread_ids.extend(thread_id);
            }
            thread_ids.sort_unstable();
            thread_ids.dedup();
            Ok(thread_ids)
        })
        .await;
    match released {
        Ok(thread_ids) if !thread_ids.is_empty() => {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(account_id, %error, "could not release the bodies that failed to download");
        }
    }
}

/// Release `message_ids`, which all failed as `failure` says.
pub(crate) async fn release_all(
    ctx: &SyncCtx,
    account_id: i64,
    message_ids: impl IntoIterator<Item = i64>,
    failure: BodyFailure,
) {
    let failed = message_ids.into_iter().map(|id| (id, failure)).collect();
    release(ctx, account_id, failed).await;
}

/// An account whose servers refuse every connection, with a message the
/// reader claimed, to drive a transport's body download into failing.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::accounts::credentials::{self, Slot};
    use crate::models::AccountConfig;
    use std::sync::Arc;
    use tokio::sync::broadcast;

    /// The claimed message.
    pub(crate) const MESSAGE: i64 = 70;

    pub(crate) struct Refused {
        pub(crate) _dir: tempfile::TempDir,
        pub(crate) ctx: SyncCtx,
        pub(crate) config: AccountConfig,
        pub(crate) thread_id: i64,
        events: broadcast::Receiver<CoreEvent>,
    }

    /// A `protocol` account, with its password saved when `password`.
    pub(crate) async fn refused(protocol: &'static str, password: bool) -> Refused {
        let dir = tempfile::tempdir().unwrap();
        let store: credentials::CredentialStoreHandle = Arc::new(
            credentials::DevelopmentFileCredentialStore::new(dir.path().join("credentials.json")),
        );
        let ctx = SyncCtx::for_tests(
            crate::db::Db::open(&dir.path().join("mail.db")).unwrap(),
            crate::db::Db::deferred_calendar(dir.path().join("calendar.db")),
            Arc::new(crate::config::Paths::for_tests(dir.path())),
            store,
        );
        // A port nothing listens on.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let (config, thread_id) = ctx
            .db
            .write(move |conn| {
                crate::db::testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET mail_protocol = ?1, incoming_host = '127.0.0.1',
                         incoming_port = ?2, jmap_url = ?3,
                         ews_url = CASE ?1 WHEN 'exchange' THEN ?4 ELSE '' END WHERE id = 1",
                    rusqlite::params![
                        protocol,
                        port,
                        format!("http://127.0.0.1:{port}/"),
                        format!("http://127.0.0.1:{port}/EWS/Exchange.asmx"),
                    ],
                )?;
                conn.execute(
                    "INSERT INTO threads (account_id, subject_norm, unread_count, last_message_at)
                     VALUES (1, 'plans', 1, 1000)",
                    [],
                )?;
                let thread_id = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                         subject, from_addr, date, is_read, body_state, jmap_id, jmap_blob_id,
                         ews_id)
                     VALUES (?1, ?2, 1, 1, 5, 'plans@test.dev', 'Plans', 'a@test.dev', 1000, 0,
                             'fetching', 'E1', 'B1', 'X1')",
                    rusqlite::params![MESSAGE, thread_id],
                )?;
                Ok((repo::accounts::get_config(conn, 1)?.unwrap(), thread_id))
            })
            .await
            .unwrap();
        if password {
            credentials::store_async(ctx.credentials.clone(), 1, Slot::Password, "pw".into())
                .await
                .unwrap();
        }
        let events = ctx.bus.subscribe();
        Refused {
            _dir: dir,
            ctx,
            config,
            thread_id,
            events,
        }
    }

    impl Refused {
        /// The reader's requests for the message, which end after it.
        pub(crate) fn request(
            &self,
        ) -> tokio::sync::mpsc::Receiver<super::super::engine::PriorityFetchCmd> {
            let (tx, rx) = tokio::sync::mpsc::channel(4);
            tx.try_send(super::super::engine::PriorityFetchCmd::Body(MESSAGE))
                .unwrap();
            rx
        }

        /// The message's body is released, failed as `failure` says, and the
        /// reader was told.
        pub(crate) async fn assert_failed(&mut self, failure: BodyFailure) {
            let state: String = self
                .ctx
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT body_state FROM messages WHERE id = ?1",
                        [MESSAGE],
                        |row| row.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(state, "none", "the claim is released");
            assert_eq!(self.ctx.body_failures.get(MESSAGE), Some(failure));
            let mut told = false;
            while let Ok(event) = self.events.try_recv() {
                if let CoreEvent::MailUpdated { thread_ids } = event {
                    told |= thread_ids.contains(&self.thread_id);
                }
            }
            assert!(told, "the reader is told");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_that_fails_is_unreachable() {
        for error in [
            CoreError::Offline,
            CoreError::Network("connect mail.test.dev:443: refused".into()),
            CoreError::Imap("connect mail.test.dev:993: timed out after 30s".into()),
            CoreError::Jmap("connection closed".into()),
        ] {
            assert_eq!(BodyFailure::of(&error), BodyFailure::Unreachable, "{error}");
        }
        for error in [
            CoreError::NotFound("message 7".into()),
            CoreError::Imap("BODY[] missing from the server's answer".into()),
            CoreError::Exchange("mail.test.dev: ErrorItemNotFound".into()),
            CoreError::NeedsReauth,
        ] {
            assert_eq!(BodyFailure::of(&error), BodyFailure::Failed, "{error}");
        }
    }

    #[test]
    fn failures_are_forgotten_by_message_and_by_account() {
        let failures = BodyFailures::default();
        failures.record(1, 10, BodyFailure::Failed);
        failures.record(1, 11, BodyFailure::Unreachable);
        failures.record(2, 20, BodyFailure::Failed);

        failures.forget(10);
        assert_eq!(failures.get(10), None);
        assert_eq!(failures.get(11), Some(BodyFailure::Unreachable));

        failures.forget_account(1);
        assert_eq!(failures.get(11), None);
        assert_eq!(failures.get(20), Some(BodyFailure::Failed));
    }

    /// A failure that comes after the body was stored leaves it stored, and
    /// records no failure.
    #[tokio::test]
    async fn a_body_stored_meanwhile_is_not_failed() {
        let fixture = testing::refused("imap", true).await;
        let ctx = &fixture.ctx;
        ctx.db
            .write(|conn| repo::messages::set_body_state(conn, testing::MESSAGE, "cached"))
            .await
            .unwrap();
        release_all(ctx, 1, [testing::MESSAGE], BodyFailure::Unreachable).await;
        assert_eq!(ctx.body_failures.get(testing::MESSAGE), None);
    }
}
