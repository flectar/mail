//! What a send handed to the mail server, kept as `sent` in its payload: the
//! `draft` as it was, the Message-ID (`id`) it goes out under, whether it was
//! `handed` over under that one, whether an earlier send of it may be out
//! already (`before`), whether a copy of it `arrived` meanwhile, and the
//! server's own copy of the draft (`serverDraft` on Exchange, with its version
//! and size there, and `imapDraft`).
//!
//! A Message-ID belongs to one version of a message (RFC 5322 section 3.6.4).
//! After a send that may be out, a copy with its Message-ID shows that this
//! version went out, so a draft that was changed since gets another one.

use super::actions;
use crate::error::{CoreError, Result, SENT_ALREADY};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

/// SQL over `pending_actions` as `pa`: the send, or an earlier one of the same
/// version, may have gone out.
const MAY_BE_OUT: &str = "(json_extract(pa.payload, '$.uncertain') IS 1
    OR json_extract(pa.payload, '$.unanswered') IS 1
    OR json_extract(pa.payload, '$.sent.before') IS 1)";

fn bare(message_id: &str) -> &str {
    message_id.trim().trim_matches(['<', '>'])
}

/// Stands for what the recipients get of a draft: its sender, recipients,
/// subject, text and files. None without the draft.
fn version(conn: &Connection, draft_id: i64) -> Result<Option<String>> {
    type Text = Option<String>;
    let written: Option<[Text; 7]> = conn
        .query_row(
            "SELECT m.from_addr, m.to_json, m.cc_json, m.bcc_json, m.subject,
                    b.text_body, b.html_body
             FROM messages m LEFT JOIN message_bodies b ON b.message_id = m.id
             WHERE m.id = ?1 AND m.is_draft = 1",
            params![draft_id],
            |row| {
                Ok([
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ])
            },
        )
        .optional()?;
    let Some(written) = written else {
        return Ok(None);
    };
    let files = conn
        .prepare_cached(
            "SELECT filename, file_path FROM draft_attachments WHERE draft_id = ?1 ORDER BY id",
        )?
        .query_map(params![draft_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    let digest = Sha256::digest(serde_json::to_vec(&(written, files))?);
    Ok(Some(
        digest[..16].iter().map(|b| format!("{b:02x}")).collect(),
    ))
}

fn message_id(conn: &Connection, draft_id: i64) -> Result<Option<String>> {
    let id: Option<String> = conn
        .query_row(
            "SELECT message_id FROM messages WHERE id = ?1 AND is_draft = 1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(id
        .map(|id| bare(&id).to_owned())
        .filter(|id| !id.is_empty()))
}

/// What the send noted, if it did.
fn noted(conn: &Connection, action_id: i64) -> Result<Option<serde_json::Value>> {
    let sent: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload, '$.sent') FROM pending_actions WHERE id = ?1",
            params![action_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(sent.map(|sent| serde_json::from_str(&sent)).transpose()?)
}

fn note(conn: &Connection, action_id: i64, sent: &serde_json::Value) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.sent', json(?2)) WHERE id = ?1",
        params![action_id, sent.to_string()],
    )?;
    Ok(())
}

/// Note the draft as the send that starts now takes it.
pub fn note_started(conn: &Connection, action_id: i64) -> Result<()> {
    let draft: Option<i64> = conn.query_row(
        "SELECT message_id FROM pending_actions WHERE id = ?1",
        params![action_id],
        |row| row.get(0),
    )?;
    let Some(draft) = draft else { return Ok(()) };
    let Some(version) = version(conn, draft)? else {
        return Ok(());
    };
    let id = message_id(conn, draft)?;
    let mut sent = match noted(conn, action_id)? {
        // Another try of the same message.
        Some(sent) if sent["id"].is_null() || sent["id"].as_str() == id.as_deref() => sent,
        // Another version of it. What the server has of the draft is still to
        // go, and the copy that came is a message of its own.
        Some(mut sent) if sent.get("serverDraft").is_some() => {
            super::ews::leave_copy(conn, draft)?;
            let mut take = |key: &str| sent[key].take();
            serde_json::json!({
                "serverDraft": take("serverDraft"),
                "serverVersion": take("serverVersion"),
                "serverSize": take("serverSize"),
            })
        }
        _ => serde_json::json!({}),
    };
    sent["draft"] = version.into();
    sent["arrived"] = false.into();
    if let Some(id) = id {
        sent["id"] = id.into();
    }
    note(conn, action_id, &sent)
}

