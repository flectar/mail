//! Kept bodies of HTML mail read again from the HTML kept with them, after
//! the way HTML is read changed (migration 086). The upgrade only notes
//! where the reading starts, so a large mailbox opens at once after it. The
//! bodies are read here in the background, a few at a time from the latest
//! message down, and stored as a downloaded body is. Sync, the user's
//! actions and bodies being downloaded go first, as they do for the
//! semantic index.

use crate::Core;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use rusqlite::{Connection, OptionalExtension, params};
use std::time::Duration;
use tokio::time::Instant;

/// How long after the app starts the first bodies are read, so that opening
/// and the first sync come first.
const FIRST_AFTER: Duration = Duration::from_secs(30);
/// Bodies read at a time, while their HTML stays under [`BATCH_BYTES`]. A
/// batch is converted off the database threads and stored in one write.
const BATCH: i64 = 16;
const BATCH_BYTES: usize = 1 << 20;
/// The pause after each batch, which keeps the reading in the background.
const PAUSE: Duration = Duration::from_millis(200);
/// How often the reading looks whether the foreground is busy
/// ([`repo::messages::foreground_busy`]), and how long it waits when it is.
const LOOK_EVERY: Duration = Duration::from_secs(3);
/// How long the reading waits after a failure.
const AFTER_FAILURE: Duration = Duration::from_secs(60);

/// What a turn of the reading found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Turn {
    /// It read a batch.
    Read,
    /// The foreground was busy, so it read none.
    Busy,
    /// No listed body is left.
    Done,
}

enum Next {
    Busy,
    /// No body is left to read. `noted` says whether where the reading
    /// stands is noted still.
    Done {
        noted: bool,
    },
    Listed(Vec<Listed>),
}

/// A message to read, with its kept body when that is to be read: it isn't
/// a draft's, it has HTML, and its text is UTF-8. Other bodies stay as they
/// are.
struct Listed {
    message_id: i64,
    kept: Option<Kept>,
}

struct Kept {
    subject: String,
    text: Option<String>,
    html: String,
    /// Gmail mail read in parts, without its original.
    gmail_parts: bool,
}

/// A message read, with its body as read again where that changed it.
struct Read {
    message_id: i64,
    changed: Option<Changed>,
}

/// A body read again: the text and HTML it changed, each None where it
/// stays, what follows from them, and the body it was read from.
struct Changed {
    text: Option<String>,
    html: Option<String>,
    snippet: String,
    verification_code: Option<String>,
    kept: Kept,
}

