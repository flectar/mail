//! Send later on every device (issue #39).
//!
//! A device that schedules a send with Flectar Mail Sync shares it as a
//! `scheduled` record and holds its send. Shortly before the send time, each
//! device that can send it claims it in that record. The server takes the
//! changes to one record one at a time, so the first claim to reach it wins
//! and every other device sees it; only the device whose claim the server
//! took sends, and only while the claim holds. That device then marks the
//! record sent, or failed.
//!
//! The device that scheduled it sends its own draft, and claims first.
//! Other devices send the draft as the mail server keeps it, so they take
//! part only once it holds the version that device uploaded. An IMAP or
//! POP3 account keeps drafts on the device that wrote them, so there the
//! record carries the message itself, which other devices keep as a draft
//! until it goes out. A message too large for a record goes into a file in
//! Flectar Mail Sync's storage instead: the record carries a preview that
//! other devices show, and only the device that sends it downloads it. When Flectar Mail Sync cannot be reached, only the
//! device that scheduled it sends it, a little late, after checking that no
//! other device did.
//!
//! A send stays shared when another device removes its account: the devices
//! that keep the account go on as before (see [`remove`] for one whose record
//! went with the account).

use super::store::{self, RecordId};
use crate::db::repo;
use crate::db::repo::actions::HELD;
use crate::db::repo::synced_sends::{self, CANCELLED, FAILED, SCHEDULED, SENT, Shared, SyncedSend};
use crate::error::{CHANGED_ELSEWHERE, Result};
use base64::Engine as _;
use flectar_mail_sync_client::{Clock, Entry};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The device that scheduled a send claims it this long before its time.
pub(crate) const ORIGIN_LEAD_MS: i64 = 2 * 60_000;
/// Other devices claim it this long before its time, if no device has.
pub(crate) const HELPER_LEAD_MS: i64 = 60_000;
/// A claim holds this long past the send time, or past when it was made.
pub(crate) const CLAIM_MS: i64 = 15 * 60_000;
/// The device holding the claim says it is sending this long before the
/// time, so a device that goes quiet before then leaves nothing in doubt.
pub(crate) const FENCE_LEAD_MS: i64 = 60_000;
/// How long another device waits past a claim's end before it takes over a
/// send the claim's device may have handed over: longer than any submission
/// can still finish (an SMTP reply may take [`crate::smtp::MESSAGE_REPLY_TIMEOUT`]),
/// with room for clocks that differ. Chubby's lock-delay, for a mail server
/// that can't check whose turn it is.
pub(crate) const TAKEOVER_DELAY_MS: i64 = 15 * 60_000;
/// The error a send fails with on every device when it may have gone out.
pub(crate) const MAYBE_SENT: &str = "maybe-sent";
/// A claim whose send still waits, for example to retry, is renewed when
/// this little of it is left.
const RENEW_LEFT_MS: i64 = 5 * 60_000;
/// When Flectar Mail Sync cannot be reached, the device that scheduled a send
/// sends it this long after its time, so a device that claimed it before
/// had time to send it, and its copy reached Sent.
const UNREACHABLE_DELAY_MS: i64 = 10 * 60_000;
/// Finished sends are forgotten after a week.
const KEEP_FINISHED_MS: i64 = 7 * 24 * 60 * 60_000;
/// A send no device here can send, a month past its time, is forgotten.
const KEEP_STUCK_MS: i64 = 30 * 24 * 60 * 60_000;
/// How far the clocks of two devices may differ where one judges by its own
/// what the other did after such a while.
const CLOCKS_DIFFER_MS: i64 = 24 * 60 * 60_000;

/// Why a send that no device could claim didn't go out: its time passed long
/// before this device could send it on its own.
const TIME_PASSED: &str = "The time it was scheduled for has passed. Check it before you send it.";
/// The largest IMAP or POP3 message a record carries: its base64 text stays
/// well under the server's record limit, as one record too large would stop
/// every upload. A larger message goes out from the device that scheduled
/// it.
pub(crate) const MAX_SHARED_MESSAGE_BYTES: usize = 176 * 1024;
/// The version of a message too large to share: only the device that
/// scheduled it can send it.
pub(crate) const LOCAL_ONLY: &str = "local";
/// The largest message that goes into a file: what mail servers accept.
pub(crate) const MAX_FILE_MESSAGE_BYTES: usize = 25 * 1000 * 1000;

/// A shared send as its record says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Record<'a> {
    pub account: &'a str,
    pub message_id: &'a str,
    pub send_at: i64,
    pub origin: &'a str,
    pub draft: Option<&'a str>,
    pub state: &'a str,
    pub error: Option<&'a str>,
    pub claim: Option<(&'a str, i64)>,
    /// The device that may have handed the message to the mail server.
    pub sending: Option<&'a str>,
    /// An IMAP or POP3 message, in base64.
    pub mime: Option<&'a str>,
    /// The file a message too large for the record went into.
    pub file: Option<&'a Value>,
    /// What other devices show of that message, in base64.
    pub preview: Option<&'a str>,
}

impl Record<'_> {
    /// The message the record carries, when it is the version to send.
    pub(super) fn message(&self) -> Option<Vec<u8>> {
        let text = self.mime?;
        base64::engine::general_purpose::STANDARD.decode(text).ok()
    }

    /// The file reference, as stored.
    pub(super) fn file_ref(&self) -> Option<String> {
        self.file
            .and_then(FileRef::parse)
            .map(|file| file.to_json())
    }

    pub(super) fn preview_bytes(&self) -> Option<Vec<u8>> {
        let text = self.preview?;
        base64::engine::general_purpose::STANDARD.decode(text).ok()
    }
}

/// A file in Flectar Mail Sync's storage, as records name it: its id, the
/// key it is sealed under, and its sealed size.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FileRef {
    pub id: [u8; 16],
    pub key: [u8; 32],
    pub size: u64,
}

impl std::fmt::Debug for FileRef {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FileRef")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

fn hex_bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn hex_text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl FileRef {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            id: hex_bytes(value.get("id")?.as_str()?)?,
            key: hex_bytes(value.get("key")?.as_str()?)?,
            size: value.get("size")?.as_u64()?,
        })
    }

    pub(crate) fn from_json(text: &str) -> Option<Self> {
        Self::parse(&serde_json::from_str(text).ok()?)
    }

    pub(crate) fn to_json(&self) -> String {
        json!({"id": hex_text(&self.id), "key": hex_text(&self.key), "size": self.size}).to_string()
    }
}

/// What a shared send's record carries besides its schedule.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Carried<'a> {
    pub mime: Option<&'a [u8]>,
    /// The file reference, as stored.
    pub file: Option<&'a str>,
    pub preview: Option<&'a [u8]>,
}

pub(super) fn parse(body: &Value) -> Option<Record<'_>> {
    let state = body.get("state").and_then(Value::as_str)?;
    if ![SCHEDULED, SENT, CANCELLED, FAILED].contains(&state) {
        return None;
    }
    let claim = body.get("claim").and_then(|claim| {
        Some((
            claim.get("device").and_then(Value::as_str)?,
            claim.get("until").and_then(Value::as_i64)?,
        ))
    });
    Some(Record {
        account: body.get("account").and_then(Value::as_str)?,
        message_id: body
            .get("messageId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())?,
        send_at: body.get("sendAt").and_then(Value::as_i64)?,
        origin: body.get("origin").and_then(Value::as_str)?,
        draft: body.get("draft").and_then(Value::as_str),
        state,
        error: body.get("error").and_then(Value::as_str),
        claim,
        sending: body.get("sending").and_then(Value::as_str),
        mime: body.get("mime").and_then(Value::as_str),
        file: body.get("file").filter(|file| file.is_object()),
        preview: body.get("preview").and_then(Value::as_str),
    })
}

/// The record body of a shared send of the account with sync id `account`,
/// with the IMAP or POP3 message, or file and preview, it carries. Every
/// field is there, null when empty.
pub(super) fn body(send: &SyncedSend, account: &str, carried: Carried) -> Value {
    let base64 = &base64::engine::general_purpose::STANDARD;
    json!({
        "account": account,
        "messageId": send.message_id,
        "sendAt": send.send_at,
        "origin": send.origin,
        "draft": send.draft_ref,
        "state": send.state,
        "error": send.error,
        "claim": match (&send.claimed_by, send.claim_until) {
            (Some(device), Some(until)) => json!({"device": device, "until": until}),
            _ => Value::Null,
        },
        "sending": send.sending,
        "mime": carried.mime.map(|mime| base64.encode(mime)),
        "file": carried
            .file
            .and_then(|file| serde_json::from_str::<Value>(file).ok()),
        "preview": carried.preview.map(|preview| base64.encode(preview)),
    })
}

/// Settle a merge of this device's change to a shared send with another
/// device's that reached the server first. A claim is never merged: the one
/// the server took stands, so two devices never both think they may send.
/// Who may be sending goes with the claim, so a device never keeps its
/// fence for a claim it lost. A send that went out stays sent.
pub(super) fn settle(base: Option<&Value>, local: &Value, remote: &Value, merged: &mut Value) {
    let Some(fields) = merged.as_object_mut() else {
        return;
    };
    let turn_of = |body: Option<&Value>| {
        body.map(|body| {
            (
                body.get("claim").cloned().unwrap_or(Value::Null),
                body.get("sending").cloned().unwrap_or(Value::Null),
            )
        })
    };
    let remote_turn = turn_of(Some(remote));
    let (claim, sending) = if remote_turn != turn_of(base) {
        remote_turn
    } else {
        turn_of(Some(local))
    }
    .unwrap_or((Value::Null, Value::Null));
    fields.insert("claim".into(), claim);
    fields.insert("sending".into(), sending);
    let sent = [local, remote]
        .iter()
        .any(|body| body.get("state").and_then(Value::as_str) == Some(SENT));
    if sent {
        fields.insert("state".into(), json!(SENT));
        fields.insert("error".into(), Value::Null);
    }
}

/// The draft of a shared send here: its id, conversation and version on the
/// mail server.
struct Draft {
    id: i64,
    thread_id: Option<i64>,
    version: Option<String>,
}

fn draft(conn: &Connection, account_id: i64, message_id: &str) -> Result<Option<Draft>> {
    Ok(conn
        .query_row(
            "SELECT m.id, m.thread_id,
                    CASE a.mail_protocol
                      WHEN 'gmail' THEN CASE WHEN m.gmail_draft_id IS NOT NULL THEN m.gm_msgid END
                      WHEN 'jmap' THEN m.jmap_id
                      -- Another device's message kept here as a draft.
                      ELSE (SELECT ss.draft_ref FROM synced_sends ss WHERE ss.shadow_id = m.id) END
             FROM messages m JOIN accounts a ON a.id = m.account_id
             WHERE m.account_id = ?1 AND m.message_id = ?2 AND m.is_draft = 1
             ORDER BY m.id DESC LIMIT 1",
            params![account_id, message_id],
            |row| {
                Ok(Draft {
                    id: row.get(0)?,
                    thread_id: row.get(1)?,
                    version: row.get(2)?,
                })
            },
        )
        .optional()?)
}

/// Whether the account holds a sent copy of the message.
fn sent_copy(conn: &Connection, account_id: i64, message_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages
           WHERE account_id = ?1 AND message_id = ?2 AND is_draft = 0)",
        params![account_id, message_id],
        |row| row.get(0),
    )?)
}

fn protocol(conn: &Connection, account_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT mail_protocol FROM accounts WHERE id = ?1",
            params![account_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Whether another device can send the account's drafts: as the mail server
/// keeps them, or as the record carries them.
fn shareable(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(matches!(
        protocol(conn, account_id)?.as_deref(),
        Some("gmail" | "jmap" | "imap" | "pop3")
    ))
}

/// Whether the account's scheduled messages travel in their records.
pub(crate) fn carries_message(protocol: &str) -> bool {
    matches!(protocol, "imap" | "pop3")
}

/// Keep another device's IMAP or POP3 message here as a draft, in the
/// account's Drafts, while it waits to go out. Returns its conversation.
fn materialize(conn: &Connection, send: &SyncedSend, mime: &[u8]) -> Result<Option<i64>> {
    let Some(drafts) = repo::folders::by_role(conn, send.account_id, crate::models::roles::DRAFTS)?
    else {
        return Ok(None);
    };
    let parsed = crate::sync::ingest::parse_or_text(mime);
    if parsed.headers.message_id.as_deref() != Some(send.message_id.as_str()) {
        tracing::warn!("a shared message does not carry the Message-ID of its schedule");
        return Ok(None);
    }
    let has_attachments = parsed
        .attachments
        .iter()
        .any(crate::mime::ParsedAttachment::is_file);
    let mut importer = crate::sync::ingest::Importer::new(conn, send.account_id)?;
    let imported = importer.insert(
        conn,
        &parsed.headers,
        &crate::sync::ingest::Delivery {
            folder_id: drafts.id,
            folder_role: Some(crate::models::roles::DRAFTS),
            uid: None,
            received_ms: None,
            seen: true,
            flagged: false,
            draft: true,
            has_attachments,
            size: i64::try_from(mime.len()).ok(),
            // The user's own message: no read receipt is owed for it.
            receipt_handled: true,
        },
    )?;
    // Its files open from the copy that goes out; this one only shows it.
    repo::messages::store_body(
        conn,
        imported.message_id,
        parsed.text.as_deref(),
        parsed.html.as_deref(),
        None,
        has_attachments,
        Some(&parsed.snippet),
    )?;
    if let Some(written) = &parsed.written {
        repo::messages::store_written_body(conn, imported.message_id, written)?;
    }
    repo::threads::recompute(conn, imported.thread_id)?;
    repo::search::index_message(conn, imported.message_id)?;
    synced_sends::set_shadow(conn, &send.sync_id, Some(imported.message_id))?;
    Ok(Some(imported.thread_id))
}

fn thread_of_action(conn: &Connection, action_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT m.thread_id FROM pending_actions pa
             JOIN messages m ON m.id = pa.message_id WHERE pa.id = ?1",
            params![action_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten())
}

fn action_state(conn: &Connection, action_id: i64) -> Result<Option<(String, Option<String>)>> {
    Ok(conn
        .query_row(
            "SELECT state, last_error FROM pending_actions WHERE id = ?1",
            params![action_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// Hold a waiting send until this device's claim on it holds.
fn hold(conn: &Connection, action_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET not_before = ?2 WHERE id = ?1 AND state = 'pending'",
        params![action_id, HELD],
    )?;
    Ok(())
}

/// Let a held send go out at `at`. Returns whether it was held.
fn release(conn: &Connection, action_id: i64, at: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE pending_actions SET not_before = ?2
         WHERE id = ?1 AND state = 'pending' AND not_before = ?3
           AND json_extract(payload, '$.needsSendPermission') IS NULL",
        params![action_id, at, HELD],
    )? > 0)
}

/// Let a send go out at `at`: a held one, or one not tried yet that waits
/// for another time, as when the send was moved. A send that waits to try
/// again keeps its wait. Returns whether its time changed.
fn send_at(conn: &Connection, action_id: i64, at: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE pending_actions SET not_before = ?2
         WHERE id = ?1 AND state = 'pending' AND not_before IS NOT ?2
           AND (not_before = ?3 OR attempts = 0)
           AND json_extract(payload, '$.needsSendPermission') IS NULL",
        params![action_id, at, HELD],
    )? > 0)
}

/// Take on a shared send another device changed. Returns the conversation
/// whose scheduled send changed here.
pub(super) fn put(
    conn: &Connection,
    sync_id: &str,
    shared: &Shared,
    now: i64,
) -> Result<Option<i64>> {
    let before = synced_sends::get(conn, sync_id)?;
    synced_sends::put_shared(conn, sync_id, shared, now)?;
    let Some(before) = before else {
        return Ok(None);
    };
    let Some(action) = before.action_id else {
        return Ok(None);
    };
    let thread = thread_of_action(conn, action)?;
    // Another claim, or none: this device stops sending it until the next
    // drive finds its own claim holds.
    if (before.claimed_by.as_deref(), before.claim_until) != (shared.claimed_by, shared.claim_until)
        && before.may_send_until.is_some()
    {
        synced_sends::set_may_send_until(conn, sync_id, None)?;
        hold(conn, action)?;
    }
    // A send going out here finishes as it is: the next drive reports it,
    // and a send that went out stays sent.
    if under_way(conn, action)? {
        return Ok(thread);
    }
    // Another version of the draft: a device that sends the server's draft
    // waits for that version to arrive, and one that keeps another device's
    // message as a draft takes on the new one.
    if before.draft_ref.as_deref() != shared.draft_ref && sends_as_is(conn, action)? {
        repo::actions::try_cancel(conn, action)?;
        synced_sends::set_action(conn, sync_id, None)?;
        synced_sends::drop_shadow(conn, sync_id)?;
        return Ok(thread);
    }
    match shared.state {
        // Taken back as this device leaves: its cancel came back, and the
        // send stays this device's own.
        CANCELLED if taken_back(conn, action)? => {}
        // Stopped here while another device may still send it (see
        // `stop`): its cancel came back, and the link stays until that
        // device's result arrives.
        CANCELLED
            if before.state == CANCELLED
                && action_state(conn, action)?.is_some_and(|(state, _)| state == "cancelled") => {}
        // Sent or cancelled on another device: this device's send stops.
        SENT | CANCELLED => {
            if shared.state == SENT && end_newer(conn, action)? {
                // It ended as one that may have gone out.
            } else if shared.state == CANCELLED {
                repo::actions::take_back(conn, action)?;
            } else {
                repo::actions::try_cancel(conn, action)?;
            }
            synced_sends::set_action(conn, sync_id, None)?;
            synced_sends::set_may_send_until(conn, sync_id, None)?;
            synced_sends::drop_shadow(conn, sync_id)?;
        }
        // A send that may have gone out shows so here too.
        FAILED => {
            fail(conn, action, shared.error, now)?;
        }
        _ => {
            // Scheduled again after it failed or was cancelled. One this
            // device took back is the group's again.
            if before.state != SCHEDULED {
                conn.execute(
                    "UPDATE pending_actions SET payload = json_remove(payload, '$.takenBack')
                     WHERE id = ?1",
                    params![action],
                )?;
                match action_state(conn, action)?
                    .map(|(state, _)| state)
                    .as_deref()
                {
                    Some("failed") => {
                        conn.execute(
                            "UPDATE pending_actions SET state = 'pending', not_before = ?2,
                                    attempts = 0, last_error = NULL, finished_at = NULL,
                                    payload = json_remove(
                                        json_set(payload, '$.sent.before', json('true')),
                                        '$.uncertain', '$.uncertainTold', '$.unanswered',
                                        '$.jmapRefusedBefore', '$.refusedToAll')
                             WHERE id = ?1",
                            params![action, HELD],
                        )?;
                    }
                    Some("pending") => hold(conn, action)?,
                    _ => synced_sends::set_action(conn, sync_id, None)?,
                }
            }
            set_send_at(conn, action, shared.send_at)?;
        }
    }
    Ok(thread)
}

/// End a waiting send as failed elsewhere with `error`: with [`MAYBE_SENT`],
/// it may have gone out, and maybe with an older text than the one here (see
/// [`end_newer`]). Returns whether the draft became one of its own for that.
fn fail(conn: &Connection, action: i64, error: Option<&str>, now: i64) -> Result<bool> {
    if error == Some(MAYBE_SENT) && end_newer(conn, action)? {
        return Ok(true);
    }
    conn.execute(
        "UPDATE pending_actions SET state = 'failed', last_error = ?2, finished_at = ?3,
                payload = CASE WHEN ?2 = ?4
                               THEN json_set(payload, '$.uncertain', json('true'))
                               ELSE payload END
         WHERE id = ?1 AND state = 'pending'",
        params![action, error, now, MAYBE_SENT],
    )?;
    let draft: Option<i64> = conn.query_row(
        "SELECT message_id FROM pending_actions WHERE id = ?1",
        params![action],
        |row| row.get(0),
    )?;
    if let Some(draft) = draft {
        repo::sent_drafts::note_missing(conn, draft)?;
    }
    Ok(false)
}

/// Cancel, on every device, the shared send that the user stopped here as
/// `action`, if it is one. Returns whether another device may still send
/// it: it holds the claim on it or said it may be sending it, or it can't
/// hear of the cancel in time, as this device can't reach Flectar Mail
/// Sync, or waits for the group's payment while the device that scheduled
/// it sends it on its own. Such a send stays linked to `action`, so its end
/// still reaches this device and the draft's conversation.
pub(crate) fn stop(
    conn: &Connection,
    action: i64,
    me: Option<&str>,
    reach: Reach,
    others: bool,
    now: i64,
) -> Result<Option<bool>> {
    let Some(send) = synced_sends::by_action(conn, action)?.filter(|send| send.state == SCHEDULED)
    else {
        return Ok(None);
    };
    synced_sends::set_state(conn, &send.sync_id, CANCELLED, None, now)?;
    // Another device's message kept here is the user's draft now: it stays
    // when the send is forgotten.
    synced_sends::keep_shadow(conn, &send.sync_id)?;
    let may_go_out = match me {
        // No longer syncing: nothing reaches the other devices.
        None => true,
        Some(me) => {
            others_may_send(&send, me, now)
                || match reach {
                    Reach::Usable => false,
                    Reach::Unreachable => others,
                    Reach::PaymentRequired => send.origin != me,
                }
        }
    };
    if !may_go_out {
        synced_sends::set_action(conn, &send.sync_id, None)?;
    }
    Ok(Some(may_go_out))
}

/// Whether this device's send goes out as the mail server keeps the draft.
fn sends_as_is(conn: &Connection, action_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT json_extract(payload, '$.asIs') = 1 FROM pending_actions WHERE id = ?1",
            params![action_id],
            |row| row.get::<_, Option<bool>>(0),
        )
        .optional()?
        .flatten()
        .unwrap_or(false))
}