/// Note that the send is about to hand its message over under `message_id`.
pub fn note_handed(conn: &Connection, action_id: i64, message_id: &str) -> Result<()> {
    let mut sent = noted(conn, action_id)?.unwrap_or_else(|| serde_json::json!({}));
    sent["id"] = bare(message_id).into();
    sent["handed"] = true.into();
    note(conn, action_id, &sent)
}

/// Note `draft`, where the IMAP server has the draft that is about to go out.
/// Returns that, or what an earlier try of the same message noted.
pub fn note_imap_draft(
    conn: &Connection,
    action_id: i64,
    draft: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>> {
    let mut sent = noted(conn, action_id)?.unwrap_or_else(|| serde_json::json!({}));
    let Some(draft) = draft else {
        return Ok(sent.get("imapDraft").cloned());
    };
    sent["imapDraft"] = draft.clone();
    note(conn, action_id, &sent)?;
    Ok(Some(draft))
}

/// The Exchange server's own copy of a draft, as it was last read here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerDraft {
    /// None for a draft that the server never had.
    pub id: Option<String>,
    pub version: Option<String>,
    pub size: Option<i64>,
}

/// The id a draft has on the server. One that stands in Sent has that of the
/// copy there.
const DRAFT_ID: &str = "CASE WHEN EXISTS (SELECT 1 FROM folders f
                                          WHERE f.id = m.folder_id AND f.role = 'sent')
                             THEN NULL ELSE m.ews_id END";

/// SQL over the draft as `m` and its send as `pa`: what the send noted as `key`
/// when a copy of its message arrived, as the draft has that one's id since, or
/// else `now`. The note counts also where it is null.
fn on_server(key: &str, now: &str) -> String {
    format!(
        "CASE WHEN json_type(pa.payload, '$.sent.serverDraft') IS NULL THEN {now}
              ELSE json_extract(pa.payload, '$.sent.{key}') END"
    )
}

/// SQL for the id, version and size of a [`ServerDraft`].
fn server_draft_columns() -> String {
    [
        on_server("serverDraft", DRAFT_ID),
        on_server("serverVersion", "m.graph_draft_key"),
        on_server("serverSize", "m.size"),
    ]
    .join(", ")
}

/// The Exchange server's own copy of the draft that the send takes, also after
/// a copy of the message took its place here.
pub fn server_draft(conn: &Connection, action_id: i64, draft_id: i64) -> Result<ServerDraft> {
    let sql = format!(
        "SELECT {} FROM messages m LEFT JOIN pending_actions pa ON pa.id = ?1 WHERE m.id = ?2",
        server_draft_columns()
    );
    Ok(conn.query_row(&sql, params![action_id, draft_id], |row| {
        Ok(ServerDraft {
            id: row.get(0)?,
            version: row.get(1)?,
            size: row.get(2)?,
        })
    })?)
}

/// Whether a try of the send handed its message over under `message_id`, or a
/// send of the same version before it did.
pub fn was_handed(conn: &Connection, action_id: i64, message_id: &str) -> Result<bool> {
    Ok(noted(conn, action_id)?.is_some_and(|sent| {
        sent["id"].as_str() == Some(bare(message_id))
            && (sent["handed"] == true || sent["before"] == true)
    }))
}

