//! How the text of messages was read whose encoding wasn't certain (#883),
//! and which of them the user had repaired.

use crate::error::Result;
use crate::mime::ParsedHeaders;
use crate::models::TextRepair;
use rusqlite::{Connection, OptionalExtension, params};

/// SQL that holds for message row `m` when its text is to be stored as a
/// repair of its encoding reads it: the user asked for this copy, or for
/// another one and not against this.
const IS_REPAIRED: &str = "COALESCE(
        (SELECT r.repaired FROM text_readings r WHERE r.message_id = m.id),
        EXISTS (SELECT 1 FROM text_repairs p
                WHERE p.account_id = m.account_id AND p.original_message_id = m.message_id))";

/// SQL for what [`text_repair`] reads of message row `m`: how its own text is
/// stored, whatever another copy of it reads as. A repair that took the
/// original as it names itself has nothing to take back.
pub(super) const STATE_COLUMN: &str = "CASE WHEN m.is_draft = 1 THEN 0
              WHEN EXISTS (SELECT 1 FROM text_readings r WHERE r.message_id = m.id)
              THEN (SELECT CASE WHEN r.repaired = 1 AND r.repairable = 1 THEN 2
                                ELSE r.repairable END
                    FROM text_readings r WHERE r.message_id = m.id)
              WHEN m.is_outgoing = 0 AND m.id < (SELECT MAX(below) FROM text_readings_kept_from)
              THEN 3 ELSE 0 END";

/// What a message's menu offers, from [`STATE_COLUMN`]. Of mail stored before
/// readings were kept, only `texts` say whether there is anything to repair.
pub(super) fn text_repair(state: i64, texts: &[Option<&str>]) -> TextRepair {
    match state {
        1 => TextRepair::Offered,
        2 => TextRepair::Repaired,
        3 if texts.iter().flatten().any(|text| !text.is_ascii()) => TextRepair::Offered,
        _ => TextRepair::None,
    }
}

/// Whether the text of message `id` is to be stored as a repair reads it.
pub fn is_repaired(conn: &Connection, id: i64) -> Result<bool> {
    let sql = format!("SELECT {IS_REPAIRED} FROM messages m WHERE m.id = ?1");
    let repaired = conn
        .prepare_cached(&sql)?
        .query_row([id], |row| row.get(0))
        .optional()?;
    Ok(repaired.unwrap_or(false))
}

/// Whether the user had the message `message_id` names repaired, before it
/// came to this account anew.
pub fn was_repaired(conn: &Connection, account_id: i64, message_id: Option<&str>) -> Result<bool> {
    let Some(message_id) = message_id else {
        return Ok(false);
    };
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM text_repairs
             WHERE account_id = ?1 AND original_message_id = ?2)",
        )?
        .query_row(params![account_id, message_id], |row| row.get(0))?)
}

/// The user had message `id` repaired, or took that back. Its Message-ID is
/// kept while any copy of it in the account is repaired, so a server that
/// hands over this one anew gives it repaired as well.
pub fn set_repaired(conn: &Connection, id: i64, repaired: bool) -> Result<()> {
    conn.execute(
        "INSERT INTO text_readings (message_id, repairable, repaired) VALUES (?1, 1, ?2)
         ON CONFLICT (message_id) DO UPDATE SET repaired = excluded.repaired",
        params![id, repaired],
    )?;
    if repaired {
        conn.execute(
            "INSERT OR IGNORE INTO text_repairs (account_id, original_message_id)
             SELECT account_id, message_id FROM messages
             WHERE id = ?1 AND message_id IS NOT NULL",
            [id],
        )?;
    } else {
        conn.execute(
            "DELETE FROM text_repairs WHERE (account_id, original_message_id) IN
                 (SELECT account_id, message_id FROM messages WHERE id = ?1)
             AND NOT EXISTS (
                 SELECT 1 FROM messages m JOIN text_readings r ON r.message_id = m.id
                 WHERE m.account_id = text_repairs.account_id
                   AND m.message_id = text_repairs.original_message_id AND r.repaired = 1)",
            [id],
        )?;
    }
    Ok(())
}