/// What a shared send that left the group changed here.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Removed {
    /// Its conversation.
    pub thread: Option<i64>,
    /// The account whose worker is to hear that this device sends it, or saves
    /// its draft.
    pub nudge: Option<i64>,
    /// This device's send of it, now that it may have gone out.
    pub maybe_sent: Option<i64>,
}

/// A shared send that another device took out of the group, where its record
/// last said `last`, if this device knows.
///
/// A send that ended is forgotten a week later, and one that no device could
/// send a month past its time. A record goes while its send still waits when a
/// device that doesn't leave it alone removes the account or no longer syncs
/// it. Nobody cancelled the send then, and the device that scheduled it sends
/// it on its own. Where this device may have missed how the send ended, it
/// doesn't go out by itself, and the user hears that it may have, also when
/// the account was added again meanwhile and so is among the `rejoined`.
pub(super) fn remove(
    conn: &Connection,
    sync_id: &str,
    last: Option<&Record>,
    rejoined: &[i64],
    now: i64,
) -> Result<Removed> {
    let mut removed = Removed::default();
    let Some(mut send) = synced_sends::delete(conn, sync_id)? else {
        return Ok(removed);
    };
    let Some(action) = send.action_id else {
        return Ok(removed);
    };
    if held(conn, action)? {
        let waits_here = send.state == SCHEDULED
            && send.send_at >= now - KEEP_STUCK_MS + CLOCKS_DIFFER_MS
            && !sends_as_is(conn, action)?;
        let maybe_sent = match last {
            Some(last) => last.state == FAILED && last.error == Some(MAYBE_SENT),
            None => {
                waits_here
                    && (rejoined.contains(&send.account_id) || !syncs(conn, send.account_id)?)
            }
        };
        if taken_back(conn, action)? {
            // Forgotten by the others as well: it goes out from here.
            release_taken_back(conn, &send, action)?;
            removed.nudge = Some(send.account_id);
        } else if waits_here && let Some(last) = last.filter(|last| last.state == SCHEDULED) {
            send.claimed_by = last.claim.map(|(device, _)| device.to_owned());
            send.claim_until = last.claim.map(|(_, until)| until);
            send.sending = last.sending.map(str::to_owned);
            send_alone(conn, &send, action)?;
            removed.nudge = Some(send.account_id);
        } else if maybe_sent {
            let apart = fail(conn, action, Some(MAYBE_SENT), now)?;
            removed.nudge = apart.then_some(send.account_id);
            removed.maybe_sent = Some(action);
        } else if last.is_some_and(|last| last.state == SENT) && end_newer(conn, action)? {
            // Its end and its removal came at once (see `put`).
            removed.nudge = Some(send.account_id);
            removed.maybe_sent = Some(action);
        } else {
            repo::actions::take_back(conn, action)?;
        }
    }
    removed.thread = thread_of_action(conn, action)?;
    Ok(removed)
}

/// Queue what changed here of the shared sends in the accounts.
pub(super) fn queue_changes(
    conn: &Connection,
    accounts: &[i64],
    device: RecordId,
    clock: &Clock,
) -> Result<()> {
    let ids = synced_sends::all(conn)?
        .into_iter()
        .filter(|send| accounts.contains(&send.account_id))
        .filter_map(|send| super::collections::sync_id_bytes(&send.sync_id))
        .collect::<BTreeSet<_>>();
    if ids.is_empty() {
        return Ok(());
    }
    let mirror = store::load_mirror(conn)?;
    let names = super::collections::Names::default();
    let mut sends = super::collections::snapshot(conn, &names, &mirror, (device, json!({})))?;
    sends.retain(|id, _| ids.contains(id));
    store::track_only(conn, &sends, clock)?;
    Ok(())
}

/// Whether the account syncs. One that another device removed doesn't.
fn syncs(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE id = ?1 AND sync_id IS NOT NULL)",
        params![account_id],
        |row| row.get(0),
    )?)
}

/// Whether the group has the send, or this device's change to it is on the
/// way there.
fn in_group(conn: &Connection, sync_id: &str) -> Result<bool> {
    let Some(id) = super::collections::sync_id_bytes(sync_id) else {
        return Ok(false);
    };
    Ok(store::has_pending(conn, &id)? || store::mirrored_entry(conn, &id)?.is_some())
}

/// Whether the group has the send, or had it.
fn known_to_group(conn: &Connection, sync_id: &str) -> Result<bool> {
    match super::collections::sync_id_bytes(sync_id) {
        Some(id) => Ok(store::mirrored_stamp_ms(conn, &id)?.is_some()),
        None => Ok(false),
    }
}

/// Whether a send here waits for its turn, and isn't let go yet.
fn held(conn: &Connection, action: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
                        WHERE id = ?1 AND state = 'pending' AND not_before = ?2)",
        params![action, HELD],
        |row| row.get(0),
    )?)
}

/// Have a send that waits here go out from this device, the one that
/// scheduled it, as the group no longer has it.
fn send_alone(conn: &Connection, send: &SyncedSend, action: i64) -> Result<bool> {
    mark_taken_back(conn, action)?;
    release_taken_back(conn, send, action)
}

/// Keep the send time a held send shows in step with its record.
fn set_send_at(conn: &Connection, action_id: i64, send_at: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.sendAt', ?2)
         WHERE id = ?1 AND state IN ('pending', 'failed')
           AND json_extract(payload, '$.sendAt') IS NOT ?2",
        params![action_id, send_at],
    )?;
    Ok(())
}

/// Whether Flectar Mail Sync can take claims right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The last run reached the server, which takes this device's changes.
    Usable,
    /// The server cannot be reached, or the last run failed.
    Unreachable,
    /// The server refuses changes until the group pays: no device can
    /// claim, so the device that scheduled a send sends it on time.
    PaymentRequired,
}

/// What driving the shared sends changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Driven {
    /// Accounts whose sends came due.
    pub nudge: Vec<i64>,
    /// Conversations whose scheduled send changed.
    pub threads: Vec<i64>,
    /// A claim or a result waits to reach the other devices.
    pub upload: bool,
    /// Shared sends this device may send once their file is downloaded.
    pub fetch: Vec<String>,
    /// Sends of this device that may have gone out.
    pub maybe_sent: Vec<i64>,
}

impl Driven {
    fn thread(&mut self, thread: Option<i64>) {
        if let Some(thread) = thread
            && !self.threads.contains(&thread)
        {
            self.threads.push(thread);
        }
    }

    fn nudge(&mut self, account_id: i64) {
        if !self.nudge.contains(&account_id) {
            self.nudge.push(account_id);
        }
    }
}

/// Whose turn the server holds for a shared send: its claim, and the device
/// that may be sending it.
#[derive(Debug, Default)]
struct Turn {
    claim: Option<(String, i64)>,
    sending: Option<String>,
}

/// The turn the server holds for a shared send, unless this device has a
/// change to it on the way: it then waits for the server's answer.
fn committed_turn(conn: &Connection, id: &RecordId) -> Result<Option<Turn>> {
    if store::has_pending(conn, id)? {
        return Ok(None);
    }
    let entry: Option<Entry> = store::mirrored_entry(conn, id)?;
    let record = entry
        .as_ref()
        .filter(|entry| entry.collection == super::collections::SCHEDULED)
        .and_then(|entry| parse(&entry.body));
    Ok(Some(Turn {
        claim: record
            .as_ref()
            .and_then(|record| record.claim)
            .map(|(device, until)| (device.to_owned(), until)),
        sending: record.and_then(|record| record.sending).map(str::to_owned),
    }))
}

/// Before this device sends the message, it checks that it didn't go out
/// already: another device may have handed it over (see [`TAKEOVER_DELAY_MS`]).
fn check_first(conn: &Connection, action: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.checkFirst', json('true'))
         WHERE id = ?1",
        params![action],
    )?;
    Ok(())
}

/// Whether this device's send ended without knowing if it went out.
fn uncertain(conn: &Connection, action: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT json_extract(payload, '$.uncertain') = 1 FROM pending_actions WHERE id = ?1",
            params![action],
            |row| row.get::<_, Option<bool>>(0),
        )
        .optional()?
        .flatten()
        .unwrap_or(false))
}

/// End this device's send whose message went out from elsewhere, when that one
/// may have an older text than the draft here: the server hadn't got the newer
/// one. The draft and its schedule end as
/// [`repo::sent_drafts::end_waiting`] says, and a save that runs meanwhile is
/// followed by another. Returns whether it did.
pub(crate) fn end_newer(conn: &Connection, action: i64) -> Result<bool> {
    let draft: Option<i64> = conn.query_row(
        "SELECT message_id FROM pending_actions WHERE id = ?1",
        params![action],
        |row| row.get(0),
    )?;
    let Some(draft) = draft else {
        return Ok(false);
    };
    let ended = repo::actions::may_have_newer_text(conn, draft)?
        && repo::sent_drafts::end_waiting(conn, draft)?.is_some();
    if ended {
        repo::actions::save_after_running(conn, draft)?;
    }
    Ok(ended)
}

/// This device is no longer sending: what it tried is known not to have
/// gone out, so the next device sends without checking first.
fn stop_sending(conn: &Connection, send: &SyncedSend, me: &str, now: i64) -> Result<bool> {
    if send.sending.as_deref() != Some(me) {
        return Ok(false);
    }
    synced_sends::set_sending(conn, &send.sync_id, None, now)?;
    Ok(true)
}