/// The send of a draft written here that waits, if the mail server can't have
/// its message from it yet.
fn waiting(conn: &Connection, draft_id: i64) -> Result<Option<i64>> {
    let send: Option<i64> = conn
        .query_row(
            &format!(
                "SELECT id FROM pending_actions
                 WHERE message_id = ?1 AND kind = 'send' AND state = 'pending'
                   AND NOT {} AND json_extract(payload, '$.asIs') IS NOT 1
                   AND json_extract(payload, '$.jmapPreparedEmailId') IS NULL
                 ORDER BY id DESC LIMIT 1",
                actions::SEND_TAKEN
            ),
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?;
    let (Some(send), Some(id)) = (send, message_id(conn, draft_id)?) else {
        return Ok(None);
    };
    Ok((!was_handed(conn, send, &id)?).then_some(send))
}

/// An older text of a draft went out from elsewhere, as the server had it,
/// while a send of the text here waits. That send would take the other message
/// for its own, so it ends as one that may have gone out. The draft becomes one
/// of its own and is saved again, over the version that a save made anew. Returns
/// the send that ended.
pub fn end_waiting(conn: &Connection, draft_id: i64) -> Result<Option<i64>> {
    let send = waiting(conn, draft_id)?;
    if send.is_some() {
        let made_anew = actions::made_anew(conn, draft_id)?;
        actions::end_sends(
            conn,
            draft_id,
            &CoreError::SendUncertain(SENT_ALREADY.into()),
        )?;
        super::gmail::read_again(conn, draft_id)?;
        if made_anew {
            actions::save_with_new_id(conn, draft_id)?;
        } else {
            super::messages::set_apart(conn, draft_id)?;
            actions::save_again(conn, draft_id)?;
        }
        super::draft_versions::forget_import(conn, draft_id)?;
    }
    Ok(send)
}

/// [`end_waiting`] when the message that went out is here already.
pub fn end_if_sent(conn: &Connection, draft_id: i64) -> Result<Option<i64>> {
    let sent: bool = conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM messages d
           JOIN messages o ON o.account_id = d.account_id AND o.message_id = d.message_id
           WHERE d.id = ?1 AND d.message_id <> '' AND o.is_draft = 0)",
        params![draft_id],
        |row| row.get(0),
    )?;
    if sent {
        end_waiting(conn, draft_id)
    } else {
        Ok(None)
    }
}

/// Note that a copy of the message arrived from the server while the draft is
/// being sent, which proves that it went out. On Exchange the draft then takes
/// the copy's id, so the server's own draft is noted with it, once for all
/// tries of the same message.
pub fn note_arrived(conn: &Connection, draft_id: i64) -> Result<()> {
    conn.prepare_cached(
        "UPDATE pending_actions
         SET payload = json_insert(
                 json_set(payload, '$.sent.arrived', json('true')),
                 '$.sent.serverDraft', (SELECT ews_id FROM messages WHERE id = ?1),
                 '$.sent.serverVersion', (SELECT graph_draft_key FROM messages WHERE id = ?1),
                 '$.sent.serverSize', (SELECT size FROM messages WHERE id = ?1))
         WHERE message_id = ?1 AND kind = 'send' AND state = 'inflight'
           AND json_extract(payload, '$.sent.arrived') IS NOT 1",
    )?
    .execute(params![draft_id])?;
    Ok(())
}

/// A send that ended as one that may be out, and whose message arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrived {
    pub action_id: i64,
    pub draft_id: i64,
    /// When the send ended.
    pub ended_at: i64,
    /// The Exchange server's own copy of the draft.
    pub server_draft: ServerDraft,
    /// Where the IMAP server has the draft.
    pub imap_draft: Option<serde_json::Value>,
    /// The copy in Sent is a message of its own, besides the draft.
    pub filed: bool,
}

