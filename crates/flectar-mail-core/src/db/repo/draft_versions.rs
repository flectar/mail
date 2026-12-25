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

/// Another draft here with the Message-ID of one, which may be the same draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    pub id: i64,
    /// Its Email, once the server has it.
    pub email: Option<String>,
    /// Changes with each save.
    date: i64,
    /// Whether it was saved or sent here, so its text here is all there is of
    /// it. Otherwise it is as the server has it.
    pub written_here: bool,
}

/// The copies of the draft in Drafts, as each upload whose answer was lost, or
/// that couldn't be stored here, left one for a sync to add. Without those that
/// more than the text tells apart, that an agent wrote, or that wait to be
/// sent.
pub fn copies_of(conn: &Connection, draft_id: i64) -> Result<Vec<Copy>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT o.id, o.jmap_id, o.date,
                    o.internal_date IS NOT o.date
                    OR EXISTS (SELECT 1 FROM pending_actions a
                               WHERE a.message_id = o.id AND a.kind IN ('save_draft', 'send'))
             FROM messages d
             JOIN messages o ON o.account_id = d.account_id AND o.message_id = d.message_id
             JOIN folders f ON f.id = o.folder_id AND f.role = 'drafts'
             WHERE d.id = ?1 AND d.message_id <> '' AND o.id <> d.id AND o.is_draft = 1
               AND o.body_state = 'cached' AND o.is_starred = d.is_starred
               AND NOT EXISTS (SELECT 1 FROM agent_drafts WHERE draft_id IN (o.id, d.id))
               AND NOT EXISTS (SELECT 1 FROM unfinished_recipients
                               WHERE draft_id IN (o.id, d.id))
               AND NOT EXISTS (SELECT 1 FROM draft_missing_files
                               WHERE draft_id IN (o.id, d.id))
               AND NOT EXISTS (SELECT 1 FROM message_labels WHERE message_id IN (o.id, d.id)
                               GROUP BY label_id HAVING COUNT(*) = 1)
               AND NOT EXISTS (SELECT 1 FROM pending_actions pa WHERE pa.message_id = o.id
                               AND ({WAITING_SEND}
                                    OR json_extract(pa.payload, '$.jmapImporting') = 1))
             ORDER BY o.id",
            WAITING_SEND = actions::WAITING_SEND
        ))?
        .query_map(params![draft_id], |row| {
            Ok(Copy {
                id: row.get(0)?,
                email: row.get(1)?,
                date: row.get(2)?,
                written_here: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// What went with a message removed here.
#[derive(Debug, Default)]
pub struct Removed {
    pub thread: Option<i64>,
    /// The downloaded original.
    pub original: Option<String>,
    /// Copies of the files attached to it here.
    pub staged: Vec<String>,
}

/// Remove the `copy` of the draft from this device, unless something of either
/// changed since it was found.
pub fn remove_copy(conn: &Connection, draft_id: i64, copy: &Copy) -> Result<Option<Removed>> {
    if !copies_of(conn, draft_id)?.contains(copy) {
        return Ok(None);
    }
    let row = super::messages::get_row(conn, copy.id)?;
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
         WHERE message_id = ?1 AND kind = 'save_draft' AND state = 'pending'",
        params![copy.id, crate::models::now_ms()],
    )?;
    let staged = super::messages::take_draft_attachment_paths(conn, copy.id)?;
    super::messages::delete(conn, copy.id)?;
    let (thread, original) = row.map_or((None, None), |row| (row.thread_id, row.raw_path));
    if let Some(thread_id) = thread {
        super::threads::recompute(conn, thread_id)?;
    }
    Ok(Some(Removed {
        thread,
        original,
        staged,
    }))
}

/// Whether a message here other than the draft stands for the Email.
pub fn is_anothers(
    conn: &Connection,
    account_id: i64,
    draft_id: i64,
    email_id: &str,
) -> Result<bool> {
    Ok(super::messages::by_jmap_id(conn, account_id, email_id)?
        .is_some_and(|row| row.id != draft_id))
}

/// Whether a message with the draft's Message-ID is here that is no draft.
pub fn went_out(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM messages d
           JOIN messages o ON o.account_id = d.account_id AND o.message_id = d.message_id
           WHERE d.id = ?1 AND d.message_id <> '' AND o.id <> d.id AND o.is_draft = 0)",
        params![draft_id],
        |row| row.get(0),
    )?)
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