/// Move the shared sends along on this device, as device `me` (hex): hold
/// or create its sends, claim the ones due, release the ones it claimed,
/// and report how its own sends went. `others` says whether the group has
/// other devices, which may have sent a send this device can't reach the
/// server to ask about.
///
/// Any device that can send a message may send it, but only in its turn:
/// with a claim the server took, and only once the server also took its word
/// that it is sending (`sending`), the fence another device reads before it
/// takes over. A send that may have gone out is never sent again by itself.
pub(crate) fn drive(
    conn: &Connection,
    me: &str,
    now: i64,
    reach: Reach,
    others: bool,
) -> Result<Driven> {
    let mut driven = Driven::default();
    for mut send in synced_sends::all(conn)? {
        if send.state != SCHEDULED {
            // Taken back from the group as this device leaves: it goes out
            // from here once the other devices heard so.
            if let Some(action) = send.action_id
                && send.state == CANCELLED
                && action_state(conn, action)?.is_some_and(|(state, _)| state == "pending")
                && taken_back(conn, action)?
            {
                if heard(conn, &send.sync_id)? && release_taken_back(conn, &send, action)? {
                    driven.nudge(send.account_id);
                    driven.thread(thread_of_action(conn, action)?);
                }
                continue;
            }
            // Stopped here while another device may still send it (see
            // `stop`): the link stays until that device's result arrives.
            if send.state == CANCELLED
                && let Some(action) = send.action_id
                && action_state(conn, action)?.is_some_and(|(state, _)| state == "cancelled")
            {
                continue;
            }
            // Another device ended the schedule while this one was sending
            // it: it went out, or it didn't.
            if let Some(action) = send.action_id
                && let Some((state, _)) = action_state(conn, action)?
                && state != "inflight"
            {
                if state == "done" {
                    synced_sends::set_state(conn, &send.sync_id, SENT, None, now)?;
                    synced_sends::set_shadow(conn, &send.sync_id, None)?;
                    driven.upload = true;
                } else {
                    if send.state == CANCELLED {
                        repo::actions::take_back(conn, action)?;
                        driven.nudge(send.account_id);
                    } else if send.state == SENT && end_newer(conn, action)? {
                        driven.maybe_sent.push(action);
                        driven.nudge(send.account_id);
                    } else {
                        repo::actions::try_cancel(conn, action)?;
                    }
                    synced_sends::drop_shadow(conn, &send.sync_id)?;
                }
                synced_sends::set_action(conn, &send.sync_id, None)?;
                driven.thread(thread_of_action(conn, action)?);
            }
            continue;
        }
        let origin = send.origin == me;

        // In an account that no longer syncs, and never shared or no longer:
        // no device can claim it.
        if !syncs(conn, send.account_id)? && !in_group(conn, &send.sync_id)? {
            if let Some(action) = send.action_id {
                if sent_copy(conn, send.account_id, &send.message_id)? && end_newer(conn, action)? {
                    // It went out without the newer text here.
                    driven.maybe_sent.push(action);
                    driven.nudge(send.account_id);
                } else if !origin {
                    repo::actions::try_cancel(conn, action)?;
                } else {
                    // The group had it: what became of it there is unknown.
                    // It may even have been cancelled just before an older
                    // version of the app took it out, which Sent can't show.
                    let had_it = known_to_group(conn, &send.sync_id)?;
                    // An older version held it here past its time. Nobody
                    // expects it to go out that late.
                    if now > send.send_at.saturating_add(CLOCKS_DIFFER_MS) && held(conn, action)? {
                        let why = if had_it { MAYBE_SENT } else { TIME_PASSED };
                        if fail(conn, action, Some(why), now)? {
                            driven.nudge(send.account_id);
                        }
                        if had_it {
                            driven.maybe_sent.push(action);
                        }
                    } else {
                        if had_it {
                            check_first(conn, action)?;
                        }
                        if send_alone(conn, &send, action)? {
                            driven.nudge(send.account_id);
                        }
                    }
                }
                driven.thread(thread_of_action(conn, action)?);
            }
            synced_sends::delete(conn, &send.sync_id)?;
            continue;
        }

        // How this device's own send went.
        if let Some(action) = send.action_id {
            match action_state(conn, action)? {
                Some((state, error))
                    if matches!(state.as_str(), "done" | "failed" | "cancelled") =>
                {
                    // It may have gone out: no device sends it again by
                    // itself, and every device says so.
                    if state == "failed" && uncertain(conn, action)? {
                        synced_sends::set_state(
                            conn,
                            &send.sync_id,
                            FAILED,
                            Some(MAYBE_SENT),
                            now,
                        )?;
                        driven.upload = true;
                        driven.thread(thread_of_action(conn, action)?);
                        continue;
                    }
                    // Another device's send that failed here may still go
                    // out from the device that scheduled it: this one leaves
                    // it to the others, rather than failing it everywhere.
                    // One that the user changed or threw away elsewhere
                    // meanwhile goes out from no device, nor does one whose
                    // recipients the server refused.
                    let withdrawn = error.as_deref() == Some(CHANGED_ELSEWHERE)
                        || repo::actions::refused_to_all(conn, action)?;
                    if state == "failed" && !origin && !withdrawn {
                        leave_to_others(conn, &send, me, error.as_deref(), now)?;
                        retire(conn, action, now)?;
                        driven.upload = true;
                        driven.thread(thread_of_action(conn, action)?);
                        continue;
                    }
                    let result = match state.as_str() {
                        "done" => SENT,
                        "failed" => FAILED,
                        _ => CANCELLED,
                    };
                    let error = error.filter(|_| result == FAILED);
                    synced_sends::set_state(conn, &send.sync_id, result, error.as_deref(), now)?;
                    if result != FAILED {
                        synced_sends::set_action(conn, &send.sync_id, None)?;
                        // Sent from here, or cancelled here: the message
                        // kept for another device is this device's own now.
                        synced_sends::keep_shadow(conn, &send.sync_id)?;
                    }
                    stop_sending(conn, &send, me, now)?;
                    driven.upload = true;
                    driven.thread(thread_of_action(conn, action)?);
                    continue;
                }
                Some(_) => {}
                None => {
                    synced_sends::set_action(conn, &send.sync_id, None)?;
                    send.action_id = None;
                }
            }
        }

        // Already sent, as the account's Sent shows.
        if sent_copy(conn, send.account_id, &send.message_id)? {
            // But as another app or device had it, without the newer text here.
            if let Some(action) = send.action_id
                && end_newer(conn, action)?
            {
                driven.maybe_sent.push(action);
                driven.nudge(send.account_id);
                driven.thread(thread_of_action(conn, action)?);
                driven.upload = true;
                continue;
            }
            if let Some(action) = send.action_id {
                repo::actions::try_cancel(conn, action)?;
                driven.thread(thread_of_action(conn, action)?);
            }
            synced_sends::set_state(conn, &send.sync_id, SENT, None, now)?;
            synced_sends::set_action(conn, &send.sync_id, None)?;
            driven.upload = true;
            continue;
        }

        // Another device's IMAP or POP3 message comes with its schedule: it
        // waits here as a draft.
        if !origin
            && send.action_id.is_none()
            && send.shadow_id.is_none()
            && send
                .draft_ref
                .as_deref()
                .is_some_and(|version| version != LOCAL_ONLY)
            && protocol(conn, send.account_id)?
                .as_deref()
                .is_some_and(carries_message)
            && let Some(shown) = match synced_sends::mime(conn, &send.sync_id)? {
                Some(mime) => Some(mime),
                None => synced_sends::file(conn, &send.sync_id)?.1,
            }
        {
            driven.thread(materialize(conn, &send, &shown)?);
        }
        let local_draft = draft(conn, send.account_id, &send.message_id)?;

        // The device that scheduled it shares the version it uploaded.
        if origin
            && let Some(version) = local_draft.as_ref().and_then(|draft| draft.version.clone())
            && send.draft_ref.as_deref() != Some(version.as_str())
            && !draft_upload_waiting(conn, local_draft.as_ref().map(|draft| draft.id))?
        {
            synced_sends::set_draft_ref(conn, &send.sync_id, &version, now)?;
            send.draft_ref = Some(version);
            driven.upload = true;
        }

        // Make this device's send for it, held.
        if send.action_id.is_none() {
            let usable_draft = local_draft.as_ref().filter(|draft| {
                origin
                    || (send.draft_ref.is_some()
                        && draft.version.as_deref() == send.draft_ref.as_deref())
            });
            match usable_draft {
                Some(draft) if origin || shareable(conn, send.account_id)? => {
                    let action = hold_new(conn, &send, draft, origin)?;
                    synced_sends::set_action(conn, &send.sync_id, Some(action))?;
                    send.action_id = Some(action);
                    driven.thread(draft.thread_id);
                }
                // The device that scheduled it no longer has the draft: it
                // was deleted here.
                None if origin => {
                    synced_sends::set_state(conn, &send.sync_id, CANCELLED, None, now)?;
                    driven.upload = true;
                    continue;
                }
                // Nothing here can send it, long after its time.
                _ if send.send_at < now - KEEP_STUCK_MS => {
                    store::leave_unreadable(conn, "?1", params![send.sync_id])?;
                    synced_sends::delete(conn, &send.sync_id)?;
                    driven.upload = true;
                    continue;
                }
                _ => continue,
            }
        }
        let Some(action) = send.action_id else {
            continue;
        };
        // Another device's draft changed here since: wait for the version
        // the device that scheduled it uploaded, unless it is going out.
        if !origin
            && local_draft
                .as_ref()
                .and_then(|draft| draft.version.as_deref())
                != send.draft_ref.as_deref()
            && sends_as_is(conn, action)?
            && !under_way(conn, action)?
        {
            repo::actions::try_cancel(conn, action)?;
            synced_sends::set_action(conn, &send.sync_id, None)?;
            driven.thread(thread_of_action(conn, action)?);
            continue;
        }

        if reach != Reach::Usable {
            // Without Flectar Mail Sync, only the device that scheduled it
            // sends it, and then without a claim. Where no other device can
            // have claimed it (the group waits for a payment, or has no
            // other device) it sends on time. Otherwise another device may
            // have sent it meanwhile: it waits for that send to finish, and
            // checks first that it didn't go out.
            let others_may_have_sent = others && reach != Reach::PaymentRequired;
            let late = if others_may_have_sent {
                UNREACHABLE_DELAY_MS
            } else {
                0
            };
            if origin
                && now >= send.send_at.saturating_add(late)
                && send.may_send_until != Some(HELD)
            {
                if others_may_have_sent {
                    check_first(conn, action)?;
                }
                synced_sends::set_may_send_until(conn, &send.sync_id, Some(HELD))?;
                // The other devices hear of it once the server answers; a
                // claim that never ended would keep them from ever
                // stepping in.
                synced_sends::set_claim(conn, &send.sync_id, Some(me), Some(now + CLAIM_MS), now)?;
                synced_sends::set_sending(conn, &send.sync_id, Some(me), now)?;
                if release(conn, action, now)? {
                    driven.nudge(send.account_id);
                }
            }
            continue;
        }
        let Some(record_id) = super::collections::sync_id_bytes(&send.sync_id) else {
            continue;
        };
        let Some(turn) = committed_turn(conn, &record_id)? else {
            // This device's change waits to reach the server: upload it,
            // then act on the answer.
            driven.upload = true;
            continue;
        };
        match turn.claim {
            // The send moved past this device's claim: it gives the claim
            // up, and the devices claim it again nearer the new time.
            Some((device, until)) if device == me && until > now && until <= send.send_at => {
                synced_sends::set_may_send_until(conn, &send.sync_id, None)?;
                hold(conn, action)?;
                synced_sends::set_claim(conn, &send.sync_id, None, None, now)?;
                if !under_way(conn, action)? {
                    stop_sending(conn, &send, me, now)?;
                }
                driven.upload = true;
            }
            Some((device, until)) if device == me && until > now => {
                // Another device's message in a file is fetched first: this
                // device says it is sending only once it is ready to.
                if !origin && waits_for_file(conn, &send.sync_id)? {
                    driven.fetch.push(send.sync_id.clone());
                } else if turn.sending.as_deref() == Some(me) {
                    if send.may_send_until != Some(until) {
                        synced_sends::set_may_send_until(conn, &send.sync_id, Some(until))?;
                    }
                    if send_at(conn, action, send.send_at)? {
                        driven.nudge(send.account_id);
                        driven.thread(thread_of_action(conn, action)?);
                    }
                } else {
                    // The send waits until the server took this device's
                    // word that it is sending, which it gives near the time.
                    if send.may_send_until.is_some() {
                        synced_sends::set_may_send_until(conn, &send.sync_id, None)?;
                    }
                    hold(conn, action)?;
                    if now >= send.send_at - FENCE_LEAD_MS {
                        // Another device may have handed it over before.
                        if turn.sending.is_some() {
                            check_first(conn, action)?;
                        }
                        synced_sends::set_sending(conn, &send.sync_id, Some(me), now)?;
                        driven.upload = true;
                    }
                }
                // A send that still waits, say to retry, keeps its claim
                // while it gets anywhere. One that keeps failing stops, so
                // the claim runs out for a device that may do better: what
                // it tried is known not to have gone out (an outcome nobody
                // knows fails the send), so that device sends without doubt.
                if until != HELD && until - now < RENEW_LEFT_MS {
                    if !struggling(conn, action)? {
                        synced_sends::set_claim(
                            conn,
                            &send.sync_id,
                            Some(me),
                            Some(now + CLAIM_MS),
                            now,
                        )?;
                        driven.upload = true;
                    } else if !under_way(conn, action)? && stop_sending(conn, &send, me, now)? {
                        synced_sends::set_may_send_until(conn, &send.sync_id, None)?;
                        hold(conn, action)?;
                        driven.upload = true;
                    }
                }
            }
            Some((_, until)) if until > now => {
                // Another device sends it.
                if send.may_send_until.is_some() {
                    synced_sends::set_may_send_until(conn, &send.sync_id, None)?;
                }
                hold(conn, action)?;
            }
            lapsed => {
                if send.may_send_until.is_some() {
                    synced_sends::set_may_send_until(conn, &send.sync_id, None)?;
                }
                hold(conn, action)?;
                // This device's own word, from a claim that ran out: it
                // isn't sending, and what it tried didn't go out.
                if turn.sending.as_deref() == Some(me)
                    && !under_way(conn, action)?
                    && stop_sending(conn, &send, me, now)?
                {
                    driven.upload = true;
                }
                // Another device may have handed it over and gone quiet: no
                // device takes over until that submission can have ended,
                // and the one that does checks first that it didn't go out.
                let elsewhere = turn.sending.as_deref().is_some_and(|device| device != me);
                let settled = !elsewhere
                    || now
                        >= lapsed
                            .as_ref()
                            .map_or(send.send_at + CLAIM_MS, |(_, until)| *until)
                            .saturating_add(TAKEOVER_DELAY_MS);
                let lead = if origin {
                    ORIGIN_LEAD_MS
                } else {
                    HELPER_LEAD_MS
                };
                if settled
                    && now >= send.send_at - lead
                    && takes_turn(conn, &send, me, origin, lapsed, action, now)?
                {
                    let until = send.send_at.max(now) + CLAIM_MS;
                    synced_sends::set_claim(conn, &send.sync_id, Some(me), Some(until), now)?;
                    if now >= send.send_at - FENCE_LEAD_MS {
                        if elsewhere {
                            check_first(conn, action)?;
                        }
                        synced_sends::set_sending(conn, &send.sync_id, Some(me), now)?;
                    }
                    driven.upload = true;
                }
            }
        }
    }
    if synced_sends::prune_finished(conn, now - KEEP_FINISHED_MS)? > 0 {
        driven.upload = true;
    }
    Ok(driven)
}

/// Whether this device claims a send that no device holds a claim on. A
/// device whose claim ran out with nothing sent gives the others a claim's
/// time first, where they may send it. The device that scheduled it leaves
/// it to them while its account waits for the user to sign in again, and
/// takes it once signed in. Another device claims only what it can send
/// itself; if it can't after all, its claim runs out for the others.
fn takes_turn(
    conn: &Connection,
    send: &SyncedSend,
    me: &str,
    origin: bool,
    lapsed: Option<(String, i64)>,
    action: i64,
    now: i64,
) -> Result<bool> {
    let gave_up = lapsed.is_some_and(|(device, until)| device == me && now < until + CLAIM_MS)
        && struggling(conn, action)?;
    if gave_up {
        return Ok(false);
    }
    if origin {
        return signed_in(conn, send.account_id);
    }
    Ok(send.failed_here.is_none() && may_send_from(conn, send.account_id, action)?)
}

/// Whether this device's send is going out right now.
fn under_way(conn: &Connection, action: i64) -> Result<bool> {
    Ok(action_state(conn, action)?.is_some_and(|(state, _)| state == "inflight"))
}

/// Whether this device's send has failed an attempt, and still waits.
fn struggling(conn: &Connection, action: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT last_error IS NOT NULL FROM pending_actions
             WHERE id = ?1 AND state IN ('pending', 'inflight')",
            params![action],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// Whether the account can send here, not waiting for the user to sign in
/// again.
fn signed_in(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT sync_state <> 'needs_reauth' FROM accounts WHERE id = ?1",
            params![account_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// Whether the address the send's draft is from may send on this device.
/// Addresses added by hand stay on the device that added them. A message
/// not here yet, in a file, is checked when it goes out.
fn may_send_from(conn: &Connection, account_id: i64, action: i64) -> Result<bool> {
    let from: Option<String> = conn
        .query_row(
            "SELECT m.from_addr FROM pending_actions pa JOIN messages m ON m.id = pa.message_id
             WHERE pa.id = ?1",
            params![action],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(match from {
        Some(from) => repo::sender_identities::get_verified(conn, account_id, &from)?.is_some(),
        None => true,
    })
}

/// Another device's send that this device could not send: it lets go of
/// it, and never claims it again.
fn leave_to_others(
    conn: &Connection,
    send: &SyncedSend,
    me: &str,
    error: Option<&str>,
    now: i64,
) -> Result<()> {
    synced_sends::set_failed_here(conn, &send.sync_id, error.unwrap_or_default())?;
    synced_sends::set_action(conn, &send.sync_id, None)?;
    synced_sends::set_may_send_until(conn, &send.sync_id, None)?;
    if send.claimed_by.as_deref() == Some(me) {
        synced_sends::set_claim(conn, &send.sync_id, None, None, now)?;
    }
    // It failed for sure here, so nothing went out.
    stop_sending(conn, send, me, now)?;
    Ok(())
}

/// A failed send of this device's that another device's record took over
/// leaves this device's Scheduled list.
fn retire(conn: &Connection, action: i64, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
         WHERE id = ?1 AND state = 'failed'",
        params![action, now],
    )?;
    Ok(())
}

/// Whether a shared message is in a file that is not here yet.
fn waits_for_file(conn: &Connection, sync_id: &str) -> Result<bool> {
    Ok(synced_sends::file(conn, sync_id)?.0.is_some()
        && synced_sends::mime(conn, sync_id)?.is_none())
}

/// Whether the draft's latest edit still waits to reach the mail server.
fn draft_upload_waiting(conn: &Connection, draft_id: Option<i64>) -> Result<bool> {
    match draft_id {
        Some(draft_id) => repo::actions::draft_upload_waiting(conn, draft_id),
        None => Ok(false),
    }
}

/// A held send of `draft` for a shared send. Another device's draft goes
/// out as the mail server keeps it.
fn hold_new(conn: &Connection, send: &SyncedSend, draft: &Draft, origin: bool) -> Result<i64> {
    let mut payload = json!({
        "draftId": draft.id,
        "scheduled": true,
        "sendAt": send.send_at,
        "syncedSend": send.sync_id,
    });
    if !origin {
        payload["asIs"] = json!(true);
        let protocol: String = conn.query_row(
            "SELECT mail_protocol FROM accounts WHERE id = ?1",
            params![send.account_id],
            |row| row.get(0),
        )?;
        // A JMAP send submits the server's Email as it is.
        if protocol == "jmap"
            && let Some(version) = &send.draft_ref
        {
            payload["jmapPreparedEmailId"] = json!(version);
        }
    }
    repo::actions::enqueue(
        conn,
        send.account_id,
        "send",
        Some(draft.id),
        draft.thread_id,
        &payload,
        Some(HELD),
    )
}

/// Who sends this device's own shared sends once it stops syncing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Departure {
    /// No other device does: the group is gone, has no other device, or
    /// waits for a payment. They go out from here.
    Alone,
    /// The group goes on, and this device took them back as it left (see
    /// [`take_back`]): they go out from here, but for one another device
    /// may still send.
    TakenBack,
    /// The group goes on and keeps them, as when another device removed
    /// this one: it sends those it can, and this device the rest.
    Kept,
}

/// What changed here as this device stopped sharing sends.
#[derive(Debug, Default)]
pub(crate) struct Detached {
    /// Conversations whose scheduled send changed.
    pub threads: Vec<i64>,
    /// Sends of this device that may have gone out.
    pub maybe_sent: Vec<i64>,
}

/// A send this device took back from the group as it left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TakenBack {
    sync_id: String,
    action_id: Option<i64>,
}

/// Take this device's own shared sends back from the group as it leaves:
/// cancelled for the other devices, they go out from here once those heard
/// so (see [`release_taken_back`]). Until then each stays held, and a try
/// to send it waits (see [`repo::actions::try_claim`]), so it can't go out
/// while another device may still send it. One another device may be
/// sending stays with the group: that device said so, holds the claim on
/// it, or held it until less than [`TAKEOVER_DELAY_MS`] ago.
pub(crate) fn take_back(conn: &Connection, me: &str, now: i64) -> Result<Vec<TakenBack>> {
    let mut taken = Vec::new();
    for send in synced_sends::all(conn)? {
        if send.origin != me
            || send.state != SCHEDULED
            || others_may_send(&send, me, now - TAKEOVER_DELAY_MS)
        {
            continue;
        }
        synced_sends::set_state(conn, &send.sync_id, CANCELLED, None, now)?;
        if let Some(action) = send.action_id {
            hold(conn, action)?;
            mark_taken_back(conn, action)?;
        }
        taken.push(TakenBack {
            sync_id: send.sync_id,
            action_id: send.action_id,
        });
    }
    Ok(taken)
}

fn mark_taken_back(conn: &Connection, action: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.takenBack', json('true'))
         WHERE id = ?1",
        params![action],
    )?;
    Ok(())
}

