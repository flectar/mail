//! Bodies the reader asked for that couldn't be downloaded (#1116).
//!
//! A failure is kept in memory only, until the user asks again: the reader
//! says the message couldn't be downloaded instead of loading forever, and
//! opening the message doesn't ask again by itself, so an open reader can't
//! retry in a loop while offline. The body's row goes back to `'none'` as
//! before, so the background download can still store it, and after a
//! restart opening the message asks again.
//!
//! A failure is kept with the message's identity on its server, and holds
//! only while the row still names that message: SQLite gives a deleted row's
//! id to the next row when it was the largest (sqlite.org/autoinc.html), and
//! a new message must not inherit an old one's failure.

use super::engine::SyncCtx;
use crate::db::repo;
use crate::error::CoreError;
use crate::events::CoreEvent;
use rusqlite::{Connection, OptionalExtension};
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
    /// The server was reached but didn't send the body, or said to ask
    /// again later.
    Failed,
}

impl BodyFailure {
    /// The failure an error of a body download stands for. A network error
    /// is often an answer to try again later, such as an HTTP 5xx or an
    /// Exchange server busy for now, which the connection has nothing to do
    /// with, so it counts only when it says no connection was made or
    /// nothing came in time.
    pub fn of(error: &CoreError) -> Self {
        match error {
            CoreError::Offline | CoreError::NotConnected(_) => Self::Unreachable,
            CoreError::Network(reason) if never_answered(reason) => Self::Unreachable,
            CoreError::Imap(reason) | CoreError::Jmap(reason)
                if crate::queue::is_connection_failure(reason) =>
            {
                Self::Unreachable
            }
            // A worker's error, which comes as its words.
            CoreError::Other(words) => Self::of_words(words),
            _ => Self::Failed,
        }
    }

    fn of_words(words: &str) -> Self {
        let unreachable = match words.split_once(" error: ") {
            Some(("network", reason)) => never_answered(reason),
            Some(("imap" | "jmap", reason)) => crate::queue::is_connection_failure(reason),
            _ => words == CoreError::Offline.to_string(),
        };
        if unreachable {
            Self::Unreachable
        } else {
            Self::Failed
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Failed => "failed",
        }
    }
}

/// Whether a network error, as the transports word one, says the
/// connection couldn't be made or the server didn't answer in time: an
/// Exchange connection ("connect mail.example.com: ...", "Exchange didn't
/// answer within 60s", "... stalled for 60s") or a JMAP request ("could not
/// connect", "did not answer in time"). Gmail says `Offline` for those.
fn never_answered(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    reason.starts_with("connect ")
        || [
            "could not connect",
            "did not answer in time",
            "didn't answer within",
            "stalled for",
            "timed out",
        ]
        .iter()
        .any(|words| reason.contains(words))
}

/// A body that failed to download.
#[derive(Debug)]
struct Entry {
    account_id: i64,
    /// The message's identity on its server, as [`identity`] gives it.
    identity: String,
    failure: BodyFailure,
}

/// A reader that asked for a body.
#[derive(Debug)]
struct Asked {
    account_id: i64,
    /// What the message is, as [`asked_identity`] gives it, so that a mark
    /// outliving its row doesn't count for a new message stored under the
    /// same id.
    identity: String,
}

/// What a message is, without its place on the server, which a reset of
/// its folder's UIDs changes while the reader waits: its account, its
/// Message-ID, its date and its sender. `None` once the row is gone.
fn asked_identity(conn: &Connection, message_id: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT account_id || '|' || ifnull(message_id, '') || '|' || ifnull(date, '')
             || '|' || ifnull(from_addr, '')
         FROM messages WHERE id = ?1",
        [message_id],
        |row| row.get(0),
    )
    .optional()
}

/// The message's identity on its server: each transport's own id (an IMAP
/// UID with its folder's UIDVALIDITY, a JMAP, EWS or Gmail id) and its
/// Message-ID, or `None` once the row is gone.
fn identity(conn: &Connection, message_id: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT m.account_id || '|' || ifnull(m.folder_id, '') || '|'
             || ifnull(f.uidvalidity, '') || '|' || ifnull(m.uid, '') || '|'
             || ifnull(m.jmap_id, '') || '|' || ifnull(m.ews_id, '') || '|'
             || ifnull(m.gm_msgid, '') || '|' || ifnull(m.message_id, '')
         FROM messages m LEFT JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ?1",
        [message_id],
        |row| row.get(0),
    )
    .optional()
}

