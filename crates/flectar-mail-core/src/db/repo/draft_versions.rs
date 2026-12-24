//! The versions of a draft on a JMAP server. An Email never changes, so each
//! save makes a new one and then removes the one before it (#1493).
//!
//! While a new version is on its way, a note on the save (`jmapImporting`)
//! says that the server may have it although this device doesn't know its id.
//! Linking the draft to it takes the note away and queues the removal of the
//! version before it, all in one transaction. So whatever stops a save, the
//! draft shows once here, and the server ends up with one version.

use super::actions;
use crate::error::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// Note that the server is about to get a new version of the draft from the
/// save or send `action_id`. False when that was cancelled, as when the draft
/// was deleted.
pub fn note_import(conn: &Connection, action_id: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.jmapImporting', json('true'))
         WHERE id = ?1 AND state = 'inflight'",
        params![action_id],
    )? != 0)
}

/// The last save or send of the draft that left a note, as it stopped before
/// it knew how it went.
pub fn interrupted_by(conn: &Connection, draft_id: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MAX(id) FROM pending_actions
         WHERE message_id = ?1 AND json_extract(payload, '$.jmapImporting') = 1",
        params![draft_id],
        |row| row.get(0),
    )?)
}

/// The server has no version of the draft that this device doesn't know.
pub fn forget_import(conn: &Connection, draft_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_remove(payload, '$.jmapImporting')
         WHERE message_id = ?1 AND json_extract(payload, '$.jmapImporting') = 1",
        params![draft_id],
    )?;
    Ok(())
}

/// The draft here whose save was interrupted and may have made the Email with
/// this Message-ID, which no message here stands for.
pub fn interrupted_draft(
    conn: &Connection,
    account_id: i64,
    message_id: &str,
) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT m.id FROM messages m
             WHERE m.account_id = ?1 AND m.message_id = ?2 AND m.is_draft = 1
               AND EXISTS (SELECT 1 FROM pending_actions a
                           WHERE a.message_id = m.id
                             AND json_extract(a.payload, '$.jmapImporting') = 1)
             LIMIT 1",
        )?
        .query_row(params![account_id, message_id], |row| row.get(0))
        .optional()?)
}

/// Link the draft to its version on the server, Email `email_id`. When that
/// `replaces` the one it was linked to, queue the removal of that, and return
/// it with the action that removes it.
pub fn link(
    conn: &Connection,
    draft_id: i64,
    email_id: &str,
    blob_id: Option<&str>,
    replaces: bool,
) -> Result<Option<(String, i64)>> {
    let (account_id, thread_id, before): (i64, Option<i64>, Option<String>) = conn.query_row(
        "SELECT account_id, thread_id, jmap_id FROM messages WHERE id = ?1",
        params![draft_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    super::messages::set_jmap_remote(conn, draft_id, email_id, blob_id)?;
    forget_import(conn, draft_id)?;
    let Some(before) = before.filter(|before| replaces && before != email_id) else {
        return Ok(None);
    };
    let removal = remove(conn, account_id, thread_id, Some(&before), None)?;
    Ok(Some((before, removal)))
}

/// Queue the removal of a draft's version `email_id`, and of every version
/// with `message_id` in Drafts.
pub fn remove(
    conn: &Connection,
    account_id: i64,
    thread_id: Option<i64>,
    email_id: Option<&str>,
    message_id: Option<&str>,
) -> Result<i64> {
    let mut payload = serde_json::json!({});
    if let Some(email_id) = email_id {
        payload["jmapEmailId"] = email_id.into();
    }
    if let Some(message_id) = message_id {
        payload["messageId"] = message_id.into();
    }
    actions::enqueue(
        conn,
        account_id,
        "delete_draft",
        None,
        thread_id,
        &payload,
        None,
    )
}

/// Whether the Email in Drafts, which no message here stands for, waits to be
/// removed.
pub fn is_leaving(
    conn: &Connection,
    account_id: i64,
    email_id: &str,
    message_id: Option<&str>,
) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (
               SELECT 1 FROM pending_actions
               WHERE account_id = ?1 AND state IN ('pending', 'inflight')
                 AND kind = 'delete_draft'
                 AND (json_extract(payload, '$.jmapEmailId') = ?2
                      OR json_extract(payload, '$.messageId') = ?3))",
        )?
        .query_row(params![account_id, email_id, message_id], |row| row.get(0))?)
}
