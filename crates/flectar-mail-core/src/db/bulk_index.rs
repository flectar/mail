//! Keeps the search index from being joined again and again while mail comes
//! in bulk, and joins it once the store rests.
//!
//! FTS5 writes what a transaction adds to the index as a piece of its own and
//! joins pieces as they get many, which writes them again. By its defaults it
//! joins four of a size, and any piece a tenth of which was deleted. During a
//! first sync that is most of what the app writes, as each message is indexed
//! with its header and once more with its text, for which the first entry is
//! deleted. See <https://www.sqlite.org/fts5.html#special_insert_commands>.

use super::{Bulk, BulkWrites};
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

/// How many pieces of a size FTS5 joins bit by bit as more is written, how
/// many it joins at once if that falls behind, and the percentage of deleted
/// entries from which it joins a piece again. They are stored in the index.
struct Rules {
    automerge: i64,
    crisismerge: i64,
    deletemerge: i64,
}

/// FTS5's own.
const USUAL: Rules = Rules {
    automerge: 4,
    crisismerge: 16,
    deletemerge: 10,
};
const IN_BULK: Rules = Rules {
    automerge: 16,
    crisismerge: 64,
    deletemerge: 0,
};
/// How many rows a bulk download changes before the rules are others for it.
/// Ordinary mail is indexed as usual.
const BULK_ROWS: u64 = 10_000;
/// How long a step of the joining may hold up what the user does next.
const STEP_WITHIN: Duration = Duration::from_millis(50);
/// How many pages a step writes, at first and at most.
const STEP_PAGES: i64 = 60;
const STEP_PAGES_AT_MOST: i64 = 250;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// Nobody has looked since the connection opened.
    Unknown,
    Usual,
    InBulk,
    /// The index isn't joined since a bulk download.
    Unjoined,
}

pub(super) struct IndexKeeper {
    bulk: Arc<Bulk>,
    state: State,
    /// How many rows the connection had changed when the bulk download began.
    began: Option<u64>,
    step_pages: i64,
    /// Held while the index is joined, so that the log is kept as during a
    /// download.
    joining: Option<BulkWrites>,
}

impl IndexKeeper {
    pub(super) fn new(bulk: Arc<Bulk>) -> Self {
        Self {
            bulk,
            state: State::Unknown,
            began: None,
            step_pages: STEP_PAGES,
            joining: None,
        }
    }

    fn in_bulk(&self) -> bool {
        self.bulk.downloads.load(Ordering::Relaxed) > usize::from(self.joining.is_some())
    }

    /// Whether the index is to be joined now, by [`Self::join`].
    pub(super) fn joins(&self) -> bool {
        self.joining.is_some()
    }

    /// Called when the connection closes.
    pub(super) fn closing(&mut self) {
        self.state = State::Unknown;
        self.began = None;
        self.joining = None;
    }

    /// Somebody has work for the store. The joining goes on at the next rest.
    pub(super) fn before_job(&mut self, conn: &Connection) {
        self.joining = None;
        if !self.in_bulk() {
            self.began = None;
            return;
        }
        let changes = conn.total_changes();
        let began = *self.began.get_or_insert(changes);
        if self.state == State::InBulk || changes - began < BULK_ROWS {
            return;
        }
        match set_rules(conn, &IN_BULK) {
            Ok(()) => self.state = State::InBulk,
            Err(error) => {
                self.began = None;
                tracing::debug!(%error, "could not prepare the search index for a download");
            }
        }
    }

    /// Called once a burst of work is over. An app that was closed during a
    /// bulk download has left its rules in the index.
    pub(super) fn at_rest(&mut self, conn: &Connection) {
        if self.joining.is_some() || self.in_bulk() {
            return;
        }
        if self.state == State::Unknown {
            match crisis_rule(conn) {
                Ok(rule) if rule.is_none_or(|rule| rule == USUAL.crisismerge) => {
                    self.state = State::Usual;
                }
                Ok(_) => self.state = State::Unjoined,
                Err(error) => tracing::debug!(%error, "could not read the search index's rules"),
            }
        }
        if matches!(self.state, State::InBulk | State::Unjoined) {
            // Until all is joined, the next write would join whatever is there
            // in one go by the usual rule.
            let rules = Rules {
                crisismerge: IN_BULK.crisismerge,
                ..USUAL
            };
            match set_rules(conn, &rules) {
                Ok(()) => {
                    self.state = State::Unjoined;
                    self.bulk.downloads.fetch_add(1, Ordering::Relaxed);
                    self.joining = Some(BulkWrites(Arc::clone(&self.bulk)));
                }
                Err(error) => tracing::debug!(%error, "could not start to join the search index"),
            }
        }
    }