/// The account's sends that may be out and whose message arrived in Sent or
/// the Inbox, with their drafts as they were sent. A draft in Trash is gone
/// for the user. One that another device sent has no original here to file in
/// Sent, so it waits until its copy is there.
pub fn arrived(conn: &Connection, account_id: i64) -> Result<Vec<Arrived>> {
    let copy = |roles: &str| {
        format!(
            "EXISTS (SELECT 1 FROM messages c JOIN folders f ON f.id = c.folder_id
                     WHERE c.account_id = m.account_id AND c.message_id = m.message_id
                       AND c.is_draft = 0 AND f.role IN ({roles}))"
        )
    };
    let mut statement = conn.prepare_cached(&format!(
        "SELECT pa.id, m.id, COALESCE(pa.finished_at, m.date),
                {}, json_extract(pa.payload, '$.sent.draft'),
                json_extract(pa.payload, '$.sent.imapDraft'), {}
         FROM pending_actions pa JOIN messages m ON m.id = pa.message_id
         WHERE pa.account_id = ?1 AND {} AND m.is_draft = 1 AND NOT {}
           AND (json_extract(pa.payload, '$.sent.arrived') IS 1 OR {})
           AND (m.raw_path IS NOT NULL OR {})
           AND NOT EXISTS (SELECT 1 FROM pending_actions o
                           WHERE o.message_id = m.id AND o.id != pa.id
                             AND o.state IN ('pending', 'inflight'))
         ORDER BY pa.id",
        copy("'sent'"),
        server_draft_columns(),
        actions::MAY_BE_OUT,
        actions::IN_TRASH,
        copy("'sent', 'inbox'"),
        copy("'sent'"),
    ))?;
    let found = statement
        .query_map(params![account_id], |row| {
            let imap_draft: Option<String> = row.get(5)?;
            Ok((
                Arrived {
                    action_id: row.get(0)?,
                    draft_id: row.get(1)?,
                    ended_at: row.get(2)?,
                    server_draft: ServerDraft {
                        id: row.get(6)?,
                        version: row.get(7)?,
                        size: row.get(8)?,
                    },
                    imap_draft: imap_draft.and_then(|draft| serde_json::from_str(&draft).ok()),
                    filed: row.get(3)?,
                },
                row.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut arrived = Vec::new();
    for (send, sent) in found {
        if sent.is_some() && sent == version(conn, send.draft_id)? {
            arrived.push(send);
        }
    }
    Ok(arrived)
}

/// What a send that starts over keeps of the one before.
pub(super) fn kept(conn: &Connection, action_id: i64) -> Result<Option<serde_json::Value>> {
    let Some(mut sent) = noted(conn, action_id)? else {
        return Ok(None);
    };
    let may_be_out: bool = conn.query_row(
        &format!("SELECT {MAY_BE_OUT} FROM pending_actions pa WHERE pa.id = ?1"),
        params![action_id],
        |row| row.get(0),
    )?;
    if may_be_out {
        sent["before"] = true.into();
    }
    Ok(Some(sent))
}

/// Note the draft as it is now for the sends that may have taken it out and
/// noted nothing: those of another device, or of the app before it did.
pub fn note_missing(conn: &Connection, draft_id: i64) -> Result<()> {
    let sends = conn
        .prepare_cached(&format!(
            "SELECT pa.id FROM pending_actions pa
             WHERE pa.message_id = ?1 AND pa.kind = 'send' AND {MAY_BE_OUT}
               AND json_extract(pa.payload, '$.sent.draft') IS NULL"
        ))?
        .query_map(params![draft_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for send in sends {
        note_started(conn, send)?;
    }
    Ok(())
}

/// Take the Message-ID from a draft that was changed since it may have gone
/// out under it, here or in another app. It then goes out as a message of its
/// own, and the copy of the version before isn't taken for it. The composer
/// writes a draft a little differently from a message that goes out where text
/// runs right to left without a chosen direction or a file goes as a link, so
/// one of those counts as changed once it is saved as a draft. Sent again, it
/// can arrive twice, which the user was told.
pub fn renew_if_changed(conn: &Connection, draft_id: i64) -> Result<()> {
    let (Some(id), Some(version)) = (message_id(conn, draft_id)?, version(conn, draft_id)?) else {
        return Ok(());
    };
    // A draft changed in another app can be a new row here, which its sends
    // know by the Message-ID alone.
    let changed: bool = conn
        .prepare_cached(&format!(
            "SELECT EXISTS (
               SELECT 1 FROM pending_actions pa
               WHERE pa.account_id = (SELECT account_id FROM messages WHERE id = ?1)
                 AND pa.kind = 'send' AND {MAY_BE_OUT}
                 AND json_extract(pa.payload, '$.sent.draft') != ?3
                 AND CASE WHEN json_extract(pa.payload, '$.sent.id') IS NULL
                          THEN pa.message_id = ?1
                          ELSE json_extract(pa.payload, '$.sent.id') = ?2 END)"
        ))?
        .query_row(params![draft_id, id, version], |row| row.get(0))?;
    if !changed {
        return Ok(());
    }
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.sent.id', ?2)
         WHERE message_id = ?1 AND kind = 'send'
           AND json_extract(payload, '$.sent.draft') IS NOT NULL
           AND json_extract(payload, '$.sent.id') IS NULL",
        params![draft_id, id],
    )?;
    conn.execute(
        "UPDATE messages SET message_id = NULL WHERE id = ?1",
        params![draft_id],
    )?;
    super::draft_versions::forget_import(conn, draft_id)
}

/// SQL over a draft as `m`: its IMAP server has a version of it.
const ON_IMAP: &str = "(m.is_draft = 1 AND (m.uid IS NOT NULL OR m.size IS NOT NULL)
    AND (SELECT mail_protocol FROM accounts a WHERE a.id = m.account_id) = 'imap')";

/// Whether the draft is as its IMAP server has it: nothing was saved here yet.
pub fn is_the_servers(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM messages m WHERE m.id = ?1 AND {ON_IMAP}
               AND NOT EXISTS (SELECT 1 FROM drafts_meta d WHERE d.message_id = m.id))"
        ),
        params![draft_id],
        |row| row.get(0),
    )?)
}

