use crate::error::{CoreError, Result};
use crate::models::now_ms;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashSet;

/// The `next_retry_at` of another copy that isn't to be fetched (see
/// [`note_copy`]).
const NOT_WANTED: i64 = i64::MAX;
/// The `next_retry_at` of another copy to fetch with this check or the next.
const WANTED: i64 = 0;
/// Whether message `m` can stand for the copy `sync_failures` notes. Mail the
/// user sent to themselves shows both in Sent and in the Inbox (see
/// [`super::messages::in_sent_or_inbox`]).
const STANDS_FOR_COPY: &str = "NOT EXISTS (
    SELECT 1 FROM folders home JOIN folders f ON f.id = sync_failures.folder_id
    WHERE home.id = m.folder_id
      AND (home.role, f.role) IN (VALUES ('sent', 'inbox'), ('inbox', 'sent')))";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncFailure {
    pub id: i64,
    pub account_id: i64,
    pub stage: String,
    pub folder_id: Option<i64>,
    pub message_id: Option<i64>,
    pub uid: Option<i64>,
    pub attempts: i64,
    pub next_retry_at: Option<i64>,
    pub last_error: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// For a header the Inbox's scan for new mail left here, the first UID
    /// that arrived while the account was followed. Fetched again, the
    /// message is sorted by the rules and may notify, as the scan would have
    /// done (#995).
    pub notify_min_uid: Option<i64>,
}

fn from_row(row: &Row) -> rusqlite::Result<SyncFailure> {
    Ok(SyncFailure {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        stage: row.get("stage")?,
        folder_id: row.get("folder_id")?,
        message_id: row.get("message_id")?,
        uid: row.get("uid")?,
        attempts: row.get("attempts")?,
        next_retry_at: row.get("next_retry_at")?,
        last_error: row.get("last_error")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        notify_min_uid: row.get("notify_min_uid")?,
    })
}

/// Keep `uid`'s header for the ledger to fetch again. `notify_min_uid` is
/// the Inbox scan's, for new mail it leaves here (see
/// [`SyncFailure::notify_min_uid`]). A later record without one keeps it.
pub fn record_header(
    conn: &Connection,
    folder_id: i64,
    uid: i64,
    next_retry_at: Option<i64>,
    error: &str,
    notify_min_uid: Option<i64>,
) -> Result<i64> {
    record_header_at(
        conn,
        folder_id,
        uid,
        next_retry_at,
        error,
        notify_min_uid,
        now_ms(),
    )
}

pub fn record_header_at(
    conn: &Connection,
    folder_id: i64,
    uid: i64,
    next_retry_at: Option<i64>,
    error: &str,
    notify_min_uid: Option<i64>,
    now: i64,
) -> Result<i64> {
    let changed = conn.execute(
        "INSERT INTO sync_failures (
             account_id, stage, folder_id, uid, next_retry_at, last_error, created_at, updated_at,
             notify_min_uid
         )
         SELECT account_id, 'header', id, ?2, ?3, ?4, ?5, ?5, ?6
         FROM folders WHERE id = ?1
         ON CONFLICT(folder_id, uid) WHERE stage = 'header' DO UPDATE SET
             attempts = sync_failures.attempts + 1,
             next_retry_at = excluded.next_retry_at,
             last_error = excluded.last_error,
             updated_at = excluded.updated_at,
             notify_min_uid = COALESCE(excluded.notify_min_uid, sync_failures.notify_min_uid)",
        params![folder_id, uid, next_retry_at, error, now, notify_min_uid],
    )?;
    if changed == 0 {
        return Err(CoreError::NotFound(format!("folder {folder_id}")));
    }
    Ok(conn.query_row(
        "SELECT id FROM sync_failures
         WHERE stage = 'header' AND folder_id = ?1 AND uid = ?2",
        params![folder_id, uid],
        |row| row.get(0),
    )?)
}

pub fn record_content(
    conn: &Connection,
    message_id: i64,
    next_retry_at: Option<i64>,
    error: &str,
) -> Result<i64> {
    record_content_at(conn, message_id, next_retry_at, error, now_ms())
}