    /// Joins some more of the index. Ends the joining with the last of it.
    pub(super) fn join(&mut self, conn: &Connection) {
        let started = Instant::now();
        let more = join_step(conn, self.step_pages).and_then(|more| {
            if !more {
                set_rules(conn, &USUAL)?;
            }
            Ok(more)
        });
        match more {
            Ok(true) => {
                let took = started.elapsed();
                if took > STEP_WITHIN {
                    self.step_pages = (self.step_pages / 2).max(1);
                } else if took < STEP_WITHIN / 4 {
                    self.step_pages = (self.step_pages * 2).min(STEP_PAGES_AT_MOST);
                }
                return;
            }
            Ok(false) => self.state = State::Usual,
            // The next rest goes on.
            Err(error) => tracing::debug!(%error, "could not join the search index"),
        }
        self.joining = None;
    }
}

fn set_rules(conn: &Connection, rules: &Rules) -> rusqlite::Result<()> {
    let all = conn.unchecked_transaction()?;
    for (name, value) in [
        ("automerge", rules.automerge),
        ("crisismerge", rules.crisismerge),
        ("deletemerge", rules.deletemerge),
    ] {
        command(&all, name, value)?;
    }
    all.commit()
}

fn command(conn: &Connection, name: &str, value: i64) -> rusqlite::Result<()> {
    conn.prepare_cached("INSERT INTO messages_fts(messages_fts, rank) VALUES (?1, ?2)")?
        .execute(params![name, value])?;
    Ok(())
}

/// The rule that tells whether the index was left as in a bulk download. An
/// index has none until it is set for the first time.
fn crisis_rule(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT v FROM messages_fts_config WHERE k = 'crisismerge'",
        [],
        |row| row.get(0),
    )
    .optional()
}

/// Joins pieces until about `pages` are written. Returns whether there was
/// something to join: FTS5 changes fewer than two rows if not.
fn join_step(conn: &Connection, pages: i64) -> rusqlite::Result<bool> {
    let changes = conn.total_changes();
    command(conn, "merge", pages)?;
    Ok(conn.total_changes() - changes >= 2)
}

#[cfg(test)]
mod tests {
    use super::super::{Db, testutil};
    use super::*;