/// The bodies that failed to download since launch, by message.
#[derive(Debug, Default)]
pub struct BodyFailures {
    failures: Mutex<HashMap<i64, Entry>>,
    /// The bodies a reader asked for or waits for, by message. Only their
    /// failures are recorded: a body asked for in the background, such as
    /// one read for a code, that fails is released silently, so a reader
    /// that opens it later asks for it again.
    asked: Mutex<HashMap<i64, Asked>>,
}

impl BodyFailures {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Entry>> {
        self.failures.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn asked_map(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Asked>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Note that a reader asked for the message's body, or waits for a
    /// download already underway, so a failure to download it is recorded
    /// and shown. Called in the writer's transaction, so it is in order with
    /// [`release_in`].
    pub fn asked(
        &self,
        conn: &Connection,
        account_id: i64,
        message_id: i64,
    ) -> rusqlite::Result<()> {
        if let Some(identity) = asked_identity(conn, message_id)? {
            self.asked_map().insert(
                message_id,
                Asked {
                    account_id,
                    identity,
                },
            );
        }
        Ok(())
    }

    /// Whether a reader asked for the message's body, as it is now, which
    /// the mark is then spent on.
    fn take_asked(&self, conn: &Connection, message_id: i64) -> rusqlite::Result<bool> {
        let Some(asked) = self.asked_map().remove(&message_id) else {
            return Ok(false);
        };
        Ok(asked_identity(conn, message_id)?.as_ref() == Some(&asked.identity))
    }

    /// Why the message's body couldn't be downloaded, if it couldn't. A
    /// failure of a message the row no longer names is forgotten.
    pub fn get(&self, conn: &Connection, message_id: i64) -> rusqlite::Result<Option<BodyFailure>> {
        let Some(failure) = self.map().get(&message_id).map(|entry| entry.failure) else {
            return Ok(None);
        };
        let now = identity(conn, message_id)?;
        let mut map = self.map();
        match map.get(&message_id) {
            Some(entry) if Some(&entry.identity) == now.as_ref() => Ok(Some(failure)),
            _ => {
                map.remove(&message_id);
                Ok(None)
            }
        }
    }

    /// The failure recorded for the row, whatever message it names now.
    #[cfg(test)]
    pub(crate) fn recorded(&self, message_id: i64) -> Option<BodyFailure> {
        self.map().get(&message_id).map(|entry| entry.failure)
    }

    fn record(
        &self,
        conn: &Connection,
        account_id: i64,
        message_id: i64,
        failure: BodyFailure,
    ) -> rusqlite::Result<()> {
        if let Some(identity) = identity(conn, message_id)? {
            self.map().insert(
                message_id,
                Entry {
                    account_id,
                    identity,
                    failure,
                },
            );
        }
        Ok(())
    }

    /// Forget the message's failure, so that opening it asks again.
    pub fn forget(&self, message_id: i64) {
        self.map().remove(&message_id);
        self.asked_map().remove(&message_id);
    }

    /// Forget the failures of an account whose worker is replaced: the new
    /// one may well download what the old one couldn't. Its readers still
    /// wait for what they asked for (see [`Self::asked_threads`]).
    pub fn forget_failures(&self, account_id: i64) {
        self.map().retain(|_, entry| entry.account_id != account_id);
    }

    /// Whether a reader asked for a body of the account.
    pub fn asked_any(&self, account_id: i64) -> bool {
        self.asked_map()
            .values()
            .any(|asked| asked.account_id == account_id)
    }

    /// The conversations a reader asked for a body of that isn't stored yet
    /// and didn't fail.
    pub fn asked_threads(&self, conn: &Connection, account_id: i64) -> rusqlite::Result<Vec<i64>> {
        let asked: Vec<(i64, String)> = self
            .asked_map()
            .iter()
            .filter(|(_, asked)| asked.account_id == account_id)
            .map(|(message_id, asked)| (*message_id, asked.identity.clone()))
            .collect();
        let mut thread_ids = Vec::new();
        for (message_id, identity) in asked {
            if asked_identity(conn, message_id)?.as_ref() != Some(&identity) {
                continue;
            }
            let waits: Option<i64> = conn
                .query_row(
                    "SELECT thread_id FROM messages WHERE id = ?1 AND body_state <> 'cached'",
                    [message_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            thread_ids.extend(waits);
        }
        thread_ids.sort_unstable();
        thread_ids.dedup();
        Ok(thread_ids)
    }

    /// Forget all about an account, which is removed.
    pub fn forget_account(&self, account_id: i64) {
        self.map().retain(|_, entry| entry.account_id != account_id);
        self.asked_map()
            .retain(|_, asked| asked.account_id != account_id);
    }
}

/// Release the claims of `failed` that are still open, record why each
/// that a reader asked for failed, and tell the reader. A body stored
/// meanwhile stays, with no failure.
pub(crate) async fn release(ctx: &SyncCtx, account_id: i64, failed: Vec<(i64, BodyFailure)>) {
    if failed.is_empty() {
        return;
    }
    let failures = ctx.body_failures.clone();
    let released = ctx
        .db
        .write(move |conn| release_in(conn, &failures, account_id, failed))
        .await;
    match released {
        Ok(thread_ids) => announce(ctx, thread_ids),
        Err(error) => {
            tracing::warn!(account_id, %error, "could not release the bodies that failed to download");
        }
    }
}

/// [`release`] inside the caller's write, which then [`announce`]s the
/// threads returned.
pub(crate) fn release_in(
    conn: &Connection,
    failures: &BodyFailures,
    account_id: i64,
    failed: impl IntoIterator<Item = (i64, BodyFailure)>,
) -> crate::error::Result<Vec<i64>> {
    let mut thread_ids = Vec::new();
    for (message_id, failure) in failed {
        let asked = failures.take_asked(conn, message_id)?;
        if !repo::messages::cancel_body_fetch(conn, message_id)? || !asked {
            continue;
        }
        // Recorded with the release, so a request can't claim the body
        // between them and ask again at once.
        failures.record(conn, account_id, message_id, failure)?;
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
}

/// Tell the reader that the bodies of `thread_ids` failed.
pub(crate) fn announce(ctx: &SyncCtx, thread_ids: Vec<i64>) {
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
}

/// Those of `message_ids` that are still claimed after a request for them
/// that ended well. Such a message moved while it downloaded, so what came
/// wasn't stored. It is asked for once more, where it is now, and then
/// released: a claim left open would count against what the account's worker
/// is asked for at once until that worker ends.
pub(crate) async fn still_claimed(ctx: &SyncCtx, message_ids: Vec<i64>) -> Vec<i64> {
    let asked = message_ids.clone();
    let through = ctx
        .db
        .read(move |conn| repo::messages::not_fetching(conn, asked))
        .await
        .unwrap_or_default();
    message_ids
        .into_iter()
        .filter(|message_id| !through.contains(message_id))
        .collect()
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
                        format!("https://127.0.0.1:{port}/"),
                        format!("https://127.0.0.1:{port}/EWS/Exchange.asmx"),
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
        reader_asked(&ctx, 1, vec![MESSAGE]).await;
        let events = ctx.bus.subscribe();
        Refused {
            _dir: dir,
            ctx,
            config,
            thread_id,
            events,
        }
    }

    /// Note that a reader asked for the bodies of `message_ids`.
    pub(crate) async fn reader_asked(ctx: &SyncCtx, account_id: i64, message_ids: Vec<i64>) {
        let failures = ctx.body_failures.clone();
        ctx.db
            .write(move |conn| {
                for message_id in message_ids {
                    failures.asked(conn, account_id, message_id)?;
                }
                Ok(())
            })
            .await
            .unwrap();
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
            assert_eq!(self.ctx.body_failures.recorded(MESSAGE), Some(failure));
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
            CoreError::Network("connect mail.test.dev: timed out after 30s".into()),
            CoreError::Network("Exchange didn't answer within 60s".into()),
            CoreError::Network(
                "JMAP discovery at mail.test.dev failed: could not connect: refused".into(),
            ),
            CoreError::Network(
                "JMAP message download failed: the server did not answer in time".into(),
            ),
        ] {
            assert_eq!(BodyFailure::of(&error), BodyFailure::Unreachable, "{error}");
            let words = CoreError::Other(error.to_string());
            assert_eq!(BodyFailure::of(&words), BodyFailure::Unreachable, "{error}");
        }
        // A server that answered, if only to say to ask again later.
        for error in [
            CoreError::NotFound("message 7".into()),
            CoreError::Imap("BODY[] missing from the server's answer".into()),
            CoreError::Exchange("mail.test.dev: ErrorItemNotFound".into()),
            CoreError::NeedsReauth,
            CoreError::Network("Gmail 503 Service Unavailable: Backend Error".into()),
            CoreError::Network("invalid Gmail JSON: EOF while parsing a value".into()),
            CoreError::Network("malformed Gmail batch part".into()),
            CoreError::Network("connect.test.dev is unavailable for now (502 Bad Gateway)".into()),
            CoreError::Network(
                "connect.test.dev: ErrorConnectionFailed: the mailbox server is busy".into(),
            ),
            CoreError::Network("mail.test.dev closed the connection before answering".into()),
        ] {
            assert_eq!(BodyFailure::of(&error), BodyFailure::Failed, "{error}");
            let words = CoreError::Other(error.to_string());
            assert_eq!(BodyFailure::of(&words), BodyFailure::Failed, "{error}");
        }
    }

    #[test]
    fn failures_are_forgotten_by_message_and_by_account() {
        let failures = BodyFailures::default();
        for (account_id, message_id, failure) in [
            (1, 10, BodyFailure::Failed),
            (1, 11, BodyFailure::Unreachable),
            (2, 20, BodyFailure::Failed),
        ] {
            let identity = String::new();
            failures.map().insert(
                message_id,
                Entry {
                    account_id,
                    identity,
                    failure,
                },
            );
        }

        failures.forget(10);
        assert_eq!(failures.recorded(10), None);
        assert_eq!(failures.recorded(11), Some(BodyFailure::Unreachable));

        failures.forget_account(1);
        assert_eq!(failures.recorded(11), None);
        assert_eq!(failures.recorded(20), Some(BodyFailure::Failed));
    }

    /// A message stored under a deleted one's id doesn't take the old one's
    /// failure, while the old one, as long as it is there, keeps it.
    #[tokio::test]
    async fn a_failure_stays_with_its_message_not_its_id() {
        let fixture = testing::refused("imap", true).await;
        let ctx = &fixture.ctx;
        release_all(ctx, 1, [testing::MESSAGE], BodyFailure::Failed).await;
        let failures = ctx.body_failures.clone();
        let kept = ctx
            .db
            .read(move |conn| Ok(failures.get(conn, testing::MESSAGE)?))
            .await
            .unwrap();
        assert_eq!(kept, Some(BodyFailure::Failed));

        let thread_id = fixture.thread_id;
        ctx.db
            .write(move |conn| {
                conn.execute("DELETE FROM messages WHERE id = ?1", [testing::MESSAGE])?;
                conn.execute(
                    "INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                         subject, from_addr, date, is_read, body_state)
                     VALUES (?1, ?2, 1, 1, 6, 'lunch@test.dev', 'Lunch', 'a@test.dev', 2000, 0,
                             'none')",
                    rusqlite::params![testing::MESSAGE, thread_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let failures = ctx.body_failures.clone();
        let inherited = ctx
            .db
            .read(move |conn| Ok(failures.get(conn, testing::MESSAGE)?))
            .await
            .unwrap();
        assert_eq!(inherited, None);
        assert_eq!(ctx.body_failures.recorded(testing::MESSAGE), None);
    }

    /// A reader's mark for a deleted message doesn't count for a new one
    /// stored under its id, whose background download fails silently.
    #[tokio::test]
    async fn a_mark_stays_with_its_message_not_its_id() {
        let fixture = testing::refused("imap", true).await;
        let ctx = &fixture.ctx;
        let thread_id = fixture.thread_id;
        ctx.db
            .write(move |conn| {
                conn.execute("DELETE FROM messages WHERE id = ?1", [testing::MESSAGE])?;
                conn.execute(
                    "INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                         subject, from_addr, date, is_read, body_state)
                     VALUES (?1, ?2, 1, 1, 6, 'lunch@test.dev', 'Lunch', 'b@test.dev', 2000, 0,
                             'fetching')",
                    rusqlite::params![testing::MESSAGE, thread_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        release_all(ctx, 1, [testing::MESSAGE], BodyFailure::Failed).await;
        assert_eq!(ctx.body_failures.recorded(testing::MESSAGE), None);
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
        assert_eq!(ctx.body_failures.recorded(testing::MESSAGE), None);
    }
}