/// Attempt count of the content-stage failure for a message (`0` when none has
/// been recorded yet). Callers use it to widen the retry backoff so a body
/// that keeps failing does not re-run every minute forever.
pub fn content_attempts(conn: &Connection, message_id: i64) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT attempts FROM sync_failures WHERE stage = 'content' AND message_id = ?1",
            params![message_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

pub fn record_content_at(
    conn: &Connection,
    message_id: i64,
    next_retry_at: Option<i64>,
    error: &str,
    now: i64,
) -> Result<i64> {
    let changed = conn.execute(
        "INSERT INTO sync_failures (
             account_id, stage, message_id, next_retry_at, last_error, created_at, updated_at
         )
         SELECT account_id, 'content', id, ?2, ?3, ?4, ?4
         FROM messages WHERE id = ?1
         ON CONFLICT(message_id) WHERE stage = 'content' DO UPDATE SET
             attempts = sync_failures.attempts + 1,
             next_retry_at = excluded.next_retry_at,
             last_error = excluded.last_error,
             updated_at = excluded.updated_at",
        params![message_id, next_retry_at, error, now],
    )?;
    if changed == 0 {
        return Err(CoreError::NotFound(format!("message {message_id}")));
    }
    Ok(conn.query_row(
        "SELECT id FROM sync_failures WHERE stage = 'content' AND message_id = ?1",
        params![message_id],
        |row| row.get(0),
    )?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<SyncFailure>> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, stage, folder_id, message_id, uid, attempts,
                next_retry_at, last_error, created_at, updated_at, notify_min_uid
         FROM sync_failures WHERE id = ?1",
    )?;
    Ok(stmt.query_row(params![id], from_row).optional()?)
}

fn due(
    conn: &Connection,
    account_id: i64,
    stage: &str,
    now: i64,
    limit: i64,
) -> Result<Vec<SyncFailure>> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, stage, folder_id, message_id, uid, attempts,
                next_retry_at, last_error, created_at, updated_at, notify_min_uid
         FROM sync_failures
         WHERE account_id = ?1 AND stage = ?2 AND attempts > 0
           AND (next_retry_at IS NULL OR next_retry_at <= ?3)
         ORDER BY updated_at, id LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(params![account_id, stage, now, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn due_headers(
    conn: &Connection,
    account_id: i64,
    now: i64,
    limit: i64,
) -> Result<Vec<SyncFailure>> {
    due(conn, account_id, "header", now, limit)
}

/// When the next header that failed gets another try. A time that is over says
/// that one is due.
pub fn next_header_retry(conn: &Connection, account_id: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MIN(next_retry_at) FROM sync_failures
         WHERE account_id = ?1 AND stage = 'header' AND attempts > 0",
        [account_id],
        |row| row.get(0),
    )?)
}

pub fn due_content(
    conn: &Connection,
    account_id: i64,
    now: i64,
    limit: i64,
) -> Result<Vec<SyncFailure>> {
    due(conn, account_id, "content", now, limit)
}

/// The headers of new mail that `folder_id`'s scan left here (see
/// [`SyncFailure::notify_min_uid`]) and that are due at `now`, oldest first,
/// but those that failed `tries` times or more.
pub fn due_new_mail(
    conn: &Connection,
    folder_id: i64,
    now: i64,
    tries: i64,
    limit: i64,
) -> Result<Vec<SyncFailure>> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, stage, folder_id, message_id, uid, attempts,
                next_retry_at, last_error, created_at, updated_at, notify_min_uid
         FROM sync_failures
         WHERE stage = 'header' AND folder_id = ?1 AND uid IS NOT NULL
           AND notify_min_uid IS NOT NULL AND attempts < ?2
           AND (next_retry_at IS NULL OR next_retry_at <= ?3)
         ORDER BY updated_at, id LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(params![folder_id, tries, now, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The UIDs of `folder_id` that need no fetching when the folder is
/// compared: those whose headers the ledger tries again by itself, and the
/// other copies of messages the app has with their place on the server.
pub fn header_uids(conn: &Connection, folder_id: i64) -> Result<HashSet<i64>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT uid FROM sync_failures
         WHERE stage = 'header' AND folder_id = ?1 AND uid IS NOT NULL
           AND (attempts > 0
                OR EXISTS (SELECT 1 FROM messages m
                           WHERE m.account_id = sync_failures.account_id
                             AND m.message_id = sync_failures.last_error
                             AND m.uid IS NOT NULL AND {STANDS_FOR_COPY}))"
    ))?;
    let uids = stmt
        .query_map(params![folder_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(uids)
}

/// Note that `uid` of `folder_id` is another copy of the message
/// `message_id`, which the app has elsewhere. Should that one leave its
/// folder, this one is fetched (see [`want_copies`]). Nothing failed, so a
/// copy has no attempts, which tells it from the ledger's other headers, and
/// it keeps the Message-ID in place of an error.
pub fn note_copy(conn: &Connection, folder_id: i64, uid: i64, message_id: &str) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO sync_failures (
             account_id, stage, folder_id, uid, attempts, next_retry_at, last_error,
             created_at, updated_at
         )
         SELECT account_id, 'header', id, ?2, 0, ?3, ?4, ?5, ?5
         FROM folders WHERE id = ?1
         ON CONFLICT(folder_id, uid) WHERE stage = 'header' DO UPDATE SET
             attempts = 0,
             next_retry_at = excluded.next_retry_at,
             last_error = excluded.last_error,
             updated_at = excluded.updated_at,
             notify_min_uid = NULL",
    )?
    .execute(params![folder_id, uid, NOT_WANTED, message_id, now_ms()])?;
    Ok(())
}