/// Whether this device took the send back from the group as it leaves.
fn taken_back(conn: &Connection, action: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT json_extract(payload, '$.takenBack') = 1 FROM pending_actions WHERE id = ?1",
            params![action],
            |row| row.get::<_, Option<bool>>(0),
        )
        .optional()?
        .flatten()
        .unwrap_or(false))
}

/// Whether the other devices heard that this device took a send back: the
/// server's copy of its record no longer has it scheduled, or never had it,
/// and no change of this device's to it waits to reach the server.
fn heard(conn: &Connection, sync_id: &str) -> Result<bool> {
    let Some(id) = super::collections::sync_id_bytes(sync_id) else {
        return Ok(true);
    };
    if store::has_pending(conn, &id)? {
        return Ok(false);
    }
    let entry: Option<Entry> = store::mirrored_entry(conn, &id)?;
    Ok(entry
        .as_ref()
        .filter(|entry| entry.collection == super::collections::SCHEDULED)
        .and_then(|entry| parse(&entry.body))
        .is_none_or(|record| record.state != SCHEDULED))
}

/// Whether the other devices heard of every send this device took back.
pub(crate) fn heard_all(conn: &Connection, taken: &[TakenBack]) -> Result<bool> {
    for send in taken {
        if !heard(conn, &send.sync_id)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Let a send this device took back go out from here: at its time, as the
/// other devices heard that it did. Where the server's copy shows another
/// device saying it may be sending it, that device may have handed it over
/// before it heard: the send then waits until that submission can no
/// longer be under way, as a takeover does, and checks first that it
/// didn't go out. Returns whether it was waiting.
fn release_taken_back(conn: &Connection, send: &SyncedSend, action: i64) -> Result<bool> {
    let elsewhere = send
        .sending
        .as_deref()
        .is_some_and(|device| device != send.origin);
    let at = if elsewhere {
        let end = match (send.claimed_by.as_deref(), send.claim_until) {
            (Some(device), Some(until)) if device != send.origin => until,
            _ => send.send_at.saturating_add(CLAIM_MS),
        };
        send.send_at.max(end.saturating_add(TAKEOVER_DELAY_MS))
    } else {
        send.send_at
    };
    let released = conn.execute(
        "UPDATE pending_actions
         SET not_before = CASE WHEN not_before = ?3 THEN ?2 ELSE not_before END,
             payload = CASE WHEN ?4 THEN json_set(json_remove(payload, '$.takenBack'),
                                                  '$.checkFirst', json('true'))
                            ELSE json_remove(payload, '$.takenBack') END
         WHERE id = ?1 AND state = 'pending' AND json_extract(payload, '$.takenBack') = 1",
        params![action, at, HELD, elsewhere],
    )? > 0;
    synced_sends::set_action(conn, &send.sync_id, None)?;
    Ok(released)
}

/// The other devices did not hear that this device took these sends back:
/// they wait for the group again. One the others heard of stays this
/// device's, as does one already forgotten or ended here.
pub(crate) fn give_back(conn: &Connection, taken: &[TakenBack], now: i64) -> Result<()> {
    for send in taken {
        if synced_sends::get(conn, &send.sync_id)?.is_none_or(|record| record.state != CANCELLED)
            || heard(conn, &send.sync_id)?
        {
            continue;
        }
        synced_sends::set_state(conn, &send.sync_id, SCHEDULED, None, now)?;
        if let Some(action) = send.action_id {
            conn.execute(
                "UPDATE pending_actions SET payload = json_remove(payload, '$.takenBack')
                 WHERE id = ?1",
                params![action],
            )?;
            synced_sends::set_action(conn, &send.sync_id, Some(action))?;
        }
    }
    Ok(())
}

/// Move a waiting send from `from` to `to`: held, or due at its time.
fn move_held(conn: &Connection, action: i64, from: i64, to: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET not_before = ?3
         WHERE id = ?1 AND state = 'pending' AND not_before = ?2",
        params![action, from, to],
    )?;
    Ok(())
}

/// Whether a device other than the one that scheduled the send holds a
/// claim on it that still holds: that device may be sending it.
fn claimed_elsewhere(send: &SyncedSend, now: i64) -> bool {
    send.claimed_by
        .as_deref()
        .is_some_and(|device| device != send.origin)
        && send.claim_until.is_some_and(|until| until > now)
}

/// Whether a device other than `me` may still send a shared send: it said
/// it may be sending it, or holds a claim on it that ends after `after`.
fn others_may_send(send: &SyncedSend, me: &str, after: i64) -> bool {
    send.sending.as_deref().is_some_and(|device| device != me)
        || (send
            .claimed_by
            .as_deref()
            .is_some_and(|device| device != me)
            && send.claim_until.is_some_and(|until| until > after))
}

/// Whether the other devices can send it without this one: from the mail
/// server's copy of its draft, or the message its record carries.
fn group_can_send(conn: &Connection, send: &SyncedSend) -> Result<bool> {
    if send
        .draft_ref
        .as_deref()
        .is_none_or(|version| version == LOCAL_ONLY)
    {
        return Ok(false);
    }
    Ok(match protocol(conn, send.account_id)?.as_deref() {
        Some(protocol) if carries_message(protocol) => {
            synced_sends::mime(conn, &send.sync_id)?.is_some()
                || synced_sends::file(conn, &send.sync_id)?.0.is_some()
        }
        Some(_) => true,
        None => false,
    })
}

/// Stop sharing sends: this device no longer syncs. A send of another
/// device's draft is dropped. A send of this device's own draft goes out
/// from here at its time, unless another device sends it (see
/// [`Departure`]); then it stays a draft here.
///
/// Another device may have removed the account of such a send, so whether any
/// is left to send it is unknown: the user hears that it may have gone out.
pub(crate) fn detach(conn: &Connection, departure: Departure, now: i64) -> Result<Detached> {
    let mut detached = Detached::default();
    for send in synced_sends::all(conn)? {
        if let Some(action) = send.action_id {
            let taken = taken_back(conn, action)?;
            let waiting = if taken && (departure != Departure::Kept || heard(conn, &send.sync_id)?)
            {
                // Taken back as this device left, and the others heard so.
                release_taken_back(conn, &send, action)?;
                true
            } else if send.state == SCHEDULED || taken {
                let elsewhere = sends_as_is(conn, action)?
                    || match departure {
                        Departure::Alone => false,
                        // Left to the group as this device took the rest back.
                        Departure::TakenBack => {
                            others_may_send(&send, &send.origin, now - TAKEOVER_DELAY_MS)
                        }
                        Departure::Kept => {
                            claimed_elsewhere(&send, now) || group_can_send(conn, &send)?
                        }
                    };
                if elsewhere
                    && departure == Departure::Kept
                    && !sends_as_is(conn, action)?
                    && !syncs(conn, send.account_id)?
                    && action_state(conn, action)?.is_some_and(|(state, _)| state == "pending")
                {
                    fail(conn, action, Some(MAYBE_SENT), now)?;
                    detached.maybe_sent.push(action);
                } else if elsewhere {
                    repo::actions::try_cancel(conn, action)?;
                } else {
                    move_held(conn, action, HELD, send.send_at)?;
                }
                true
            } else {
                false
            };
            if waiting && let Some(thread) = thread_of_action(conn, action)? {
                detached.threads.push(thread);
            }
        }
        synced_sends::delete(conn, &send.sync_id)?;
    }
    // Files in the group's storage are no longer this device's to remove.
    synced_sends::clear_files_gone(conn)?;
    Ok(detached)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    const AT: i64 = 10_000_000;

    /// Claims in a group of more than one device.
    fn drive(conn: &Connection, me: &str, now: i64, reach: Reach) -> Result<Driven> {
        super::drive(conn, me, now, reach, true)
    }
    const ORIGIN: &str = "aa";
    const HELPER: &str = "bb";

    /// A JMAP account and its draft, uploaded as Email `version`.
    fn setup(version: &str) -> Connection {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap', sync_id = '0123456789abcdef0123456789abcdef';
             INSERT INTO sender_identities (account_id, email, is_primary, is_provider_default,
                                            verification_status)
               VALUES (1, 'me@test.dev', 1, 1, 'accepted');
             INSERT INTO threads (id, account_id, subject_norm, last_message_at) VALUES (5, 1, 'plans', 1);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (id, thread_id, account_id, folder_id, message_id, subject,
                                   from_addr, date, is_read, is_draft, jmap_id)
             VALUES (9, 5, 1, 1, 'plans@example.com', 'Plans', 'me@test.dev', 1, 1, 1, ?1)",
            params![version],
        )
        .unwrap();
        conn
    }

    /// The device that scheduled the draft: its held send and shared send.
    fn scheduled_here(conn: &Connection) -> (String, i64) {
        let action = repo::actions::enqueue(
            conn,
            1,
            "send",
            Some(9),
            Some(5),
            &json!({"draftId": 9, "scheduled": true, "sendAt": AT}),
            Some(HELD),
        )
        .unwrap();
        let sync_id =
            synced_sends::create(conn, 1, "plans@example.com", AT, ORIGIN, action, 0).unwrap();
        (sync_id, action)
    }

    /// Another device's shared send of the draft, as its record arrives.
    fn scheduled_elsewhere(conn: &Connection, draft: Option<&str>) -> String {
        let sync_id = "fedcba9876543210fedcba9876543210".to_owned();
        put(conn, &sync_id, &shared(draft, None), 0).unwrap();
        sync_id
    }

    fn shared<'a>(draft: Option<&'a str>, claim: Option<(&'static str, i64)>) -> Shared<'a> {
        Shared {
            account_id: 1,
            message_id: "plans@example.com",
            send_at: AT,
            origin: ORIGIN,
            draft_ref: draft,
            state: SCHEDULED,
            error: None,
            claimed_by: claim.map(|(device, _)| device),
            claim_until: claim.map(|(_, until)| until),
            sending: None,
        }
    }

    /// The server took the record with `claim`, and with this device's word
    /// on who is sending it, as an upload of this device's change does.
    fn server_has(conn: &Connection, sync_id: &str, claim: Option<(&str, i64)>) {
        let sending = synced_sends::get(conn, sync_id).unwrap().unwrap().sending;
        server_has_turn(conn, sync_id, claim, sending.as_deref());
    }

    /// The server took the record with `claim` and `sending`.
    fn server_has_turn(
        conn: &Connection,
        sync_id: &str,
        claim: Option<(&str, i64)>,
        sending: Option<&str>,
    ) {
        let send = synced_sends::get(conn, sync_id).unwrap().unwrap();
        let mut body = body(
            &send,
            "0123456789abcdef0123456789abcdef",
            Carried::default(),
        );
        body["claim"] = match claim {
            Some((device, until)) => json!({"device": device, "until": until}),
            None => Value::Null,
        };
        body["sending"] = json!(sending);
        mirror(conn, sync_id, &body);
        // This device takes the server's version.
        let shared = Shared {
            send_at: send.send_at,
            claimed_by: claim.map(|(device, _)| device),
            claim_until: claim.map(|(_, until)| until),
            sending,
            ..shared(send.draft_ref.as_deref(), None)
        };
        synced_sends::put_shared(conn, sync_id, &shared, 0).unwrap();
    }

    /// The server holds `body` as the record.
    fn mirror(conn: &Connection, sync_id: &str, body: &Value) {
        let id = super::super::collections::sync_id_bytes(sync_id).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO device_sync_mirror
               (record_id, seq, stamp_ms, stamp_counter, stamp_device, collection, schema, body)
             VALUES (?1, 1, 1, 0, ?2, 'scheduled', 1, ?3)",
            params![&id[..], &[0u8; 16][..], body.to_string()],
        )
        .unwrap();
    }

    /// The server took this device's version of the record, as it is here.
    fn server_took(conn: &Connection, sync_id: &str) {
        let send = synced_sends::get(conn, sync_id).unwrap().unwrap();
        let body = body(
            &send,
            "0123456789abcdef0123456789abcdef",
            Carried::default(),
        );
        mirror(conn, sync_id, &body);
    }

    fn not_before(conn: &Connection, action: i64) -> i64 {
        conn.query_row(
            "SELECT not_before FROM pending_actions WHERE id = ?1",
            params![action],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn payload_of(conn: &Connection, action: i64) -> Value {
        let payload: String = conn
            .query_row(
                "SELECT payload FROM pending_actions WHERE id = ?1",
                params![action],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&payload).unwrap()
    }

    fn action_state(conn: &Connection, action: i64) -> String {
        conn.query_row(
            "SELECT state FROM pending_actions WHERE id = ?1",
            params![action],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn graph_permission_holds_survive_new_device_claims_and_retiming() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        let until = crate::models::now_ms() + 180_000;
        synced_sends::set_may_send_until(&conn, &sync_id, Some(until)).unwrap();
        assert!(repo::actions::try_claim(&conn, action).unwrap());
        repo::graph_sends::wait(&conn, action, crate::SendPermission::Send).unwrap();
        assert!(!release(&conn, action, AT).unwrap());
        assert!(!send_at(&conn, action, AT + 1).unwrap());
        assert!(!repo::actions::try_claim(&conn, action).unwrap());
        repo::graph_sends::release(&conn, 1, crate::SendPermission::Send).unwrap();
        // Consent doesn't extend the device lease.
        synced_sends::set_may_send_until(&conn, &sync_id, Some(0)).unwrap();
        assert!(!repo::actions::try_claim(&conn, action).unwrap());
        assert!(release(&conn, action, AT).unwrap());
        synced_sends::set_may_send_until(&conn, &sync_id, Some(until)).unwrap();
        assert!(repo::actions::try_claim(&conn, action).unwrap());
    }

    #[test]
    fn the_device_that_scheduled_it_claims_it_and_sends_once_the_server_took_the_claim() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);

        // Well before the time: it shares the uploaded version, and waits.
        let driven = drive(&conn, ORIGIN, AT - 10 * 60_000, Reach::Usable).unwrap();
        assert!(driven.upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.draft_ref.as_deref(), Some("E1"));
        assert_eq!(send.claimed_by, None);

        // Shortly before: it claims.
        let now = AT - ORIGIN_LEAD_MS;
        assert!(drive(&conn, ORIGIN, now, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.claimed_by.as_deref(), Some(ORIGIN));
        assert_eq!(send.claim_until, Some(AT + CLAIM_MS));
        assert_eq!(
            not_before(&conn, action),
            HELD,
            "it holds the send until the server answers"
        );

        // The server took it. Near the time it says it is sending, and its
        // send waits for the server to take that too.
        server_has(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)));
        let driven = drive(&conn, ORIGIN, now + 1_000, Reach::Usable).unwrap();
        assert!(driven.nudge.is_empty());
        assert_eq!(not_before(&conn, action), HELD);
        let near = AT - FENCE_LEAD_MS;
        assert!(drive(&conn, ORIGIN, near, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.sending.as_deref(), Some(ORIGIN));
        assert_eq!(not_before(&conn, action), HELD);

        // Once it did, the send goes out at its time.
        server_has(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)));
        let driven = drive(&conn, ORIGIN, near + 1_000, Reach::Usable).unwrap();
        assert_eq!(driven.nudge, vec![1]);
        assert_eq!(not_before(&conn, action), AT);
        assert_eq!(
            synced_sends::get(&conn, &sync_id)
                .unwrap()
                .unwrap()
                .may_send_until,
            Some(AT + CLAIM_MS)
        );

        // Once sent, every device learns it.
        repo::actions::set_state(&conn, action, "done", None).unwrap();
        assert!(
            drive(&conn, ORIGIN, AT + 5_000, Reach::Usable)
                .unwrap()
                .upload
        );
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!((send.state.as_str(), send.action_id), (SENT, None));
    }

    #[test]
    fn the_device_holding_the_claim_follows_the_send_when_it_moves() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        let now = AT - FENCE_LEAD_MS;
        drive(&conn, ORIGIN, now, Reach::Usable).unwrap();
        server_has(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)));
        drive(&conn, ORIGIN, now, Reach::Usable).unwrap();
        server_has(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)));
        drive(&conn, ORIGIN, now, Reach::Usable).unwrap();
        assert_eq!(not_before(&conn, action), AT);

        // "Send now", from any device: it sends now, under the same claim.
        synced_sends::reschedule(&conn, &sync_id, now + 5, now + 5).unwrap();
        server_has(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)));
        assert_eq!(
            drive(&conn, ORIGIN, now + 10, Reach::Usable).unwrap().nudge,
            vec![1]
        );
        assert_eq!(not_before(&conn, action), now + 5);

        // Moved to tomorrow, past the claim: it gives the claim up.
        let tomorrow = AT + 86_400_000;
        synced_sends::reschedule(&conn, &sync_id, tomorrow, now + 20).unwrap();
        server_has(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)));
        assert!(
            drive(&conn, ORIGIN, now + 30, Reach::Usable)
                .unwrap()
                .upload
        );
        assert_eq!(not_before(&conn, action), HELD);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!((send.claimed_by, send.may_send_until), (None, None));
        assert_eq!(send.sending, None, "nothing went out");
    }

    #[test]
    fn a_device_holds_its_send_while_another_devices_claim_holds() {
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));

        // It holds a send of the server's draft, ready to step in.
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        let action = send.action_id.expect("a held send");
        assert_eq!(not_before(&conn, action), HELD);
        let payload: String = conn
            .query_row(
                "SELECT payload FROM pending_actions WHERE id = ?1",
                params![action],
                |row| row.get(0),
            )
            .unwrap();
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["asIs"], json!(true));
        assert_eq!(payload["jmapPreparedEmailId"], json!("E1"));

        // The device that scheduled it claimed it first.
        server_has(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)));
        let driven = drive(&conn, HELPER, AT, Reach::Usable).unwrap();
        assert!(!driven.upload, "no claim of its own");
        assert_eq!(not_before(&conn, action), HELD);
        // Even made due, the send waits: this device may not send it.
        conn.execute(
            "UPDATE pending_actions SET not_before = 0 WHERE id = ?1",
            params![action],
        )
        .unwrap();
        assert!(!repo::actions::try_claim(&conn, action).unwrap());
        assert_eq!(not_before(&conn, action), HELD);

        // That claim ran out, and that device never said it was sending:
        // this device steps in at once, sending without a check.
        let later = AT + CLAIM_MS + 1;
        assert!(drive(&conn, HELPER, later, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.claimed_by.as_deref(), Some(HELPER));
        assert_eq!(send.claim_until, Some(later + CLAIM_MS));
        assert_eq!(send.sending.as_deref(), Some(HELPER));
        assert_eq!(payload_of(&conn, action).get("checkFirst"), None);
    }

    #[test]
    fn no_device_sends_over_one_that_may_have_sent_it() {
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();

        // The device that scheduled it said it was sending, then went quiet.
        server_has_turn(&conn, &sync_id, Some((ORIGIN, AT + CLAIM_MS)), Some(ORIGIN));
        // Its claim ran out, but its submission may still end: no takeover.
        for now in [AT + CLAIM_MS + 1, AT + CLAIM_MS + TAKEOVER_DELAY_MS - 1] {
            assert!(!drive(&conn, HELPER, now, Reach::Usable).unwrap().upload);
            assert_eq!(not_before(&conn, action), HELD);
        }

        // Once it can't, this device takes over, and checks first.
        let later = AT + CLAIM_MS + TAKEOVER_DELAY_MS;
        assert!(drive(&conn, HELPER, later, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.claimed_by.as_deref(), Some(HELPER));
        assert_eq!(send.sending.as_deref(), Some(HELPER));
        assert_eq!(payload_of(&conn, action)["checkFirst"], json!(true));
        server_has(&conn, &sync_id, Some((HELPER, later + CLAIM_MS)));
        drive(&conn, HELPER, later + 1, Reach::Usable).unwrap();
        assert_eq!(not_before(&conn, action), AT);

        // Claimed by this device while the other one's word stood, it checks
        // first too.
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();
        server_has_turn(&conn, &sync_id, Some((HELPER, AT + CLAIM_MS)), Some(ORIGIN));
        assert!(drive(&conn, HELPER, AT, Reach::Usable).unwrap().upload);
        assert_eq!(payload_of(&conn, action)["checkFirst"], json!(true));
        assert_eq!(not_before(&conn, action), HELD);
    }

    /// Another device's send, claimed and released here.
    fn sending_for_the_origin(conn: &Connection) -> (String, i64) {
        let sync_id = scheduled_elsewhere(conn, Some("E1"));
        drive(conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        server_has(conn, &sync_id, None);
        assert!(drive(conn, HELPER, AT, Reach::Usable).unwrap().upload);
        server_has(conn, &sync_id, Some((HELPER, AT + CLAIM_MS)));
        drive(conn, HELPER, AT + 1, Reach::Usable).unwrap();
        let send = synced_sends::get(conn, &sync_id).unwrap().unwrap();
        (sync_id, send.action_id.unwrap())
    }

    #[test]
    fn a_send_going_out_here_finishes_whatever_another_device_says() {
        let conn = setup("E1");
        let (sync_id, action) = sending_for_the_origin(&conn);
        conn.execute(
            "UPDATE pending_actions SET state = 'inflight' WHERE id = ?1",
            params![action],
        )
        .unwrap();
        // Cancelled on the device that scheduled it, meanwhile.
        let cancelled = Shared {
            state: CANCELLED,
            ..shared(Some("E1"), Some((HELPER, AT + CLAIM_MS)))
        };
        put(&conn, &sync_id, &cancelled, AT + 2).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.action_id, Some(action), "still this device's send");

        // It went out: every device hears so.
        conn.execute(
            "UPDATE pending_actions SET state = 'done' WHERE id = ?1",
            params![action],
        )
        .unwrap();
        assert!(drive(&conn, HELPER, AT + 3, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.state, SENT);
    }

    #[test]
    fn a_device_that_cannot_send_another_devices_send_leaves_it_to_the_others() {
        let conn = setup("E1");
        let (sync_id, action) = sending_for_the_origin(&conn);
        conn.execute(
            "UPDATE pending_actions SET state = 'failed',
                    last_error = 'not an authorized sender identity'
             WHERE id = ?1",
            params![action],
        )
        .unwrap();
        assert!(drive(&conn, HELPER, AT + 2, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.state, SCHEDULED, "still the other devices' to send");
        assert_eq!(send.claimed_by, None);
        assert_eq!(send.sending, None, "nothing went out");
        assert!(send.failed_here.is_some());
        assert_eq!(action_state(&conn, action), "cancelled");

        // Free to claim again, this device leaves it alone.
        server_has(&conn, &sync_id, None);
        drive(&conn, HELPER, AT + 3, Reach::Usable).unwrap();
        let later = AT + 3 * CLAIM_MS;
        assert!(!drive(&conn, HELPER, later, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.claimed_by, None);
        assert_eq!(not_before(&conn, send.action_id.unwrap()), HELD);
    }

    #[test]
    fn a_claim_that_gets_nowhere_runs_out_for_another_device() {
        let conn = setup("E1");
        let (sync_id, action) = sending_for_the_origin(&conn);
        // Every try fails, for a reason of this device's.
        conn.execute(
            "UPDATE pending_actions SET attempts = 3, last_error = 'connection refused'
             WHERE id = ?1",
            params![action],
        )
        .unwrap();
        let near_end = AT + CLAIM_MS - 1_000;
        assert!(
            drive(&conn, HELPER, near_end, Reach::Usable)
                .unwrap()
                .upload
        );
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.claim_until, Some(AT + CLAIM_MS), "not renewed");
        // It stops sending: none of its tries went out, so the next device
        // needs no check.
        assert_eq!(send.sending, None);
        assert_eq!(not_before(&conn, action), HELD);
        server_has(&conn, &sync_id, Some((HELPER, AT + CLAIM_MS)));

        // Run out, it gives the others a claim's time first.
        let lapsed = AT + CLAIM_MS + 1;
        assert!(!drive(&conn, HELPER, lapsed, Reach::Usable).unwrap().upload);
        assert_eq!(not_before(&conn, action), HELD);
        let turn = AT + 2 * CLAIM_MS + 1;
        assert!(drive(&conn, HELPER, turn, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.claimed_by.as_deref(), Some(HELPER));
    }

    #[test]
    fn a_device_claims_only_what_it_can_send_itself() {
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        server_has(&conn, &sync_id, None);

        // The draft is from an address added by hand on another device.
        conn.execute(
            "UPDATE messages SET from_addr = 'alias@test.dev' WHERE id = 9",
            [],
        )
        .unwrap();
        assert!(!drive(&conn, HELPER, AT, Reach::Usable).unwrap().upload);
        conn.execute(
            "UPDATE messages SET from_addr = 'me@test.dev' WHERE id = 9",
            [],
        )
        .unwrap();
        assert!(drive(&conn, HELPER, AT, Reach::Usable).unwrap().upload);
    }

    #[test]
    fn signed_out_the_device_that_scheduled_it_leaves_it_to_the_others() {
        let conn = setup("E1");
        let (sync_id, _) = scheduled_here(&conn);
        drive(&conn, ORIGIN, AT - 10 * 60_000, Reach::Usable).unwrap();
        server_has(&conn, &sync_id, None);
        conn.execute("UPDATE accounts SET sync_state = 'needs_reauth'", [])
            .unwrap();
        assert!(!drive(&conn, ORIGIN, AT, Reach::Usable).unwrap().upload);
        // Signed in again, it sends it.
        conn.execute("UPDATE accounts SET sync_state = 'idle'", [])
            .unwrap();
        assert!(drive(&conn, ORIGIN, AT, Reach::Usable).unwrap().upload);
    }

    #[test]
    fn other_devices_send_only_the_version_that_was_uploaded() {
        let conn = setup("E1");
        // Not uploaded yet.
        let sync_id = scheduled_elsewhere(&conn, None);
        drive(&conn, HELPER, AT, Reach::Usable).unwrap();
        assert_eq!(
            synced_sends::get(&conn, &sync_id)
                .unwrap()
                .unwrap()
                .action_id,
            None
        );

        // Another version than this device has.
        put(&conn, &sync_id, &shared(Some("E2"), None), 1).unwrap();
        drive(&conn, HELPER, AT, Reach::Usable).unwrap();
        assert_eq!(
            synced_sends::get(&conn, &sync_id)
                .unwrap()
                .unwrap()
                .action_id,
            None
        );

        // That version arrives here.
        conn.execute("UPDATE messages SET jmap_id = 'E2' WHERE id = 9", [])
            .unwrap();
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();

        // And it changes again: this device drops its send of the old one.
        put(&conn, &sync_id, &shared(Some("E3"), None), 2).unwrap();
        assert_eq!(action_state(&conn, action), "cancelled");
        assert_eq!(
            synced_sends::get(&conn, &sync_id)
                .unwrap()
                .unwrap()
                .action_id,
            None
        );
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(
            send.state, SCHEDULED,
            "a dropped old version is no cancellation"
        );
        assert_eq!(send.action_id, None);
    }

    fn waiting_saves(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM pending_actions
             WHERE kind = 'save_draft' AND state = 'pending'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// The draft and its newest save, which came to `state`, as this device
    /// scheduled it.
    /// With `anew` that one made the draft anew, which was gone.
    fn scheduled_with_a_save(state: &str) -> (Connection, String, i64) {
        let conn = setup("E1");
        conn.execute("UPDATE messages SET body_state = 'cached'", [])
            .unwrap();
        let save = repo::actions::queue_save(&conn, 1, 9, Some(5), None).unwrap();
        let made_anew = state == "anew";
        let state = if made_anew { "done" } else { state };
        repo::actions::set_state(&conn, save, state, None).unwrap();
        let (sync_id, action) = scheduled_here(&conn);
        if made_anew {
            assert!(repo::actions::note_made_anew(&conn, 9).unwrap());
        }
        (conn, sync_id, action)
    }

    /// The send ended with the question, and the draft is one of its own that
    /// is saved.
    fn asks_and_keeps_the_draft(conn: &Connection, action: i64, state: &str) {
        assert_eq!(action_state(conn, action), "failed", "{state}");
        assert_eq!(payload_of(conn, action)["uncertain"], json!(true));
        let draft: (String, bool) = conn
            .query_row(
                "SELECT message_id, is_draft FROM messages WHERE id = 9",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_ne!(draft.0, "plans@example.com", "{state}");
        assert!(draft.1, "{state}");
        assert_eq!(waiting_saves(conn), 1, "{state}");
    }

    /// The message went out from elsewhere, as Sent or another device tells.
    /// The server never got the text here, so that one is an older text.
    #[test]
    fn a_newer_text_does_not_count_as_the_message_that_went_out() {
        for state in ["pending", "inflight", "cancelled", "failed", "anew"] {
            let (conn, sync_id, action) = scheduled_with_a_save(state);
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, date, is_read, is_draft)
                 VALUES (5, 1, 1, 'plans@example.com', 'Plans', 'me@test.dev', 2, 1, 0)",
                [],
            )
            .unwrap();
            let driven = drive(&conn, ORIGIN, AT - 1, Reach::Usable).unwrap();
            assert_eq!(driven.maybe_sent, [action], "{state}");
            assert!(driven.upload, "{state}");
            asks_and_keeps_the_draft(&conn, action, state);
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!(
                (send.state.as_str(), send.error.as_deref(), send.action_id),
                (FAILED, Some(MAYBE_SENT), None),
                "{state}"
            );

            // Another device sent it, or may have.
            for (ended, error) in [(SENT, None), (FAILED, Some(MAYBE_SENT))] {
                let (conn, sync_id, action) = scheduled_with_a_save(state);
                let theirs = Shared {
                    state: ended,
                    error,
                    ..shared(Some("E1"), None)
                };
                put(&conn, &sync_id, &theirs, 1).unwrap();
                asks_and_keeps_the_draft(&conn, action, state);
                let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
                assert_eq!((send.state.as_str(), send.action_id), (ended, None));
            }
        }
    }

    /// This device can't know, or learns only as the record goes, that the
    /// message went out. The server never got the text here, so that one may be
    /// an older text.
    #[test]
    fn a_newer_text_stays_when_the_record_of_its_send_goes() {
        let gone = "UPDATE device_sync_mirror SET schema = NULL, body = NULL";
        let sent = "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                          from_addr, date, is_read, is_draft)
                    VALUES (5, 1, 1, 'plans@example.com', 'Plans', 'me@test.dev', 2, 1, 0)";
        for state in ["pending", "inflight", "cancelled", "failed", "anew"] {
            for (last, syncs, rejoined) in [
                (None, false, false),
                (None, true, true),
                (Some((SENT, None)), false, false),
                (Some((SENT, None)), true, false),
                (Some((FAILED, Some(MAYBE_SENT))), true, false),
            ] {
                let (conn, sync_id, action) = scheduled_with_a_save(state);
                if !syncs {
                    stop_syncing(&conn);
                }
                let mut send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
                let record = last.map(|(state, error)| {
                    send.state = state.to_owned();
                    send.error = error.map(str::to_owned);
                    body(&send, "cc", Carried::default())
                });
                let last = record.as_ref().and_then(parse);
                assert_eq!(last.is_some(), record.is_some());
                let rejoined: &[i64] = if rejoined { &[1] } else { &[] };
                let removed = remove(&conn, &sync_id, last.as_ref(), rejoined, 1).unwrap();
                asks_and_keeps_the_draft(&conn, action, state);
                assert_eq!((removed.nudge, removed.maybe_sent), (Some(1), Some(action)));
            }

            // The group had it once, and it is late here, or in Sent.
            for (now, in_sent) in [(AT + CLOCKS_DIFFER_MS + 1, false), (1, true)] {
                let (conn, sync_id, action) = scheduled_with_a_save(state);
                server_took(&conn, &sync_id);
                conn.execute(gone, []).unwrap();
                if in_sent {
                    conn.execute(sent, []).unwrap();
                }
                stop_syncing(&conn);
                let driven = drive(&conn, ORIGIN, now, Reach::Usable).unwrap();
                asks_and_keeps_the_draft(&conn, action, state);
                assert_eq!((driven.nudge, driven.maybe_sent), (vec![1], vec![action]));
                assert!(!synced_sends::any(&conn).unwrap());
            }

            // This device was removed from the group.
            let (conn, sync_id, action) = scheduled_with_a_save(state);
            synced_sends::set_draft_ref(&conn, &sync_id, "E1", 0).unwrap();
            stop_syncing(&conn);
            let detached = detach(&conn, Departure::Kept, AT - 10 * 60_000).unwrap();
            asks_and_keeps_the_draft(&conn, action, state);
            assert_eq!(detached.maybe_sent, [action]);
        }
    }

    /// Its last word and its removal come at once: as when it came before.
    #[test]
    fn a_send_that_may_have_gone_out_says_so_when_its_record_goes_too() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        let mut send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        (send.state, send.error) = (FAILED.to_owned(), Some(MAYBE_SENT.to_owned()));
        let record = body(&send, "cc", Carried::default());
        let removed = remove(&conn, &sync_id, parse(&record).as_ref(), &[], 1).unwrap();
        assert_eq!((removed.nudge, removed.maybe_sent), (None, Some(action)));
        let told = repo::actions::untold_uncertain_sends(&conn).unwrap();
        assert_eq!(told.len(), 1);
    }

    /// The device that sends for another one found the message changed or
    /// thrown away. So no device sends it.
    #[test]
    fn a_message_thrown_away_elsewhere_goes_out_from_no_device() {
        let conn = setup("E1");
        let (sync_id, action) = sending_for_the_origin(&conn);
        repo::actions::set_state(&conn, action, "failed", Some(CHANGED_ELSEWHERE)).unwrap();
        assert!(drive(&conn, HELPER, AT + 2, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(
            (send.state.as_str(), send.error.as_deref()),
            (FAILED, Some(CHANGED_ELSEWHERE))
        );
        assert_eq!((send.sending, send.failed_here), (None, None));
    }

    /// The device that sends for another one learned that the server refuses
    /// everyone. The others would be told the same, so none sends it again.
    #[test]
    fn a_message_everyone_was_refused_on_fails_for_the_group() {
        let conn = setup("E1");
        let (sync_id, action) = sending_for_the_origin(&conn);
        repo::actions::note_refused_to_all(&conn, action).unwrap();
        let refused = "smtp error: 550 5.1.1 No such user";
        repo::actions::set_state(&conn, action, "failed", Some(refused)).unwrap();
        assert!(drive(&conn, HELPER, AT + 2, Reach::Usable).unwrap().upload);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(
            (send.state.as_str(), send.error.as_deref()),
            (FAILED, Some(refused))
        );
        assert_eq!((send.sending, send.failed_here), (None, None));
    }

    /// An earlier send stopped the save of the draft. Once another device
    /// cancels this one, the draft has to be saved, but not once its text is
    /// sent.
    #[test]
    fn a_draft_is_saved_when_another_device_cancels_its_send() {
        for (state, saves) in [(CANCELLED, 1), (SENT, 0)] {
            let saved = if state == SENT { "done" } else { "cancelled" };
            let (conn, sync_id, action) = scheduled_with_a_save(saved);
            let ended = Shared {
                state,
                ..shared(Some("E1"), None)
            };
            put(&conn, &sync_id, &ended, 1).unwrap();
            assert_eq!(action_state(&conn, action), "cancelled");
            assert_eq!(waiting_saves(&conn), saves, "{state}");
        }
    }

    /// Another app's version has the Message-ID of a draft that is one of its
    /// own now. The schedule ends as the send did, for every device, and that
    /// version doesn't go out in its place.
    #[test]
    fn a_draft_set_apart_ends_its_schedule() {
        let refused = "Gmail refused it";
        for (state, unsure, ends, error) in [
            ("failed", false, FAILED, Some(refused)),
            ("failed", true, FAILED, Some(MAYBE_SENT)),
            ("cancelled", false, CANCELLED, None),
        ] {
            let conn = setup("E1");
            conn.execute(
                "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail'",
                [],
            )
            .unwrap();
            let (sync_id, action) = scheduled_here(&conn);
            server_took(&conn, &sync_id);
            theirs_beside(&conn);
            repo::actions::set_state(&conn, action, state, Some(refused)).unwrap();
            if unsure {
                repo::actions::fail_uncertain(&conn, action, refused).unwrap();
            }
            assert!(repo::messages::set_apart_unless_sending(&conn, 9).unwrap());

            let driven = drive(&conn, ORIGIN, AT + 5, Reach::Usable).unwrap();
            assert!(driven.nudge.is_empty(), "{state}");
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!((send.state.as_str(), send.action_id), (ends, None));
            assert_eq!(send.error.as_deref(), error);
            assert_eq!(sends_of(&conn, 10), 0, "{state}");
        }
    }

    /// The user schedules the draft while its save looks at the server.
    #[test]
    fn a_draft_scheduled_meanwhile_is_not_set_apart() {
        let conn = setup("E1");
        conn.execute(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail'",
            [],
        )
        .unwrap();
        let (sync_id, action) = scheduled_here(&conn);
        server_took(&conn, &sync_id);
        theirs_beside(&conn);
        assert!(!repo::messages::set_apart_unless_sending(&conn, 9).unwrap());
        drive(&conn, ORIGIN, AT - 1, Reach::Usable).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(
            (send.state.as_str(), send.action_id),
            (SCHEDULED, Some(action))
        );
        assert_eq!(sends_of(&conn, 10), 0);
    }

    /// Another app's version of the draft, as message 10.
    fn theirs_beside(conn: &Connection) {
        conn.execute(
            "INSERT INTO messages (id, thread_id, account_id, folder_id, message_id, subject,
                                   from_addr, date, is_read, is_draft, gm_msgid, gmail_draft_id)
             VALUES (10, 5, 1, 1, 'plans@example.com', 'Theirs', 'me@test.dev', 2, 1, 1,
                     'M2', 'D')",
            [],
        )
        .unwrap();
    }

    fn sends_of(conn: &Connection, draft: i64) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM pending_actions WHERE kind = 'send' AND message_id = ?1",
            params![draft],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn a_send_finished_elsewhere_stops_here() {
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();

        // It failed on the device that tried: it shows failed here too.
        let failed = Shared {
            state: FAILED,
            error: Some("mailbox full"),
            ..shared(Some("E1"), None)
        };
        assert_eq!(put(&conn, &sync_id, &failed, 1).unwrap(), Some(5));
        assert_eq!(action_state(&conn, action), "failed");

        // Scheduled again: held again.
        put(&conn, &sync_id, &shared(Some("E1"), None), 2).unwrap();
        assert_eq!(action_state(&conn, action), "pending");
        assert_eq!(not_before(&conn, action), HELD);

        // Sent elsewhere: this device's send is cancelled.
        let sent = Shared {
            state: SENT,
            ..shared(Some("E1"), None)
        };
        put(&conn, &sync_id, &sent, 3).unwrap();
        assert_eq!(action_state(&conn, action), "cancelled");
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!((send.state.as_str(), send.action_id), (SENT, None));
    }

    #[test]
    fn a_cancelled_or_failed_send_here_is_reported() {
        for (state, expected) in [("cancelled", CANCELLED), ("failed", FAILED)] {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            repo::actions::set_state(&conn, action, state, Some("refused")).unwrap();
            assert!(drive(&conn, ORIGIN, AT, Reach::Usable).unwrap().upload);
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!(send.state, expected);
            assert_eq!(send.error.is_some(), expected == FAILED);
        }
    }

    #[test]
    fn a_send_that_may_have_gone_out_fails_on_every_device() {
        // Here, whether this device scheduled it or not: never left to the
        // others, who would send it again.
        for device in [ORIGIN, HELPER] {
            let conn = setup("E1");
            let (sync_id, action) = if device == ORIGIN {
                scheduled_here(&conn)
            } else {
                sending_for_the_origin(&conn)
            };
            repo::actions::fail_uncertain(&conn, action, "its reply was lost").unwrap();
            assert!(drive(&conn, device, AT + 1, Reach::Usable).unwrap().upload);
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!(
                (send.state.as_str(), send.error.as_deref()),
                (FAILED, Some(MAYBE_SENT))
            );
            assert_eq!(send.failed_here, None);
        }

        // Elsewhere: the send here shows it may have gone out too.
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();
        let failed = Shared {
            state: FAILED,
            error: Some(MAYBE_SENT),
            ..shared(Some("E1"), None)
        };
        put(&conn, &sync_id, &failed, 1).unwrap();
        assert_eq!(action_state(&conn, action), "failed");
        assert_eq!(payload_of(&conn, action)["uncertain"], json!(true));

        // Scheduled again there: what this send came to is open again, and a
        // plain failure now is no more than that.
        repo::actions::told_of_uncertain_send(&conn, action).unwrap();
        repo::actions::note_send_unanswered(&conn, action).unwrap();
        put(&conn, &sync_id, &shared(Some("E1"), None), 1).unwrap();
        assert_eq!(action_state(&conn, action), "pending");
        for key in ["uncertain", "uncertainTold", "unanswered"] {
            assert!(payload_of(&conn, action).get(key).is_none(), "{key}");
        }
        put(&conn, &sync_id, &failed, 1).unwrap();

        // Sent again by the user, who checked: no device holds it up.
        let failed = Shared {
            sending: Some(ORIGIN),
            ..failed
        };
        put(&conn, &sync_id, &failed, 2).unwrap();
        synced_sends::reschedule(&conn, &sync_id, AT + 5, 3).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!((send.state.as_str(), send.sending), (SCHEDULED, None));
        // A send still under way keeps who is sending it.
        synced_sends::set_sending(&conn, &sync_id, Some(ORIGIN), 4).unwrap();
        synced_sends::reschedule(&conn, &sync_id, AT + 10, 5).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.sending.as_deref(), Some(ORIGIN));
    }

    /// Another app sends the draft that the IMAP server has. A text that was
    /// changed here before it was scheduled still goes out, and one that wasn't
    /// is out already. The composer saves both first.
    #[tokio::test]
    async fn an_imap_draft_changed_here_is_not_taken_for_the_version_sent_elsewhere() {
        for changed in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let paths = crate::config::Paths::for_tests(temp.path());
            let core = crate::Core::start(paths).await.unwrap();
            let seeded = core.db.write(|conn| {
                testutil::seed_account(conn);
                conn.execute_batch(
                    "UPDATE accounts SET sync_id = '0123456789abcdef0123456789abcdef';
                     INSERT INTO sender_identities (account_id, email, is_primary,
                                                    is_provider_default, verification_status)
                       VALUES (1, 'me@test.dev', 1, 1, 'accepted');
                     INSERT INTO folders (id, account_id, path, role)
                       VALUES (3, 1, 'Drafts', 'drafts');
                     INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                       VALUES (5, 1, 'plans', 1);
                     INSERT INTO messages (id, thread_id, account_id, folder_id, message_id,
                                           subject, from_addr, to_json, date, is_read, is_draft,
                                           uid, size, body_state)
                       VALUES (9, 5, 1, 3, 'plans@example.com', 'Plans', 'me@test.dev',
                               '[{\"email\":\"ann@test.dev\"}]', 1, 1, 1, 3, 100, 'cached');
                     INSERT INTO message_bodies (message_id, text_body) VALUES (9, 'Lunch?');",
                )?;
                Ok(())
            });
            seeded.await.unwrap();
            let mut draft = core.get_draft(9).await.unwrap();
            if changed {
                draft.body_text = "Lunch on Friday?".into();
            }
            assert_eq!(core.save_draft(draft).await.unwrap(), 9);

            let scheduled = core.db.write(move |conn| {
                let draft = repo::messages::get_row(conn, 9)?.unwrap();
                let policy = crate::mail_security::MailSecurity::default();
                let action = crate::schedule_shared_send(
                    conn, &draft, &policy, AT, ORIGIN, false, !changed,
                )?;
                // By this the server's draft is found once this one went out.
                let theirs = repo::sent_drafts::imap_version_id(conn, action)?;
                assert_eq!(theirs.as_deref(), Some("plans@example.com"));
                conn.execute(
                    "INSERT INTO messages (id, thread_id, account_id, folder_id, message_id,
                                           subject, from_addr, date, uid)
                     VALUES (10, 5, 1, 1, 'plans@example.com', 'Plans', 'me@test.dev', 1, 7)",
                    [],
                )?;
                let sync_id = synced_sends::by_action(conn, action)?.unwrap().sync_id;
                drive(conn, ORIGIN, AT - 10 * 60_000, Reach::Usable)?;
                let send = synced_sends::get(conn, &sync_id)?.unwrap();
                Ok((send.state, action_state(conn, action)))
            });
            let ends = if changed {
                (SCHEDULED, "pending")
            } else {
                (SENT, "cancelled")
            };
            let (state, action) = scheduled.await.unwrap();
            assert_eq!((state.as_str(), action.as_str()), ends);
        }
    }

    /// The first version of a draft may have gone out, and its copy is in
    /// Sent. Scheduled again, a draft that was changed goes out, and one that
    /// wasn't is out already.
    #[test]
    fn a_draft_changed_after_it_may_have_gone_out_is_scheduled_as_a_new_message() {
        for changed in [false, true] {
            let conn = setup("E1");
            conn.execute("UPDATE accounts SET mail_protocol = 'imap'", [])
                .unwrap();
            let (first, action) = scheduled_here(&conn);
            repo::sent_drafts::note_started(&conn, action).unwrap();
            repo::actions::fail_uncertain(&conn, action, "its reply was lost").unwrap();
            drive(&conn, ORIGIN, AT + 1, Reach::Usable).unwrap();
            conn.execute(
                "INSERT INTO messages (id, thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, date, uid)
                 VALUES (10, 5, 1, 1, 'plans@example.com', 'Plans', 'me@test.dev', 1, 7)",
                [],
            )
            .unwrap();
            if changed {
                conn.execute("UPDATE messages SET subject = 'New' WHERE id = 9", [])
                    .unwrap();
            }
            repo::sent_drafts::renew_if_changed(&conn, 9).unwrap();
            let draft = repo::messages::get_row(&conn, 9).unwrap().unwrap();
            let policy = crate::mail_security::MailSecurity::default();
            let later = AT + 24 * 60 * 60_000;
            let again =
                crate::schedule_shared_send(&conn, &draft, &policy, later, ORIGIN, false, false)
                    .unwrap();
            assert_eq!(again, action);
            drive(&conn, ORIGIN, AT + 2, Reach::Usable).unwrap();
            let sends = synced_sends::all(&conn).unwrap();
            let before = sends.iter().find(|send| send.sync_id == first).unwrap();
            if changed {
                assert_eq!(before.state, CANCELLED);
                let new = sends.iter().find(|send| send.sync_id != first).unwrap();
                assert_eq!((new.state.as_str(), new.send_at), (SCHEDULED, later));
                assert_ne!(new.message_id, "plans@example.com");
                assert_eq!(action_state(&conn, action), "pending");
            } else {
                assert_eq!((before.state.as_str(), sends.len()), (SENT, 1));
                assert_eq!(action_state(&conn, action), "cancelled");
            }
        }
    }

    #[test]
    fn a_send_stopped_here_while_another_device_may_send_it_stays_linked() {
        // Nobody else holds it, and the others hear of the cancel.
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        repo::actions::try_cancel(&conn, action).unwrap();
        let stopped = stop(&conn, action, Some(ORIGIN), Reach::Usable, true, AT - 1).unwrap();
        assert_eq!(stopped, Some(false));
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!((send.state.as_str(), send.action_id), (CANCELLED, None));

        // Another device holds the claim on it, or said it may be sending
        // it; this device can't reach the others; or the group waits for a
        // payment while the device that scheduled it sends it on its own.
        let cases = [
            (Some((HELPER, AT + CLAIM_MS)), None, Reach::Usable, ORIGIN),
            (None, Some(HELPER), Reach::Usable, ORIGIN),
            (None, None, Reach::Unreachable, ORIGIN),
            (None, None, Reach::PaymentRequired, HELPER),
        ];
        for (claim, sending, reach, me) in cases {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            server_has_turn(&conn, &sync_id, claim, sending);
            repo::actions::try_cancel(&conn, action).unwrap();
            let stopped = stop(&conn, action, Some(me), reach, true, AT - 1).unwrap();
            assert_eq!(stopped, Some(true), "{claim:?} {sending:?} {reach:?}");
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!(
                (send.state.as_str(), send.action_id),
                (CANCELLED, Some(action))
            );
            // It stays linked while that device's result may come, as its
            // cancel comes back merged with another device's change too...
            drive(&conn, ORIGIN, AT, Reach::Usable).unwrap();
            let merged = Shared {
                state: CANCELLED,
                sending: Some(HELPER),
                ..shared(None, Some((HELPER, AT + CLAIM_MS)))
            };
            put(&conn, &sync_id, &merged, AT).unwrap();
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!(send.action_id, Some(action));
            // ...and it went out: the draft's conversation here hears so.
            let sent = Shared {
                state: SENT,
                ..shared(None, None)
            };
            assert_eq!(put(&conn, &sync_id, &sent, AT + 1).unwrap(), Some(5));
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!((send.state.as_str(), send.action_id), (SENT, None));
        }

        // Waiting for the payment, the device that scheduled it stops it:
        // no other device can claim it meanwhile.
        let conn = setup("E1");
        let (_, action) = scheduled_here(&conn);
        repo::actions::try_cancel(&conn, action).unwrap();
        let stopped = stop(
            &conn,
            action,
            Some(ORIGIN),
            Reach::PaymentRequired,
            true,
            AT - 1,
        )
        .unwrap();
        assert_eq!(stopped, Some(false));
    }

    #[test]
    fn a_draft_deleted_where_it_was_scheduled_cancels_it_everywhere() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        conn.execute("DELETE FROM pending_actions WHERE id = ?1", params![action])
            .unwrap();
        conn.execute("DELETE FROM messages WHERE id = 9", [])
            .unwrap();
        drive(&conn, ORIGIN, AT, Reach::Usable).unwrap();
        assert_eq!(
            synced_sends::get(&conn, &sync_id).unwrap().unwrap().state,
            CANCELLED
        );
    }

    #[test]
    fn a_send_nothing_here_can_send_is_forgotten_a_month_later() {
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, None);
        drive(&conn, HELPER, AT + KEEP_STUCK_MS - 1, Reach::Usable).unwrap();
        assert!(synced_sends::get(&conn, &sync_id).unwrap().is_some());
        assert!(
            drive(&conn, HELPER, AT + KEEP_STUCK_MS + 1, Reach::Usable)
                .unwrap()
                .upload
        );
        assert!(synced_sends::get(&conn, &sync_id).unwrap().is_none());
    }

    #[test]
    fn a_send_forgotten_here_stays_for_the_group_if_its_record_cant_be_read() {
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, None);
        let id = super::super::collections::sync_id_bytes(&sync_id).unwrap();
        store::set_local_hash(&conn, &id, Some(store::UNREADABLE)).unwrap();
        drive(&conn, HELPER, AT + KEEP_STUCK_MS + 1, Reach::Usable).unwrap();
        assert!(synced_sends::get(&conn, &sync_id).unwrap().is_none());
        // Without a hash it doesn't count as deleted.
        let hashes = store::load_local_hashes(&conn).unwrap();
        assert_eq!(hashes.get(&id), None);
    }

    #[test]
    fn a_gmail_draft_counts_once_gmail_named_it() {
        let conn = setup("E1");
        conn.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail', auth_kind = 'oauth2';
             UPDATE messages SET gm_msgid = 'G1' WHERE id = 9;",
        )
        .unwrap();
        let sync_id = scheduled_elsewhere(&conn, Some("G1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        assert_eq!(
            synced_sends::get(&conn, &sync_id)
                .unwrap()
                .unwrap()
                .action_id,
            None
        );
        conn.execute(
            "UPDATE messages SET gmail_draft_id = 'r-1' WHERE id = 9",
            [],
        )
        .unwrap();
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();
        let payload: String = conn
            .query_row(
                "SELECT payload FROM pending_actions WHERE id = ?1",
                params![action],
                |row| row.get(0),
            )
            .unwrap();
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["asIs"], json!(true));
        assert!(payload.get("jmapPreparedEmailId").is_none());
    }

    #[test]
    fn a_copy_in_sent_means_it_went_out() {
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                   from_addr, date, is_read, is_draft)
             VALUES (5, 1, 1, 'plans@example.com', 'Plans', 'me@test.dev', 2, 1, 0)",
            [],
        )
        .unwrap();
        drive(&conn, HELPER, AT, Reach::Usable).unwrap();
        assert_eq!(action_state(&conn, action), "cancelled");
        assert_eq!(
            synced_sends::get(&conn, &sync_id).unwrap().unwrap().state,
            SENT
        );
    }

    #[test]
    fn without_flectar_mail_sync_only_the_device_that_scheduled_it_sends_it() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        drive(
            &conn,
            ORIGIN,
            AT + UNREACHABLE_DELAY_MS - 1,
            Reach::Unreachable,
        )
        .unwrap();
        assert_eq!(
            not_before(&conn, action),
            HELD,
            "a device that claimed it may be sending"
        );
        let now = AT + UNREACHABLE_DELAY_MS;
        assert_eq!(
            drive(&conn, ORIGIN, now, Reach::Unreachable).unwrap().nudge,
            vec![1]
        );
        assert_eq!(not_before(&conn, action), now);
        // Another device may have sent it meanwhile: it checks first.
        assert_eq!(payload_of(&conn, action)["checkFirst"], json!(true));
        assert_eq!(
            synced_sends::get(&conn, &sync_id)
                .unwrap()
                .unwrap()
                .sending
                .as_deref(),
            Some(ORIGIN)
        );
        assert!(repo::actions::try_claim(&conn, action).unwrap());

        // The only device in its group: no other one can have sent it, so it
        // goes out on time.
        let conn = setup("E1");
        let (_, action) = scheduled_here(&conn);
        super::drive(&conn, ORIGIN, AT, Reach::Unreachable, false).unwrap();
        assert_eq!(not_before(&conn, action), AT);
        assert_eq!(payload_of(&conn, action).get("checkFirst"), None);

        // Uploads refused until the group pays: no device can claim, so it
        // goes out on time.
        let conn = setup("E1");
        let (_, action) = scheduled_here(&conn);
        drive(&conn, ORIGIN, AT, Reach::PaymentRequired).unwrap();
        assert_eq!(not_before(&conn, action), AT);
        assert_eq!(payload_of(&conn, action).get("checkFirst"), None);

        // Another device never sends without a claim.
        let conn = setup("E1");
        let elsewhere = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let action = synced_sends::get(&conn, &elsewhere)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();
        drive(&conn, HELPER, AT + 60 * 60_000, Reach::Unreachable).unwrap();
        assert_eq!(not_before(&conn, action), HELD);
        let _ = sync_id;
    }

    #[test]
    fn any_account_type_goes_out_from_another_device() {
        // An IMAP message, carried in its record, and a JMAP one, from the
        // server's draft: either goes out from this device when the device
        // that scheduled it is off.
        for imap in [true, false] {
            let conn = if imap { imap_helper() } else { setup("E1") };
            let sync_id = if imap {
                // A device claims only what it can send as itself.
                conn.execute(
                    "INSERT INTO sender_identities (account_id, email, is_primary,
                                                    is_provider_default, verification_status)
                     VALUES (1, 'me@test.dev', 1, 1, 'accepted')",
                    [],
                )
                .unwrap();
                let id = scheduled_elsewhere(&conn, Some("v1"));
                synced_sends::put_mime(&conn, &id, Some(MESSAGE)).unwrap();
                id
            } else {
                scheduled_elsewhere(&conn, Some("E1"))
            };
            drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
            server_has(&conn, &sync_id, None);
            assert!(
                drive(&conn, HELPER, AT - HELPER_LEAD_MS, Reach::Usable)
                    .unwrap()
                    .upload
            );
            server_has(&conn, &sync_id, Some((HELPER, AT + CLAIM_MS)));
            let driven = drive(&conn, HELPER, AT - HELPER_LEAD_MS + 1, Reach::Usable).unwrap();
            assert_eq!(driven.nudge, vec![1], "imap: {imap}");
            let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            assert_eq!(not_before(&conn, send.action_id.unwrap()), AT);
        }
    }

    #[test]
    fn turning_sync_off_keeps_own_sends_and_drops_the_others() {
        let conn = setup("E1");
        let (_, own) = scheduled_here(&conn);
        conn.execute(
            "INSERT INTO messages (id, thread_id, account_id, folder_id, message_id, subject,
                                   from_addr, date, is_read, is_draft, jmap_id)
             VALUES (10, 5, 1, 1, 'other@example.com', 'Other', 'me@test.dev', 1, 1, 1, 'E9')",
            [],
        )
        .unwrap();
        let elsewhere = "fedcba9876543210fedcba9876543210";
        put(
            &conn,
            elsewhere,
            &Shared {
                message_id: "other@example.com",
                ..shared(Some("E9"), None)
            },
            0,
        )
        .unwrap();
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let theirs = synced_sends::get(&conn, elsewhere)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();

        detach(&conn, Departure::Alone, AT - 10 * 60_000).unwrap();
        assert_eq!(
            not_before(&conn, own),
            AT,
            "its own send goes out at its time"
        );
        assert_eq!(action_state(&conn, theirs), "cancelled");
        assert!(!synced_sends::any(&conn).unwrap());
    }

    #[test]
    fn a_device_that_leaves_takes_its_sends_back_unless_another_holds_the_claim() {
        let conn = setup("E1");
        let (own, action) = scheduled_here(&conn);
        server_took(&conn, &own);
        let claimed_action = repo::actions::enqueue(
            &conn,
            1,
            "send",
            Some(9),
            Some(5),
            &json!({"draftId": 9, "scheduled": true, "sendAt": AT}),
            Some(HELD),
        )
        .unwrap();
        let claimed =
            synced_sends::create(&conn, 1, "later@example.com", AT, ORIGIN, claimed_action, 0)
                .unwrap();
        let now = AT - HELPER_LEAD_MS;
        synced_sends::set_claim(&conn, &claimed, Some(HELPER), Some(AT + CLAIM_MS), now).unwrap();

        let taken = take_back(&conn, ORIGIN, now).unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].sync_id, own);
        let send = synced_sends::get(&conn, &own).unwrap().unwrap();
        assert_eq!(send.state, CANCELLED, "the other devices forget it");
        // Until they heard so, they may still send it: it waits here.
        assert_eq!(send.action_id, Some(action));
        assert_eq!(not_before(&conn, action), HELD);
        assert_eq!(not_before(&conn, claimed_action), HELD);

        // The other devices did not hear of it: it waits for them again.
        assert!(!heard_all(&conn, &taken).unwrap());
        give_back(&conn, &taken, now + 1).unwrap();
        let send = synced_sends::get(&conn, &own).unwrap().unwrap();
        assert_eq!(send.state, SCHEDULED);
        assert_eq!(send.action_id, Some(action));
        assert_eq!(not_before(&conn, action), HELD);
        assert_eq!(payload_of(&conn, action).get("takenBack"), None);

        // They did: it goes out from here at its time, and the one another
        // device claimed is that device's to send.
        let taken = take_back(&conn, ORIGIN, now).unwrap();
        server_took(&conn, &own);
        assert!(heard_all(&conn, &taken).unwrap());
        detach(&conn, Departure::TakenBack, now).unwrap();
        assert_eq!(not_before(&conn, action), AT);
        assert_eq!(payload_of(&conn, action).get("checkFirst"), None);
        assert_eq!(action_state(&conn, claimed_action), "cancelled");
        assert!(!synced_sends::any(&conn).unwrap());
    }

    #[test]
    fn a_device_that_leaves_leaves_to_the_group_what_another_device_may_still_send() {
        let now = AT + CLAIM_MS + 60_000;
        // Another device said it may be sending it; held a claim on it until
        // less than the takeover delay ago; or held one long enough ago and
        // never said so.
        let cases = [
            (None, Some(HELPER), false),
            (Some((HELPER, now - TAKEOVER_DELAY_MS + 1)), None, false),
            (Some((HELPER, now - TAKEOVER_DELAY_MS)), None, true),
        ];
        for (claim, sending, taken) in cases {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            server_has_turn(&conn, &sync_id, claim, sending);
            let back = take_back(&conn, ORIGIN, now).unwrap();
            assert_eq!(back.len(), usize::from(taken), "{claim:?} {sending:?}");
            let state = synced_sends::get(&conn, &sync_id).unwrap().unwrap().state;
            assert_eq!(state == SCHEDULED, !taken);
            assert_eq!(not_before(&conn, action), HELD);
            // Left to the group, it stays a draft here.
            detach(&conn, Departure::TakenBack, now).unwrap();
            let expected = if taken { "pending" } else { "cancelled" };
            assert_eq!(action_state(&conn, action), expected);
        }
    }

    #[test]
    fn a_send_taken_back_goes_out_only_once_the_other_devices_heard_so() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        server_took(&conn, &sync_id);
        // Past its time, it would go out at once.
        let now = AT + 5;
        let taken = take_back(&conn, ORIGIN, now).unwrap();
        assert_eq!(taken.len(), 1);

        // Due or not, it waits while the others may still send it.
        conn.execute(
            "UPDATE pending_actions SET not_before = 0 WHERE id = ?1",
            params![action],
        )
        .unwrap();
        assert!(!repo::actions::try_claim(&conn, action).unwrap());
        assert_eq!(not_before(&conn, action), HELD);
        assert!(
            drive(&conn, ORIGIN, now, Reach::Usable)
                .unwrap()
                .nudge
                .is_empty()
        );
        assert_eq!(not_before(&conn, action), HELD);

        // Its cancel comes back merged with another device's change: the
        // send stays this device's.
        let merged = Shared {
            state: CANCELLED,
            ..shared(None, Some((HELPER, AT - 1)))
        };
        put(&conn, &sync_id, &merged, now).unwrap();
        assert_eq!(action_state(&conn, action), "pending");

        // The server took it: the send goes out from here, at its time.
        server_took(&conn, &sync_id);
        assert_eq!(
            drive(&conn, ORIGIN, now, Reach::Usable).unwrap().nudge,
            vec![1]
        );
        assert_eq!(not_before(&conn, action), AT);
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.action_id, None);
        let payload = payload_of(&conn, action);
        assert_eq!(payload.get("takenBack"), None);
        assert_eq!(payload.get("checkFirst"), None);
    }

    #[test]
    fn a_send_taken_back_from_a_device_that_may_have_sent_it_waits_and_checks_first() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        server_took(&conn, &sync_id);
        let now = AT + 5;
        take_back(&conn, ORIGIN, now).unwrap();
        // The server had taken another device's word that it may be sending
        // it, which this one hears only as its cancel merges.
        let merged = Shared {
            state: CANCELLED,
            sending: Some(HELPER),
            ..shared(None, Some((HELPER, AT + CLAIM_MS)))
        };
        put(&conn, &sync_id, &merged, now).unwrap();
        server_took(&conn, &sync_id);
        drive(&conn, ORIGIN, now, Reach::Usable).unwrap();
        assert_eq!(not_before(&conn, action), AT + CLAIM_MS + TAKEOVER_DELAY_MS);
        assert_eq!(payload_of(&conn, action)["checkFirst"], json!(true));

        // It went out from that device: nothing goes out from here.
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        server_took(&conn, &sync_id);
        take_back(&conn, ORIGIN, now).unwrap();
        let sent = Shared {
            state: SENT,
            ..shared(None, None)
        };
        put(&conn, &sync_id, &sent, now).unwrap();
        server_took(&conn, &sync_id);
        drive(&conn, ORIGIN, now, Reach::Usable).unwrap();
        assert_eq!(action_state(&conn, action), "cancelled");

        // Scheduled again elsewhere meanwhile: it is the group's again.
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        server_took(&conn, &sync_id);
        take_back(&conn, ORIGIN, now).unwrap();
        put(&conn, &sync_id, &shared(None, None), now).unwrap();
        assert_eq!(payload_of(&conn, action).get("takenBack"), None);
        assert_eq!(not_before(&conn, action), HELD);
    }

    /// Another device removed the send's account, and synced the removal.
    fn stop_syncing(conn: &Connection) {
        conn.execute("UPDATE accounts SET sync_id = NULL", [])
            .unwrap();
    }

    #[test]
    fn a_send_whose_record_went_with_its_account_goes_out_from_the_device_that_scheduled_it() {
        let until = AT + CLAIM_MS;
        let late = until + TAKEOVER_DELAY_MS;
        let month = AT + KEEP_STUCK_MS;
        let ended = ("cancelled", None);
        // What the record last said, when it went, and what becomes of the
        // send here and when it goes out.
        for (state, turn, now, expected) in [
            (SCHEDULED, None, 1, ("pending", Some((AT, false)))),
            // The other device's word goes for more than its claim.
            (
                SCHEDULED,
                Some(Some(HELPER)),
                1,
                ("pending", Some((late, true))),
            ),
            (SCHEDULED, Some(None), 1, ("pending", Some((AT, false)))),
            // Forgotten as nothing could send it.
            (SCHEDULED, None, month, ended),
            (CANCELLED, None, 1, ended),
            (SENT, None, 1, ended),
            (FAILED, None, 1, ended),
        ] {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            stop_syncing(&conn);
            let mut send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
            send.state = state.to_owned();
            if let Some(sending) = turn {
                (send.claimed_by, send.claim_until) = (Some(HELPER.to_owned()), Some(until));
                send.sending = sending.map(str::to_owned);
            }
            let record = body(&send, "cc", Carried::default());
            let removed = remove(&conn, &sync_id, parse(&record).as_ref(), &[], now).unwrap();
            let case = format!("{state} {turn:?} {now}");
            assert_eq!(action_state(&conn, action), expected.0, "{case}");
            let goes_out = expected.1.is_some();
            assert_eq!(removed.nudge, goes_out.then_some(1), "{case}");
            assert_eq!((removed.thread, removed.maybe_sent), (Some(5), None));
            if let Some((at, checks)) = expected.1 {
                assert_eq!(not_before(&conn, action), at, "{case}");
                let payload = payload_of(&conn, action);
                assert_eq!(payload.get("checkFirst").is_some(), checks, "{case}");
                assert!(repo::actions::try_claim(&conn, action).unwrap(), "{case}");
            }
        }
    }

    #[test]
    fn a_send_that_may_have_ended_unheard_doesnt_go_out_by_itself() {
        // The account no longer syncs, so the record went with it: the user
        // hears that the message may have gone out. While it does, the record
        // went a week after the send ended.
        for (syncs, expected) in [(false, "failed"), (true, "cancelled")] {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            if !syncs {
                stop_syncing(&conn);
            }
            let removed = remove(&conn, &sync_id, None, &[], 1).unwrap();
            assert_eq!(action_state(&conn, action), expected);
            assert_eq!(removed.maybe_sent, (!syncs).then_some(action));
            let told = repo::actions::untold_uncertain_sends(&conn).unwrap();
            assert_eq!(told.len(), usize::from(!syncs));
            assert_eq!(removed.nudge, None);
        }

        // Another device's is that device's to send.
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, 1, Reach::Usable).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        let record = body(&send, "cc", Carried::default());
        stop_syncing(&conn);
        remove(&conn, &sync_id, parse(&record).as_ref(), &[], 1).unwrap();
        assert_eq!(action_state(&conn, send.action_id.unwrap()), "cancelled");
    }

    #[test]
    fn in_an_account_that_no_longer_syncs_a_send_the_group_lacks_goes_out_from_here() {
        for had_it in [false, true] {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            if had_it {
                server_took(&conn, &sync_id);
                conn.execute(
                    "UPDATE device_sync_mirror SET schema = NULL, body = NULL",
                    [],
                )
                .unwrap();
            }
            // While the account syncs, its record is still to go up.
            drive(&conn, ORIGIN, 1, Reach::Usable).unwrap();
            assert_eq!(not_before(&conn, action), HELD);

            stop_syncing(&conn);
            let driven = drive(&conn, ORIGIN, 1, Reach::Usable).unwrap();
            assert_eq!((driven.nudge, driven.threads), (vec![1], vec![5]));
            assert_eq!(not_before(&conn, action), AT);
            let payload = payload_of(&conn, action);
            assert_eq!(payload.get("checkFirst").is_some(), had_it);
            assert!(!synced_sends::any(&conn).unwrap());
        }

        // Another device's is gone for good.
        let conn = setup("E1");
        let sync_id = scheduled_elsewhere(&conn, Some("E1"));
        drive(&conn, HELPER, 1, Reach::Usable).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        stop_syncing(&conn);
        drive(&conn, HELPER, 1, Reach::Usable).unwrap();
        assert_eq!(action_state(&conn, send.action_id.unwrap()), "cancelled");
        assert!(!synced_sends::any(&conn).unwrap());
    }

    #[test]
    fn a_send_an_older_version_held_past_its_time_doesnt_go_out_late() {
        for had_it in [false, true] {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            if had_it {
                server_took(&conn, &sync_id);
                conn.execute(
                    "UPDATE device_sync_mirror SET schema = NULL, body = NULL",
                    [],
                )
                .unwrap();
            }
            stop_syncing(&conn);
            let late = AT + CLOCKS_DIFFER_MS + 1;
            let driven = drive(&conn, ORIGIN, late, Reach::Usable).unwrap();
            assert_eq!(action_state(&conn, action), "failed");
            assert_eq!((driven.nudge, driven.threads), (vec![], vec![5]));
            // Only one the group had can have gone out.
            assert_eq!(driven.maybe_sent.contains(&action), had_it);
            let told = repo::actions::untold_uncertain_sends(&conn).unwrap();
            assert_eq!(told.len(), usize::from(had_it));
            let error = super::action_state(&conn, action).unwrap().unwrap().1;
            let why = if had_it { MAYBE_SENT } else { TIME_PASSED };
            assert_eq!(error.as_deref(), Some(why));
            assert!(!synced_sends::any(&conn).unwrap());
        }

        // Up to a day late it still goes out.
        let conn = setup("E1");
        let (_, action) = scheduled_here(&conn);
        stop_syncing(&conn);
        drive(&conn, ORIGIN, AT + CLOCKS_DIFFER_MS, Reach::Usable).unwrap();
        assert_eq!(not_before(&conn, action), AT);
    }

    #[test]
    fn a_removed_device_says_so_when_the_group_may_not_send_its_message() {
        for (syncs, expected) in [(true, "cancelled"), (false, "failed")] {
            let conn = setup("E1");
            let (sync_id, action) = scheduled_here(&conn);
            synced_sends::set_draft_ref(&conn, &sync_id, "E1", 0).unwrap();
            if !syncs {
                stop_syncing(&conn);
            }
            let detached = detach(&conn, Departure::Kept, AT - 10 * 60_000).unwrap();
            assert_eq!(action_state(&conn, action), expected);
            assert_eq!(detached.threads, [5]);
            assert_eq!(detached.maybe_sent.contains(&action), !syncs);
        }
    }

    #[test]
    fn devices_still_take_turns_with_a_send_whose_account_no_longer_syncs() {
        let conn = setup("E1");
        let (sync_id, action) = scheduled_here(&conn);
        synced_sends::set_draft_ref(&conn, &sync_id, "E1", 0).unwrap();
        server_took(&conn, &sync_id);
        stop_syncing(&conn);
        let driven = drive(&conn, ORIGIN, AT - ORIGIN_LEAD_MS, Reach::Usable).unwrap();
        assert!(driven.upload, "its claim goes up");
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.claimed_by.as_deref(), Some(ORIGIN));
        assert_eq!(not_before(&conn, action), HELD);
    }

    #[test]
    fn a_removed_device_leaves_to_the_group_what_the_group_can_send() {
        let conn = setup("E1");
        let (uploaded, sent_elsewhere) = scheduled_here(&conn);
        synced_sends::set_draft_ref(&conn, &uploaded, "E1", 0).unwrap();
        let unshared_action = repo::actions::enqueue(
            &conn,
            1,
            "send",
            Some(9),
            Some(5),
            &json!({"draftId": 9, "scheduled": true, "sendAt": AT}),
            Some(HELD),
        )
        .unwrap();
        synced_sends::create(
            &conn,
            1,
            "later@example.com",
            AT,
            ORIGIN,
            unshared_action,
            0,
        )
        .unwrap();

        detach(&conn, Departure::Kept, AT - 10 * 60_000).unwrap();
        // The other devices have the draft the server keeps, and send it.
        assert_eq!(action_state(&conn, sent_elsewhere), "cancelled");
        // Not uploaded yet: only this device can send it.
        assert_eq!(not_before(&conn, unshared_action), AT);
        assert!(!synced_sends::any(&conn).unwrap());
    }

    #[test]
    fn the_claim_the_server_took_stands_in_a_merge() {
        let base = json!({"sendAt": 1, "state": "scheduled", "claim": null});
        let local =
            json!({"sendAt": 1, "state": "scheduled", "claim": {"device": "aa", "until": 9}});
        let remote =
            json!({"sendAt": 1, "state": "scheduled", "claim": {"device": "bb", "until": 7}});
        // Newer local stamp: the plain merge would mix both claims.
        let mut merged = crate::device_sync::merge::merge(Some(&base), &local, &remote, false);
        settle(Some(&base), &local, &remote, &mut merged);
        assert_eq!(merged["claim"], json!({"device": "bb", "until": 7}));

        // Who is sending goes with the claim: a device that lost its claim
        // loses its word too, and one whose claim stands keeps it.
        let local = json!({"sendAt": 1, "state": "scheduled",
                           "claim": {"device": "aa", "until": 9}, "sending": "aa"});
        let remote = json!({"sendAt": 1, "state": "scheduled",
                            "claim": {"device": "bb", "until": 7}, "sending": "bb"});
        let mut merged = crate::device_sync::merge::merge(Some(&base), &local, &remote, false);
        settle(Some(&base), &local, &remote, &mut merged);
        assert_eq!(merged["sending"], json!("bb"));
        let claimed = json!({"sendAt": 1, "state": "scheduled",
                             "claim": {"device": "aa", "until": 9}, "sending": null});
        let remote = json!({"sendAt": 2, "state": "scheduled",
                            "claim": {"device": "aa", "until": 9}, "sending": null});
        let mut merged = crate::device_sync::merge::merge(Some(&claimed), &local, &remote, false);
        settle(Some(&claimed), &local, &remote, &mut merged);
        assert_eq!(merged["sending"], json!("aa"));
        assert_eq!(merged["sendAt"], json!(2));

        // A send that went out stays sent.
        let local = json!({"sendAt": 1, "state": "sent", "error": null, "claim": null});
        let remote = json!({"sendAt": 5, "state": "cancelled", "error": null, "claim": null});
        let mut merged = crate::device_sync::merge::merge(Some(&base), &local, &remote, true);
        settle(Some(&base), &local, &remote, &mut merged);
        assert_eq!(merged["state"], json!("sent"));
    }

    /// A helper with an IMAP account, which keeps its drafts on each device.
    fn imap_helper() -> Connection {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET sync_id = '0123456789abcdef0123456789abcdef';
             INSERT INTO folders (id, account_id, path, role) VALUES (3, 1, 'Drafts', 'drafts');",
        )
        .unwrap();
        conn
    }

    const MESSAGE: &[u8] = b"Message-ID: <plans@example.com>\r\nFrom: Me <me@test.dev>\r\n\
        To: ann@example.com\r\nBcc: boss@example.com\r\nSubject: Plans\r\n\
        Date: Mon, 2 Nov 2026 09:00:00 +0000\r\n\r\nSee you on Monday.\r\n";

    /// The draft kept here for another device's message: its id, whether it
    /// is still a draft, and its subject.
    fn shadow(conn: &Connection, sync_id: &str) -> Option<(i64, bool, String)> {
        let id = synced_sends::get(conn, sync_id).unwrap()?.shadow_id?;
        conn.query_row(
            "SELECT id, is_draft, subject FROM messages WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn another_devices_imap_message_waits_here_as_a_draft_and_goes_out_as_it_is() {
        let conn = imap_helper();
        let sync_id = scheduled_elsewhere(&conn, Some("v1"));
        synced_sends::put_mime(&conn, &sync_id, Some(MESSAGE)).unwrap();
        let driven = drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let (draft, is_draft, subject) = shadow(&conn, &sync_id).expect("kept as a draft");
        assert!(is_draft);
        assert_eq!(subject, "Plans");
        assert_eq!(driven.threads.len(), 1);
        // Its send waits, held, and goes out as the record carries it.
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .expect("a held send");
        assert_eq!(not_before(&conn, action), HELD);
        let payload: String = conn
            .query_row(
                "SELECT payload FROM pending_actions WHERE id = ?1",
                params![action],
                |row| row.get(0),
            )
            .unwrap();
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["asIs"], true);
        assert_eq!(payload["draftId"], draft);
        assert_eq!(payload["syncedSend"], sync_id.as_str());

        // A new version replaces the draft kept here.
        put(&conn, &sync_id, &shared(Some("v2"), None), 0).unwrap();
        assert_eq!(shadow(&conn, &sync_id), None);
        assert_eq!(action_state(&conn, action), "cancelled");
        let gone: bool = conn
            .query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM messages WHERE id = ?1)",
                params![draft],
                |row| row.get(0),
            )
            .unwrap();
        assert!(gone);
        synced_sends::put_mime(&conn, &sync_id, Some(MESSAGE)).unwrap();
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        assert!(shadow(&conn, &sync_id).is_some());

        // Sent from another device: the draft kept here goes too.
        let sent = Shared {
            state: SENT,
            ..shared(Some("v2"), None)
        };
        put(&conn, &sync_id, &sent, 0).unwrap();
        assert_eq!(shadow(&conn, &sync_id), None);
    }

    #[test]
    fn a_message_too_large_to_share_goes_out_from_its_device_alone() {
        let conn = imap_helper();
        let sync_id = scheduled_elsewhere(&conn, Some(LOCAL_ONLY));
        drive(&conn, HELPER, AT, Reach::Usable).unwrap();
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        assert_eq!(send.shadow_id, None);
        assert_eq!(send.action_id, None);
    }

    #[test]
    fn the_device_that_scheduled_an_imap_message_keeps_no_copy() {
        let conn = imap_helper();
        let sync_id = scheduled_elsewhere(&conn, Some("v1"));
        synced_sends::put_mime(&conn, &sync_id, Some(MESSAGE)).unwrap();
        drive(&conn, ORIGIN, AT - 10 * 60_000, Reach::Usable).unwrap();
        assert_eq!(shadow(&conn, &sync_id), None);
    }

    #[test]
    fn the_record_carries_an_imap_message() {
        let conn = imap_helper();
        let sync_id = scheduled_elsewhere(&conn, Some("v1"));
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        let carried = Carried {
            mime: Some(MESSAGE),
            ..Carried::default()
        };
        let body = body(&send, "0123456789abcdef0123456789abcdef", carried);
        assert_eq!(parse(&body).unwrap().message().as_deref(), Some(MESSAGE));
        assert!(
            parse(&super::body(
                &send,
                "0123456789abcdef0123456789abcdef",
                Carried::default()
            ))
            .unwrap()
            .message()
            .is_none()
        );
    }

    #[test]
    fn a_draft_kept_for_another_device_stays_once_cancelled_here() {
        let conn = imap_helper();
        let sync_id = scheduled_elsewhere(&conn, Some("v1"));
        synced_sends::put_mime(&conn, &sync_id, Some(MESSAGE)).unwrap();
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let (draft, ..) = shadow(&conn, &sync_id).unwrap();
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .unwrap();
        repo::actions::try_cancel(&conn, action).unwrap();
        drive(&conn, HELPER, AT - 9 * 60_000, Reach::Usable).unwrap();
        // Forgotten a week later, the send leaves the draft to the user.
        drive(&conn, HELPER, AT + KEEP_FINISHED_MS + 60_000, Reach::Usable).unwrap();
        assert_eq!(synced_sends::get(&conn, &sync_id).unwrap(), None);
        let kept: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1 AND is_draft = 1)",
                params![draft],
                |row| row.get(0),
            )
            .unwrap();
        assert!(kept);
    }

    /// Another device's message that the user cancels here, with Cancel
    /// send or as its send ends here otherwise, is a draft made here from
    /// then on. No server has it, so its moves end on this device.
    #[test]
    fn a_draft_kept_for_another_device_counts_as_made_here_once_cancelled() {
        for cancel_send in [true, false] {
            let conn = imap_helper();
            let sync_id = scheduled_elsewhere(&conn, Some("v1"));
            synced_sends::put_mime(&conn, &sync_id, Some(MESSAGE)).unwrap();
            drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
            let (draft, ..) = shadow(&conn, &sync_id).unwrap();
            let made_here = || -> bool {
                conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM drafts_meta WHERE message_id = ?1)",
                    params![draft],
                    |row| row.get(0),
                )
                .unwrap()
            };
            assert!(!made_here(), "a shadow is another device's message");
            let action = synced_sends::get(&conn, &sync_id)
                .unwrap()
                .unwrap()
                .action_id
                .unwrap();
            repo::actions::try_cancel(&conn, action).unwrap();
            if cancel_send {
                stop(
                    &conn,
                    action,
                    Some(HELPER),
                    Reach::Usable,
                    true,
                    AT - 9 * 60_000,
                )
                .unwrap();
            } else {
                drive(&conn, HELPER, AT - 9 * 60_000, Reach::Usable).unwrap();
            }
            assert_eq!(
                synced_sends::get(&conn, &sync_id)
                    .unwrap()
                    .unwrap()
                    .shadow_id,
                None
            );
            assert!(made_here(), "Cancel send: {cancel_send}");
        }
    }

    #[test]
    fn another_devices_large_message_waits_for_its_file_before_its_send_starts() {
        let conn = imap_helper();
        let sync_id = scheduled_elsewhere(&conn, Some("v1"));
        let preview = crate::mime::preview(MESSAGE, "See you on Monday.");
        let file = FileRef {
            id: [3; 16],
            key: [4; 32],
            size: 9000,
        }
        .to_json();
        synced_sends::put_file(&conn, &sync_id, Some(&file), Some(&preview)).unwrap();

        // Shown from its preview, and held.
        drive(&conn, HELPER, AT - 10 * 60_000, Reach::Usable).unwrap();
        let (_, is_draft, subject) = shadow(&conn, &sync_id).expect("kept as a draft");
        assert!(is_draft);
        assert_eq!(subject, "Plans");
        let action = synced_sends::get(&conn, &sync_id)
            .unwrap()
            .unwrap()
            .action_id
            .expect("a held send");

        // Its claim holds: the file comes first.
        let now = AT - HELPER_LEAD_MS;
        drive(&conn, HELPER, now, Reach::Usable).unwrap();
        server_has(&conn, &sync_id, Some((HELPER, AT + CLAIM_MS)));
        let driven = drive(&conn, HELPER, now, Reach::Usable).unwrap();
        assert_eq!(driven.fetch, vec![sync_id.clone()]);
        assert_eq!(not_before(&conn, action), HELD);

        // Fetched: it says it is sending, and goes out at its time.
        synced_sends::put_mime(&conn, &sync_id, Some(MESSAGE)).unwrap();
        let driven = drive(&conn, HELPER, now, Reach::Usable).unwrap();
        assert!(driven.fetch.is_empty());
        assert!(driven.upload);
        assert_eq!(not_before(&conn, action), HELD);
        server_has(&conn, &sync_id, Some((HELPER, AT + CLAIM_MS)));
        drive(&conn, HELPER, now, Reach::Usable).unwrap();
        assert_eq!(not_before(&conn, action), AT);
    }

    #[test]
    fn a_file_reference_and_preview_travel_in_the_record() {
        let conn = imap_helper();
        let sync_id = scheduled_elsewhere(&conn, Some("v1"));
        let send = synced_sends::get(&conn, &sync_id).unwrap().unwrap();
        let file = FileRef {
            id: [3; 16],
            key: [4; 32],
            size: 9000,
        };
        let json = file.to_json();
        let carried = Carried {
            file: Some(&json),
            preview: Some(b"Subject: Plans\r\n\r\nSee you"),
            ..Carried::default()
        };
        let body = body(&send, "0123456789abcdef0123456789abcdef", carried);
        let record = parse(&body).unwrap();
        assert_eq!(FileRef::from_json(&record.file_ref().unwrap()), Some(file));
        assert_eq!(
            record.preview_bytes().as_deref(),
            Some(&b"Subject: Plans\r\n\r\nSee you"[..])
        );
        assert!(record.message().is_none());
    }
}
