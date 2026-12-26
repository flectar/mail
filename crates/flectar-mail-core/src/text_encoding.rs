//! Repairing the text encoding of a message, when it names the wrong one
//! (#883).
//!
//! Text that names no encoding is read right as it arrives
//! (`mime::text_encoding`). One that names a known one is believed, as the
//! letters can't prove it wrong, so there the user says so.

use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::mime::ParsedBody;
use crate::{Core, sync::ingest};

impl Core {
    /// Read message `message_id` again in the encoding its letters show,
    /// whatever it names, and store it so. Its original comes from this
    /// device or else from its server, and stays here. False when that reads
    /// no better, and then the message stays as it is.
    pub async fn repair_text_encoding(&self, message_id: i64) -> Result<bool> {
        let raw = self.message_original(message_id).await?;
        let (parsed, raw) = parse(raw).await?;
        let shown = self
            .db
            .read(move |conn| repo::messages::detail(conn, message_id))
            .await?;
        // A server that decoded the text may have lost letters of it or read
        // them in another way, so its original can be the better one as it is.
        let better = match &parsed.repaired {
            Some(_) => true,
            None => {
                let lost = |text: &str| text.contains(char::REPLACEMENT_CHARACTER);
                // The HTML is what shows. A plain text alone has it only on
                // one side.
                let html = shown.html_body.as_deref().zip(parsed.html.as_deref());
                letters(shown.text_body.as_deref()) != letters(parsed.text.as_deref())
                    || html.is_some_and(|(shown, read)| letters(Some(shown)) != letters(Some(read)))
                    || lost(&shown.subject) && !lost(&parsed.headers.subject)
            }
        };
        if !better {
            self.db
                .write(move |conn| {
                    let own_header = repo::text_readings::has_own_header(conn, message_id)?;
                    let reading = repo::text_readings::TextReading {
                        own_header,
                        ..Default::default()
                    };
                    repo::text_readings::note(conn, message_id, reading)
                })
                .await?;
            self.announce_text(message_id).await?;
            return Ok(false);
        }
        self.store_read_again(message_id, &raw, parsed, true)
            .await?;
        Ok(true)
    }

    /// Take the repair of message `message_id` back: it reads as it says.
    pub async fn undo_text_encoding_repair(&self, message_id: i64) -> Result<()> {
        let raw = self.message_original(message_id).await?;
        let (parsed, raw) = parse(raw).await?;
        self.store_read_again(message_id, &raw, parsed, false).await
    }

    async fn store_read_again(
        &self,
        message_id: i64,
        raw: &[u8],
        parsed: ParsedBody,
        repaired: bool,
    ) -> Result<()> {
        let row = self
            .db
            .read(move |conn| repo::messages::get_row(conn, message_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("the message".into()))?;
        let kept = match row.raw_path {
            Some(path) if tokio::fs::try_exists(&path).await.unwrap_or(false) => path,
            _ => crate::mail_files::write(
                &self.paths,
                row.account_id,
                &format!("{message_id}.text.eml"),
                raw,
                "message cache",
            )
            .await?
            .to_string_lossy()
            .into_owned(),
        };
        let thread_ids = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let Some(row) = repo::messages::get_row(&tx, message_id)? else {
                    return Err(CoreError::NotFound("the message".into()));
                };
                // Files read from an original are numbered as its parts, not
                // as Gmail's.
                tx.execute(
                    "DELETE FROM attachments WHERE message_id = ?1 AND EXISTS (
                         SELECT 1 FROM messages
                         WHERE id = ?1 AND gm_msgid IS NOT NULL AND raw_path IS NULL)",
                    [message_id],
                )?;
                repo::text_readings::set_repaired(&tx, message_id, repaired)?;
                let mut thread_ids = ingest::store_body(&tx, message_id, &kept, &parsed)?;
                repo::messages::body_read_again(&tx, message_id)?;
                // They were made from the text as it was.
                tx.execute(
                    "DELETE FROM message_translations WHERE message_id = ?1",
                    [message_id],
                )?;
                if let Some(thread_id) = row.thread_id {
                    repo::threads::recompute(&tx, thread_id)?;
                    if !thread_ids.contains(&thread_id) {
                        thread_ids.push(thread_id);
                    }
                }
                tx.commit()?;
                Ok(thread_ids)
            })
            .await?;
        self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        Ok(())
    }

    async fn announce_text(&self, message_id: i64) -> Result<()> {
        let row = self
            .db
            .read(move |conn| repo::messages::get_row(conn, message_id))
            .await?;
        if let Some(thread_id) = row.and_then(|row| row.thread_id) {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread_id],
            });
        }
        Ok(())
    }
}

/// Parsing a large message takes a while.
async fn parse(raw: Vec<u8>) -> Result<(ParsedBody, Vec<u8>)> {
    crate::tasks::spawn_blocking(move || (ingest::parse_or_text(&raw), raw))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))
}

/// The letters of a text that depend on its encoding, and what stands for lost
/// ones. A server can lay the rest out in its own way.
fn letters(text: Option<&str>) -> String {
    text.unwrap_or_default()
        .chars()
        .filter(|letter| {
            !letter.is_ascii()
                && (letter.is_alphanumeric() || *letter == char::REPLACEMENT_CHARACTER)
        })
        .collect()
}

#[cfg(test)]
mod tests;