/// Have the account's other copies of `message_ids` fetched, which just left
/// the folders the app had them in.
pub fn want_copies(conn: &Connection, account_id: i64, message_ids: &[String]) -> Result<()> {
    if message_ids.is_empty() {
        return Ok(());
    }
    conn.execute(
        "UPDATE sync_failures SET next_retry_at = ?3
         WHERE account_id = ?1 AND stage = 'header' AND attempts = 0
           AND last_error IN (SELECT value FROM json_each(?2))",
        params![account_id, serde_json::to_string(message_ids)?, WANTED],
    )?;
    Ok(())
}

/// The copies [`want_copies`] asked for, as folder and UID.
pub fn wanted_copies(conn: &Connection, account_id: i64) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT folder_id, uid FROM sync_failures
         WHERE account_id = ?1 AND stage = 'header' AND next_retry_at = ?2 AND attempts = 0
         ORDER BY folder_id, uid",
    )?;
    Ok(stmt
        .query_map(params![account_id, WANTED], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// The wanted copies of messages the app has again need no fetching.
pub fn settle_copies(conn: &Connection, account_id: i64) -> Result<()> {
    conn.prepare_cached(&format!(
        "UPDATE sync_failures SET next_retry_at = ?3
         WHERE account_id = ?1 AND stage = 'header' AND next_retry_at = ?2 AND attempts = 0
           AND EXISTS (SELECT 1 FROM messages m
                       WHERE m.account_id = ?1 AND m.message_id = sync_failures.last_error
                         AND m.is_draft = 0 AND {STANDS_FOR_COPY})"
    ))?
    .execute(params![account_id, WANTED, NOT_WANTED])?;
    Ok(())
}

/// Forget the noted copies of `folder_id` that `keep` turns down, such as
/// those the server no longer has.
pub fn forget_copies(
    conn: &Connection,
    folder_id: i64,
    mut keep: impl FnMut(i64) -> bool,
) -> Result<()> {
    let uids = conn
        .prepare(
            "SELECT uid FROM sync_failures
             WHERE stage = 'header' AND folder_id = ?1 AND attempts = 0",
        )?
        .query_map(params![folder_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for uid in uids {
        if !keep(uid) {
            clear_header(conn, folder_id, uid)?;
        }
    }
    Ok(())
}

pub fn clear_header(conn: &Connection, folder_id: i64, uid: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "DELETE FROM sync_failures
             WHERE stage = 'header' AND folder_id = ?1 AND uid = ?2",
        )?
        .execute(params![folder_id, uid])?
        > 0)
}

pub fn clear_content(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached("DELETE FROM sync_failures WHERE stage = 'content' AND message_id = ?1")?
        .execute(params![message_id])?
        > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    #[test]
    fn header_failures_upsert_gate_and_clear() {
        let c = testutil::conn();
        testutil::seed_account(&c);

        let id = record_header_at(&c, 1, 42, Some(200), "fetch", None, 100).unwrap();
        assert!(due_headers(&c, 1, 199, 10).unwrap().is_empty());
        assert_eq!(
            record_header_at(&c, 1, 42, Some(300), "parse", None, 150).unwrap(),
            id
        );
        let row = get(&c, id).unwrap().unwrap();
        assert_eq!(row.attempts, 2);
        assert_eq!(row.last_error, "parse");
        assert_eq!(row.created_at, 100);
        assert_eq!(row.updated_at, 150);
        assert_eq!(row.notify_min_uid, None);
        assert_eq!(due_headers(&c, 1, 300, 10).unwrap(), vec![row]);
        assert!(clear_header(&c, 1, 42).unwrap());
        assert!(get(&c, id).unwrap().is_none());
    }

    /// New Inbox mail keeps the scan's notify point when the ledger records
    /// it again without one, so a retry that fails doesn't make it old mail
    /// (#995).
    #[test]
    fn a_header_keeps_its_notify_point() {
        let c = testutil::conn();
        testutil::seed_account(&c);

        let id = record_header_at(&c, 1, 42, Some(200), "NO", Some(40), 100).unwrap();
        assert_eq!(get(&c, id).unwrap().unwrap().notify_min_uid, Some(40));
        record_header_at(&c, 1, 42, Some(300), "BYE", None, 150).unwrap();
        let row = get(&c, id).unwrap().unwrap();
        assert_eq!((row.attempts, row.notify_min_uid), (2, Some(40)));
        assert_eq!(due_headers(&c, 1, 300, 10).unwrap(), vec![row]);
    }

    /// The live sync takes the new mail of one folder that is due, until it
    /// has failed too often, and leaves older mail to the history worker
    /// (#1080).
    #[test]
    fn new_mail_is_due_by_folder_until_it_fails_too_often() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        c.execute(
            "INSERT INTO folders (id, account_id, path) VALUES (2, 1, 'Lists')",
            [],
        )
        .unwrap();
        let record = |folder_id, uid, retry_at, notify_min_uid, now| {
            record_header_at(
                &c,
                folder_id,
                uid,
                Some(retry_at),
                "NO",
                notify_min_uid,
                now,
            )
            .unwrap()
        };
        let later = record(1, 44, 200, Some(40), 120);
        let first = record(1, 45, 100, Some(40), 110);
        record(1, 30, 100, None, 100);
        record(1, 46, 300, Some(40), 100);
        record(2, 47, 100, Some(40), 100);
        let worn = record(1, 48, 100, Some(40), 100);
        record(1, 48, 100, Some(40), 130);
        record(1, 48, 100, Some(40), 140);
        assert_eq!(get(&c, worn).unwrap().unwrap().attempts, 3);

        let due = |tries, limit| {
            due_new_mail(&c, 1, 200, tries, limit)
                .unwrap()
                .into_iter()
                .map(|row| row.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(due(3, 10), [first, later]);
        assert_eq!(due(3, 1), [first]);
        assert_eq!(due(4, 10), [first, later, worn]);
    }

    /// Another copy of a message waits without being tried until the message
    /// leaves its folder. Once tried and failed, it is a failure like others.
    #[test]
    fn another_copy_is_fetched_once_the_message_left() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        note_copy(&c, 1, 42, "one@test.dev").unwrap();
        note_copy(&c, 1, 43, "two@test.dev").unwrap();
        assert!(due_headers(&c, 1, i64::MAX, 10).unwrap().is_empty());
        assert!(wanted_copies(&c, 1).unwrap().is_empty());
        // Neither message is here, so comparing the folder fetches them.
        assert!(header_uids(&c, 1).unwrap().is_empty());

        want_copies(&c, 1, &["two@test.dev".into(), "three@test.dev".into()]).unwrap();
        settle_copies(&c, 1).unwrap();
        assert_eq!(wanted_copies(&c, 1).unwrap(), [(1, 43)]);
        assert!(due_headers(&c, 1, i64::MAX, 10).unwrap().is_empty());

        // A draft of it isn't the message, which the app then has again.
        let (_, message) = testutil::seed_message(&c, "a@test.dev", "Two", false);
        c.execute(
            "UPDATE messages SET message_id = 'two@test.dev', uid = 7 WHERE id = ?1",
            [message],
        )
        .unwrap();
        for (draft, wanted) in [(true, vec![(1, 43)]), (false, vec![])] {
            c.execute("UPDATE messages SET is_draft = ?1", [draft])
                .unwrap();
            settle_copies(&c, 1).unwrap();
            assert_eq!(wanted_copies(&c, 1).unwrap(), wanted);
        }
        assert_eq!(header_uids(&c, 1).unwrap(), [43].into());

        want_copies(&c, 1, &["two@test.dev".into()]).unwrap();
        record_header_at(&c, 1, 43, Some(200), "NO", None, 100).unwrap();
        assert!(wanted_copies(&c, 1).unwrap().is_empty());
        assert_eq!(due_headers(&c, 1, 200, 10).unwrap()[0].uid, Some(43));

        forget_copies(&c, 1, |_| false).unwrap();
        want_copies(&c, 1, &["one@test.dev".into()]).unwrap();
        assert!(wanted_copies(&c, 1).unwrap().is_empty());
    }

    #[test]
    fn content_failure_is_unique_per_message_and_cascades() {
        let c = testutil::conn();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        testutil::seed_account(&c);
        let (_, message_id) = testutil::seed_message(&c, "a@test.dev", "Body", false);

        let id = record_content_at(&c, message_id, None, "decode", 10).unwrap();
        assert_eq!(
            record_content_at(&c, message_id, Some(30), "fetch", 20).unwrap(),
            id
        );
        let due = due_content(&c, 1, 30, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].attempts, 2);
        c.execute("DELETE FROM messages WHERE id = ?1", params![message_id])
            .unwrap();
        assert!(get(&c, id).unwrap().is_none());
    }

    #[test]
    fn content_attempts_counts_recorded_failures() {
        let c = testutil::conn();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        testutil::seed_account(&c);
        let (_, message_id) = testutil::seed_message(&c, "a@test.dev", "Attempts", false);

        assert_eq!(content_attempts(&c, message_id).unwrap(), 0);
        record_content_at(&c, message_id, None, "decode", 10).unwrap();
        assert_eq!(content_attempts(&c, message_id).unwrap(), 1);
        record_content_at(&c, message_id, None, "decode", 20).unwrap();
        assert_eq!(content_attempts(&c, message_id).unwrap(), 2);
    }
}