/// How the text of a message was read.
#[derive(Debug, Clone, Copy, Default)]
pub struct TextReading {
    /// A repair may show it another way.
    pub repairable: bool,
    /// It was read as a repair reads it.
    pub repaired: bool,
    /// Its subject and names are from the message itself.
    pub own_header: bool,
}

/// Note how the text of message `id` was read, which is stored now. The
/// header kept for this goes.
pub fn note(conn: &Connection, id: i64, reading: TextReading) -> Result<()> {
    let TextReading {
        repairable,
        repaired,
        own_header,
    } = reading;
    let old = conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM text_readings_kept_from WHERE ?1 < below)")?
        .query_row([id], |row| row.get::<_, bool>(0))?;
    if repairable || repaired || own_header || old {
        conn.prepare_cached(
            "INSERT INTO text_readings (message_id, repairable, repaired, own_header)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (message_id) DO UPDATE SET
                 repairable = excluded.repairable,
                 repaired = COALESCE(excluded.repaired, repaired),
                 own_header = excluded.own_header, header = NULL",
        )?
        .execute(params![
            id,
            repairable,
            repaired.then_some(true),
            own_header
        ])?;
    } else {
        conn.prepare_cached(
            "DELETE FROM text_readings WHERE message_id = ?1 AND repaired IS NULL",
        )?
        .execute([id])?;
    }
    Ok(())
}

/// Whether the subject and the names of message `id` were read here.
pub fn has_own_header(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM text_readings WHERE message_id = ?1 AND own_header = 1)",
        )?
        .query_row([id], |row| row.get(0))?)
}

/// Keep `header` of message `id` until its text is here ([`held_header`]).
pub fn hold_header(conn: &Connection, id: i64, header: &[u8]) -> Result<()> {
    conn.execute(
        "INSERT INTO text_readings (message_id, header) VALUES (?1, ?2)
         ON CONFLICT (message_id) DO UPDATE SET header = excluded.header",
        params![id, header],
    )?;
    Ok(())
}

pub fn held_header(conn: &Connection, id: i64) -> Result<Option<Vec<u8>>> {
    Ok(conn
        .prepare_cached("SELECT header FROM text_readings WHERE message_id = ?1")?
        .query_row([id], |row| row.get::<_, Option<Vec<u8>>>(0))
        .optional()?
        .flatten())
}

/// Store the subject and the names of message `id` as `headers` has them. A
/// contact learned from the sender follows. A notification that is out already
/// keeps what it said.
pub fn store_header(conn: &Connection, id: i64, headers: &ParsedHeaders) -> Result<()> {
    if let Some(name) = headers.from.as_ref().and_then(|from| from.name.as_deref()) {
        super::contacts::rename_learned(conn, id, name)?;
    }
    conn.prepare_cached(
        "UPDATE messages SET subject = ?2, from_name = COALESCE(?3, from_name),
                to_json = ?4, cc_json = ?5
         WHERE id = ?1 AND is_draft = 0",
    )?
    .execute(params![
        id,
        headers.subject,
        headers.from.as_ref().and_then(|from| from.name.as_deref()),
        serde_json::to_string(&headers.to)?,
        serde_json::to_string(&headers.cc)?,
    ])?;
    Ok(())
}

/// What decides whether a message that its server decoded is read from its
/// bytes at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerText {
    pub repaired: bool,
    /// Letters of its subject or its sender were lost on the server.
    pub broken_header: bool,
    /// It came after `since`.
    pub new: bool,
}

/// [`ServerText`] of message `id`, with what the server listed of it.
pub fn server_text(conn: &Connection, id: i64, since: i64) -> Result<ServerText> {
    let sql = format!(
        "SELECT {IS_REPAIRED},
                instr(m.subject || COALESCE(m.from_name, ''), char(65533)) > 0,
                COALESCE(m.internal_date, m.date) > ?2
         FROM messages m WHERE m.id = ?1"
    );
    let found = conn
        .prepare_cached(&sql)?
        .query_row(params![id, since], |row| {
            Ok(ServerText {
                repaired: row.get(0)?,
                broken_header: row.get(1)?,
                new: row.get(2)?,
            })
        })
        .optional()?;
    Ok(found.unwrap_or_default())
}
