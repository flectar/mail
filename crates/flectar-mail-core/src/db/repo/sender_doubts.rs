//! What the account's server says against the sender of a message, for the
//! line above it.

use super::messages::{is_copied, stamping_server};
use crate::error::Result;
use crate::mime::ParsedHeaders;
use crate::models::SenderDoubt;
use rusqlite::{Connection, OptionalExtension, params};

/// SQL for the doubt the line above message row `m` tells, as it is stored.
/// Mail in Sent, drafts and mail kept on this device have none.
pub(super) const SHOWN_DOUBT: &str = "
    (SELECT d.doubt FROM sender_doubts d
     WHERE d.message_id = m.id AND m.is_draft = 0
       AND EXISTS (SELECT 1 FROM accounts a
                   WHERE a.id = m.account_id AND a.mail_protocol <> 'local')
       AND NOT EXISTS (SELECT 1 FROM folders f
                       WHERE f.id = m.folder_id AND f.role = 'sent')
       AND NOT EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                       WHERE mf.message_id = m.id AND f.role = 'sent'))";

/// Store what `headers` of message `id` say against its sender. A header
/// without a field of the account's own server on top changes nothing: a
/// provider can list the field with the message and leave it out of its file.
pub fn note(conn: &Connection, id: i64, headers: &ParsedHeaders) -> Result<()> {
    match told(conn, id, headers)? {
        Some(Some(doubt)) => store(conn, id, Some(&doubt)),
        Some(None) => {
            conn.prepare_cached("DELETE FROM sender_doubts WHERE message_id = ?1")?
                .execute([id])?;
            Ok(())
        }
        None => Ok(()),
    }
}

/// What the account's server tells of the sender in `headers` of message
/// `id`. None when no field on top is that server's.
fn told(
    conn: &Connection,
    id: i64,
    headers: &ParsedHeaders,
) -> Result<Option<Option<SenderDoubt>>> {
    let Some(stamp) = &headers.authentication_stamp else {
        return Ok(None);
    };
    let Some(account_id) = account(conn, id)? else {
        return Ok(None);
    };
    let (Some(server), Some(name)) = (stamping_server(conn, account_id)?, &stamp.opens_as) else {
        return Ok(None);
    };
    if !server.wrote(name.as_deref()) || is_copied(conn, account_id, stamp)? {
        return Ok(None);
    }
    Ok(Some(headers.sender_doubt.clone()))
}

fn account(conn: &Connection, id: i64) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT account_id FROM messages WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?)
}

fn store(conn: &Connection, id: i64, doubt: Option<&SenderDoubt>) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO sender_doubts (message_id, doubt) VALUES (?1, ?2)
         ON CONFLICT (message_id) DO UPDATE SET doubt = excluded.doubt",
    )?
    .execute(params![id, doubt.map(serde_json::to_string).transpose()?])?;
    Ok(())
}

/// Where the header of message `id` is kept, when it was never read for this:
/// its account's server gives results, and nothing is stored of them.
pub fn header_to_read(conn: &Connection, id: i64) -> Result<Option<String>> {
    let unread: Option<(i64, Option<String>)> = conn
        .prepare_cached(
            "SELECT account_id, raw_path FROM messages
             WHERE id = ?1 AND sender_verification = '' AND is_draft = 0
               AND NOT EXISTS (SELECT 1 FROM sender_doubts WHERE message_id = ?1)",
        )?
        .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    Ok(match unread {
        Some((account_id, path)) if stamping_server(conn, account_id)?.is_some() => path,
        _ => None,
    })
}

/// Store what `headers`, read from the file of message `id`, say against its
/// sender, or that they were read. Returns what the line above it tells.
pub fn note_read(
    conn: &Connection,
    id: i64,
    headers: &ParsedHeaders,
) -> Result<Option<SenderDoubt>> {
    let doubt = told(conn, id, headers)?.flatten();
    store(conn, id, doubt.as_ref())?;
    shown(conn, id)
}

fn shown(conn: &Connection, id: i64) -> Result<Option<SenderDoubt>> {
    let stored: Option<String> = conn
        .query_row(
            &format!("SELECT {SHOWN_DOUBT} FROM messages m WHERE m.id = ?1"),
            [id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(stored
        .map(|doubt| serde_json::from_str(&doubt))
        .transpose()?)
}

#[cfg(test)]
mod tests;