impl Core {
    /// Long-lived loop, until no body is left to read: reads the bodies again
    /// a batch at a time.
    pub(crate) async fn html_bodies_loop(&self) {
        tokio::time::sleep(FIRST_AFTER).await;
        // When the foreground was last found not busy.
        let mut looked_at = None::<Instant>;
        loop {
            let look = looked_at.is_none_or(|at| at.elapsed() >= LOOK_EVERY);
            let wait = match self.read_html_bodies_again(look).await {
                Ok(Turn::Read) => {
                    if look {
                        looked_at = Some(Instant::now());
                    }
                    PAUSE
                }
                Ok(Turn::Busy) => LOOK_EVERY,
                Ok(Turn::Done) => return,
                Err(error) => {
                    tracing::warn!(%error, "reading kept HTML bodies again failed");
                    AFTER_FAILURE
                }
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// Reads the next batch of bodies again, unless `look` finds the
    /// foreground busy, and tells the app of the conversations that changed.
    pub(crate) async fn read_html_bodies_again(&self, look: bool) -> Result<Turn> {
        let pace = self.pace.clone();
        let next = self
            .db
            .read(move |conn| {
                let Some(ids) = next_listed(conn)? else {
                    return Ok(Next::Done { noted: false });
                };
                if ids.is_empty() {
                    return Ok(Next::Done { noted: true });
                }
                if look && repo::messages::foreground_busy(conn, &pace)? {
                    return Ok(Next::Busy);
                }
                kept_bodies(conn, ids).map(Next::Listed)
            })
            .await?;
        let listed = match next {
            Next::Busy => return Ok(Turn::Busy),
            Next::Done { noted } => {
                if noted {
                    self.db
                        .write(|conn| {
                            conn.execute("DELETE FROM html_bodies_to_read_again", [])?;
                            Ok(())
                        })
                        .await?;
                }
                return Ok(Turn::Done);
            }
            Next::Listed(listed) => listed,
        };
        let ids: Vec<i64> = listed.iter().map(|listed| listed.message_id).collect();
        let read = match crate::tasks::spawn_blocking(move || read_listed(listed)).await {
            Ok(read) => read,
            // A body that can't be read stays as it is, and so do the others
            // of its batch, rather than hold up the rest.
            Err(error) if error.is_panic() => {
                tracing::warn!(?ids, "reading kept HTML bodies again panicked");
                ids.into_iter()
                    .map(|message_id| Read {
                        message_id,
                        changed: None,
                    })
                    .collect()
            }
            Err(error) => return Err(CoreError::Other(format!("reading HTML bodies: {error}"))),
        };
        let thread_ids = self.db.write(move |conn| store_read(conn, read)).await?;
        if !thread_ids.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        Ok(Turn::Read)
    }
}

/// The messages to read next, the latest first: those below where the
/// reading stands whose bodies have HTML. None once the reading is done.
fn next_listed(conn: &Connection) -> Result<Option<Vec<i64>>> {
    let Some(below) = conn
        .query_row("SELECT below FROM html_bodies_to_read_again", [], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?
    else {
        return Ok(None);
    };
    // typeof() reads a row's header, not its HTML.
    Ok(Some(
        conn.prepare_cached(
            "SELECT message_id FROM message_bodies
             WHERE message_id < ?1 AND typeof(html_body) = 'text'
             ORDER BY message_id DESC LIMIT ?2",
        )?
        .query_map(params![below, BATCH], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?,
    ))
}

/// The kept bodies of `ids`, in turn, as long as their HTML stays under
/// [`BATCH_BYTES`], and always the first.
fn kept_bodies(conn: &Connection, ids: Vec<i64>) -> Result<Vec<Listed>> {
    let mut body = conn.prepare_cached(
        "SELECT m.subject, m.is_draft, b.text_body, b.html_body,
                m.gm_msgid IS NOT NULL AND m.raw_path IS NULL
                  AND EXISTS (SELECT 1 FROM accounts a
                              WHERE a.id = m.account_id AND a.mail_protocol = 'gmail')
         FROM messages m LEFT JOIN message_bodies b ON b.message_id = m.id
         WHERE m.id = ?1",
    )?;
    let mut listed = Vec::with_capacity(ids.len());
    let mut bytes = 0;
    for message_id in ids {
        let kept = body
            .query_row([message_id], |row| {
                // Drafts keep what was written here.
                if row.get::<_, bool>(1)? {
                    return Ok(None);
                }
                // A body without HTML, or whose text isn't UTF-8, stays.
                let (Ok(text), Ok(html)) =
                    (row.get_ref(2)?.as_str_or_null(), row.get_ref(3)?.as_str())
                else {
                    return Ok(None);
                };
                Ok(Some(Kept {
                    subject: row.get(0)?,
                    text: text.map(str::to_owned),
                    html: html.to_owned(),
                    gmail_parts: row.get(4)?,
                }))
            })
            .optional()?
            .flatten();
        bytes += kept.as_ref().map_or(0, |kept| kept.html.len());
        listed.push(Listed { message_id, kept });
        if bytes >= BATCH_BYTES {
            break;
        }
    }
    Ok(listed)
}

/// Each body read again ([`read_again`]), with its preview and code
/// as a downloaded body has them.
fn read_listed(listed: Vec<Listed>) -> Vec<Read> {
    listed
        .into_iter()
        .map(|Listed { message_id, kept }| Read {
            message_id,
            changed: kept.and_then(|kept| {
                let (text, html) = read_again(kept.text.as_deref(), &kept.html, kept.gmail_parts)?;
                let body_text = text.as_deref().or(kept.text.as_deref());
                let body_html = html.as_deref().unwrap_or(&kept.html);
                let snippet = crate::mime::make_body_snippet(body_text, Some(body_html));
                let verification_code = repo::messages::find_verification_code(
                    &kept.subject,
                    body_text,
                    Some(body_html),
                    &snippet,
                );
                Some(Changed {
                    text,
                    html,
                    snippet,
                    verification_code,
                    kept,
                })
            }),
        })
        .collect()
}

/// Stores the bodies read again as a downloaded body is stored, and goes on
/// below them. The conversations whose messages changed.
fn store_read(conn: &mut Connection, read: Vec<Read>) -> Result<Vec<i64>> {
    let tx = conn.transaction()?;
    if let Some(last) = read.iter().map(|read| read.message_id).min() {
        tx.execute("UPDATE html_bodies_to_read_again SET below = ?1", [last])?;
    }
    let mut thread_ids = Vec::new();
    for Read {
        message_id,
        changed,
    } in read
    {
        let Some(changed) = changed else {
            continue;
        };
        // A body stored since it was read was read the way it is now.
        if tx.execute(
            "UPDATE message_bodies
             SET text_body = COALESCE(?2, text_body), html_body = COALESCE(?3, html_body)
             WHERE message_id = ?1 AND text_body IS ?4 AND html_body = ?5",
            params![
                message_id,
                changed.text,
                changed.html,
                changed.kept.text,
                changed.kept.html
            ],
        )? == 0
        {
            continue;
        }
        // What follows from the body, as `repo::messages::store_body` has it.
        tx.execute(
            "UPDATE messages SET
               snippet = ?2,
               verification_code = CASE
                 WHEN is_outgoing = 0 AND is_draft = 0 AND sender_verification != '' THEN ?3
               END,
               embedding_state = 'pending'
             WHERE id = ?1",
            params![message_id, changed.snippet, changed.verification_code],
        )?;
        repo::search::index_message(&tx, message_id)?;
        let thread_id = tx
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                [message_id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten();
        if let Some(thread_id) = thread_id
            && !thread_ids.contains(&thread_id)
        {
            thread_ids.push(thread_id);
        }
    }
    for &thread_id in &thread_ids {
        repo::threads::recompute(&tx, thread_id)?;
    }
    tx.commit()?;
    Ok(thread_ids)
}

/// A kept body of HTML mail as it reads now, where that differs: its text,
/// then its HTML, each None where it stays. A head whose end tag was left
/// out was kept holding a copy of the body, which
/// [`crate::mime::body_copied_into_head`] finds, and the HTML loses it. The
/// text is read from the HTML again when it was read from it: when there is
/// none, as IMAP and JMAP kept for mail without a plain part, or it is
/// blank, or it is what an older reading made of the HTML: what
/// [`tag_stripped_text`] gave for Gmail mail read in parts (#672), what
/// mail-parser 0.11 gave, which ran blocks together (#685), or what the HTML
/// gave while its head held the copy.
fn read_again(
    text: Option<&str>,
    html: &str,
    gmail_parts: bool,
) -> Option<(Option<String>, Option<String>)> {
    let copy = crate::mime::body_copied_into_head(html);
    let from_html = match text {
        None => true,
        Some(text) if text.trim().is_empty() => true,
        // A plain part keeps the CR of its line breaks, which none of the
        // conversions writes, so nearly every one is ruled out here.
        Some(text) => {
            !text.contains('\r')
                && (gmail_parts && text == tag_stripped_text(html)
                    || text == mail_parser::decoders::html::html_to_text(html)
                    || copy.is_some() && text == crate::mime::html_to_text(html))
        }
    };
    let repaired = copy.map(|copy| {
        let mut repaired = html.to_owned();
        repaired.replace_range(copy, "");
        repaired
    });
    let read = from_html
        .then(|| crate::mime::html_to_text(repaired.as_deref().unwrap_or(html)))
        .filter(|read| text != Some(read.as_str()));
    (read.is_some() || repaired.is_some()).then_some((read, repaired))
}

/// The text Gmail mail without a plain part was given before #672, kept here
/// as it was: its HTML with each tag replaced by a space, then its runs of
/// whitespace collapsed to one space.
fn tag_stripped_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for character in html.chars() {
        match character {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(character),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
#[path = "html_bodies_tests.rs"]
mod tests;