/// Before a send of an IMAP draft is queued: when its text isn't the one that the
/// server has, take the Message-ID from it. That one is the server's version's,
/// which another app can still send, and each version has its own (RFC 5322 section
/// 3.6.4). A copy of that one in Sent then isn't taken for the text here, which goes
/// out beside it. `as_opened` says that nothing was changed here.
///
/// Returns what the send has to note as `imapVersion`: the `id` of the server's
/// version, by which the server finds it later, and the `draft` as it was if that
/// is the same text. The next send of the draft goes by that.
pub fn leave_imap_version(
    conn: &Connection,
    draft_id: i64,
    as_opened: bool,
) -> Result<Option<serde_json::Value>> {
    let id = message_id(conn, draft_id)?;
    let version = version(conn, draft_id)?;
    let before: Option<Option<String>> = conn
        .query_row(
            "SELECT json_extract(payload, '$.imapVersion') FROM pending_actions
             WHERE message_id = ?1 AND kind = 'send' ORDER BY id DESC LIMIT 1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?;
    let left = match before {
        Some(None) => return Ok(None),
        Some(Some(noted)) => serde_json::from_str(&noted)?,
        None => {
            let on_server: bool = conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM messages m WHERE m.id = ?1 AND {ON_IMAP})"),
                params![draft_id],
                |row| row.get(0),
            )?;
            let Some(id) = id.as_deref().filter(|_| on_server) else {
                return Ok(None);
            };
            let same = as_opened || is_the_servers(conn, draft_id)?;
            serde_json::json!({ "id": id, "draft": version.as_deref().filter(|_| same) })
        }
    };
    let same = version.is_some() && left["draft"].as_str() == version.as_deref();
    if !same && id.is_some() && left["id"].as_str() == id.as_deref() {
        conn.execute(
            "UPDATE messages SET message_id = NULL WHERE id = ?1",
            params![draft_id],
        )?;
    }
    Ok(Some(left))
}

/// Note what [`leave_imap_version`] returned for the send that was queued then.
pub fn note_imap_version(
    conn: &Connection,
    action_id: i64,
    left: Option<&serde_json::Value>,
) -> Result<()> {
    if let Some(left) = left {
        conn.execute(
            "UPDATE pending_actions SET payload = json_set(payload, '$.imapVersion', json(?2))
             WHERE id = ?1",
            params![action_id, left.to_string()],
        )?;
    }
    Ok(())
}

