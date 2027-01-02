//! How much of an account's mail comes over Gmail's IMAP in 24 hours. Google
//! suspends an account that goes over 2,500 MB, with all its apps, so this
//! app stays far below. The bytes count before a command that brings them is
//! sent, and in the mail store, which keeps them across restarts.

use super::SyncCtx;
use crate::error::{CoreError, Result};
use crate::models::now_ms;
use rusqlite::{Connection, params};

/// The most of a day.
const MOST: u64 = 500 * 1000 * 1000;
const USED_UP: &str = "what comes of a day over Gmail's IMAP came already";
const HOUR_MS: i64 = 60 * 60 * 1000;

#[derive(Clone)]
pub(super) struct Day {
    db: crate::db::Db,
    account_id: i64,
}

/// Bytes that count already, for a command that may be sent.
#[must_use = "what came may be less, or more"]
pub(super) struct Taken {
    day: Day,
    bytes: u64,
}

impl Day {
    pub(super) fn of(ctx: &SyncCtx, account_id: i64) -> Self {
        Self {
            db: ctx.db.clone(),
            account_id,
        }
    }

    /// Counts `bytes` for a command, or fails when that many no longer fit in
    /// the day. It may be sent once this went well.
    pub(super) async fn take(&self, bytes: u64) -> Result<Taken> {
        let account_id = self.account_id;
        let fits = self
            .db
            .write_telling(move |conn| {
                let fits = take(conn, account_id, bytes, MOST, now_ms())?;
                Ok((fits, false))
            })
            .await?;
        if !fits {
            return Err(CoreError::Other(USED_UP.into()));
        }
        Ok(Taken {
            day: self.clone(),
            bytes,
        })
    }
}

/// Whether [`Day::take`] failed as the day is used up.
pub(super) fn is_used_up(error: &CoreError) -> bool {
    matches!(error, CoreError::Other(text) if text == USED_UP)
}

impl Taken {
    /// Counts what came in place of what was taken. Without it, as when the
    /// connection broke, what was taken stands.
    pub(super) async fn came(self, bytes: u64) -> Result<()> {
        let account_id = self.day.account_id;
        let more = i64::try_from(bytes).unwrap_or(i64::MAX)
            - i64::try_from(self.bytes).unwrap_or(i64::MAX);
        self.day
            .db
            .write_telling(move |conn| Ok((add(conn, account_id, more, now_ms())?, false)))
            .await
    }
}

/// Counts `bytes` for the account at `now` unless the last 24 hours then hold
/// more than `most`.
fn take(conn: &mut Connection, account_id: i64, bytes: u64, most: u64, now: i64) -> Result<bool> {
    let tx = conn.transaction()?;
    let hour = now.div_euclid(HOUR_MS);
    // The hour that began up to 24 hours ago counts in full.
    tx.execute("DELETE FROM gmail_imap_hours WHERE hour < ?1", [hour - 24])?;
    // A clock that was set back leaves hours that are still to come. They
    // count from now on, or they would count until the clock is there again.
    let ahead: i64 = tx.query_row(
        "SELECT COALESCE(SUM(bytes), 0) FROM gmail_imap_hours WHERE account_id = ?1 AND hour > ?2",
        [account_id, hour],
        |row| row.get(0),
    )?;
    if ahead != 0 {
        tx.execute(
            "DELETE FROM gmail_imap_hours WHERE account_id = ?1 AND hour > ?2",
            [account_id, hour],
        )?;
        add(&tx, account_id, ahead, now)?;
    }
    let came: i64 = tx.query_row(
        "SELECT COALESCE(SUM(bytes), 0) FROM gmail_imap_hours WHERE account_id = ?1",
        [account_id],
        |row| row.get(0),
    )?;
    let fits = u64::try_from(came).unwrap_or(0).saturating_add(bytes) <= most;
    if fits {
        add(
            &tx,
            account_id,
            i64::try_from(bytes).unwrap_or(i64::MAX),
            now,
        )?;
    }
    tx.commit()?;
    Ok(fits)
}

fn add(conn: &Connection, account_id: i64, bytes: i64, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO gmail_imap_hours (account_id, hour, bytes) VALUES (?1, ?2, ?3)
         ON CONFLICT (account_id, hour) DO UPDATE SET bytes = bytes + excluded.bytes",
        params![account_id, now.div_euclid(HOUR_MS), bytes],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The store at `path`, with the accounts 1 and 2.
    fn store(path: &std::path::Path) -> Connection {
        let mut conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT OR IGNORE INTO accounts (
                id, email, provider, auth_kind, mail_protocol, username, incoming_host,
                incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES
               (1, 'a@gmail.example', 'gmail', 'oauth2', 'gmail', 'a', '', 0, '', 0, 0, '{}'),
               (2, 'b@gmail.example', 'gmail', 'oauth2', 'gmail', 'b', '', 0, '', 0, 0, '{}');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn a_day_holds_no_more_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let open = || store(&dir.path().join("mail.db"));
        let now = 1_000 * HOUR_MS + 5;
        assert!(take(&mut open(), 1, 60, 100, now).unwrap());
        // Each of these starts anew from what is on disk.
        assert!(!take(&mut open(), 1, 41, 100, now + HOUR_MS).unwrap());
        assert!(take(&mut open(), 1, 40, 100, now + HOUR_MS).unwrap());
        assert!(!take(&mut open(), 1, 1, 100, now + 23 * HOUR_MS).unwrap());
        // Another account has a day of its own.
        assert!(take(&mut open(), 2, 100, 100, now).unwrap());
        // The first 60 are more than 24 hours ago, the 40 aren't.
        assert!(!take(&mut open(), 1, 61, 100, now + 25 * HOUR_MS).unwrap());
        assert!(take(&mut open(), 1, 60, 100, now + 25 * HOUR_MS).unwrap());
    }

    #[test]
    fn what_came_takes_the_place_of_what_was_taken() {
        let mut conn = store(":memory:".as_ref());
        assert!(take(&mut conn, 1, 100, 100, 0).unwrap());
        add(&conn, 1, -70, 0).unwrap();
        assert!(take(&mut conn, 1, 70, 100, 0).unwrap());
        assert!(!take(&mut conn, 1, 1, 100, 0).unwrap());
    }

    #[test]
    fn a_clock_set_back_frees_nothing() {
        let mut conn = store(":memory:".as_ref());
        let now = 1_000 * HOUR_MS;
        let before = now - 480 * HOUR_MS;
        assert!(take(&mut conn, 1, 100, 100, now).unwrap());
        assert!(!take(&mut conn, 1, 1, 100, before).unwrap());
        // It counts for a day from then, not until the clock is there again.
        assert!(!take(&mut conn, 1, 1, 100, before + 24 * HOUR_MS).unwrap());
        assert!(take(&mut conn, 1, 100, 100, before + 25 * HOUR_MS).unwrap());
    }

    #[test]
    fn the_count_leaves_with_the_account() {
        let mut conn = store(":memory:".as_ref());
        assert!(take(&mut conn, 1, 60, 100, 0).unwrap());
        assert!(take(&mut conn, 2, 70, 100, 0).unwrap());
        conn.execute("DELETE FROM accounts WHERE id = 1", [])
            .unwrap();
        let left: i64 = conn
            .query_row("SELECT SUM(bytes) FROM gmail_imap_hours", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(left, 70);
    }
}
