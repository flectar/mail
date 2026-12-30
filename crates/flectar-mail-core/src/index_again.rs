//! Mail indexed again for search, after words without spaces came to be
//! cut up (migration 120, [`crate::search::unspaced`]) and recipient lists
//! came to contribute only names and addresses (migration 129). Each
//! upgrade only notes where this starts, so a large mailbox opens at once
//! after it. The messages are looked at here in the background, a few at a
//! time from the latest down, and only what is indexed another way now is
//! written: a message, the names of its files, and the text of those.
//! Until then a search finds them as it did before. Sync, the user's actions
//! and bodies being downloaded go first.

use crate::Core;
use crate::db::repo;
use crate::error::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::time::Duration;
use tokio::time::Instant;

/// How long after the app starts the first messages are looked at. Shorter
/// than for other background work: whoever opens the app only briefly gets on
/// with this too, and `foreground_busy` holds it back during the first sync.
const FIRST_AFTER: Duration = Duration::from_secs(10);
/// Messages looked at in one read, while their text stays under
/// [`BATCH_TEXT`] characters, and indexed again in one write. The user's
/// actions wait behind that write, so it is a short one.
const BATCH: i64 = 50;
const BATCH_TEXT: i64 = 1 << 18;
/// The pause after each batch, which keeps this in the background.
const PAUSE: Duration = Duration::from_millis(200);
/// How often this looks whether the foreground is busy
/// ([`repo::messages::foreground_busy`]), and how long it waits when it is.
const LOOK_EVERY: Duration = Duration::from_secs(3);
/// How long this waits after a failure.
const AFTER_FAILURE: Duration = Duration::from_secs(60);

/// What a turn found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Turn {
    /// It went through a batch.
    Indexed,
    /// The foreground was busy, so it did nothing.
    Busy,
    /// No message is left.
    Done,
}

enum Next {
    Busy,
    /// No message is left. `noted` says whether where this stands is noted
    /// still.
    Done {
        noted: bool,
    },
    Batch(Batch),
}

/// The messages of a batch to index again, and the last it looked at.
#[derive(Debug, Default)]
struct Batch {
    last: i64,
    messages: Vec<i64>,
    files: Vec<i64>,
}

impl Core {
    /// Long-lived loop, until every message has been looked at.
    pub(crate) async fn index_again_loop(&self) {
        tokio::time::sleep(FIRST_AFTER).await;
        // When the foreground was last found not busy.
        let mut looked_at = None::<Instant>;
        loop {
            let look = looked_at.is_none_or(|at| at.elapsed() >= LOOK_EVERY);
            let wait = match self.index_messages_again(look).await {
                Ok(Turn::Indexed) => {
                    if look {
                        looked_at = Some(Instant::now());
                    }
                    PAUSE
                }
                Ok(Turn::Busy) => LOOK_EVERY,
                Ok(Turn::Done) => return,
                Err(error) => {
                    tracing::warn!(%error, "indexing mail again failed");
                    AFTER_FAILURE
                }
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// Indexes the next batch of messages again where that changes something,
    /// unless `look` finds the foreground busy.
    pub(crate) async fn index_messages_again(&self, look: bool) -> Result<Turn> {
        let pace = self.pace.clone();
        let next = self
            .db
            .read(move |conn| {
                let Some(below) = stands_at(conn)? else {
                    return Ok(Next::Done { noted: false });
                };
                if look && repo::messages::foreground_busy(conn, &pace)? {
                    return Ok(Next::Busy);
                }
                Ok(match next_batch(conn, below)? {
                    Some(batch) => Next::Batch(batch),
                    None => Next::Done { noted: true },
                })
            })
            .await?;
        match next {
            Next::Busy => Ok(Turn::Busy),
            Next::Done { noted } => {
                if noted {
                    self.db
                        .write(|conn| {
                            conn.execute("DELETE FROM messages_to_index_again", [])?;
                            Ok(())
                        })
                        .await?;
                }
                Ok(Turn::Done)
            }
            Next::Batch(batch) => {
                self.db.write(move |conn| index_batch(conn, &batch)).await?;
                Ok(Turn::Indexed)
            }
        }
    }
}

/// The id every message still to be looked at is below.
fn stands_at(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT below FROM messages_to_index_again", [], |row| {
            row.get(0)
        })
        .optional()?)
}

/// The latest messages below `below`, up to [`BATCH`] of them and
/// [`BATCH_TEXT`] characters, and always one. None when there is no other.
fn next_batch(conn: &Connection, below: i64) -> Result<Option<Batch>> {
    // Even malformed lists can have put words in the old index.
    let rows = conn
        .prepare_cached(
            "SELECT id, to_json <> '[]' OR cc_json <> '[]'
             FROM messages WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
        )?
        .query_map(params![below, BATCH], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut batch = Batch::default();
    let mut characters = 0;
    for (id, recipients) in rows {
        let (differs, length) = repo::search::indexed_another_way(conn, id)?;
        batch.last = id;
        if recipients || differs {
            batch.messages.push(id);
        }
        if differs {
            batch.files.push(id);
        }
        characters += length;
        if characters >= BATCH_TEXT {
            break;
        }
    }
    Ok(Some(batch))
}

/// Indexes the messages of `batch` again and notes how far this is, in one
/// transaction: closed at any time, the app goes on from there.
fn index_batch(conn: &mut Connection, batch: &Batch) -> Result<()> {
    let tx = conn.transaction()?;
    for &id in &batch.messages {
        repo::search::index_message(&tx, id)?;
    }
    for &id in &batch.files {
        repo::search::index_files(&tx, id)?;
    }
    tx.execute(
        "UPDATE messages_to_index_again SET below = ?1",
        [batch.last],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
#[path = "index_again_tests.rs"]
mod tests;