/// The Message-ID of the draft's version on its IMAP server, if the send notes it.
pub fn imap_version_id(conn: &Connection, action_id: i64) -> Result<Option<String>> {
    Ok(conn.query_row(
        "SELECT json_extract(payload, '$.imapVersion.id') FROM pending_actions WHERE id = ?1",
        params![action_id],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    /// A draft that is sent as `plans@test.dev`, and its send, under way.
    fn sending() -> (Connection, i64, i64) {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, draft) = testutil::seed_message(&conn, "me@test.dev", "Plans", false);
        conn.execute(
            "UPDATE messages SET is_draft = 1, message_id = 'plans@test.dev' WHERE id = ?1",
            [draft],
        )
        .unwrap();
        let payload = serde_json::json!({ "draftId": draft });
        let send = actions::enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
        assert!(actions::try_claim(&conn, send).unwrap());
        (conn, draft, send)
    }

    fn change(conn: &Connection, draft: i64, sql: &str) {
        note_missing(conn, draft).unwrap();
        conn.execute(sql, [draft]).unwrap();
        renew_if_changed(conn, draft).unwrap();
    }

    /// A message with the Message-ID of the draft went out. Only a send of the
    /// text here that waits and wasn't handed over ends for that.
    #[test]
    fn a_waiting_send_ends_when_the_message_went_out_from_elsewhere() {
        for (sql, ends) in [
            ("SELECT 1", true),
            ("UPDATE pending_actions SET state = 'inflight'", false),
            (
                "UPDATE pending_actions
                 SET payload = json_set(payload, '$.asIs', json('true'))",
                false,
            ),
            (
                "UPDATE pending_actions
                 SET payload = json_set(payload, '$.jmapPreparedEmailId', 'E1')",
                false,
            ),
            (
                "UPDATE pending_actions SET payload = json_set(
                   payload, '$.sent', json('{\"id\": \"plans@test.dev\", \"handed\": true}'))",
                false,
            ),
        ] {
            let (conn, draft, send) = sending();
            actions::set_state(&conn, send, "pending", None).unwrap();
            conn.execute_batch(sql).unwrap();
            assert_eq!(end_if_sent(&conn, draft).unwrap(), None, "{sql}");
            let (_, sent) = testutil::seed_message(&conn, "me@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET message_id = 'plans@test.dev' WHERE id = ?1",
                [sent],
            )
            .unwrap();
            let ended = end_if_sent(&conn, draft).unwrap();
            assert_eq!(ended, ends.then_some(send), "{sql}");
            let id = message_id(&conn, draft).unwrap().unwrap();
            assert_eq!(id != "plans@test.dev", ends, "{sql}");
        }
    }

    /// The server still has the version from before the change here, with the
    /// Message-ID of that one.
    #[test]
    fn an_imap_draft_changed_here_leaves_the_message_id_to_the_servers_version() {
        for (sql, as_opened, leaves) in [
            ("SELECT 1", false, true),
            ("UPDATE messages SET uid = NULL, size = 9", false, true),
            ("SELECT 1", true, false),
            ("DELETE FROM drafts_meta", false, false),
            ("UPDATE messages SET uid = NULL", false, false),
            ("UPDATE accounts SET mail_protocol = 'jmap'", false, false),
        ] {
            let (conn, draft, _) = sending();
            conn.execute("INSERT INTO drafts_meta (message_id) VALUES (?1)", [draft])
                .unwrap();
            conn.execute("DELETE FROM pending_actions", []).unwrap();
            conn.execute_batch(sql).unwrap();
            leave_imap_version(&conn, draft, as_opened).unwrap();
            let left = message_id(&conn, draft).unwrap().is_none();
            assert_eq!(left, leaves, "{sql}, {as_opened}");
        }
    }

    /// The first send noted the server's version, so later ones know whether the
    /// draft still is that one. A draft that has its own Message-ID keeps it.
    #[test]
    fn a_later_send_of_an_imap_draft_knows_the_servers_version() {
        for as_opened in [true, false] {
            let (conn, draft, _) = sending();
            conn.execute("INSERT INTO drafts_meta (message_id) VALUES (?1)", [draft])
                .unwrap();
            conn.execute("DELETE FROM pending_actions", []).unwrap();
            let left = leave_imap_version(&conn, draft, as_opened).unwrap();
            assert_eq!(left.as_ref().unwrap()["id"], "plans@test.dev");
            let name = |id: &str| {
                let sql = "UPDATE messages SET message_id = ?2 WHERE id = ?1
                           AND message_id IS NULL";
                conn.execute(sql, params![draft, id]).unwrap();
                message_id(&conn, draft).unwrap().unwrap()
            };
            let first = name("own@test.dev");
            assert_eq!(first == "plans@test.dev", as_opened);
            let payload = serde_json::json!({ "draftId": draft });
            let send =
                actions::enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
            note_imap_version(&conn, send, left.as_ref()).unwrap();
            actions::set_state(&conn, send, "cancelled", None).unwrap();

            let again = leave_imap_version(&conn, draft, false).unwrap();
            assert_eq!(again, left);
            assert_eq!(name("again@test.dev"), first, "the same text");
            conn.execute(SUBJECT, [draft]).unwrap();
            assert_eq!(leave_imap_version(&conn, draft, false).unwrap(), left);
            let own = if as_opened {
                "new@test.dev"
            } else {
                "own@test.dev"
            };
            assert_eq!(name("new@test.dev"), own);
            let noted = imap_version_id(&conn, send).unwrap();
            assert_eq!(noted.as_deref(), Some("plans@test.dev"));
        }
    }

    /// A copy in the Inbox ends a send whose original is here to file in Sent.
    #[test]
    fn a_send_without_its_original_waits_for_the_copy_in_sent() {
        let (conn, draft, send) = sending();
        actions::fail_uncertain(&conn, send, "no reply").unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Sent', 'sent')",
            [],
        )
        .unwrap();
        let (_, copy) = testutil::seed_message(&conn, "me@test.dev", "Plans", false);
        let original = |path: Option<&str>| {
            let sql = "UPDATE messages SET raw_path = ?2 WHERE id = ?1";
            conn.execute(sql, params![draft, path]).unwrap();
        };
        let found = |folder: i64| {
            conn.execute(
                "UPDATE messages SET message_id = 'plans@test.dev', folder_id = ?2 WHERE id = ?1",
                [copy, folder],
            )
            .unwrap();
            let found = arrived(&conn, 1).unwrap();
            found.iter().map(|send| send.filed).collect::<Vec<_>>()
        };
        original(None);
        assert!(found(1).is_empty());
        assert_eq!(found(2), [true]);
        original(Some("/original"));
        assert_eq!(found(1), [false]);
    }

    /// An Exchange draft takes the id of the copy that came while it was sent.
    /// The server's own draft is still known, to go as after any send.
    #[test]
    fn the_servers_draft_is_known_after_the_copy_took_its_place() {
        let (conn, draft, send) = sending();
        let linked_to = |id: &str| {
            let sql = "UPDATE messages SET ews_id = ?2, raw_path = '/original' WHERE id = ?1";
            conn.execute(sql, params![draft, id]).unwrap();
        };
        linked_to("draft");
        note_arrived(&conn, draft).unwrap();
        linked_to("copy");
        note_arrived(&conn, draft).unwrap();
        actions::fail_uncertain(&conn, send, "no reply").unwrap();
        let found = arrived(&conn, 1).unwrap();
        assert_eq!(found[0].server_draft.id.as_deref(), Some("draft"));
    }

    /// Sent again, the draft still has the id of the copy that came during the
    /// first try. That one is none of the server's drafts.
    #[test]
    fn the_servers_draft_is_known_to_the_next_try() {
        for had in [Some("draft"), None] {
            let (conn, draft, send) = sending();
            let linked_to = |id: Option<&str>, version: Option<&str>, size: i64| {
                let sql = "UPDATE messages SET ews_id = ?2, graph_draft_key = ?3, size = ?4,
                                  raw_path = '/original' WHERE id = ?1";
                conn.execute(sql, params![draft, id, version, size])
                    .unwrap();
            };
            let noted = ServerDraft {
                id: had.map(str::to_owned),
                version: had.map(|_| "v1".to_owned()),
                size: Some(7),
            };
            linked_to(had, noted.version.as_deref(), 7);
            assert_eq!(server_draft(&conn, send, draft).unwrap(), noted);
            for copy in ["copy", "second copy"] {
                note_arrived(&conn, draft).unwrap();
                linked_to(Some(copy), None, 9);
                assert_eq!(server_draft(&conn, send, draft).unwrap(), noted);
                actions::fail_uncertain(&conn, send, "no reply").unwrap();
                let found = arrived(&conn, 1).unwrap();
                assert_eq!(found[0].server_draft, noted, "{copy}");
                let payload = serde_json::json!({ "draftId": draft });
                actions::queue_send_again(&conn, send, 0, &payload).unwrap();
                assert!(actions::try_claim(&conn, send).unwrap());
                assert_eq!(server_draft(&conn, send, draft).unwrap(), noted);
            }
            // Changed, it goes out as another message, and the server's draft
            // is the same.
            actions::fail_uncertain(&conn, send, "no reply").unwrap();
            change(&conn, draft, SUBJECT);
            let payload = serde_json::json!({ "draftId": draft });
            actions::queue_send_again(&conn, send, 0, &payload).unwrap();
            assert!(actions::try_claim(&conn, send).unwrap());
            assert_eq!(server_draft(&conn, send, draft).unwrap(), noted);
            let copy: Option<String> = conn
                .query_row(
                    "SELECT ews_id FROM messages WHERE id = ?1",
                    [draft],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(copy, None);
        }
    }

    const SUBJECT: &str = "UPDATE messages SET subject = 'New plans' WHERE id = ?1";

    #[test]
    fn only_a_changed_draft_that_may_be_out_gets_another_message_id() {
        let changes = [
            SUBJECT,
            "UPDATE messages SET bcc_json = '[{\"email\":\"a@test.dev\"}]' WHERE id = ?1",
            "UPDATE messages SET from_addr = 'other@test.dev' WHERE id = ?1",
            "INSERT INTO draft_attachments (draft_id, file_path, filename) VALUES (?1, '/a', 'a')",
            "INSERT OR REPLACE INTO message_bodies (message_id, text_body) VALUES (?1, 'More')",
        ];
        for sql in changes {
            // The server didn't take it.
            let (conn, draft, send) = sending();
            actions::set_state(&conn, send, "failed", Some("refused")).unwrap();
            change(&conn, draft, sql);
            assert!(message_id(&conn, draft).unwrap().is_some(), "{sql}");

            let (conn, draft, send) = sending();
            actions::fail_uncertain(&conn, send, "no reply").unwrap();
            let saved = "UPDATE messages SET date = date + 1 WHERE id = ?1";
            change(&conn, draft, saved);
            assert!(message_id(&conn, draft).unwrap().is_some(), "{sql}");
            change(&conn, draft, sql);
            assert_eq!(message_id(&conn, draft).unwrap(), None, "{sql}");

            // The next Message-ID stays through further changes.
            let named = "UPDATE messages SET message_id = 'new@test.dev' WHERE id = ?1";
            conn.execute(named, [draft]).unwrap();
            change(
                &conn,
                draft,
                "UPDATE messages SET subject = '3' WHERE id = ?1",
            );
            assert!(message_id(&conn, draft).unwrap().is_some(), "{sql}");
        }
    }

    /// Sent again unchanged and taken back, the first send may still be out.
    #[test]
    fn a_send_that_starts_over_remembers_that_the_one_before_may_be_out() {
        let (conn, draft, send) = sending();
        actions::fail_uncertain(&conn, send, "no reply").unwrap();
        let payload = serde_json::json!({ "draftId": draft });
        actions::queue_send_again(&conn, send, 0, &payload).unwrap();
        assert!(actions::try_claim(&conn, send).unwrap());
        assert!(was_handed(&conn, send, "<plans@test.dev>").unwrap());
        actions::set_state(&conn, send, "pending", None).unwrap();
        assert!(actions::try_cancel(&conn, send).unwrap());
        change(&conn, draft, SUBJECT);
        assert_eq!(message_id(&conn, draft).unwrap(), None);
    }

    /// A send that the server never answered waits for its next try when the
    /// user takes it back.
    #[test]
    fn a_send_without_an_answer_that_is_taken_back_may_be_out() {
        for unanswered in [false, true] {
            let (conn, draft, send) = sending();
            if unanswered {
                actions::note_send_unanswered(&conn, send).unwrap();
            }
            actions::set_state(&conn, send, "pending", None).unwrap();
            assert!(actions::take_back_send(&conn, send).unwrap());
            assert_eq!(actions::draft_may_be_out(&conn, draft).unwrap(), unanswered);
        }
    }

    /// Sync stores a draft that another app changed as a new one, under the
    /// Message-ID it had.
    #[test]
    fn a_draft_changed_in_another_app_gets_another_message_id_too() {
        let (conn, draft, send) = sending();
        actions::fail_uncertain(&conn, send, "no reply").unwrap();
        super::super::messages::delete(&conn, draft).unwrap();
        let (_, changed) = testutil::seed_message(&conn, "me@test.dev", "New plans", false);
        conn.execute(
            "UPDATE messages SET is_draft = 1, message_id = 'plans@test.dev' WHERE id = ?1",
            [changed],
        )
        .unwrap();
        renew_if_changed(&conn, changed).unwrap();
        assert_eq!(message_id(&conn, changed).unwrap(), None);
    }

    /// A send of another device, or of the app before it noted drafts.
    #[test]
    fn a_send_that_noted_nothing_counts_from_the_draft_as_it_is() {
        let (conn, draft, send) = sending();
        actions::fail_uncertain(&conn, send, "no reply").unwrap();
        conn.execute(
            "UPDATE pending_actions SET payload = json_remove(payload, '$.sent')",
            [],
        )
        .unwrap();
        change(&conn, draft, "UPDATE messages SET date = 1 WHERE id = ?1");
        assert!(message_id(&conn, draft).unwrap().is_some());
        change(&conn, draft, SUBJECT);
        assert_eq!(message_id(&conn, draft).unwrap(), None);
    }
}