    fn rules(conn: &Connection) -> [Option<i64>; 3] {
        ["automerge", "crisismerge", "deletemerge"].map(|name| {
            conn.query_row(
                "SELECT v FROM messages_fts_config WHERE k = ?1",
                [name],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
        })
    }

    fn all(rules: &Rules) -> [Option<i64>; 3] {
        [rules.automerge, rules.crisismerge, rules.deletemerge].map(Some)
    }

    /// Indexes messages `from` to `to`, ten to a transaction, each with its
    /// header first and then once more with its text, as a download does.
    fn index(conn: &Connection, from: i64, to: i64) {
        for first in (from..to).step_by(10) {
            let ids = first..(first + 10).min(to);
            for text in ["", "harbour"] {
                let ten = conn.unchecked_transaction().unwrap();
                for id in ids.clone() {
                    ten.execute("DELETE FROM messages_fts WHERE rowid = ?1", [id])
                        .unwrap();
                    ten.execute(
                        "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
                         VALUES (?1, 'number' || ?1, 'sender' || (?1 % 7), 'me', ?2 || ' w' || ?1)",
                        params![id, text],
                    )
                    .unwrap();
                }
                ten.commit().unwrap();
            }
        }
    }

    /// The pieces the index consists of.
    fn pieces(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(DISTINCT id >> 37) FROM messages_fts_data
             WHERE id >> 37 BETWEEN 1 AND 65535",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn found(conn: &Connection, words: &str) -> Vec<(i64, String)> {
        conn.prepare(
            "SELECT rowid, format('%.9f', bm25(messages_fts, 4.0, 2.0, 2.0, 1.0))
             FROM messages_fts WHERE messages_fts MATCH ?1 ORDER BY rowid",
        )
        .unwrap()
        .query_map([words], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// Joins until the keeper has enough, which has to be soon.
    fn join_all(keeper: &mut IndexKeeper, conn: &Connection) {
        for _ in 0..1_000 {
            if !keeper.joins() {
                return;
            }
            keeper.join(conn);
        }
        panic!("the joining never ends");
    }

    fn download(bulk: &Arc<Bulk>) -> BulkWrites {
        bulk.downloads.fetch_add(1, Ordering::Relaxed);
        BulkWrites(Arc::clone(bulk))
    }

    fn change_rows(conn: &Connection, rows: u64) {
        conn.execute_batch("CREATE TEMP TABLE IF NOT EXISTS changed(n)")
            .unwrap();
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO changed SELECT i FROM n",
            [rows as i64],
        )
        .unwrap();
    }

    /// Neither an ordinary start nor ordinary mail writes to the rules.
    #[test]
    fn only_a_large_download_changes_the_rules() {
        let conn = testutil::conn();
        let bulk = Arc::new(Bulk::default());
        let mut keeper = IndexKeeper::new(Arc::clone(&bulk));
        let before = conn.total_changes();
        keeper.before_job(&conn);
        keeper.at_rest(&conn);
        assert!(!keeper.joins());
        assert_eq!(conn.total_changes(), before);

        change_rows(&conn, BULK_ROWS);
        keeper.before_job(&conn);
        let small = download(&bulk);
        keeper.before_job(&conn);
        change_rows(&conn, BULK_ROWS - 1);
        keeper.before_job(&conn);
        drop(small);
        keeper.before_job(&conn);
        keeper.at_rest(&conn);
        assert!(!keeper.joins());
        assert_eq!(rules(&conn), [None; 3]);

        let _large = download(&bulk);
        keeper.before_job(&conn);
        change_rows(&conn, BULK_ROWS);
        keeper.before_job(&conn);
        assert_eq!(rules(&conn), all(&IN_BULK));
        keeper.at_rest(&conn);
        assert!(!keeper.joins(), "the download goes on");
    }

    /// The app was closed in the middle of a download. The next one joins the
    /// index at its first rest, bit by bit, and finds the same after that.
    #[test]
    fn a_download_that_was_cut_off_is_joined_later() {
        let conn = testutil::conn();
        set_rules(&conn, &IN_BULK).unwrap();
        // Fewer pieces than those rules join.
        index(&conn, 1, 71);
        conn.execute("DELETE FROM messages_fts WHERE rowid % 5 = 0", [])
            .unwrap();
        let searches = ["harbour", "sender3 harbour", "w42", "number45"];
        let before = searches.map(|words| found(&conn, words));
        assert_eq!(before[0].len(), 56);
        assert!(before[3].is_empty(), "deleted");
        assert!(pieces(&conn) > 10);

        let bulk = Arc::new(Bulk::default());
        let mut keeper = IndexKeeper::new(Arc::clone(&bulk));
        keeper.step_pages = 1;
        keeper.at_rest(&conn);
        assert!(keeper.joins());
        keeper.join(&conn);
        assert!(keeper.joins(), "a step is only some of it");
        assert_eq!(rules(&conn), [Some(4), Some(64), Some(10)]);

        // Somebody does something, until the next rest.
        keeper.before_job(&conn);
        assert!(!keeper.joins());
        assert_eq!(bulk.downloads.load(Ordering::Relaxed), 0);
        assert_eq!(searches.map(|words| found(&conn, words)), before);
        keeper.at_rest(&conn);
        join_all(&mut keeper, &conn);
        assert_eq!(rules(&conn), all(&USUAL));
        assert!(pieces(&conn) < 4);
        assert_eq!(searches.map(|words| found(&conn, words)), before);
        assert_eq!(bulk.downloads.load(Ordering::Relaxed), 0);

        let done = conn.total_changes();
        keeper.at_rest(&conn);
        assert!(!keeper.joins());
        assert_eq!(conn.total_changes(), done, "it's over");
    }

    /// The rules are those for a download again when one begins before the
    /// index is joined.
    #[test]
    fn a_download_may_begin_before_the_index_is_joined() {
        let conn = testutil::conn();
        set_rules(&conn, &IN_BULK).unwrap();
        index(&conn, 1, 300);
        let bulk = Arc::new(Bulk::default());
        let mut keeper = IndexKeeper::new(Arc::clone(&bulk));
        keeper.at_rest(&conn);
        assert!(keeper.joins());
        let texts = download(&bulk);
        keeper.before_job(&conn);
        assert!(!keeper.joins());
        change_rows(&conn, BULK_ROWS);
        keeper.before_job(&conn);
        assert_eq!(rules(&conn), all(&IN_BULK));
        drop(texts);
        keeper.at_rest(&conn);
        join_all(&mut keeper, &conn);
        assert_eq!(rules(&conn), all(&USUAL));
    }

    /// The store's writer joins the index by itself once it is told of a rest,
    /// and leaves no log behind.
    #[tokio::test]
    async fn the_writer_joins_the_index_at_rest() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let mail = Db::open(&path).unwrap();
        let texts = mail.bulk_writes();
        for rows in [BULK_ROWS, 1] {
            mail.write(move |conn| {
                change_rows(conn, rows);
                Ok(())
            })
            .await
            .unwrap();
        }
        mail.write(|conn| {
            assert_eq!(rules(conn), all(&IN_BULK));
            index(conn, 1, 300);
            Ok(())
        })
        .await
        .unwrap();
        drop(texts);
        mail.release_cache_memory().await.unwrap();
        let asked = Instant::now();
        // The reader doesn't disturb the writer.
        while mail.read(|conn| Ok(rules(conn))).await.unwrap() != all(&USUAL) {
            assert!(asked.elapsed() < super::super::BUSY_TIMEOUT, "never joined");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(mail.read(|conn| Ok(pieces(conn))).await.unwrap() < 4);
        let log = super::super::repair::beside(&path, "-wal");
        while std::fs::metadata(&log).map_or(0, |log| log.len()) > 0 {
            assert!(asked.elapsed() < super::super::BUSY_TIMEOUT, "a log stays");
            tokio::time::sleep(Duration::from_millis(5)).await;
            // It stays until the next rest if this test read just then.
            mail.release_cache_memory().await.unwrap();
        }
    }
}
