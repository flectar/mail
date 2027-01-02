use crate::error::{CoreError, Result};
use crate::models::now_ms;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::{HashMap, HashSet};

use super::parse_json_column;

/// `not_before` of a send held for Flectar Mail Sync: it never comes due on
/// its own, and goes out only once this device's claim on it holds.
pub const HELD: i64 = i64::MAX;

/// How long before its claim ends a device stops starting a synced send, so
/// the next device that claims it never sends at the same time.
pub const CLAIM_MARGIN_MS: i64 = 60_000;

/// SQL over `pending_actions`: the action is a send its mail server took,
/// as a JMAP server that accepted its submission. The message went out, and
/// what is left only files it, so no one takes it back or sends it again,
/// and it never counts as not sent.
pub const SEND_TAKEN: &str = "(json_extract(payload, '$.jmapSubmissionAccepted') IS 1)";

/// SQL over `pending_actions` as `pa`: a send that still has its draft to
/// send. It waits for its time or for the end of the undo-send window, is
/// under way, or failed at a time the user chose and waits for them in
/// Scheduled. One its mail server took went out, even if filing it failed
/// (see [`SEND_TAKEN`]).
pub const WAITING_SEND: &str = "(pa.kind = 'send'
    AND (pa.state IN ('pending', 'inflight')
         OR (pa.state = 'failed' AND json_extract(pa.payload, '$.scheduled') = 1
             AND json_extract(pa.payload, '$.jmapSubmissionAccepted') IS NOT 1)))";

/// SQL over a [`WAITING_SEND`] `pa`: one that Cancel send stops, as it waits
/// for a time the user chose. Any other is on its way out: sending, in its
/// undo-send window, or taken by its mail server.
pub const SCHEDULED_WAITING_SEND: &str = "(pa.state IN ('pending', 'failed')
    AND json_extract(pa.payload, '$.scheduled') = 1
    AND json_extract(pa.payload, '$.jmapSubmissionAccepted') IS NOT 1)";

/// SQL over a transfer `t` and its source message `m`: the message is in
/// Trash, and its copy isn't in the other account yet. Until then the one in
/// Trash may be the only one.
pub(super) const COPYING_FROM_TRASH: &str = "(t.stage IN ('fetch', 'upload')
    AND (EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'trash')
         OR EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                    WHERE mf.message_id = m.id AND f.role = 'trash')))";

/// SQL for the accounts whose Empty Trash picks what it deletes.
const JMAP_ACCOUNTS: &str = "(SELECT id FROM accounts WHERE mail_protocol = 'jmap')";

/// SQL for the accounts whose folders are labels.
const GMAIL_ACCOUNTS: &str = "(SELECT id FROM accounts WHERE mail_protocol = 'gmail')";

/// SQL for the accounts whose folders and their mail are on this device alone.
const DEVICE_ACCOUNTS: &str = "(SELECT id FROM accounts WHERE mail_protocol IN ('pop3', 'local'))";

/// What an Undo doesn't find when its message isn't where the change had put
/// it any more.
pub const MOVED_ON: &str = "the message to move back";

/// What a move doesn't find when the folder it goes to was deleted.
pub const FOLDER_GONE: &str = "the folder to move to";

/// SQL for the accounts whose sends go out beside the changes to their mail,
/// and whose server keeps a draft as a message of its own.
const EXCHANGE_ACCOUNTS: &str =
    "(SELECT id FROM accounts WHERE mail_protocol IN ('exchange', 'graph'))";

/// How soon a send that waits for a change to its draft is looked at again, if
/// nothing tells of the change's end.
const HELD_SEND_CHECK_MS: i64 = 30_000;

/// Why Empty Trash ends when mail goes to Trash while it waits.
pub const TRASH_GREW: &str =
    "mail was moved to Trash before it was emptied. Empty Trash again to delete everything in it";

/// Whether mail is still on its way out of the Trash of `account` (an SQL
/// expression), to another folder or another account. The server has it in
/// Trash until then, and emptying Trash deletes all it finds there, so Empty
/// Trash waits (#1336). It waits for a move queued after it too, as that
/// message left Trash here before Trash was emptied. Only moves `mv` that
/// meet the SQL condition `moves` count.
///
/// A move out of Trash that failed while a later one of the same message
/// waited isn't taken back here, so the message is still in Trash there until
/// that one is settled (see [`failed_move_before`]).
///
/// JMAP deletes message by message, so there Empty Trash leaves such mail
/// alone instead (see [`filed_since`]).
fn leaving_trash_sql(account: &str, moves: &str) -> String {
    format!(
        "({account} NOT IN {JMAP_ACCOUNTS} AND (
          EXISTS (SELECT 1 FROM pending_actions mv
                  JOIN pending_actions leaving ON leaving.id = mv.id
                    OR (leaving.message_id = mv.message_id AND leaving.id < mv.id
                        AND leaving.state = 'failed')
                  JOIN folders f ON f.id = json_extract(leaving.payload, '$.srcFolderId')
                  WHERE mv.account_id = {account} AND {moves}
                    AND mv.kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
                    AND leaving.kind
                      IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
                    AND f.role = 'trash')
          OR EXISTS (SELECT 1 FROM mail_transfers t JOIN messages m ON m.id = t.source_message_id
                     WHERE t.source_account_id = {account} AND {COPYING_FROM_TRASH})))"
    )
}

/// Whether mail is still on its way out of the folders `tree` of an account, to
/// another folder or another account. The server has it in there until then,
/// and deletes it for good with the folder, though it left the folder here.
/// Gmail only takes the label off, but the move names that label and would
/// fail without it.
///
/// A move that failed while a later one of the same message waited isn't taken
/// back here, so the server still has the mail where that move was to take it
/// from. It counts until the later one is settled.
///
/// A move from one of the folders to another doesn't count, as that mail goes
/// with them either way. Nor does one of mail that is only on this device,
/// which is in its new folder already. A copy counts as the server makes it
/// from the mail in the folder, and a transfer until its copy is in the other
/// account.
pub fn mail_is_leaving(conn: &Connection, account_id: i64, tree: &HashSet<i64>) -> Result<bool> {
    let mut changes = conn.prepare(&format!(
        "SELECT kind, message_id, payload FROM pending_actions
         WHERE account_id = ?1 AND state IN ('pending', 'inflight', 'failed') AND {FILES_MAIL}
           AND account_id NOT IN {DEVICE_ACCOUNTS}
           AND (state != 'failed' OR (kind != 'copy' AND EXISTS (
                 SELECT 1 FROM pending_actions later
                 WHERE later.message_id = pending_actions.message_id
                   AND later.id > pending_actions.id
                   AND later.state IN ('pending', 'inflight')
                   AND later.{FILES_MAIL} AND later.kind != 'copy')))"
    ))?;
    let mut changes = changes.query(params![account_id])?;
    while let Some(change) = changes.next()? {
        let payload = parse_json_column(&change.get::<_, String>(2)?, 2)?;
        let [mut from, to] = move_sides(&payload);
        // A copy names only where it goes.
        if change.get::<_, String>(0)? == "copy"
            && let Some(message_id) = change.get(1)?
        {
            let filed = super::messages::filed_in(conn, message_id)?;
            from = filed.into_iter().map(|(id, _)| id).collect();
        }
        if from.iter().any(|id| tree.contains(id) && !to.contains(id)) && !to.is_subset(tree) {
            return Ok(true);
        }
    }
    let mut transfers = conn.prepare(
        "SELECT t.source_message_id FROM mail_transfers t
         WHERE t.source_account_id = ?1 AND t.stage IN ('fetch', 'upload')
           AND t.source_message_id IS NOT NULL",
    )?;
    let mut transfers = transfers.query(params![account_id])?;
    while let Some(transfer) = transfers.next()? {
        let filed = super::messages::filed_in(conn, transfer.get(0)?)?;
        if filed.iter().any(|(id, _)| tree.contains(id)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// SQL over `pending_actions` of `account` (an SQL expression): the action
/// changes a message, and an older change to it, which meets the SQL condition
/// `waits` on `older`, has to go out first.
///
/// That is one to the same flag or label, which would undo this one, and any
/// move, as the server is asked for the message where its last move put it.
/// On Gmail a folder is a label, so there a label change counts as a move.
/// Only JMAP moves hold nothing up: there one can overtake another (see
/// [`jmap_moved_between`]).
///
/// What holds up a change also holds up all that waits for that change.
/// Otherwise one could be due that [`claim`] refuses, and the worker would
/// try it over and over.
fn behind_older_sql(account: &str, waits: &str) -> String {
    format!(
        "EXISTS (
          SELECT 1 FROM pending_actions older INDEXED BY idx_pending_actions_message
          WHERE older.message_id = pending_actions.message_id AND older.state = 'pending'
            AND (older.created_at, older.id) < (pending_actions.created_at, pending_actions.id)
            AND {waits}
            AND CASE
              WHEN (older.{FILES_MAIL} AND {account} NOT IN {JMAP_ACCOUNTS})
                  OR (older.kind IN ('add_label', 'remove_label')
                    AND {account} IN {GMAIL_ACCOUNTS})
                THEN pending_actions.{FILES_MAIL} OR pending_actions.{MARKS_MAIL}
              WHEN older.kind IN ('add_label', 'remove_label')
                THEN pending_actions.kind IN ('add_label', 'remove_label')
                  AND json_extract(older.payload, '$.labelId')
                    = json_extract(pending_actions.payload, '$.labelId')
              WHEN older.kind IN ('set_keyword', 'clear_keyword')
                THEN pending_actions.kind IN ('set_keyword', 'clear_keyword')
                  AND json_extract(older.payload, '$.keyword')
                    = json_extract(pending_actions.payload, '$.keyword')
              WHEN older.kind IN ('star', 'unstar')
                THEN pending_actions.kind IN ('star', 'unstar')
              WHEN older.kind IN ('mark_read', 'mark_unread')
                THEN pending_actions.kind IN ('mark_read', 'mark_unread')
            END)"
    )
}

/// SQL over a send in `pending_actions`: a change to its draft is under way on
/// the Exchange server, or may have gone through without an answer (see
/// [`may_have_run_sql`]). The server's draft goes once the message is sent, and
/// such a change gives it another id or version, which only its answer or its
/// next try tells. One that never went out holds up no send, due or not: the
/// draft is still the one known here.
fn send_waits_sql() -> String {
    format!(
        "(pending_actions.account_id IN {EXCHANGE_ACCOUNTS} AND EXISTS (
          SELECT 1 FROM pending_actions change INDEXED BY idx_pending_actions_message
          WHERE change.message_id = pending_actions.message_id
            AND (change.{FILES_MAIL} OR change.{MARKS_MAIL})
            AND (change.state = 'inflight' OR (change.state = 'pending'
              AND (json_extract(change.payload, '$.lookFirst') = 1
                OR json_extract(change.payload, '$.serverMarked') = 1)))))"
    )
}

/// SQL over `pending_actions`: the action changes a draft that is being sent
/// from an Exchange account (see [`send_waits_sql`]) or a JMAP one, where the
/// draft becomes another Email as it goes out, and where a save would make one
/// more (#1704).
fn being_sent_sql() -> String {
    format!(
        "((pending_actions.account_id IN {EXCHANGE_ACCOUNTS} AND ({FILES_MAIL} OR {MARKS_MAIL})
          OR pending_actions.account_id IN {JMAP_ACCOUNTS} AND pending_actions.kind <> 'send')
         AND EXISTS (
          SELECT 1 FROM pending_actions send INDEXED BY idx_pending_actions_message
          WHERE send.message_id = pending_actions.message_id
            AND send.kind = 'send' AND send.state = 'inflight'))"
    )
}

/// SQL over `pending_actions` of `account` at the time `now` (SQL expressions):
/// the action has nothing to wait for (see [`leaving_trash_sql`],
/// [`behind_older_sql`] and [`being_sent_sql`]) but what was queued before it
/// and is due too. That runs in the same pass, so Empty Trash keeps its place
/// between what was queued before and after it, and [`claim`] checks how it
/// ended. A move out of Trash queued after it, as Undo does, has to go first,
/// though.
pub(crate) fn may_run_sql(account: &str, now: &str) -> String {
    let moves = format!(
        "(mv.state = 'inflight' OR (mv.state = 'pending' AND (mv.not_before > {now}
           OR (mv.created_at, mv.id) > (pending_actions.created_at, pending_actions.id))))"
    );
    format!(
        "(kind <> 'empty_trash' OR NOT {}) AND NOT {} AND NOT {}",
        leaving_trash_sql(account, &moves),
        behind_older_sql(account, &format!("older.not_before > {now}")),
        being_sent_sql()
    )
}

#[derive(Debug, Clone)]
pub struct PendingAction {
    pub id: i64,
    pub account_id: i64,
    pub kind: String,
    pub message_id: Option<i64>,
    pub thread_id: Option<i64>,
    pub payload: serde_json::Value,
    pub state: String,
    pub attempts: i64,
    pub not_before: Option<i64>,
    pub created_at: i64,
}

fn from_row(row: &Row) -> rusqlite::Result<PendingAction> {
    let payload_json = row.get::<_, String>("payload")?;
    let payload = parse_json_column(&payload_json, 5)?;
    Ok(PendingAction {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        kind: row.get("kind")?,
        message_id: row.get("message_id")?,
        thread_id: row.get("thread_id")?,
        payload,
        state: row.get("state")?,
        attempts: row.get("attempts")?,
        not_before: row.get("not_before")?,
        created_at: row.get("created_at")?,
    })
}

pub fn enqueue(
    conn: &Connection,
    account_id: i64,
    kind: &str,
    message_id: Option<i64>,
    thread_id: Option<i64>,
    payload: &serde_json::Value,
    not_before: Option<i64>,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO pending_actions (account_id, kind, message_id, thread_id, payload, not_before, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            account_id,
            kind,
            message_id,
            thread_id,
            serde_json::to_string(payload)?,
            not_before,
            now_ms()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Notes that the app queued the actions `ids` by itself, such as the mark on
/// a message that was opened or what a rule does with new mail. The user isn't
/// told when one fails.
pub fn note_automatic(conn: &Connection, ids: &[i64]) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "UPDATE pending_actions SET payload = json_set(payload, '$.automatic', json('true'))
         WHERE id = ?1",
    )?;
    for id in ids {
        stmt.execute(params![id])?;
    }
    Ok(())
}

/// Whether another send of the same account as `id` is under way.
pub fn behind_another_send(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions other
                        JOIN pending_actions send ON send.account_id = other.account_id
                        WHERE send.id = ?1 AND other.id != ?1
                          AND other.kind = 'send' AND other.state = 'inflight')",
        params![id],
        |row| row.get(0),
    )?)
}

/// Queue emptying `account_id`'s Trash. One that still waits makes way, as it
/// goes before what was thrown away since.
pub fn enqueue_empty_trash(conn: &Connection, account_id: i64, folder_id: i64) -> Result<i64> {
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
         WHERE account_id = ?1 AND kind = 'empty_trash' AND state = 'pending'",
        params![account_id, now_ms()],
    )?;
    let payload = serde_json::json!({ "folderId": folder_id });
    enqueue(conn, account_id, "empty_trash", None, None, &payload, None)
}

/// Due actions for one account, oldest first.
pub fn due(conn: &Connection, account_id: i64, now: i64, limit: i64) -> Result<Vec<PendingAction>> {
    // cal_% actions belong to the CalDAV task, not the IMAP executor.
    let mut stmt = conn.prepare(&format!(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions
         WHERE account_id = ?1 AND state = 'pending' AND (not_before IS NULL OR not_before <= ?2)
           AND kind NOT LIKE 'cal!_%' ESCAPE '!' AND {}
         ORDER BY created_at ASC, id ASC LIMIT ?3",
        may_run_sql("?1", "?2")
    ))?;
    let rows = stmt
        .query_map(params![account_id, now, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Due IMAP/local actions for one account. SMTP submission has a dedicated
/// worker so an Inbox sync can never hold an interactive send in the queue.
pub fn due_except_send(
    conn: &Connection,
    account_id: i64,
    now: i64,
    limit: i64,
) -> Result<Vec<PendingAction>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions
         WHERE account_id = ?1 AND state = 'pending' AND (not_before IS NULL OR not_before <= ?2)
           AND kind NOT LIKE 'cal!_%' ESCAPE '!' AND kind <> 'send' AND {}
         ORDER BY created_at ASC, id ASC LIMIT ?3",
        may_run_sql("?1", "?2")
    ))?;
    let rows = stmt
        .query_map(params![account_id, now, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Due SMTP submissions for one account, oldest first, without those that wait
/// for a change to their draft (see [`send_waits_sql`]). Only the dedicated
/// outbound worker calls this query.
pub fn due_sends(
    conn: &Connection,
    account_id: i64,
    now: i64,
    limit: i64,
) -> Result<Vec<PendingAction>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions
         WHERE account_id = ?1 AND state = 'pending' AND kind = 'send'
           AND (not_before IS NULL OR not_before <= ?2) AND NOT {}
         ORDER BY created_at ASC, id ASC LIMIT ?3",
        send_waits_sql()
    ))?;
    let rows = stmt
        .query_map(params![account_id, now, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The messages of the account that are being sent.
pub(crate) fn being_sent(conn: &Connection, account_id: i64) -> Result<HashSet<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT message_id FROM pending_actions
             WHERE account_id = ?1 AND kind = 'send' AND state = 'inflight'
               AND message_id IS NOT NULL",
        )?
        .query_map(params![account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Claim a send that can go out during a Gmail upload, or beside the other
/// work of a JMAP account. A send must wait for changes already under way or
/// ahead of it on the same draft. On JMAP a mark ahead of it can come after
/// it, as it finds the message by its id here, whatever Email that is by then,
/// and a send can name no message (see [`unsend_held_again`]).
pub(crate) fn claim_independent_send(
    conn: &Connection,
    account_id: i64,
    now: i64,
) -> Result<Option<PendingAction>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions AS send
         WHERE account_id = ?1 AND state = 'pending' AND kind = 'send'
           AND (not_before IS NULL OR not_before <= ?2)
           AND (message_id IS NOT NULL OR account_id IN {JMAP_ACCOUNTS})
           AND NOT EXISTS (
               SELECT 1 FROM pending_actions AS other
               WHERE other.message_id = send.message_id
                 AND (other.state = 'inflight' OR (
                     other.state = 'pending'
                     AND (other.not_before IS NULL OR other.not_before <= ?2)
                     AND (other.created_at, other.id) < (send.created_at, send.id)
                     AND NOT (other.{MARKS_MAIL} AND send.account_id IN {JMAP_ACCOUNTS})
                 ))
           )
         ORDER BY created_at, id LIMIT 1"
    ))?;
    while let Some(action) = stmt
        .query_row(params![account_id, now], from_row)
        .optional()?
    {
        if try_claim(conn, action.id)? {
            return Ok(Some(action));
        }
        // A shared send whose claim lapsed is now held. Try the next one.
    }
    Ok(None)
}

/// Whether one account has more IMAP/SMTP actions ready to execute now.
/// CalDAV actions are owned by the calendar task and intentionally excluded.
pub fn has_due(conn: &Connection, account_id: i64, now: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(
                 SELECT 1 FROM pending_actions
                 WHERE account_id = ?1 AND state = 'pending'
                   AND (not_before IS NULL OR not_before <= ?2)
                   AND kind NOT LIKE 'cal!_%' ESCAPE '!' AND {}
             )",
            may_run_sql("?1", "?2")
        ),
        params![account_id, now],
        |row| row.get(0),
    )?)
}

pub fn has_due_except_send(conn: &Connection, account_id: i64, now: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(
                 SELECT 1 FROM pending_actions
                 WHERE account_id = ?1 AND state = 'pending'
                   AND (not_before IS NULL OR not_before <= ?2)
                   AND kind NOT LIKE 'cal!_%' ESCAPE '!' AND kind <> 'send' AND {}
             )",
            may_run_sql("?1", "?2")
        ),
        params![account_id, now],
        |row| row.get(0),
    )?)
}

/// Whether a mail action is under way, or due in an account that can run it
/// now. One for later doesn't count, such as a scheduled send, one held for
/// Flectar Mail Sync or one that waits for its next try, nor does one that
/// waits for such a one. Nor does one of an account that is offline, needs a
/// sign-in or was asked to wait by its server: all of these can last for days.
/// It reads the index of waiting actions one account after another, in the
/// order written, and costs the same however many are done.
pub fn any_under_way(conn: &Connection, now: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT EXISTS(
                 SELECT 1 FROM accounts a
                 CROSS JOIN pending_actions ON pending_actions.account_id = a.id
                 WHERE pending_actions.state IN ('pending', 'inflight')
                   AND kind NOT LIKE 'cal!_%' ESCAPE '!'
                   AND (pending_actions.state = 'inflight'
                        OR (a.sync_state = 'idle'
                            AND (not_before IS NULL OR not_before <= ?1) AND {}))
             )",
            may_run_sql("pending_actions.account_id", "?1")
        ))?
        .query_row(params![now], |row| row.get(0))?)
}

pub fn has_due_sends(conn: &Connection, account_id: i64, now: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(
                 SELECT 1 FROM pending_actions
                 WHERE account_id = ?1 AND state = 'pending' AND kind = 'send'
                   AND (not_before IS NULL OR not_before <= ?2) AND NOT {}
             )",
            send_waits_sql()
        ),
        params![account_id, now],
        |row| row.get(0),
    )?)
}

/// A series answer changes every occurrence. It must neither overtake an
/// earlier answer to one date nor be overtaken by one (#1676). Different
/// dates are independent. The queue id also orders clicks in the same ms.
fn behind_answer_sql(waits: &str) -> String {
    format!(
        "EXISTS (
           SELECT 1 FROM pending_actions older
           WHERE older.account_id = pending_actions.account_id
             AND older.kind = 'cal_answer' AND older.id < pending_actions.id
             AND older.state IN ('pending', 'inflight') AND {waits}
             AND json_extract(older.payload, '$.eventId')
                 = json_extract(pending_actions.payload, '$.eventId')
             AND (json_extract(older.payload, '$.occurrence') IS NULL
               OR json_extract(pending_actions.payload, '$.occurrence') IS NULL
               OR json_extract(older.payload, '$.occurrence')
                  = json_extract(pending_actions.payload, '$.occurrence')))"
    )
}

/// Due CalDAV write actions (the calendar task's slice of the queue).
pub fn due_calendar(
    conn: &Connection,
    account_id: i64,
    now: i64,
    limit: i64,
) -> Result<Vec<PendingAction>> {
    // Keep a retry out of the way of other events. If both answers are
    // due they can run in one pass, with a fresh check just before sending.
    let waiting = behind_answer_sql("(older.state = 'inflight' OR older.not_before > ?2)");
    let mut stmt = conn.prepare(&format!(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions
         WHERE account_id = ?1 AND state = 'pending' AND (not_before IS NULL OR not_before <= ?2)
           AND kind LIKE 'cal!_%' ESCAPE '!'
           AND (kind <> 'cal_answer' OR NOT {waiting})
         ORDER BY id ASC LIMIT ?3"
    ))?;
    let rows = stmt
        .query_map(params![account_id, now, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The events that the calendar actions not done yet are about.
pub fn queued_calendar_events(conn: &Connection, account_id: i64) -> Result<HashSet<i64>> {
    let mut stmt = conn.prepare(
        "SELECT payload ->> '$.eventId' FROM pending_actions
         WHERE account_id = ?1 AND state IN ('pending', 'inflight')
           AND kind LIKE 'cal!_%' ESCAPE '!'",
    )?;
    let events = stmt
        .query_map([account_id], |row| row.get::<_, Option<i64>>(0))?
        .filter_map(rusqlite::Result::transpose)
        .collect::<rusqlite::Result<_>>()?;
    Ok(events)
}

/// Due actions of the kind `kind` in every account, oldest first.
pub fn due_kind(conn: &Connection, kind: &str, now: i64, limit: i64) -> Result<Vec<PendingAction>> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions
         WHERE kind = ?1 AND state = 'pending' AND (not_before IS NULL OR not_before <= ?2)
         ORDER BY created_at ASC, id ASC LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![kind, now, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Whether an action of the kind `kind` is due in the account `account_id`.
pub fn has_due_kind(conn: &Connection, account_id: i64, kind: &str, now: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
                        WHERE account_id = ?1 AND kind = ?2 AND state = 'pending'
                          AND (not_before IS NULL OR not_before <= ?3))",
        params![account_id, kind, now],
        |row| row.get(0),
    )?)
}

/// How many of these actions are still to be tried, or being tried: waiting
/// without an error from an earlier try, or in flight. One that is gone
/// counts as tried.
pub fn untried(conn: &Connection, ids: &[i64]) -> Result<usize> {
    let mut statement = conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
                        WHERE id = ?1
                          AND (state = 'inflight'
                               OR (state = 'pending' AND last_error IS NULL)))",
    )?;
    let mut untried = 0;
    for id in ids {
        if statement.query_row(params![id], |row| row.get::<_, bool>(0))? {
            untried += 1;
        }
    }
    Ok(untried)
}

/// Drafts waiting to be sent at a time the user chose, soonest first.
pub fn scheduled_sends(conn: &Connection) -> Result<Vec<crate::models::ScheduledSend>> {
    let mut statement = conn.prepare(
        "SELECT pa.id, pa.message_id, m.thread_id, pa.account_id,
                COALESCE(json_extract(pa.payload, '$.sendAt'), pa.not_before) AS send_at,
                CASE WHEN pa.state = 'failed' AND json_extract(pa.payload, '$.uncertain') = 1
                     THEN 'uncertain' ELSE pa.state END,
                pa.last_error
         FROM pending_actions pa LEFT JOIN messages m ON m.id = pa.message_id
         WHERE pa.kind = 'send' AND pa.message_id IS NOT NULL
           AND pa.state IN ('pending', 'inflight', 'failed')
           AND json_extract(pa.payload, '$.scheduled') = 1
         ORDER BY send_at",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(crate::models::ScheduledSend {
            action_id: row.get(0)?,
            draft_id: row.get(1)?,
            thread_id: row.get(2)?,
            account_id: row.get(3)?,
            send_at: row.get::<_, Option<i64>>(4)?.unwrap_or_default(),
            state: row.get(5)?,
            error: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The conversations that hold a draft that waits to be sent (see
/// [`WAITING_SEND`]).
pub fn threads_with_waiting_sends(conn: &Connection) -> Result<std::collections::HashSet<i64>> {
    let mut statement = conn.prepare(&format!(
        "SELECT DISTINCT m.thread_id FROM pending_actions pa
         JOIN messages m ON m.id = pa.message_id
         WHERE {WAITING_SEND} AND m.is_draft = 1 AND m.thread_id IS NOT NULL"
    ))?;
    let threads = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(threads)
}

/// The drafts in Trash, of one account or of every account, that wait to be
/// sent (see [`WAITING_SEND`]).
pub fn waiting_sends_in_trash(conn: &Connection, account_id: Option<i64>) -> Result<Vec<i64>> {
    let mut statement = conn.prepare(&format!(
        "SELECT DISTINCT m.id FROM pending_actions pa
         JOIN messages m ON m.id = pa.message_id
         WHERE {WAITING_SEND} AND m.is_draft = 1
           AND (?1 IS NULL OR m.account_id = ?1)
           AND {IN_TRASH}
         ORDER BY m.id"
    ))?;
    let drafts = statement
        .query_map(params![account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(drafts)
}

/// Splits drafts that wait to be sent into those whose send waits for a
/// time the user chose, which Cancel send stops, and those on their way out
/// (see [`SCHEDULED_WAITING_SEND`]).
pub fn split_waiting_sends(conn: &Connection, drafts: &[i64]) -> Result<(Vec<i64>, Vec<i64>)> {
    let mut statement = conn.prepare_cached(&format!(
        "SELECT NOT EXISTS(SELECT 1 FROM pending_actions pa
                           WHERE pa.message_id = ?1 AND {WAITING_SEND}
                             AND NOT {SCHEDULED_WAITING_SEND})"
    ))?;
    let (mut scheduled, mut sending) = (Vec::new(), Vec::new());
    for &draft in drafts {
        if statement.query_row(params![draft], |row| row.get::<_, bool>(0))? {
            scheduled.push(draft);
        } else {
            sending.push(draft);
        }
    }
    Ok((scheduled, sending))
}

/// Whether a message that was a draft has been sent, from here or by another
/// device, or is on its way out. None when it is gone, which doesn't say
/// whether it was sent.
pub fn went_out(conn: &Connection, message_id: i64) -> Result<Option<bool>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT m.is_draft = 0
                    OR EXISTS (SELECT 1 FROM pending_actions pa
                               WHERE pa.message_id = m.id AND {WAITING_SEND}
                                 AND NOT {SCHEDULED_WAITING_SEND})
                    OR EXISTS (SELECT 1 FROM pending_actions
                               WHERE message_id = m.id AND kind = 'send' AND {SEND_TAKEN})
                    OR EXISTS (SELECT 1 FROM synced_sends s
                               WHERE s.account_id = m.account_id
                                 AND s.message_id = m.message_id AND s.state = 'sent')
             FROM messages m WHERE m.id = ?1"
        ))?
        .query_row(params![message_id], |row| row.get(0))
        .optional()?)
}

/// Whether the last scheduled send of the conversation to end went out,
/// rather than being cancelled. False when its message is gone (see
/// [`went_out`]).
pub fn last_scheduled_went_out(conn: &Connection, thread_id: i64) -> Result<bool> {
    let last = conn
        .prepare_cached(
            "SELECT m.id FROM pending_actions pa LEFT JOIN messages m ON m.id = pa.message_id
             WHERE COALESCE(m.thread_id, pa.thread_id) = ?1 AND pa.kind = 'send'
               AND json_extract(pa.payload, '$.scheduled') = 1
             ORDER BY COALESCE(pa.finished_at, 0) DESC, pa.id DESC LIMIT 1",
        )?
        .query_row(params![thread_id], |row| row.get::<_, Option<i64>>(0))
        .optional()?
        .flatten();
    Ok(match last {
        Some(message) => went_out(conn, message)? == Some(true),
        None => false,
    })
}

/// Stop the draft's waiting or failed send, and save the draft on the server
/// ([`save_again`]). Returns the action it stopped.
/// One its mail server took went out, and stays (see [`SEND_TAKEN`]).
pub fn cancel_draft_send(conn: &Connection, draft_id: i64, now_ms: i64) -> Result<Option<i64>> {
    let action: Option<i64> = conn
        .query_row(
            &format!(
                "SELECT id FROM pending_actions
                 WHERE message_id = ?1 AND kind = 'send' AND state IN ('pending', 'failed')
                   AND NOT {SEND_TAKEN}
                 ORDER BY id DESC LIMIT 1"
            ),
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(action) = action {
        conn.execute(
            "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2 WHERE id = ?1",
            params![action, now_ms],
        )?;
        save_again(conn, draft_id)?;
    }
    Ok(action)
}

/// The accounts of which a timed mail action came due after `after`, up to
/// `until`.
pub fn mail_due_between(conn: &Connection, after: i64, until: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT account_id FROM pending_actions
         WHERE state = 'pending' AND not_before > ?1 AND not_before <= ?2
           AND kind NOT LIKE 'cal!_%' ESCAPE '!'",
    )?;
    let accounts = stmt.query_map(params![after, until], |row| row.get(0))?;
    Ok(accounts.collect::<rusqlite::Result<_>>()?)
}

/// The accounts of which a timed action of the calendar store came due after
/// `after`, up to `until`.
pub fn due_between(conn: &Connection, after: i64, until: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT account_id FROM pending_actions
         WHERE state = 'pending' AND not_before > ?1 AND not_before <= ?2",
    )?;
    let accounts = stmt.query_map(params![after, until], |row| row.get(0))?;
    Ok(accounts.collect::<rusqlite::Result<_>>()?)
}

/// When the next timed action after `now` comes due. One that is [`HELD`]
/// never does.
pub fn next_due_after(conn: &Connection, now: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MIN(not_before) FROM pending_actions
         WHERE state = 'pending' AND not_before > ?1 AND not_before < ?2",
        params![now, HELD],
        |row| row.get(0),
    )?)
}

/// When the account's next send is to be looked at. One that waits for a change
/// to its draft (see [`send_waits_sql`]) goes out as soon as the worker hears
/// that the change is over, and is looked at again after a while anyway.
pub fn next_send_due_at(conn: &Connection, account_id: i64, now: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT MIN(MAX(COALESCE(not_before, created_at), IIF({}, ?3 + ?4, 0)))
                 FROM pending_actions
                 WHERE account_id = ?1 AND state = 'pending' AND kind = 'send'
                   AND COALESCE(not_before, 0) < ?2",
                send_waits_sql()
            ),
            params![account_id, HELD, now, HELD_SEND_CHECK_MS],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten())
}

/// Cancel the answers still waiting to reach the server of event
/// `event_id`, for the same occurrence of it (`occurrence`, a RECURRENCE-ID)
/// or, with None, for the whole event and each of its occurrences, as an
/// answer to a series is one to all of them. Returns how many there were.
pub fn cancel_waiting_answers(
    conn: &Connection,
    event_id: i64,
    occurrence: Option<i64>,
) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE pending_actions SET state = 'cancelled'
         WHERE kind = 'cal_answer' AND state = 'pending'
           AND json_extract(payload, '$.eventId') = ?1
           AND (?2 IS NULL OR json_extract(payload, '$.occurrence') = ?2)",
        params![event_id, occurrence],
    )?)
}

/// Take the changes still waiting to reach the server to the occurrence
/// `occurrence` (a RECURRENCE-ID) of event `event_id`, for a newer change
/// that goes up with them: they are cancelled, and their payloads returned,
/// oldest first.
pub fn take_waiting_occurrences(
    conn: &Connection,
    event_id: i64,
    occurrence: i64,
) -> Result<Vec<serde_json::Value>> {
    let mut statement = conn.prepare(
        "SELECT id, payload FROM pending_actions
         WHERE kind = 'cal_occurrence' AND state = 'pending'
           AND json_extract(payload, '$.eventId') = ?1
           AND json_extract(payload, '$.occurrence') = ?2
         ORDER BY id",
    )?;
    let waiting = statement
        .query_map(params![event_id, occurrence], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut payloads = Vec::with_capacity(waiting.len());
    for (id, payload) in waiting {
        conn.execute(
            "UPDATE pending_actions SET state = 'cancelled' WHERE id = ?1",
            params![id],
        )?;
        payloads.push(parse_json_column(&payload, 1)?);
    }
    Ok(payloads)
}

/// Whether a change of the occurrence `occurrence` (a RECURRENCE-ID) of event
/// `event_id` is on its way to the server now.
pub fn occurrence_goes_up(conn: &Connection, event_id: i64, occurrence: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
             WHERE kind = 'cal_occurrence' AND state = 'inflight'
               AND json_extract(payload, '$.eventId') = ?1
               AND json_extract(payload, '$.occurrence') = ?2)",
        params![event_id, occurrence],
        |row| row.get(0),
    )?)
}

/// Whether the user deleted the occurrence `occurrence` (a RECURRENCE-ID) of
/// event `event_id` here, as far back as finished changes are kept. Not where
/// that failed, as the occurrence stayed then.
pub fn occurrence_deleted_here(conn: &Connection, event_id: i64, occurrence: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
             WHERE kind = 'cal_occurrence' AND state NOT IN ('cancelled', 'failed')
               AND json_extract(payload, '$.eventId') = ?1
               AND json_extract(payload, '$.occurrence') = ?2
               AND json_extract(payload, '$.change') IS NULL)",
        params![event_id, occurrence],
        |row| row.get(0),
    )?)
}

/// The next change after the action `id` of the same occurrence that still has
/// to go up, by its id and payload. None when `id` is of another kind.
pub fn next_occurrence_change(
    conn: &Connection,
    id: i64,
) -> Result<Option<(i64, serde_json::Value)>> {
    Ok(conn
        .query_row(
            "SELECT later.id, later.payload FROM pending_actions a
             JOIN pending_actions later
               ON later.kind = a.kind AND later.id > a.id
                  AND later.state IN ('pending', 'inflight')
             WHERE a.id = ?1 AND a.kind = 'cal_occurrence'
               AND json_extract(later.payload, '$.eventId') = json_extract(a.payload, '$.eventId')
               AND json_extract(later.payload, '$.occurrence')
                   = json_extract(a.payload, '$.occurrence')
             ORDER BY later.id LIMIT 1",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    parse_json_column(&row.get::<_, String>(1)?, 1)?,
                ))
            },
        )
        .optional()?)
}

/// A change of an occurrence `a` that failed for good, and that no later one
/// of the same occurrence made up for.
const FAILED_OCCURRENCE: &str = "a.kind = 'cal_occurrence' AND a.state = 'failed'
    AND NOT EXISTS (
        SELECT 1 FROM pending_actions newer
        WHERE newer.account_id = a.account_id AND newer.kind = a.kind
          AND newer.id > a.id AND newer.state = 'done'
          AND json_extract(newer.payload, '$.eventId') = json_extract(a.payload, '$.eventId')
          AND json_extract(newer.payload, '$.occurrence')
              = json_extract(a.payload, '$.occurrence'))";

/// A change of an occurrence `a` that waits to go up or goes up now.
const UNSENT_OCCURRENCE: &str = "a.kind = 'cal_occurrence' AND a.state IN ('pending', 'inflight')";

/// A change of an occurrence `a` that waits to go up or failed for good.
pub(super) fn open_occurrence() -> String {
    format!("(({UNSENT_OCCURRENCE}) OR ({FAILED_OCCURRENCE}))")
}

/// The events of the calendars of the connection `connection_id` with a
/// change of an occurrence that failed for good, while no other change of
/// theirs waits to go up.
pub fn events_with_failed_occurrences(conn: &Connection, connection_id: i64) -> Result<Vec<i64>> {
    let mut statement = conn.prepare(&format!(
        "SELECT DISTINCT e.id FROM pending_actions a
         JOIN calendar_events e ON e.id = json_extract(a.payload, '$.eventId')
         JOIN calendars c ON c.id = e.calendar_id
         WHERE c.connection_id = ?1 AND e.dirty = 0 AND e.deleted = 0 AND {FAILED_OCCURRENCE}
           AND NOT EXISTS (
               SELECT 1 FROM pending_actions waiting
               WHERE waiting.kind = 'cal_occurrence' AND waiting.state IN ('pending', 'inflight')
                 AND json_extract(waiting.payload, '$.eventId') = e.id)
         ORDER BY e.id"
    ))?;
    let events = statement
        .query_map([connection_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(events)
}

/// The payloads of the changes to occurrences of event `event_id` that failed
/// for good, oldest first.
pub fn failed_occurrences(conn: &Connection, event_id: i64) -> Result<Vec<serde_json::Value>> {
    let mut statement = conn.prepare(&format!(
        "SELECT a.payload FROM pending_actions a
         WHERE json_extract(a.payload, '$.eventId') = ?1 AND {FAILED_OCCURRENCE}
         ORDER BY a.id"
    ))?;
    let payloads = statement
        .query_map([event_id], |row| {
            parse_json_column(&row.get::<_, String>(0)?, 0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(payloads)
}

/// End every change to occurrences of event `event_id`, those that failed
/// for good too, as the event takes its server's copy back.
pub fn end_occurrences(conn: &Connection, event_id: i64) -> Result<()> {
    for (id, _) in open_occurrences(conn, event_id)? {
        set_state(conn, id, "done", None)?;
    }
    Ok(())
}

/// The changes to occurrences of event `event_id` that wait to go up or
/// failed for good, by their ids and payloads, oldest first.
pub fn open_occurrences(conn: &Connection, event_id: i64) -> Result<Vec<(i64, serde_json::Value)>> {
    occurrences_of(conn, event_id, &open_occurrence())
}

/// As [`open_occurrences`], those only that wait to go up, or go up now.
pub fn unsent_occurrences(
    conn: &Connection,
    event_id: i64,
) -> Result<Vec<(i64, serde_json::Value)>> {
    occurrences_of(conn, event_id, UNSENT_OCCURRENCE)
}

/// The changes `a` to occurrences of event `event_id` that are as `which`
/// says.
fn occurrences_of(
    conn: &Connection,
    event_id: i64,
    which: &str,
) -> Result<Vec<(i64, serde_json::Value)>> {
    let mut statement = conn.prepare(&format!(
        "SELECT a.id, a.payload FROM pending_actions a
         WHERE json_extract(a.payload, '$.eventId') = ?1 AND ({which})
         ORDER BY a.id"
    ))?;
    let changes = statement
        .query_map([event_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                parse_json_column(&row.get::<_, String>(1)?, 1)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(changes)
}

/// The series of the account with a change of an occurrence that waits to go
/// up or failed for good, where the copy here says which occurrences the
/// server's has: no edit of the series waits, and its calendar isn't
/// Outlook's or Exchange's.
pub fn events_with_open_occurrences(conn: &Connection, account_id: i64) -> Result<Vec<i64>> {
    let mut statement = conn.prepare(&format!(
        "SELECT DISTINCT e.id FROM pending_actions a
         JOIN calendar_events e ON e.id = json_extract(a.payload, '$.eventId')
         JOIN calendars c ON c.id = e.calendar_id
         JOIN calendar_connections k ON k.id = c.connection_id
         WHERE a.account_id = ?1 AND (({UNSENT_OCCURRENCE}) OR ({FAILED_OCCURRENCE}))
           AND e.dirty = 0 AND e.deleted = 0 AND e.caldav_href IS NOT NULL
           AND k.kind NOT IN ('microsoft', 'exchange')
         ORDER BY e.id"
    ))?;
    let events = statement
        .query_map([account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(events)
}

/// The event at `href` in the calendar `calendar_id` and its iCalendar UID,
/// when a change of an occurrence of it is waiting or failed for good and no
/// other change of it is.
pub fn event_with_open_occurrences_at(
    conn: &Connection,
    calendar_id: i64,
    href: &str,
) -> Result<Option<(i64, String)>> {
    Ok(conn
        .query_row(
            "SELECT e.id, e.ical_uid FROM calendar_events e
             WHERE e.calendar_id = ?1 AND e.caldav_href = ?2 AND e.dirty = 0 AND e.deleted = 0
               AND EXISTS (
                   SELECT 1 FROM pending_actions a
                   WHERE a.account_id = e.account_id AND a.kind = 'cal_occurrence'
                     AND a.state IN ('pending', 'inflight', 'failed')
                     AND json_extract(a.payload, '$.eventId') = e.id)",
            params![calendar_id, href],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// The payloads of the account's changes to occurrences still to reach the
/// server, waiting or being tried, oldest first.
pub fn waiting_occurrences(conn: &Connection, account_id: i64) -> Result<Vec<serde_json::Value>> {
    let mut statement = conn.prepare(
        "SELECT payload FROM pending_actions
         WHERE account_id = ?1 AND kind = 'cal_occurrence'
           AND state IN ('pending', 'inflight')
         ORDER BY id",
    )?;
    let payloads = statement
        .query_map(params![account_id], |row| {
            parse_json_column(&row.get::<_, String>(0)?, 0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(payloads)
}

/// The payloads of the answers given to the event `event_id` here, oldest
/// first, whatever became of each, as far back as finished ones are kept.
pub fn answers_to(conn: &Connection, event_id: i64) -> Result<Vec<serde_json::Value>> {
    let mut statement = conn.prepare_cached(
        "SELECT payload FROM pending_actions
         WHERE kind = 'cal_answer' AND json_extract(payload, '$.eventId') = ?1
         ORDER BY id",
    )?;
    let payloads = statement
        .query_map([event_id], |row| {
            parse_json_column(&row.get::<_, String>(0)?, 0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(payloads)
}

/// The messages the actions `ids` act on, each once.
pub fn message_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<i64>> {
    let mut statement = conn.prepare("SELECT message_id FROM pending_actions WHERE id = ?1")?;
    let mut seen = std::collections::HashSet::new();
    let mut messages = Vec::new();
    for &id in ids {
        let message: Option<Option<i64>> =
            statement.query_row([id], |row| row.get(0)).optional()?;
        if let Some(Some(message)) = message
            && seen.insert(message)
        {
            messages.push(message);
        }
    }
    Ok(messages)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<PendingAction>> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions WHERE id = ?1",
    )?;
    Ok(stmt.query_row(params![id], from_row).optional()?)
}

/// End an action or put it in another state. When a move out of Trash fails
/// for good, or the last of several in a row that began there, the Empty Trash
/// waiting for it fails with it.
pub fn set_state(conn: &Connection, id: i64, state: &str, error: Option<&str>) -> Result<()> {
    if state == "failed" {
        // Asked by kind first, as the calendar store has no folders.
        if let Some(moved) = get(conn, id)?
            && files_mail(&moved.kind)
            && moved.kind != "copy"
            && began_in_trash(conn, &moved)?
        {
            fail_empty_trash(conn, moved.account_id, error)?;
        }
    }
    conn.execute(
        "UPDATE pending_actions SET state = ?2, last_error = ?3,
                finished_at = CASE WHEN ?2 IN ('done','failed','cancelled') THEN ?4 ELSE finished_at END
         WHERE id = ?1",
        params![id, state, error, now_ms()],
    )?;
    Ok(())
}

/// Mail the user took out of Trash stays there after all, with `error` as the
/// reason. An Empty Trash still waiting would delete it, so it fails too, and
/// runs once the user asks again.
pub(super) fn fail_empty_trash(
    conn: &Connection,
    account_id: i64,
    error: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET state = 'failed', last_error = ?2, finished_at = ?3
         WHERE account_id = ?1 AND kind = 'empty_trash' AND state = 'pending'",
        params![account_id, error, now_ms()],
    )?;
    Ok(())
}

/// End the Empty Trash of the account that waits, if one does, as mail the
/// user put into Trash after asking for it goes there now, and it would delete
/// that too. Only one asked for before action `before` counts, if given.
/// Returns the ids of those that ended, for the UI to hear of.
pub fn end_empty_trash_for_arrival(
    conn: &Connection,
    account_id: i64,
    before: Option<i64>,
) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "UPDATE pending_actions SET state = 'failed', last_error = ?2, finished_at = ?3
         WHERE account_id = ?1 AND kind = 'empty_trash' AND state = 'pending'
           AND (?4 IS NULL OR id < ?4)
         RETURNING id",
    )?;
    let ids = stmt
        .query_map(params![account_id, TRASH_GREW, now_ms(), before], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(ids)
}

/// The messages that waiting moves are to put into the folder `folder_id` on
/// the server. Mail that is only on this device is there already.
pub fn messages_moving_into(conn: &Connection, folder_id: i64) -> Result<Vec<i64>> {
    Ok(conn
        .prepare(&format!(
            "SELECT DISTINCT pa.message_id FROM pending_actions pa
             JOIN folders f ON f.id = ?1 AND f.account_id = pa.account_id
             WHERE pa.message_id IS NOT NULL AND pa.state IN ('pending', 'inflight')
               AND pa.kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
               AND json_extract(pa.payload, '$.targetFolderId') = ?1
               AND pa.account_id NOT IN {DEVICE_ACCOUNTS}"
        ))?
        .query_map(params![folder_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Cancel what waits to file `message_id`, up to the move `last`, as the
/// folder `gone` that one names is no longer on the server. A copy to another
/// folder still goes out.
pub fn cancel_for_lost_folder(
    conn: &Connection,
    message_id: i64,
    last: i64,
    gone: i64,
) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE pending_actions SET state = 'cancelled', finished_at = ?3,
               last_error = 'the folder is no longer on the server'
             WHERE message_id = ?1 AND id <= ?2 AND state IN ('pending', 'inflight')
               AND {FILES_MAIL}
               AND (kind != 'copy' OR json_extract(payload, '$.targetFolderId') = ?4)"
        ),
        params![message_id, last, now_ms(), gone],
    )?;
    Ok(())
}

/// The folder `gone` was deleted, so the moves that wait to put mail there end
/// as soon as they can. They forget the folder, as a new one can get its id.
pub fn forget_target(conn: &Connection, gone: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET payload = json_remove(payload, '$.targetFolderId'), not_before = NULL
         WHERE state IN ('pending', 'inflight')
           AND kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
           AND json_extract(payload, '$.targetFolderId') = ?1",
        params![gone],
    )?;
    Ok(())
}

/// Whether another move waits to take the message of `moved` on to a folder
/// that is there.
pub fn is_moved_on(conn: &Connection, moved: &PendingAction) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(
               SELECT 1 FROM pending_actions pa
               JOIN folders f ON f.id = json_extract(pa.payload, '$.targetFolderId')
               WHERE pa.message_id = ?1 AND pa.id > ?2 AND pa.state IN ('pending', 'inflight')
                 AND pa.kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move'))",
        )?
        .query_row(params![moved.message_id, moved.id], |row| row.get(0))?)
}

/// Have the waiting move `id` take its message from `folder_id`, where it is
/// `uid` if that is known, and on JMAP from all the folders `filed`.
pub fn take_from(
    conn: &Connection,
    id: i64,
    folder_id: i64,
    uid: Option<i64>,
    filed: Option<&[i64]>,
) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET payload = json_set(payload, '$.srcFolderId', ?2, '$.srcUid', ?3) WHERE id = ?1",
        params![id, folder_id, uid],
    )?;
    if let Some(filed) = filed {
        conn.execute(
            "UPDATE pending_actions
             SET payload = json_set(payload, '$.srcFolderIds', json(?2)) WHERE id = ?1",
            params![id, serde_json::to_string(filed)?],
        )?;
    }
    Ok(())
}

/// Whether `moved` takes its message out of Trash, or the first of the moves
/// before it does that failed while the next one waited. Empty Trash leaves
/// such mail alone on JMAP.
pub fn began_in_trash(conn: &Connection, moved: &PendingAction) -> Result<bool> {
    if super::accounts::protocol(conn, moved.account_id)? == Some(crate::models::MailProtocol::Jmap)
    {
        return Ok(false);
    }
    let mut later = moved.id;
    let mut source = moved.payload["srcFolderId"].as_i64();
    while let Some(folder_id) = source {
        if super::folders::get(conn, folder_id)?
            .is_some_and(|folder| folder.role.as_deref() == Some(crate::models::roles::TRASH))
        {
            return Ok(true);
        }
        let before = match moved.message_id {
            Some(message_id) => failed_move_before(conn, message_id, later, folder_id)?,
            None => None,
        };
        source = before.and_then(|(earlier, payload)| {
            later = earlier;
            payload["srcFolderId"].as_i64()
        });
    }
    Ok(false)
}

/// The account in whose Trash the waiting action `id` puts mail, if it does.
/// Asked by kind first, as the calendar store has no folders. A move within a
/// JMAP account doesn't count, as Empty Trash leaves its mail alone there (see
/// [`filed_since`]). It can't tell that of mail from another account.
fn moves_to_trash_of(conn: &Connection, id: i64, kind: Option<&str>) -> Result<Option<i64>> {
    if !matches!(
        kind,
        Some("archive" | "unarchive" | "trash" | "spam" | "not_spam" | "move" | "copy")
    ) {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            &format!(
                "SELECT pa.account_id FROM pending_actions pa
                 JOIN folders f ON f.id = json_extract(pa.payload, '$.targetFolderId')
                 WHERE pa.id = ?1 AND pa.state = 'pending' AND f.role = 'trash'
                   AND pa.account_id NOT IN {JMAP_ACCOUNTS}"
            ),
            params![id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Whether an Empty Trash of the account waits and nothing holds it back.
pub fn empty_trash_ready(conn: &Connection, account_id: i64, now: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(
                 SELECT 1 FROM pending_actions
                 WHERE account_id = ?1 AND state = 'pending' AND kind = 'empty_trash'
                   AND (not_before IS NULL OR not_before <= ?2) AND {}
             )",
            may_run_sql("?1", "?2")
        ),
        params![account_id, now],
        |row| row.get(0),
    )?)
}

/// End a send whose message the mail server may have taken although no
/// confirmation came (RFC 5321 section 4.5.3.2.6). It fails without being
/// tried again, since a second try could deliver a second copy, and shows as
/// possibly sent until the user checks.
pub fn fail_uncertain(conn: &Connection, id: i64, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.uncertain', json('true'))
         WHERE id = ?1",
        params![id],
    )?;
    set_state(conn, id, "failed", Some(error))
}

/// Note that the server refused everyone the send `id` goes to. No device sends
/// it again by itself.
pub fn note_refused_to_all(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET payload = json_set(payload, '$.refusedToAll', json('true'))
         WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Whether the server refused everyone the send `id` goes to.
pub fn refused_to_all(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT json_extract(payload, '$.refusedToAll') IS 1 FROM pending_actions WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?)
}

/// Note that a try of the send `id` ended without an answer, though the server
/// may have taken the message. Where a try looks for it in Sent first, the send
/// is tried again, and only its last failure says what is known (see
/// [`fail_if_unanswered`]).
pub fn note_send_unanswered(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.unanswered', json('true'))
         WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// End the send `id` as one that may have gone out, if one of its tries ended
/// without an answer (see [`note_send_unanswered`]). Returns whether it did.
pub fn fail_if_unanswered(conn: &Connection, id: i64, error: &str) -> Result<bool> {
    let unanswered = conn.query_row(
        "SELECT json_extract(payload, '$.unanswered') IS 1 FROM pending_actions WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    if unanswered {
        fail_uncertain(conn, id, error)?;
    }
    Ok(unanswered)
}

/// SQL over `pending_actions` as `pa`: a send that may have gone out (see
/// [`fail_uncertain`]). One its mail server took (see [`SEND_TAKEN`]) was told
/// of as sent.
pub(super) const MAY_BE_OUT: &str = "(pa.kind = 'send' AND pa.state = 'failed'
    AND json_extract(pa.payload, '$.uncertain') IS 1
    AND json_extract(pa.payload, '$.jmapSubmissionAccepted') IS NOT 1)";

/// SQL over `messages` as `m`: the message is in Trash.
pub(super) const IN_TRASH: &str = "(EXISTS (SELECT 1 FROM folders f
                        WHERE f.id = m.folder_id AND f.role = 'trash')
                OR EXISTS (SELECT 1 FROM message_folders mf
                           JOIN folders f ON f.id = mf.folder_id
                           WHERE mf.message_id = m.id AND f.role = 'trash'))";

/// The drafts whose send may have gone out and that the user hasn't been told
/// of, oldest first. One in Trash is gone for the user. Sending one again
/// starts over, as its payload is then a new one.
pub fn untold_uncertain_sends(conn: &Connection) -> Result<Vec<crate::models::UncertainSend>> {
    let mut statement = conn.prepare(&format!(
        "SELECT pa.id, m.id, COALESCE(m.subject, '')
         FROM pending_actions pa JOIN messages m ON m.id = pa.message_id
         WHERE {MAY_BE_OUT} AND m.is_draft = 1 AND NOT {IN_TRASH}
           AND json_extract(pa.payload, '$.uncertainTold') IS NOT 1
         ORDER BY pa.id",
    ))?;
    let sends = statement.query_map([], |row| {
        Ok(crate::models::UncertainSend {
            action_id: row.get(0)?,
            draft_id: row.get(1)?,
            subject: row.get(2)?,
        })
    })?;
    Ok(sends.collect::<rusqlite::Result<_>>()?)
}

/// The user knows that this send may have gone out.
pub fn told_of_uncertain_send(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET payload = json_set(payload, '$.uncertainTold', json('true'))
         WHERE id = ?1 AND state = 'failed'
           AND json_extract(payload, '$.uncertain') = 1",
        params![id],
    )?;
    Ok(())
}

/// Whether the draft's latest send may have gone out.
pub fn draft_may_be_out(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {MAY_BE_OUT} FROM pending_actions pa
                 WHERE pa.message_id = ?1 AND pa.kind = 'send'
                   AND pa.state IN ('pending', 'inflight', 'failed')
                 ORDER BY pa.id DESC LIMIT 1"
            ),
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

/// Write the payload of an action, but for what it says of the conversation
/// that its send archives. That changes while the send is under way (see
/// [`crate::answered_archive`]).
pub fn set_payload(conn: &Connection, id: i64, payload: &serde_json::Value) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET payload = CASE WHEN NOT json_valid(payload) THEN ?2
                            WHEN json_extract(payload, '$.archive') IS NULL THEN ?2
                            ELSE json_set(?2, '$.archive', json(json_extract(payload, '$.archive')))
                       END
         WHERE id=?1",
        params![id, serde_json::to_string(payload)?],
    )?;
    Ok(())
}

/// Atomically claim a pending action for execution. Returns false if it was
/// cancelled (or otherwise transitioned) since being read - the executor must
/// skip it in that case.
///
/// A send shared through Flectar Mail Sync goes out only while this device
/// may send it; otherwise it is held again until its claim holds. Sends
/// live in the mail database only: the calendar store's own queue has no
/// shared sends to check.
///
/// Empty Trash waits while mail is on its way out of Trash, also when that
/// began after the executor read what is due. So does a change to a message
/// when an older one failed since (see [`behind_older_sql`]). On Exchange, a
/// send and the changes to its draft wait for each other (see
/// [`send_waits_sql`]).
pub fn try_claim(conn: &Connection, id: i64) -> Result<bool> {
    Ok(claim(conn, id)?.is_some())
}

/// [`try_claim`], giving the Empty Trash that ended with it, if any: once a
/// move into Trash starts, one asked for before it must not run any more (see
/// [`end_empty_trash_for_arrival`]).
pub fn claim(conn: &Connection, id: i64) -> Result<Option<Vec<i64>>> {
    let kind: Option<String> = conn
        .query_row(
            "SELECT kind FROM pending_actions WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?;
    let send = kind.as_deref() == Some("send");
    if kind.as_deref() == Some("cal_answer")
        && conn
            .prepare_cached(&format!(
                "SELECT {} FROM pending_actions WHERE id = ?1",
                behind_answer_sql("TRUE")
            ))?
            .query_row([id], |row| row.get::<_, bool>(0))?
    {
        return Ok(None);
    }
    if kind.as_deref() == Some("empty_trash")
        && conn.query_row(
            &format!(
                "SELECT {} FROM pending_actions e WHERE e.id = ?1",
                leaving_trash_sql("e.account_id", "mv.state IN ('pending', 'inflight')")
            ),
            params![id],
            |row| row.get(0),
        )?
    {
        return Ok(None);
    }
    // The calendar store has no such changes, nor the accounts to ask about.
    if kind
        .as_deref()
        .is_some_and(|kind| files_mail(kind) || marks_mail(kind) || CHANGES_DRAFTS.contains(&kind))
        && conn
            .prepare_cached(&format!(
                "SELECT {} OR {} FROM pending_actions WHERE id = ?1",
                behind_older_sql("pending_actions.account_id", "TRUE"),
                being_sent_sql()
            ))?
            .query_row(params![id], |row| row.get(0))?
    {
        return Ok(None);
    }
    if send
        && conn
            .prepare_cached(&format!(
                "SELECT {} FROM pending_actions WHERE id = ?1",
                send_waits_sql()
            ))?
            .query_row(params![id], |row| row.get(0))?
    {
        return Ok(None);
    }
    // A device-sync claim or an older due snapshot cannot grant permission.
    if send
        && conn.execute(
            "UPDATE pending_actions SET not_before = ?2
             WHERE id = ?1 AND state = 'pending' AND (
               json_extract(payload, '$.needsSendPermission') IS NOT NULL OR EXISTS (
                 SELECT 1 FROM synced_sends s
                 WHERE s.action_id = ?1
                   AND NOT (s.state = 'scheduled' AND COALESCE(s.may_send_until, 0) > ?3)))",
            params![id, HELD, now_ms().saturating_add(CLAIM_MARGIN_MS)],
        )? > 0
    {
        return Ok(None);
    }
    // Before the claim, so a crash between the two can't leave the move
    // started and Empty Trash waiting.
    let ended = match moves_to_trash_of(conn, id, kind.as_deref())? {
        Some(account_id) => end_empty_trash_for_arrival(conn, account_id, Some(id))?,
        None => Vec::new(),
    };
    let n = conn.execute(
        "UPDATE pending_actions SET state = 'inflight' WHERE id = ?1 AND state = 'pending'",
        params![id],
    )?;
    if send && n > 0 {
        super::sent_drafts::note_started(conn, id)?;
    }
    Ok((n > 0).then_some(ended))
}

/// Have a send that waits or failed go out at `not_before`, as `payload` says
/// now. A version of its draft that an earlier try may have left on a JMAP
/// server stays noted (see [`super::draft_versions`]), and so does what an
/// earlier try sent (see [`super::sent_drafts`]) and that a save made the draft
/// anew (see [`note_made_anew`]).
pub fn queue_send_again(
    conn: &Connection,
    id: i64,
    not_before: i64,
    payload: &serde_json::Value,
) -> Result<()> {
    let mut payload = payload.clone();
    if let Some(sent) = super::sent_drafts::kept(conn, id)? {
        payload["sent"] = sent;
    }
    let made_anew: Option<String> = conn.query_row(
        "SELECT json_extract(payload, '$.madeAnew') FROM pending_actions WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    if let Some(made_anew) = made_anew {
        payload["madeAnew"] = made_anew.into();
    }
    // One that failed before the server got the text: another app may have
    // changed the draft there since (see [`sends_beside`]).
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.beside', json('true'))
         WHERE kind = 'save_draft' AND state = 'cancelled'
           AND message_id = (SELECT message_id FROM pending_actions
                             WHERE id = ?1 AND state = 'failed')",
        params![id],
    )?;
    conn.execute(
        "UPDATE pending_actions SET state = 'pending', not_before = ?2, attempts = 0,
                last_error = NULL, finished_at = NULL,
                payload = CASE WHEN json_extract(payload, '$.jmapImporting') IS NOT NULL
                               THEN json_set(?3, '$.jmapImporting',
                                             json_extract(payload, '$.jmapImporting'))
                               ELSE ?3 END
         WHERE id = ?1",
        params![id, not_before, payload.to_string()],
    )?;
    Ok(())
}

/// Why a send that stopped after the end of its message isn't sent again.
pub(crate) const STOPPED_AFTER_END: &str = "the mail server may have accepted the message, but the app stopped before its reply came; check Sent before sending it again";

/// Reset actions abandoned mid-flight (the app was killed/crashed while one was
/// executing) back to pending so they get retried. An `inflight` row can only be
/// orphaned at startup because no actor is running yet; left as-is it would be
/// invisible to `due()` and stick forever (e.g. a send stuck on "Sending…").
///
/// A send whose message reached its end (see [`note_end_of_data`]) may have
/// gone out, though: the app stopped before the server's reply came, and
/// until that reply the server may have taken the message or not (RFC 5321
/// section 4.5.3.2.6). Sending it again could deliver it twice, so it ends
/// as one that may have gone out, as when that reply is lost. A change to
/// mail may have gone through as well, which Undo has to know.
///
/// The calendar store has this queue too, but no mail, so what is noted for
/// mail stays out of the statements that run on both.
/// Returns how many were recovered.
pub fn recover_inflight(conn: &Connection) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let now = now_ms();
    let uncertain = tx.execute(
        "UPDATE pending_actions
         SET state = 'failed', last_error = ?2, finished_at = ?1,
             payload = json_set(payload, '$.uncertain', json('true'))
         WHERE state = 'inflight' AND kind = 'send'
           AND json_extract(payload, '$.smtpEndOfData') = 1",
        params![now, STOPPED_AFTER_END],
    )?;
    let changes = tx
        .prepare(&format!(
            "SELECT id FROM pending_actions
             WHERE state = 'inflight' AND ({FILES_MAIL} OR {MARKS_MAIL})"
        ))?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for id in changes {
        note_may_have_run(&tx, id)?;
    }
    let n = tx.execute(
        "UPDATE pending_actions SET state = 'pending', not_before = ?1
         WHERE state = 'inflight'",
        params![now],
    )?;
    tx.commit()?;
    Ok(uncertain + n)
}

/// Let the changes that the account's worker was making when it stopped wait
/// again, as [`recover_inflight`] does when the app starts. A send may have
/// gone out, so that one is left to [`recover_sends`].
pub fn release_account_changes(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE pending_actions SET state = 'pending', payload = {}
             WHERE account_id = ?1 AND state = 'inflight' AND kind != 'send'",
            may_have_run_sql()
        ),
        params![account_id],
    )?;
    Ok(())
}

/// Do for the account's sends what [`recover_inflight`] does when the app
/// starts, once the worker that was sending them has ended (#1443). The one
/// that takes its place then sends them, and one whose message reached its
/// end ends as one that may have gone out. Returns those that did.
///
/// This is for a worker of the same server. The sends of an account that
/// moved to another one aren't tried there (see [`end_sends_elsewhere`]).
pub fn recover_sends(conn: &Connection, account_id: i64) -> Result<Vec<i64>> {
    let now = now_ms();
    let uncertain = conn
        .prepare(
            "UPDATE pending_actions
             SET state = 'failed', last_error = ?3, finished_at = ?2,
                 payload = json_set(payload, '$.uncertain', json('true'))
             WHERE account_id = ?1 AND state = 'inflight' AND kind = 'send'
               AND json_extract(payload, '$.smtpEndOfData') = 1
             RETURNING id",
        )?
        .query_map(params![account_id, now, STOPPED_AFTER_END], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    conn.execute(
        "UPDATE pending_actions SET state = 'pending', not_before = ?2
         WHERE account_id = ?1 AND state = 'inflight' AND kind = 'send'",
        params![account_id, now],
    )?;
    Ok(uncertain)
}

/// Why a send isn't tried on another server than the one it was under way to.
pub(crate) const SERVER_CHANGED: &str =
    "account connection changed during submission; check Sent before retrying";

/// End the account's sends that are under way as ones that may have gone out,
/// as the account signs in elsewhere from now on: nobody can ask the server
/// they went to any more, so they are never sent again by themselves. Returns
/// them. Only once the worker that was sending them has ended.
pub fn end_sends_elsewhere(conn: &Connection, account_id: i64) -> Result<Vec<i64>> {
    Ok(conn
        .prepare(
            "UPDATE pending_actions
             SET state = 'failed', last_error = ?3, finished_at = ?2,
                 payload = json_set(payload, '$.uncertain', json('true'))
             WHERE account_id = ?1 AND state = 'inflight' AND kind = 'send'
             RETURNING id",
        )?
        .query_map(params![account_id, now_ms(), SERVER_CHANGED], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// End, as [`end_sends_elsewhere`] does, the account's JMAP sends that wait for
/// their next try: the Email they are tied to is one of the server before, and
/// that one may have taken it. Those that a server or another device holds for
/// their time weren't tried from here, and go on waiting. One that the server
/// took is only still to be filed (see [`SEND_TAKEN`]).
pub fn end_prepared_sends_elsewhere(conn: &Connection, account_id: i64) -> Result<Vec<i64>> {
    Ok(conn
        .prepare(&format!(
            "UPDATE pending_actions
             SET state = 'failed', last_error = ?3, finished_at = ?2,
                 payload = json_set(payload, '$.uncertain', json('true'))
             WHERE account_id = ?1 AND state = 'pending' AND kind = 'send'
               AND json_extract(payload, '$.jmapPreparedEmailId') IS NOT NULL
               AND json_extract(payload, '$.jmapHeld.submissionId') IS NULL
               AND not_before IS NOT ?4
               AND NOT {SEND_TAKEN}
             RETURNING id",
        ))?
        .query_map(params![account_id, now_ms(), SERVER_CHANGED, HELD], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Take up a send that may have gone out again, only to file its message, as
/// it did go out. The draft can't be changed or deleted meanwhile, and should
/// this stop, the send ends as before (see [`recover_inflight`]).
pub fn claim_to_file(conn: &Connection, id: i64) -> Result<()> {
    note_end_of_data(conn, id)?;
    conn.execute(
        "UPDATE pending_actions SET state = 'inflight' WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Note that the end of a send's message is about to go out: from there
/// the mail server may take it, whatever happens to this device.
pub fn note_end_of_data(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.smtpEndOfData', json('true'))
         WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Forget [`note_end_of_data`] of a try whose message didn't go out after
/// all, as the server refused it at its end.
pub fn forget_end_of_data(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_remove(payload, '$.smtpEndOfData')
         WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Make a still-pending action due immediately ("send now" / skip the undo
/// window). Returns the action's account_id so the caller can nudge that actor,
/// or None if it was already claimed/cancelled/sent.
pub fn expedite(conn: &Connection, id: i64) -> Result<Option<i64>> {
    let n = conn.execute(
        "UPDATE pending_actions SET not_before = ?2 WHERE id = ?1 AND state = 'pending'",
        params![id, now_ms()],
    )?;
    if n == 0 {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT account_id FROM pending_actions WHERE id = ?1",
            params![id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

/// A send the account's JMAP server holds to release at its time: the
/// EmailSubmission it made, and the Email it sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSubmission {
    pub action_id: i64,
    pub draft_id: Option<i64>,
    pub submission_id: String,
    pub email_id: String,
    pub send_at: i64,
    /// The user asked to cancel it.
    pub unsend: bool,
}

/// The server holds the send now: it waits, held, until the server
/// releases it or it is cancelled.
pub fn hold_on_server(
    conn: &Connection,
    id: i64,
    submission_id: &str,
    email_id: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET state = 'pending', not_before = ?4, attempts = 0, last_error = NULL,
             payload = json_set(json_remove(payload, '$.serverHold', '$.unsend'),
                                '$.jmapHeld',
                                json_object('submissionId', ?2, 'emailId', ?3))
         WHERE id = ?1",
        params![id, submission_id, email_id, HELD],
    )?;
    let draft: Option<i64> = conn.query_row(
        "SELECT message_id FROM pending_actions WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    match draft {
        Some(draft) => saves_are_up(conn, draft),
        None => Ok(()),
    }
}

/// The server got the draft's text with its send, so the saves that failed or
/// made way for the send are done.
pub fn saves_are_up(conn: &Connection, draft_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET state = 'done'
         WHERE message_id = ?1 AND kind = 'save_draft' AND state IN ('cancelled', 'failed')",
        params![draft_id],
    )?;
    Ok(())
}

/// The server cannot hold the send after all: this device sends it at its
/// time.
pub fn hold_on_device(conn: &Connection, id: i64, send_at: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET state = 'pending', not_before = ?2, payload = json_remove(payload, '$.serverHold')
         WHERE id = ?1",
        params![id, send_at],
    )?;
    Ok(())
}

/// The account's sends its JMAP server holds, as this device knows them.
pub fn held_submissions(conn: &Connection, account_id: i64) -> Result<Vec<HeldSubmission>> {
    let mut statement = conn.prepare(
        "SELECT id, message_id, json_extract(payload, '$.jmapHeld.submissionId'),
                json_extract(payload, '$.jmapHeld.emailId'),
                COALESCE(json_extract(payload, '$.sendAt'), 0),
                COALESCE(json_extract(payload, '$.unsend'), 0)
         FROM pending_actions
         WHERE account_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight')
           AND json_extract(payload, '$.jmapHeld.submissionId') IS NOT NULL
         ORDER BY id",
    )?;
    let held = statement
        .query_map(params![account_id], |row| {
            Ok(HeldSubmission {
                action_id: row.get(0)?,
                draft_id: row.get(1)?,
                submission_id: row.get(2)?,
                email_id: row.get(3)?,
                send_at: row.get(4)?,
                unsend: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(held)
}

/// The waiting send of a draft its account's JMAP server holds, if any.
pub fn held_send_of(conn: &Connection, draft_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM pending_actions
             WHERE message_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight')
               AND json_extract(payload, '$.jmapHeld.submissionId') IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Whether the action is a send its account's JMAP server holds.
pub fn is_held_on_server(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT json_extract(payload, '$.jmapHeld.submissionId') IS NOT NULL
             FROM pending_actions WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// A submission another device or app made: the message waits here as a
/// send the server holds too. Returns the new send, unless one is here
/// already.
pub fn mirror_held(
    conn: &Connection,
    account_id: i64,
    draft_id: i64,
    thread_id: Option<i64>,
    send_at: i64,
    submission_id: &str,
    email_id: &str,
) -> Result<Option<i64>> {
    let known: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE account_id = ?1 AND kind = 'send'
             AND (json_extract(payload, '$.jmapHeld.submissionId') = ?2
                  OR (message_id = ?3 AND state IN ('pending', 'inflight'))))",
        params![account_id, submission_id, draft_id],
        |row| row.get(0),
    )?;
    if known {
        return Ok(None);
    }
    let payload = serde_json::json!({
        "draftId": draft_id,
        "scheduled": true,
        "sendAt": send_at,
        "jmapHeld": {"submissionId": submission_id, "emailId": email_id},
    });
    Ok(Some(enqueue(
        conn,
        account_id,
        "send",
        Some(draft_id),
        thread_id,
        &payload,
        Some(HELD),
    )?))
}

/// Ask for a held send to be cancelled: it comes due at once for the
/// account's JMAP actor, which cancels it on the server. Returns whether it
/// was waiting.
pub fn request_unsend(conn: &Connection, id: i64, now_ms: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE pending_actions
         SET payload = json_set(payload, '$.unsend', json('true')), not_before = ?2,
             attempts = 0, last_error = NULL
         WHERE id = ?1 AND state = 'pending'
           AND json_extract(payload, '$.jmapHeld.submissionId') IS NOT NULL",
        params![id, now_ms],
    )? == 1)
}

/// A cancel of a held send that the store no longer has: the store was made
/// anew after the user asked for it (`crate::start_over`), and the server
/// has yet to hear of it. It names no message here, and comes due at once
/// for the account's JMAP actor like one asked for just now
/// ([`request_unsend`]). Returns the send, unless one of the submission is
/// here already.
pub fn unsend_held_again(
    conn: &Connection,
    account_id: i64,
    submission_id: &str,
    email_id: &str,
    send_at: i64,
    now_ms: i64,
) -> Result<Option<i64>> {
    let known: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE account_id = ?1 AND kind = 'send'
             AND json_extract(payload, '$.jmapHeld.submissionId') = ?2)",
        params![account_id, submission_id],
        |row| row.get(0),
    )?;
    if known {
        return Ok(None);
    }
    let payload = serde_json::json!({
        "scheduled": true,
        "sendAt": send_at,
        "jmapHeld": {"submissionId": submission_id, "emailId": email_id},
        "unsend": true,
    });
    Ok(Some(enqueue(
        conn,
        account_id,
        "send",
        None,
        None,
        &payload,
        Some(now_ms),
    )?))
}

/// The cancel did not reach the server: the send stays held. Returns whether
/// it was still waiting to be cancelled.
pub fn withdraw_unsend(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE pending_actions
         SET payload = json_remove(payload, '$.unsend'), not_before = ?2
         WHERE id = ?1 AND state = 'pending' AND json_extract(payload, '$.unsend') = 1",
        params![id, HELD],
    )? == 1)
}

/// Transition pending -> cancelled; returns false if it was no longer
/// pending, or is a send its mail server took already (see [`SEND_TAKEN`]).
pub fn try_cancel(conn: &Connection, id: i64) -> Result<bool> {
    let n = conn.execute(
        &format!(
            "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
             WHERE id = ?1 AND state = 'pending' AND NOT {SEND_TAKEN}"
        ),
        params![id, now_ms()],
    )?;
    Ok(n > 0)
}

/// Cancel a send that waits, as [`take_back`] does. One whose earlier try the
/// server never answered ends as one that may have gone out.
pub fn take_back_send(conn: &Connection, id: i64) -> Result<bool> {
    let cancelled = try_cancel(conn, id)?;
    if cancelled {
        let error = "the mail server never answered; check Sent before sending it again";
        if !fail_if_unanswered(conn, id, error)? {
            save_draft_of(conn, id)?;
        }
    }
    Ok(cancelled)
}

/// Cancel an action as [`try_cancel`] does, and save the draft of a send taken
/// back this way on the server ([`save_again`]).
pub fn take_back(conn: &Connection, id: i64) -> Result<bool> {
    let cancelled = try_cancel(conn, id)?;
    if cancelled {
        save_draft_of(conn, id)?;
    }
    Ok(cancelled)
}

/// Save the draft of the send `id`, now that it is taken back.
fn save_draft_of(conn: &Connection, id: i64) -> Result<()> {
    let draft: Option<i64> = conn
        .query_row(
            "SELECT message_id FROM pending_actions
             WHERE id = ?1 AND kind = 'send' AND message_id IS NOT NULL",
            params![id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(draft) = draft {
        // Its Message-ID may be that of an older text that went out.
        if made_anew(conn, draft)? {
            save_with_new_id(conn, draft)?;
        } else {
            save_again(conn, draft)?;
        }
    }
    Ok(())
}

/// Whether a save made the draft anew under the Message-ID that it still has,
/// as its newest send or save notes (see [`note_made_anew`]).
pub fn made_anew(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM pending_actions pa JOIN messages m ON m.id = pa.message_id
           WHERE m.id = ?1
             AND pa.id IN (SELECT MAX(id) FROM pending_actions
                           WHERE message_id = ?1 AND kind IN ('send', 'save_draft')
                           GROUP BY kind)
             AND json_extract(pa.payload, '$.madeAnew') = trim(m.message_id, '<> '))",
        params![draft_id],
        |row| row.get(0),
    )?)
}

/// Give a draft another Message-ID and save it, over the version of it that
/// the server has.
pub fn save_with_new_id(conn: &Connection, draft_id: i64) -> Result<()> {
    super::messages::renew_message_id(conn, draft_id)?;
    // A JMAP sync before that save must not bring the old one back.
    conn.execute(
        "UPDATE messages SET internal_date = NULL WHERE id = ?1 AND jmap_id IS NOT NULL",
        params![draft_id],
    )?;
    queue_save_of(conn, draft_id)?;
    Ok(())
}

/// Whether a message that went out with a draft's Message-ID may have an older
/// text than the draft: the newest save of that waits, failed for good or made
/// way for a send, or it made the draft anew (see [`note_made_anew`]).
pub fn may_have_newer_text(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(made_anew(conn, draft_id)?
        || conn
            .query_row(
                "SELECT state <> 'done' FROM pending_actions
                 WHERE message_id = ?1 AND kind = 'save_draft' ORDER BY id DESC LIMIT 1",
                params![draft_id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
}

/// Note for the send of a draft that waits, and for the saves that run or wait,
/// that the draft was gone from the server, or may have been, and that save
/// made it anew under the same Message-ID, which the note keeps. It may have
/// gone out as it was before, which the server doesn't show at once. A send
/// queued later finds the note with the newest save (see [`queue_save`]). When
/// another of the user's devices sends the text here, the send still asks, once
/// too often. Returns whether that is new.
pub fn note_made_anew(conn: &Connection, draft_id: i64) -> Result<bool> {
    let new = !made_anew(conn, draft_id)?;
    let noted = conn.execute(
        "UPDATE pending_actions
         SET payload = json_set(payload, '$.madeAnew', trim(m.message_id, '<> '))
         FROM messages m
         WHERE m.id = ?1 AND m.message_id <> ''
           AND pending_actions.message_id = m.id
           AND pending_actions.kind IN ('send', 'save_draft')
           AND pending_actions.state IN ('pending', 'inflight')
           AND json_extract(payload, '$.madeAnew') IS NOT trim(m.message_id, '<> ')",
        params![draft_id],
    )?;
    Ok(new && noted > 0)
}

/// Take back [`note_made_anew`]: the save itself removed the version before.
pub fn forget_made_anew(conn: &Connection, draft_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_remove(payload, '$.madeAnew')
         WHERE message_id = ?1 AND kind IN ('send', 'save_draft')
           AND state IN ('pending', 'inflight')",
        params![draft_id],
    )?;
    Ok(())
}

/// End the sends of a draft that wait or are on their way with `error`, unless
/// the mail server took them.
pub fn end_sends(conn: &Connection, draft_id: i64, error: &CoreError) -> Result<()> {
    let sends = conn
        .prepare(&format!(
            "SELECT id FROM pending_actions
             WHERE message_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight')
               AND NOT {SEND_TAKEN}"
        ))?
        .query_map(params![draft_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    let said = error.to_string();
    for send in sends {
        if matches!(error, CoreError::SendUncertain(_)) {
            fail_uncertain(conn, send, &said)?;
        } else {
            set_state(conn, send, "failed", Some(&said))?;
        }
    }
    Ok(())
}

/// Note that the server no longer has the text of the draft, as if its newest
/// save had made way for a send: the text stays here (see
/// [`text_is_only_here`]), and the next save or send leaves the server's.
pub fn note_only_here(conn: &Connection, draft_id: i64) -> Result<()> {
    let (account_id, thread_id): (i64, Option<i64>) = conn.query_row(
        "SELECT account_id, thread_id FROM messages WHERE id = ?1",
        params![draft_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let payload = serde_json::json!({ "draftId": draft_id, "beside": true });
    let save = enqueue(
        conn,
        account_id,
        "save_draft",
        Some(draft_id),
        thread_id,
        &payload,
        None,
    )?;
    set_state(conn, save, "cancelled", None)
}

/// Whether the text of a draft never reached the server and nothing that
/// waits takes it there: its newest save failed for good, or made way for a
/// send that failed or was taken back.
pub fn text_is_only_here(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (
               SELECT 1 FROM messages m
               WHERE m.id = ?1 AND m.is_draft = 1 AND m.body_state = 'cached'
                 AND (SELECT state FROM pending_actions
                      WHERE message_id = m.id AND kind = 'save_draft'
                      ORDER BY id DESC LIMIT 1) IN ('cancelled', 'failed'))",
        )?
        .query_row(params![message_id], |row| row.get::<_, bool>(0))?
        && !has_pending_remote_creation(conn, message_id)?)
}

/// Queue the save of a draft again when its text is only here
/// ([`text_is_only_here`]). Returns whether it did.
pub fn save_again(conn: &Connection, draft_id: i64) -> Result<bool> {
    if !text_is_only_here(conn, draft_id)? {
        return Ok(false);
    }
    Ok(queue_save_of(conn, draft_id)?.is_some())
}

/// Queue a save of a draft that got another Message-ID while one runs. What that
/// one takes to the server may still have the Message-ID from before.
pub fn save_after_running(conn: &Connection, draft_id: i64) -> Result<()> {
    let only_running: bool = conn.query_row(
        "SELECT COUNT(*) > 0 AND MIN(state = 'inflight') FROM pending_actions
         WHERE message_id = ?1 AND kind = 'save_draft' AND state IN ('pending', 'inflight')",
        params![draft_id],
        |row| row.get(0),
    )?;
    if only_running {
        queue_save_of(conn, draft_id)?;
    }
    Ok(())
}

/// Queue a save of the draft if its account uploads drafts, and return it.
fn queue_save_of(conn: &Connection, draft_id: i64) -> Result<Option<i64>> {
    let (account_id, thread_id): (i64, Option<i64>) = conn.query_row(
        "SELECT account_id, thread_id FROM messages WHERE id = ?1",
        params![draft_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !super::accounts::get_config(conn, account_id)?
        .is_some_and(|account| account.uploads_drafts())
    {
        return Ok(None);
    }
    queue_save(conn, account_id, draft_id, thread_id, None).map(Some)
}

/// The server refused everyone on the draft's Email `email_id`, which is in
/// Sent or Scheduled there still. A save of the draft takes its place, though
/// the text is the same. Where drafts stay on this device, the Email only goes.
/// Either notes that it never went out, as the server may forget that (RFC 8621
/// section 7).
pub fn replace_refused(conn: &Connection, draft_id: i64, email_id: &str) -> Result<()> {
    let action = match queue_save_of(conn, draft_id)? {
        Some(save) => save,
        None => {
            let (account_id, thread_id) = conn.query_row(
                "SELECT account_id, thread_id FROM messages WHERE id = ?1",
                params![draft_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            super::messages::forget_jmap_remote(conn, draft_id)?;
            super::draft_versions::remove(conn, account_id, thread_id, Some(email_id), None)?
        }
    };
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.neverSent', ?2)
         WHERE id = ?1",
        params![action, email_id],
    )?;
    Ok(())
}

/// Whether [`replace_refused`] noted Email `email_id`.
pub fn is_noted_refused(conn: &Connection, account_id: i64, email_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE account_id = ?1 AND kind IN ('save_draft', 'delete_draft')
             AND json_extract(payload, '$.neverSent') = ?2)",
        params![account_id, email_id],
        |row| row.get(0),
    )?)
}

/// Whether a send of the draft waits or is on its way.
pub fn send_waits(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE message_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight'))",
        params![draft_id],
        |row| row.get(0),
    )?)
}

/// Whether the send of a draft leaves another app's version of it beside: the
/// save that made way for it would have, or failed (see [`queue_save`]).
pub fn sends_beside(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT state = 'failed'
                    OR (state = 'cancelled' AND json_extract(payload, '$.beside') IS 1)
             FROM pending_actions WHERE message_id = ?1 AND kind = 'save_draft'
             ORDER BY id DESC LIMIT 1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// The message on the server that a waiting send of the draft put aside: the
/// one that another app wrote in the draft.
pub fn put_aside(conn: &Connection, draft_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT json_extract(payload, '$.putAside') FROM pending_actions
             WHERE message_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight')
             ORDER BY id DESC LIMIT 1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

/// Note `message` for [`put_aside`].
pub fn note_put_aside(conn: &Connection, draft_id: i64, message: &str) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.putAside', ?2)
         WHERE message_id = ?1 AND kind = 'send' AND state IN ('pending', 'inflight')",
        params![draft_id, message],
    )?;
    Ok(())
}

/// Queue the save of a draft, not before `not_before`. Its earlier ones that
/// wait make way, and so do those that failed, as the text goes up now. After a
/// send that was taken back, or a save or send that failed, it is marked
/// `beside`: the server may have another app's version by now, and that one
/// stays. What [`note_made_anew`] and [`replace_refused`] say of the save before
/// goes on with this one.
pub fn queue_save(
    conn: &Connection,
    account_id: i64,
    draft_id: i64,
    thread_id: Option<i64>,
    not_before: Option<i64>,
) -> Result<i64> {
    let beside = text_is_only_here(conn, draft_id)?
        || conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pending_actions
               WHERE message_id = ?1 AND kind = 'save_draft'
                 AND state IN ('pending', 'inflight')
                 AND json_extract(payload, '$.beside') = 1)",
            params![draft_id],
            |row| row.get(0),
        )?;
    let made_anew: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload, '$.madeAnew') FROM pending_actions
             WHERE message_id = ?1 AND kind = 'save_draft' ORDER BY id DESC LIMIT 1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let mut payload = serde_json::json!({ "draftId": draft_id });
    if beside {
        payload["beside"] = serde_json::Value::Bool(true);
    }
    if let Some(made_anew) = made_anew {
        payload["madeAnew"] = made_anew.into();
    }
    let never_sent: Option<String> = conn
        .query_row(
            "SELECT IIF(state = 'done', NULL, json_extract(payload, '$.neverSent'))
             FROM pending_actions WHERE message_id = ?1 AND kind = 'save_draft'
             ORDER BY id DESC LIMIT 1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if let Some(never_sent) = never_sent {
        payload["neverSent"] = never_sent.into();
    }
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
         WHERE message_id = ?1 AND kind = 'save_draft' AND state IN ('pending', 'failed')",
        params![draft_id, now_ms()],
    )?;
    enqueue(
        conn,
        account_id,
        "save_draft",
        Some(draft_id),
        thread_id,
        &payload,
        not_before,
    )
}

/// The Emails of the account that [`replace_refused`] noted and whose removal
/// waits.
pub fn refused_and_leaving(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT json_extract(leaving.payload, '$.jmapEmailId') FROM pending_actions leaving
             WHERE leaving.account_id = ?1 AND leaving.state IN ('pending', 'inflight')
               AND leaving.kind = 'delete_draft'
               AND EXISTS (SELECT 1 FROM pending_actions noted
                           WHERE noted.account_id = ?1
                             AND noted.kind IN ('save_draft', 'delete_draft')
                             AND json_extract(noted.payload, '$.neverSent')
                                 = json_extract(leaving.payload, '$.jmapEmailId'))",
        )?
        .query_map(params![account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Email `email_id` is handed over once more, so what [`replace_refused`] noted
/// of it counts no longer.
pub fn forget_refused(conn: &Connection, account_id: i64, email_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_remove(payload, '$.neverSent')
         WHERE account_id = ?1 AND json_extract(payload, '$.neverSent') = ?2",
        params![account_id, email_id],
    )?;
    Ok(())
}

/// Have an action wait for its next try. One that ended while the server was
/// asked, as when the folder of a move was deleted, stays as it is.
pub fn bump_attempt(conn: &Connection, id: i64, retry_at: i64, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET attempts = attempts + 1, state = 'pending',
                not_before = ?2, last_error = ?3
         WHERE id = ?1 AND state IN ('pending', 'inflight')",
        params![id, retry_at, error],
    )?;
    Ok(())
}

/// Have a claimed action wait as it did, unless it ended meanwhile (see
/// [`bump_attempt`]).
pub fn wait_again(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET state = 'pending', last_error = NULL
         WHERE id = ?1 AND state IN ('pending', 'inflight')",
        params![id],
    )?;
    Ok(())
}

/// Return an action to the pending queue without consuming its retry budget,
/// unless it ended meanwhile (see [`bump_attempt`]).
///
/// A connection failure says nothing about whether the action itself is
/// valid. Keeping transport availability separate from delivery attempts lets
/// offline-first actions wait indefinitely for the network to return.
pub fn defer_offline(conn: &Connection, id: i64, retry_at: i64, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET state = 'pending', not_before = ?2, last_error = ?3
         WHERE id = ?1 AND state IN ('pending', 'inflight')",
        params![id, retry_at, error],
    )?;
    Ok(())
}

/// Make those of the sends `ids` that wait for another try due at `now`.
/// Whether there were any.
pub fn expedite_waiting(conn: &Connection, ids: &[i64], now: i64) -> Result<bool> {
    let mut stmt = conn.prepare(
        "UPDATE pending_actions SET not_before = ?2
         WHERE id = ?1 AND state = 'pending' AND kind = 'send'
           AND not_before > ?2 AND not_before < ?3",
    )?;
    let mut any = false;
    for id in ids {
        any |= stmt.execute(params![id, now, HELD])? > 0;
    }
    Ok(any)
}

/// Make the account's calendar changes that wait because of `error` due at
/// `now`.
pub fn expedite_offline_calendar(
    conn: &Connection,
    account_id: i64,
    error: &str,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET not_before = ?3
         WHERE account_id = ?1 AND state = 'pending' AND kind LIKE 'cal_%'
           AND last_error = ?2 AND not_before > ?3",
        params![account_id, error, now],
    )?;
    Ok(())
}

/// Move the account's sends that are due at `now` to `until`, without
/// counting an attempt, noting `error` as the reason. Returns their ids.
pub fn defer_due_sends(
    conn: &Connection,
    account_id: i64,
    now: i64,
    until: i64,
    error: &str,
) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "UPDATE pending_actions SET not_before = ?3, last_error = ?4
         WHERE account_id = ?1 AND state = 'pending' AND kind = 'send'
           AND (not_before IS NULL OR not_before <= ?2)
         RETURNING id",
    )?;
    let ids = stmt
        .query_map(params![account_id, now, until, error], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(ids)
}

/// Whether an optimistic move is still in flight from this folder. Header sync
/// uses this to avoid re-linking the old server copy to a row already moved
/// locally while the queued IMAP command is waiting to run.
pub fn has_active_move_from(conn: &Connection, message_id: i64, folder_id: i64) -> Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT payload FROM pending_actions
         WHERE message_id = ?1
           AND kind IN ('archive','unarchive','trash','spam','not_spam','move')
           AND state IN ('pending','inflight')",
    )?;
    let payloads = stmt.query_map(params![message_id], |row| row.get::<_, String>(0))?;
    for payload in payloads {
        let payload: serde_json::Value = serde_json::from_str(&payload?)?;
        if payload["srcFolderId"].as_i64() == Some(folder_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Where the first move of `message_id` queued after action `after` takes it
/// from: its folder, and its UID there when known. Until that move runs, the
/// server still has the message there, though the local row shows it moved.
pub fn next_move_source(
    conn: &Connection,
    message_id: i64,
    after: i64,
) -> Result<Option<(i64, Option<i64>)>> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM pending_actions
             WHERE message_id = ?1 AND id > ?2 AND state IN ('pending', 'inflight')
               AND kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
             ORDER BY id LIMIT 1",
            params![message_id, after],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let payload: serde_json::Value = parse_json_column(&payload, 0)?;
    Ok(payload["srcFolderId"]
        .as_i64()
        .map(|folder_id| (folder_id, payload["srcUid"].as_i64())))
}

/// The move that was to bring `message_id` into `folder_id` for the move
/// `later` to take it on from there, if it failed while that one waited: its
/// id and payload. It wasn't taken back then, so the mail is still where it
/// was to take it from.
pub fn failed_move_before(
    conn: &Connection,
    message_id: i64,
    later: i64,
    folder_id: i64,
) -> Result<Option<(i64, serde_json::Value)>> {
    let earlier = conn
        .query_row(
            "SELECT earlier.id, earlier.payload,
                    earlier.state = 'failed' AND earlier.finished_at >= later.created_at
             FROM pending_actions earlier JOIN pending_actions later ON later.id = ?2
             WHERE earlier.message_id = ?1 AND earlier.id < ?2 AND earlier.state != 'cancelled'
               AND earlier.kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
             ORDER BY earlier.id DESC LIMIT 1",
            params![message_id, later],
            |row| {
                let payload: serde_json::Value = parse_json_column(&row.get::<_, String>(1)?, 1)?;
                Ok((row.get(0)?, payload, row.get::<_, bool>(2)?))
            },
        )
        .optional()?;
    Ok(earlier
        .filter(|(_, payload, failed)| {
            *failed && payload["targetFolderId"].as_i64() == Some(folder_id)
        })
        .map(|(id, payload, _)| (id, payload)))
}

/// Note that the server put the message of the move `done` into the folder
/// `folder_id`, as `uid` there if it is known. The next move of the message
/// takes it from there, if one waits, such as one that Undo queued meanwhile,
/// and it is already shown where that one takes it.
pub fn note_moved(
    conn: &Connection,
    done: &PendingAction,
    folder_id: i64,
    uid: Option<i64>,
) -> Result<()> {
    let Some(message_id) = done.message_id else {
        return Ok(());
    };
    // A draft sent since is filed as sent.
    let sent: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pending_actions
                       WHERE message_id = ?1 AND id > ?2 AND kind = 'send' AND state = 'done')",
        params![message_id, done.id],
        |row| row.get(0),
    )?;
    if sent {
        return Ok(());
    }
    let waits = conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.srcUid',
           CASE WHEN json_extract(payload, '$.srcFolderId') = ?3 THEN ?4
                ELSE json_extract(payload, '$.srcUid') END)
         WHERE id = (
           SELECT id FROM pending_actions
           WHERE message_id = ?1 AND id > ?2 AND state IN ('pending', 'inflight')
             AND kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
           ORDER BY id LIMIT 1)",
        params![message_id, done.id, folder_id, uid],
    )?;
    // The folder can be gone here since.
    if waits == 0 && super::folders::get(conn, folder_id)?.is_some() {
        // A search on the server can have listed it by that UID already. The
        // next sync tells whether the two are the same.
        let listed = super::messages::uid_is_anothers(conn, message_id, folder_id, uid)?;
        let uid = uid.filter(|_| !listed);
        super::messages::set_uid_and_folder(conn, message_id, folder_id, uid)?;
    }
    Ok(())
}

/// Note that the server is about to copy the message of the move `id`, and
/// the UIDVALIDITY and next UID that the folder has where the copy goes. If the
/// answer never comes, the copy is found among the mail since then. Without a
/// `start`, there is none to look for.
pub fn note_copies_start(conn: &Connection, id: i64, start: Option<(i64, u32)>) -> Result<()> {
    match start {
        Some((uid_validity, next)) => conn.execute(
            "UPDATE pending_actions
             SET payload = json_set(payload, '$.copiesStart', json_array(?2, ?3)) WHERE id = ?1",
            params![id, uid_validity, next],
        )?,
        None => conn.execute(
            "UPDATE pending_actions
             SET payload = json_remove(payload, '$.copiesStart') WHERE id = ?1",
            params![id],
        )?,
    };
    Ok(())
}

/// Note the UID that the server has the message of the move `id` under in the
/// folder it comes from, should it go back there. UIDs count here only under
/// the UIDVALIDITY that is known here, and only for one message.
pub fn note_source_uid(
    conn: &Connection,
    id: i64,
    folder_id: i64,
    uid_validity: Option<i64>,
    uid: u32,
) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.srcUid', ?4)
         WHERE id = ?1
           AND EXISTS (SELECT 1 FROM folders WHERE id = ?2 AND uidvalidity = ?3)
           AND NOT EXISTS (SELECT 1 FROM messages WHERE folder_id = ?2 AND uid = ?4)",
        params![id, folder_id, uid_validity, uid],
    )?;
    Ok(())
}

/// Forget the UIDs that mail had in the folder `folder_id` when it was moved
/// out of there, for the moves that wait, and those that failed, as the mail
/// may yet go back to where one took it from. They name other mail there now,
/// so each finds its message by Message-ID, and one that is taken back leaves
/// that to the next sync.
pub fn forget_source_uids(conn: &Connection, account_id: i64, folder_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_remove(payload, '$.srcUid')
         WHERE account_id = ?1 AND state IN ('pending', 'inflight', 'failed')
           AND kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
           AND json_extract(payload, '$.srcFolderId') = ?2",
        params![account_id, folder_id],
    )?;
    Ok(())
}

/// Most recent undoable action (pending or just done, within the window).
pub fn last_undoable(conn: &Connection, since_ms: i64) -> Result<Option<PendingAction>> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions
         WHERE created_at >= ?1 AND state IN ('pending','inflight','done')
           AND kind IN ('archive','trash','spam','mark_read','mark_unread','star','unstar','snooze','send','move','add_label','remove_label')
         ORDER BY created_at DESC LIMIT 1",
    )?;
    Ok(stmt.query_row(params![since_ms], from_row).optional()?)
}

/// Whether an action that changes which mail a folder holds, or whether it
/// is read, is still on its way to the server for `account` (an SQL
/// expression): until it arrives, this device and the server count apart.
pub(crate) fn counts_settling_sql(account: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM pending_actions a
                 WHERE a.account_id = {account} AND a.state IN ('pending', 'inflight')
                   AND a.kind IN ('mark_read', 'mark_unread', 'archive', 'unarchive', 'trash',
                                  'delete_permanently', 'spam', 'not_spam', 'move', 'copy',
                                  'empty_trash', 'remove_transferred', 'mark_folder_read',
                                  'delete_draft'))"
    )
}

/// See `counts_settling_sql`.
pub fn counts_settling(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!("SELECT {}", counts_settling_sql("?1")),
        params![account_id],
        |row| row.get(0),
    )?)
}

/// The actions on `message_id` that the server hasn't taken yet, oldest first.
pub fn waiting_on(conn: &Connection, message_id: i64) -> Result<Vec<PendingAction>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, account_id, kind, message_id, thread_id, payload, state,
                attempts, not_before, created_at
         FROM pending_actions
         WHERE message_id = ?1 AND state IN ('pending', 'inflight')
         ORDER BY created_at, id",
    )?;
    let rows = stmt
        .query_map(params![message_id], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Is there any pending action referencing this message (local intent wins over remote flags)?
/// Sync asks for each message it checks, so the statement stays prepared.
pub fn has_pending_for_message(conn: &Connection, message_id: i64) -> Result<bool> {
    // Its own actions, or marking its whole folder read, still on the way:
    // through a UID, or, where the server has none, the mail received
    // before a time.
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (
                 SELECT 1 FROM pending_actions
                 WHERE message_id = ?1 AND state IN ('pending','inflight'))
             OR EXISTS (
                 SELECT 1 FROM pending_actions a JOIN messages m ON m.id = ?1
                 WHERE a.kind = 'mark_folder_read' AND a.state IN ('pending','inflight')
                   AND a.account_id = m.account_id
                   AND json_extract(a.payload, '$.folderId') = m.folder_id
                   AND (m.uid <= json_extract(a.payload, '$.throughUid')
                        OR COALESCE(m.internal_date, m.date) < json_extract(a.payload, '$.before')))",
        )?
        .query_row(params![message_id], |r| r.get(0))?)
}

/// Whether the draft's latest edit still waits to reach the mail server.
pub fn draft_upload_waiting(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE kind = 'save_draft' AND state IN ('pending', 'inflight')
             AND (message_id = ?1 OR json_extract(payload, '$.draftId') = ?1))",
        params![draft_id],
        |row| row.get(0),
    )?)
}

/// Whether an upload of the draft is queued that hasn't started, and so takes
/// the draft's latest edit along.
pub fn draft_upload_queued(conn: &Connection, draft_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE kind = 'save_draft' AND state = 'pending' AND message_id = ?1)",
        params![draft_id],
        |row| row.get(0),
    )?)
}

/// Whether local intent may recreate or submit an Email that disappeared
/// remotely. Ordinary flag/move actions cannot resurrect a destroyed Email and
/// therefore must not keep a stale local row alive. Gmail and JMAP sync ask
/// for each message they update, so the statement stays prepared.
pub fn has_pending_remote_creation(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(
               SELECT 1 FROM pending_actions
               WHERE message_id=?1 AND state IN ('pending','inflight')
                 AND kind IN ('save_draft','send','append_sent')
             )",
        )?
        .query_row(params![message_id], |row| row.get(0))?)
}

/// The folders a message is in before a queued move and after it. A JMAP
/// move names them all. Gmail's, and those an older version queued, name the
/// one it leaves and the one it goes into.
pub fn move_sides(payload: &serde_json::Value) -> [HashSet<i64>; 2] {
    let side = |every: &str, one: &str| match payload[every].as_array() {
        Some(folders) => folders.iter().filter_map(|id| id.as_i64()).collect(),
        None => payload[one].as_i64().into_iter().collect(),
    };
    [
        side("srcFolderIds", "srcFolderId"),
        side("targetFolderIds", "targetFolderId"),
    ]
}

/// SQL over `pending_actions`: one that files a message in another folder.
const FILES_MAIL: &str = "kind IN ('archive','unarchive','trash','spam','not_spam','move','copy')";

/// The kinds of action that save a message on the server or take it away, and
/// don't only change one that is there.
const CHANGES_DRAFTS: [&str; 3] = ["save_draft", "delete_draft", "delete_permanently"];

/// Whether an action of this kind files a message in another folder.
pub fn files_mail(kind: &str) -> bool {
    matches!(
        kind,
        "archive" | "unarchive" | "trash" | "spam" | "not_spam" | "move" | "copy"
    )
}

/// SQL over `pending_actions`: one that changes a flag, a label or
/// another keyword of a message.
const MARKS_MAIL: &str =
    "kind IN ('mark_read','mark_unread','star','unstar','add_label','remove_label',
              'set_keyword','clear_keyword')";

/// Whether an action of this kind changes a flag, a label or another
/// keyword of a message.
pub fn marks_mail(kind: &str) -> bool {
    matches!(
        kind,
        "mark_read"
            | "mark_unread"
            | "star"
            | "unstar"
            | "add_label"
            | "remove_label"
            | "set_keyword"
            | "clear_keyword"
    )
}

/// When the last of the moves and copies of `message_id` that wait for a time
/// is due.
pub fn moves_due(conn: &Connection, message_id: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        &format!(
            "SELECT MAX(not_before) FROM pending_actions
             WHERE message_id = ?1 AND state = 'pending' AND {FILES_MAIL}"
        ),
        [message_id],
        |row| row.get(0),
    )?)
}

/// Put `deletion` off while a move or copy queued before it is yet to go
/// out: until then the server may not have the mail in Trash, or not where
/// else it goes. It comes due with that one's next try, and takes no other
/// action's turn before. Returns whether it waits.
pub fn wait_for_moves(conn: &Connection, deletion: &PendingAction) -> Result<bool> {
    let (of, id) = match deletion.kind.as_str() {
        "delete_permanently" => ("message_id = ?1", deletion.message_id),
        "empty_trash" => (
            "EXISTS (SELECT 1 FROM message_folders
                     WHERE folder_id = ?1 AND message_id = pending_actions.message_id)",
            deletion.payload["folderId"].as_i64(),
        ),
        _ => return Ok(false),
    };
    let next_try: Option<i64> = conn.query_row(
        &format!(
            "SELECT MAX(COALESCE(not_before, 0)) FROM pending_actions
             WHERE {of} AND account_id = ?2 AND state = 'pending' AND {FILES_MAIL}
               AND (created_at, id) < (?3, ?4)"
        ),
        params![id, deletion.account_id, deletion.created_at, deletion.id],
        |row| row.get(0),
    )?;
    let Some(next_try) = next_try else {
        return Ok(false);
    };
    conn.execute(
        "UPDATE pending_actions SET not_before = ?2 WHERE id = ?1",
        params![deletion.id, next_try],
    )?;
    Ok(true)
}

/// The mail that `deletions` leave alone, each message with its JMAP id: what
/// was moved or copied since, or put back since by an undo or by the server's
/// refusal, and what is on its way to another account.
pub fn filed_since(
    conn: &Connection,
    deletions: &[PendingAction],
) -> Result<HashMap<i64, Option<String>>> {
    let mut filed = HashMap::new();
    let mut note = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> Result<()> {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id, jmap_id FROM messages WHERE id IN ({sql})"
        ))?;
        for row in stmt.query_map(params, |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (id, jmap_id) = row?;
            filed.insert(id, jmap_id);
        }
        Ok(())
    };
    for deletion in deletions {
        // The clean-up can queue thousands, each for one message.
        let (of, id) = match deletion.message_id {
            Some(message_id) => ("message_id", message_id),
            None => ("account_id", deletion.account_id),
        };
        note(
            &format!(
                "SELECT message_id FROM pending_actions
                 WHERE {of} = ?1 AND {FILES_MAIL}
                   AND (state IN ('pending','inflight') OR (state = 'done' AND id > ?2)
                        OR (state IN ('failed','cancelled') AND finished_at >= ?3))"
            ),
            params![id, deletion.id, deletion.created_at],
        )?;
    }
    note("SELECT source_message_id FROM mail_transfers", &[])?;
    Ok(filed)
}

/// The folders of a JMAP message that its queued moves and copies decide on:
/// those they take it out of or put it in, and Trash and Spam where it isn't
/// in them, as mail filed elsewhere is no longer thrown away. A move that was
/// given up while a later one waited isn't taken back, so it counts too. Of
/// the others the server knows best.
pub fn jmap_moved_between(conn: &Connection, message_id: i64) -> Result<HashSet<i64>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT payload FROM pending_actions
         WHERE message_id = ?1 AND {FILES_MAIL}
           AND (state IN ('pending','inflight')
                OR (state = 'failed' AND kind != 'copy' AND finished_at >= (
                      SELECT MIN(created_at) FROM pending_actions
                      WHERE message_id = ?1 AND state IN ('pending','inflight')
                        AND {FILES_MAIL} AND kind != 'copy')))"
    ))?;
    let payloads = stmt.query_map(params![message_id], |row| {
        parse_json_column::<serde_json::Value>(&row.get::<_, String>(0)?, 0)
    })?;
    let mut folders = HashSet::new();
    for payload in payloads {
        let payload = payload?;
        let [before, after] = move_sides(&payload);
        folders.extend(&before ^ &after);
        // Where it goes counts even when it was there already.
        folders.extend(payload["targetFolderId"].as_i64());
    }
    if folders.is_empty() {
        return Ok(folders);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT f.id FROM messages m JOIN folders f ON f.account_id = m.account_id
         WHERE m.id = ?1 AND f.role IN ('trash','spam') AND f.id IS NOT m.folder_id
           AND f.id NOT IN (SELECT folder_id FROM message_folders WHERE message_id = m.id)",
    )?;
    for folder in stmt.query_map(params![message_id], |row| row.get(0))? {
        folders.insert(folder?);
    }
    Ok(folders)
}

/// Note that the server may have the message elsewhere by now than it had
/// when these moves were queued: taking one back then tells it, even one
/// that still waits.
pub fn note_server_moved(conn: &Connection, message_id: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE pending_actions
             SET payload = json_set(payload, '$.serverMoved', json('true'))
             WHERE message_id = ?1 AND state IN ('pending','inflight') AND {FILES_MAIL}"
        ),
        params![message_id],
    )?;
    Ok(())
}

/// SQL over `pending_actions`: the payload of a change to mail that the server
/// may have made, though its answer never came (#1365). Taking it back then
/// tells the server the opposite, even while the change itself waits.
///
/// `lookFirst` is for Exchange accounts, whose worker finds out where the
/// server has the message before it moves it (see
/// `crate::queue::exchange_changes`). `twins` are the messages with the same
/// Message-ID that were here before the move, so none of them is the one that
/// moved. A later try keeps them, as a sync can have brought that one since.
fn may_have_run_sql() -> String {
    format!(
        "CASE
           WHEN {FILES_MAIL} THEN json_set(payload, '$.serverMoved', json('true'),
             '$.lookFirst', json('true'),
             '$.twins', CASE
               WHEN json_extract(payload, '$.lookFirst') = 1
               THEN json(COALESCE(json_extract(payload, '$.twins'), '[]'))
               ELSE json((SELECT json_group_array(twin.id)
                          FROM messages own JOIN messages twin
                            ON twin.account_id = own.account_id
                           AND twin.message_id = own.message_id AND twin.id <> own.id
                          WHERE own.id = pending_actions.message_id AND own.message_id <> ''))
             END)
           WHEN {MARKS_MAIL} THEN json_set(payload, '$.serverMarked', json('true'))
           ELSE payload END"
    )
}

/// Note that the server may have made the change `id`, whose answer never came
/// (see [`may_have_run_sql`]).
pub fn note_may_have_run(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE pending_actions SET payload = {} WHERE id = ?1",
            may_have_run_sql()
        ),
        params![id],
    )?;
    Ok(())
}

/// Whether any waiting move of `message_id` has to look for it on the server
/// before it goes out (see [`may_have_run_sql`]).
pub fn has_unsure_move(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT EXISTS (
               SELECT 1 FROM pending_actions
               WHERE message_id = ?1 AND state IN ('pending', 'inflight') AND {FILES_MAIL}
                 AND kind <> 'copy' AND json_extract(payload, '$.lookFirst') = 1)"
        ))?
        .query_row(params![message_id], |row| row.get(0))?)
}

/// It is known now where the server has the message of the move `id`.
pub fn forget_unsure(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_remove(payload, '$.lookFirst', '$.twins')
         WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Fields whose optimistic JMAP values must win while the corresponding
/// remote mutation is active. Keeping these guards separate prevents a star
/// action from accidentally suppressing an unrelated remote mailbox move.
pub fn jmap_reconciliation_guards(conn: &Connection, message_id: i64) -> Result<(bool, bool)> {
    Ok(conn.query_row(
        &format!(
            "SELECT
           EXISTS(SELECT 1 FROM pending_actions
                  WHERE message_id=?1 AND state IN ('pending','inflight')
                    AND {MARKS_MAIL}),
           EXISTS(SELECT 1 FROM pending_actions
                  WHERE message_id=?1 AND state IN ('pending','inflight')
                    AND kind IN ('archive','unarchive','trash','spam','not_spam','move','copy'))"
        ),
        params![message_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

/// Finished actions are kept this long for undo history.
pub const KEEP_FINISHED_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The most actions [`gc`] forgets in one write, as other writes wait for it.
const GC_AT_ONCE: usize = 2000;

/// Forget actions done or cancelled before `older_than_ms`, up to
/// [`GC_AT_ONCE`] of them, and tell whether more may be left. So go deletions
/// for good that failed: the clean-up of Trash and Junk asks a server that
/// turned them down again then (`cleanup::keeps_old_mail`). A calendar's
/// change that gave way to a newer one notes no time, so it counts from when
/// it was queued. The save that a send stopped stays with the send, which can
/// still be taken back ([`save_again`]).
pub fn gc(conn: &Connection, older_than_ms: i64) -> Result<bool> {
    let forgotten = conn.execute(
        "DELETE FROM pending_actions
         WHERE id IN (SELECT id FROM pending_actions a
                      WHERE (state IN ('done','cancelled')
                             OR (state = 'failed' AND kind = 'delete_permanently'))
                        AND COALESCE(finished_at, created_at) < ?1
                        AND NOT (kind = 'save_draft' AND state = 'cancelled'
                                 AND EXISTS (SELECT 1 FROM pending_actions s
                                             WHERE s.message_id = a.message_id AND s.kind = 'send'
                                               AND s.state IN ('pending','inflight','failed'))
                                 AND NOT EXISTS (SELECT 1 FROM pending_actions s
                                                 WHERE s.message_id = a.message_id
                                                   AND s.kind = 'save_draft' AND s.id > a.id))
                      LIMIT ?2)",
        params![older_than_ms, GC_AT_ONCE as i64],
    )?;
    Ok(forgotten == GC_AT_ONCE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    #[test]
    fn a_cancel_the_server_never_heard_of_leaves_the_send_held() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let send = enqueue(
            &conn,
            1,
            "send",
            None,
            None,
            &serde_json::json!({"draftId": 9, "scheduled": true, "sendAt": 5_000}),
            Some(1_000),
        )
        .unwrap();
        // Not held by the server yet: nothing to cancel there.
        assert!(!request_unsend(&conn, send, 2_000).unwrap());
        hold_on_server(&conn, send, "S1", "E1").unwrap();
        assert!(is_held_on_server(&conn, send).unwrap());
        assert_eq!(held_submissions(&conn, 1).unwrap()[0].send_at, 5_000);

        assert!(request_unsend(&conn, send, 2_000).unwrap());
        let held = &held_submissions(&conn, 1).unwrap()[0];
        assert!(held.unsend);
        assert_eq!(due(&conn, 1, 2_000, 10).unwrap().len(), 1, "due at once");

        assert!(withdraw_unsend(&conn, send).unwrap());
        assert!(!held_submissions(&conn, 1).unwrap()[0].unsend);
        assert!(
            due(&conn, 1, i64::MAX - 1, 10).unwrap().is_empty(),
            "held again"
        );
        assert!(!withdraw_unsend(&conn, send).unwrap());
    }

    /// A draft whose send was cancelled is still a draft. One that is being
    /// sent, was sent, or was sent by another device went out.
    #[test]
    fn a_draft_went_out_unless_its_send_waits_or_was_cancelled() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (thread, draft) = testutil::seed_message(&conn, "me@test.dev", "Plan", false);
        conn.execute("UPDATE messages SET is_draft = 1", [])
            .unwrap();
        let payload = serde_json::json!({"scheduled": true});
        let send = || {
            let (draft, thread) = (Some(draft), Some(thread));
            enqueue(&conn, 1, "send", draft, thread, &payload, Some(1)).unwrap()
        };
        let gone_out = || {
            let one = went_out(&conn, draft).unwrap();
            assert_eq!(one, Some(last_scheduled_went_out(&conn, thread).unwrap()));
            one.unwrap()
        };
        assert!(!gone_out(), "never scheduled");
        send();
        assert!(!gone_out(), "it waits");
        cancel_draft_send(&conn, draft, 5).unwrap();
        assert!(!gone_out(), "cancelled");
        // Another device sent it, and the draft is still here.
        conn.execute(
            "INSERT INTO synced_sends (sync_id, account_id, message_id, send_at, origin, state,
                                       updated_at)
             SELECT printf('%032x', 1), account_id, message_id, 1, 'other', 'sent', 1
             FROM messages",
            [],
        )
        .unwrap();
        assert!(gone_out(), "sent by another device");
        conn.execute("DELETE FROM synced_sends", []).unwrap();
        let action = send();
        assert!(try_claim(&conn, action).unwrap());
        assert!(gone_out(), "being sent");
        set_state(&conn, action, "done", None).unwrap();
        conn.execute("UPDATE messages SET is_draft = 0", [])
            .unwrap();
        assert!(gone_out(), "sent");
        assert_eq!(went_out(&conn, draft + 1).unwrap(), None);

        // A later one of the conversation was cancelled, and its draft is gone.
        let (_, later) = testutil::seed_message(&conn, "me@test.dev", "Plan", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, is_draft = 1 WHERE id = ?2",
            params![thread, later],
        )
        .unwrap();
        let action = enqueue(
            &conn,
            1,
            "send",
            Some(later),
            Some(thread),
            &payload,
            Some(1),
        )
        .unwrap();
        assert!(try_cancel(&conn, action).unwrap());
        crate::db::repo::messages::delete(&conn, later).unwrap();
        assert!(
            !last_scheduled_went_out(&conn, thread).unwrap(),
            "the draft is gone"
        );
    }

    #[test]
    fn the_calendar_store_claims_its_actions() {
        // Its own queue, without the mail database's shared sends.
        let conn = testutil::calendar_conn();
        conn.execute(
            "INSERT INTO pending_actions (id, account_id, kind, created_at)
             VALUES (1, 1, 'cal_put', 0)",
            [],
        )
        .unwrap();
        assert!(try_claim(&conn, 1).unwrap());
        // Nor does it have folders.
        set_state(&conn, 1, "failed", Some("refused")).unwrap();
    }

    #[test]
    fn an_action_stuck_in_the_past_does_not_hide_later_ones() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let empty = serde_json::json!({});
        // Due long ago, on an account that cannot run it.
        enqueue(&conn, 1, "mark_read", None, None, &empty, Some(100)).unwrap();
        enqueue(&conn, 1, "send", None, None, &empty, Some(5_000)).unwrap();
        assert_eq!(mail_due_between(&conn, 0, 200).unwrap(), [1]);
        // Nudged for it already: nothing new until the send comes due.
        assert!(mail_due_between(&conn, 200, 4_000).unwrap().is_empty());
        assert_eq!(mail_due_between(&conn, 4_000, 6_000).unwrap(), [1]);
    }

    #[test]
    fn retrying_a_series_and_a_date_keeps_the_users_order() {
        for (first, last) in [(None, Some(100)), (Some(100), None)] {
            let conn = testutil::calendar_conn();
            let answer = |event: i64, date: Option<i64>| {
                let mut payload = serde_json::json!({ "eventId": event });
                if let Some(date) = date {
                    payload["occurrence"] = date.into();
                }
                enqueue(&conn, 1, "cal_answer", None, None, &payload, None).unwrap()
            };
            let due = |now| {
                due_calendar(&conn, 1, now, 50)
                    .unwrap()
                    .into_iter()
                    .map(|a| a.id)
                    .collect::<Vec<_>>()
            };
            let older = answer(7, first);
            let newer = answer(7, last);
            let other = answer(8, None);
            conn.execute("UPDATE pending_actions SET created_at = 0", [])
                .unwrap();
            assert_eq!(due(0), [older, newer, other]);
            assert!(try_claim(&conn, older).unwrap());
            assert!(!try_claim(&conn, newer).unwrap(), "still in flight");
            assert_eq!(due(0), [other]);
            bump_attempt(&conn, older, 300, "busy").unwrap();
            assert!(!try_claim(&conn, newer).unwrap(), "stale batch");
            assert_eq!(due(299), [other]);
            assert!(try_claim(&conn, other).unwrap());
            set_state(&conn, other, "done", None).unwrap();
            assert_eq!(due(300), [older, newer]);
            assert!(try_claim(&conn, older).unwrap());
            set_state(&conn, older, "done", None).unwrap();
            assert!(try_claim(&conn, newer).unwrap());
            set_state(&conn, newer, "done", None).unwrap();
            assert!(due(500).is_empty());
        }
    }

    #[test]
    fn answers_to_independent_dates_and_a_terminal_failure_do_not_block() {
        let conn = testutil::calendar_conn();
        let answer = |date: Option<i64>| {
            let payload = serde_json::json!({ "eventId": 7, "occurrence": date });
            enqueue(&conn, 1, "cal_answer", None, None, &payload, None).unwrap()
        };
        let first = answer(Some(100));
        let second = answer(Some(200));
        assert!(try_claim(&conn, first).unwrap());
        defer_offline(&conn, first, 5000, "offline").unwrap();
        assert!(try_claim(&conn, second).unwrap());
        set_state(&conn, second, "done", None).unwrap();
        let series = answer(None);
        assert!(!try_claim(&conn, series).unwrap());
        set_state(&conn, first, "failed", Some("no longer invited")).unwrap();
        assert!(try_claim(&conn, series).unwrap());
    }

    #[test]
    fn a_waiting_answer_gives_way_to_a_newer_one_for_the_same_dates() {
        let conn = testutil::calendar_conn();
        let answer = |event: i64, occurrence: Option<i64>| {
            let mut payload = serde_json::json!({ "eventId": event });
            if let Some(occurrence) = occurrence {
                payload["occurrence"] = occurrence.into();
            }
            enqueue(&conn, 1, "cal_answer", None, None, &payload, None).unwrap()
        };
        let sent = answer(7, Some(300));
        assert!(try_claim(&conn, sent).unwrap());
        let (whole, first, second, other) = (
            answer(7, None),
            answer(7, Some(100)),
            answer(7, Some(200)),
            answer(8, None),
        );
        assert_eq!(cancel_waiting_answers(&conn, 7, Some(100)).unwrap(), 1);
        assert_eq!(cancel_waiting_answers(&conn, 7, None).unwrap(), 2);
        let state = |id: i64| -> String {
            conn.query_row(
                "SELECT state FROM pending_actions WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            [state(whole), state(first), state(second), state(other)],
            ["cancelled", "cancelled", "cancelled", "pending"]
        );
        // The server may have one that is on its way already.
        assert_eq!(state(sent), "inflight");

        // The clean-up forgets those that gave way, once they are old.
        let left = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row.get(0))
                .unwrap()
        };
        gc(&conn, now_ms() - KEEP_FINISHED_MS).unwrap();
        assert_eq!(left(), 5);
        gc(&conn, now_ms() + 1).unwrap();
        assert_eq!(left(), 2);
    }

    #[test]
    fn the_clean_up_takes_only_long_finished_actions_a_part_at_a_time() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (long_ago, cutoff) = (1, 100);
        // Those that stay come first, so each part looks past them.
        for (state, finished_at) in [
            ("done", Some(cutoff)),
            ("cancelled", Some(cutoff)),
            ("failed", Some(long_ago)),
            ("pending", None),
            ("inflight", None),
        ] {
            conn.execute(
                "INSERT INTO pending_actions (account_id, kind, state, created_at, finished_at)
                 VALUES (1, 'mark_read', ?1, ?2, ?3)",
                params![state, long_ago, finished_at],
            )
            .unwrap();
        }
        let part = GC_AT_ONCE as i64;
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO pending_actions (account_id, kind, state, created_at, finished_at)
             SELECT 1, 'mark_read', iif(i % 2, 'done', 'cancelled'), ?2, ?2 FROM n",
            params![2 * part + 1, long_ago],
        )
        .unwrap();
        let left = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row.get(0))
                .unwrap()
        };

        assert!(gc(&conn, cutoff).unwrap());
        assert_eq!(left(), 5 + part + 1);
        assert!(gc(&conn, cutoff).unwrap());
        assert_eq!(left(), 5 + 1);
        assert!(!gc(&conn, cutoff).unwrap());
        assert_eq!(left(), 5);
    }

    /// A draft in an account of the kind `protocol`, and its saves in
    /// `states`, oldest first.
    fn draft_with_saves(conn: &Connection, protocol: &str, states: &[&str]) -> i64 {
        testutil::seed_account(conn);
        conn.execute(
            "UPDATE accounts SET mail_protocol = ?1,
                    provider = CASE ?1 WHEN 'gmail' THEN 'gmail' ELSE provider END",
            [protocol],
        )
        .unwrap();
        let (_, draft) = testutil::seed_message(conn, "me@test.dev", "Plans", false);
        conn.execute(
            "UPDATE messages SET is_draft = 1, body_state = 'cached'",
            [],
        )
        .unwrap();
        for state in states {
            conn.execute(
                "INSERT INTO pending_actions
                   (account_id, kind, message_id, state, created_at, finished_at)
                 VALUES (1, 'save_draft', ?1, ?2, 1, 1)",
                params![draft, state],
            )
            .unwrap();
        }
        draft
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

    #[test]
    fn a_send_taken_back_saves_its_draft_unless_the_server_has_the_text() {
        for (protocol, saves, protects, waiting) in [
            ("gmail", &["cancelled"][..], false, 1),
            ("jmap", &["done", "cancelled"], false, 1),
            ("gmail", &["failed"], false, 1),
            ("gmail", &["cancelled", "done"], false, 0),
            ("gmail", &["cancelled", "pending"], false, 1),
            ("gmail", &[], false, 0),
            ("gmail", &["cancelled"], true, 0),
            ("imap", &["cancelled"], false, 0),
        ] {
            let conn = testutil::conn();
            let draft = draft_with_saves(&conn, protocol, saves);
            if protects {
                let account = super::super::accounts::get_config(&conn, 1).unwrap();
                let mut settings = account.unwrap().settings;
                settings.security.sign_by_default = true;
                super::super::accounts::set_settings(&conn, 1, &settings).unwrap();
            }
            let payload = serde_json::json!({ "draftId": draft });
            let send = || enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
            let case = format!("{protocol} {saves:?} {protects}");

            assert!(take_back(&conn, send()).unwrap());
            assert_eq!(waiting_saves(&conn), waiting, "{case}");
            conn.execute("DELETE FROM pending_actions WHERE state = 'pending'", [])
                .unwrap();
            send();
            assert!(cancel_draft_send(&conn, draft, 5).unwrap().is_some());
            assert_eq!(waiting_saves(&conn), waiting, "{case}");
        }
    }

    /// A save made the draft anew while its send waits. That stays known when
    /// the send gets another time. Taken back, the draft gets a Message-ID of
    /// its own and is saved with it.
    #[test]
    fn a_draft_made_anew_stays_in_doubt_until_its_message_id_changes() {
        let conn = testutil::conn();
        let draft = draft_with_saves(&conn, "jmap", &["done"]);
        let id = || -> String {
            let sql = "SELECT message_id FROM messages WHERE id = ?1";
            conn.query_row(sql, [draft], |row| row.get(0)).unwrap()
        };
        conn.execute(
            "UPDATE messages SET message_id = 'plans@test.dev', jmap_id = 'E1',
                                 internal_date = date
             WHERE id = ?1",
            [draft],
        )
        .unwrap();
        let payload = serde_json::json!({ "draftId": draft });
        let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
        assert!(!may_have_newer_text(&conn, draft).unwrap());
        assert!(note_made_anew(&conn, draft).unwrap());
        assert!(!note_made_anew(&conn, draft).unwrap(), "noted already");
        assert!(may_have_newer_text(&conn, draft).unwrap());
        for state in ["pending", "failed"] {
            set_state(&conn, send, state, None).unwrap();
            queue_send_again(&conn, send, 2_000, &payload).unwrap();
            assert!(may_have_newer_text(&conn, draft).unwrap(), "{state}");
        }

        assert!(take_back(&conn, send).unwrap());
        assert_ne!(id(), "plans@test.dev");
        assert_eq!(waiting_saves(&conn), 1);
        let kept: (String, Option<i64>) = conn
            .query_row(
                "SELECT jmap_id, internal_date FROM messages WHERE id = ?1",
                [draft],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(kept, ("E1".to_owned(), None));
        conn.execute("UPDATE pending_actions SET state = 'done'", [])
            .unwrap();
        queue_send_again(&conn, send, 0, &payload).unwrap();
        assert!(!may_have_newer_text(&conn, draft).unwrap());
    }

    /// Without a send that waits, the save itself keeps the doubt, for the saves
    /// after it and for a send that is queued later. What a later save removes
    /// itself says nothing about it.
    #[test]
    fn a_draft_scheduled_after_it_was_made_anew_is_in_doubt() {
        let conn = testutil::conn();
        let draft = draft_with_saves(&conn, "jmap", &["done"]);
        conn.execute(
            "UPDATE messages SET message_id = 'plans@test.dev', jmap_id = 'E1' WHERE id = ?1",
            [draft],
        )
        .unwrap();
        assert!(!note_made_anew(&conn, draft).unwrap(), "no save runs");
        let first = queue_save(&conn, 1, draft, None, None).unwrap();
        set_state(&conn, first, "inflight", None).unwrap();
        assert!(note_made_anew(&conn, draft).unwrap());
        set_state(&conn, first, "done", None).unwrap();
        let payload = serde_json::json!({ "draftId": draft });
        let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
        assert!(may_have_newer_text(&conn, draft).unwrap());

        let second = queue_save(&conn, 1, draft, None, None).unwrap();
        set_state(&conn, second, "inflight", None).unwrap();
        assert!(!note_made_anew(&conn, draft).unwrap(), "noted already");
        set_state(&conn, second, "done", None).unwrap();
        assert!(may_have_newer_text(&conn, draft).unwrap());

        // The server has the draft under that Message-ID, so it is saved over it.
        assert_eq!(
            crate::db::repo::sent_drafts::end_waiting(&conn, draft).unwrap(),
            Some(send)
        );
        assert_eq!(waiting_saves(&conn), 1);
        conn.execute("UPDATE pending_actions SET state = 'done'", [])
            .unwrap();
        assert!(!may_have_newer_text(&conn, draft).unwrap());
    }

    /// The person typed on, so the next save waits already when the one that runs
    /// notes its doubt. A send that is queued after both finds it.
    #[test]
    fn a_save_that_waits_keeps_the_doubt_of_the_one_that_runs() {
        for forgotten in [false, true] {
            let conn = testutil::conn();
            let draft = draft_with_saves(&conn, "jmap", &["inflight", "pending"]);
            conn.execute(
                "UPDATE messages SET message_id = 'plans@test.dev', jmap_id = 'E1' WHERE id = ?1",
                [draft],
            )
            .unwrap();
            assert!(note_made_anew(&conn, draft).unwrap());
            if forgotten {
                forget_made_anew(&conn, draft).unwrap();
            }
            conn.execute("UPDATE pending_actions SET state = 'done'", [])
                .unwrap();
            let payload = serde_json::json!({ "draftId": draft });
            enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
            assert_eq!(may_have_newer_text(&conn, draft).unwrap(), !forgotten);
        }
    }

    #[test]
    fn a_save_after_one_that_never_got_there_stays_beside_the_servers() {
        for (saves, beside) in [
            (&["cancelled"][..], true),
            (&["failed"], true),
            (&["done"], false),
            (&["pending"], false),
            (&[], false),
        ] {
            let conn = testutil::conn();
            let draft = draft_with_saves(&conn, "gmail", saves);
            // The next edit's save takes that over from one that waits.
            for _ in 0..2 {
                let save = queue_save(&conn, 1, draft, None, None).unwrap();
                let payload = get(&conn, save).unwrap().unwrap().payload;
                assert_eq!(
                    payload["beside"].as_bool() == Some(true),
                    beside,
                    "{saves:?}"
                );
            }
        }
    }

    /// A send leaves the other version after a save that failed or that was to
    /// leave it, and after a send that failed before the server got the text.
    #[test]
    fn a_send_after_one_that_never_got_there_stays_beside_the_servers() {
        let conn = testutil::conn();
        let draft = draft_with_saves(&conn, "gmail", &["done"]);
        let payload = serde_json::json!({ "draftId": draft });
        let stopped = || {
            let save = queue_save(&conn, 1, draft, None, None).unwrap();
            set_state(&conn, save, "cancelled", None).unwrap();
        };
        assert!(!sends_beside(&conn, draft).unwrap());
        stopped();
        assert!(!sends_beside(&conn, draft).unwrap());
        let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
        queue_send_again(&conn, send, 0, &payload).unwrap();
        assert!(!sends_beside(&conn, draft).unwrap(), "only moved");
        set_state(&conn, send, "failed", None).unwrap();
        queue_send_again(&conn, send, 0, &payload).unwrap();
        assert!(sends_beside(&conn, draft).unwrap());
        saves_are_up(&conn, draft).unwrap();
        assert!(!sends_beside(&conn, draft).unwrap());
        set_state(&conn, send, "done", None).unwrap();

        let save = queue_save(&conn, 1, draft, None, None).unwrap();
        set_state(&conn, save, "failed", None).unwrap();
        assert!(sends_beside(&conn, draft).unwrap());
        stopped();
        assert!(sends_beside(&conn, draft).unwrap());
    }

    #[test]
    fn a_save_that_a_send_stopped_is_kept_while_that_send_waits() {
        let conn = testutil::conn();
        let draft = draft_with_saves(&conn, "gmail", &["cancelled", "cancelled"]);
        let payload = serde_json::json!({ "draftId": draft });
        let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, Some(9)).unwrap();
        gc(&conn, 1_000).unwrap();
        assert!(!text_is_only_here(&conn, draft).unwrap());
        assert!(take_back(&conn, send).unwrap());
        assert_eq!(waiting_saves(&conn), 1);

        // The server has the text by the newest save, whose earlier ones go
        // no later than it does.
        let conn = testutil::conn();
        let draft = draft_with_saves(&conn, "gmail", &["cancelled", "done"]);
        let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, Some(9)).unwrap();
        gc(&conn, 1_000).unwrap();
        assert!(take_back(&conn, send).unwrap());
        assert_eq!(waiting_saves(&conn), 0);
    }

    #[test]
    fn a_draft_its_server_holds_for_a_send_is_saved_there() {
        let conn = testutil::conn();
        let draft = draft_with_saves(&conn, "jmap", &["cancelled"]);
        let payload = serde_json::json!({ "draftId": draft });
        let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
        hold_on_server(&conn, send, "S1", "E1").unwrap();
        set_state(&conn, send, "cancelled", None).unwrap();
        assert!(!text_is_only_here(&conn, draft).unwrap());
    }

    #[test]
    fn an_action_counts_as_tried_once_it_ended_or_failed_once() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let action = || {
            enqueue(
                &conn,
                1,
                "archive",
                None,
                None,
                &serde_json::json!({}),
                None,
            )
            .unwrap()
        };
        let (waiting, inflight, done, failed, retrying) =
            (action(), action(), action(), action(), action());
        conn.execute_batch(&format!(
            "UPDATE pending_actions SET state = 'inflight' WHERE id = {inflight};
             UPDATE pending_actions SET state = 'done' WHERE id = {done};
             UPDATE pending_actions SET state = 'failed', last_error = 'refused' WHERE id = {failed};
             UPDATE pending_actions SET last_error = 'offline', not_before = 9 WHERE id = {retrying};"
        ))
        .unwrap();

        assert_eq!(untried(&conn, &[waiting, inflight]).unwrap(), 2);
        assert_eq!(untried(&conn, &[done, failed, retrying]).unwrap(), 0);
        // One that is gone was tried, by whoever removed it.
        assert_eq!(untried(&conn, &[999]).unwrap(), 0);
    }

    #[test]
    fn due_is_stable_and_has_due_ignores_future_and_calendar_actions() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);

        let later = enqueue(&conn, 1, "star", None, None, &serde_json::json!({}), None).unwrap();
        let first = enqueue(
            &conn,
            1,
            "archive",
            None,
            None,
            &serde_json::json!({}),
            None,
        )
        .unwrap();
        let future = enqueue(
            &conn,
            1,
            "trash",
            None,
            None,
            &serde_json::json!({}),
            Some(20_000),
        )
        .unwrap();
        let calendar = enqueue(
            &conn,
            1,
            "cal_create",
            None,
            None,
            &serde_json::json!({}),
            None,
        )
        .unwrap();

        // Force the same timestamp to exercise the id tie-breaker.
        conn.execute(
            "UPDATE pending_actions SET created_at = 1 WHERE id IN (?1, ?2)",
            params![later, first],
        )
        .unwrap();

        let ids: Vec<i64> = due(&conn, 1, 10_000, 20)
            .unwrap()
            .into_iter()
            .map(|action| action.id)
            .collect();
        assert_eq!(ids, vec![later, first]);
        assert!(has_due(&conn, 1, 10_000).unwrap());

        set_state(&conn, later, "done", None).unwrap();
        set_state(&conn, first, "done", None).unwrap();
        assert!(!has_due(&conn, 1, 10_000).unwrap());
        assert!(has_due(&conn, 1, 20_000).unwrap());

        let calendar_due = due_calendar(&conn, 1, 10_000, 20).unwrap();
        assert_eq!(calendar_due.len(), 1);
        assert_eq!(calendar_due[0].id, calendar);
        assert_eq!(future, due(&conn, 1, 20_000, 20).unwrap()[0].id);
    }

    fn set_protocol(conn: &Connection, protocol: &str) {
        conn.execute(
            "UPDATE accounts SET mail_protocol = ?1,
                                 provider = iif(?1 = 'gmail', 'gmail', 'generic')",
            [protocol],
        )
        .unwrap();
    }

    /// A change waits for an older one that it depends on, both when that one
    /// waits for its next try and when it fails in the same pass.
    #[test]
    fn a_change_waits_for_an_older_one_to_its_message() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let message = |subject| testutil::seed_message(&conn, "a@test.dev", subject, false).1;
        let (plans, lunch) = (message("plans"), message("lunch"));
        let queue = |kind, message, label: i64| {
            let payload = serde_json::json!({ "labelId": label, "keyword": "$muted" });
            enqueue(&conn, 1, kind, Some(message), None, &payload, None).unwrap()
        };
        for (protocol, older, newer, waits) in [
            ("imap", ("archive", 0), ("unarchive", 0), true),
            ("imap", ("archive", 0), ("mark_read", 0), true),
            ("imap", ("archive", 0), ("delete_permanently", 0), false),
            ("imap", ("mark_read", 0), ("mark_unread", 0), true),
            ("imap", ("mark_read", 0), ("star", 0), false),
            ("imap", ("mark_read", 0), ("archive", 0), false),
            ("imap", ("unstar", 0), ("star", 0), true),
            ("imap", ("add_label", 7), ("remove_label", 7), true),
            ("imap", ("add_label", 7), ("add_label", 8), false),
            ("imap", ("remove_label", 7), ("move", 0), false),
            ("imap", ("set_keyword", 0), ("clear_keyword", 0), true),
            ("jmap", ("set_keyword", 0), ("clear_keyword", 0), true),
            ("jmap", ("set_keyword", 0), ("mark_read", 0), false),
            ("gmail", ("remove_label", 7), ("move", 0), true),
            ("jmap", ("mark_read", 0), ("mark_unread", 0), true),
            ("jmap", ("archive", 0), ("mark_read", 0), false),
            ("jmap", ("archive", 0), ("unarchive", 0), false),
        ] {
            let case = format!("{protocol}, {older:?}, {newer:?}");
            set_protocol(&conn, protocol);
            conn.execute("DELETE FROM pending_actions", []).unwrap();
            let first = queue(older.0, plans, older.1);
            let other = queue(newer.0, lunch, newer.1);
            let second = queue(newer.0, plans, newer.1);
            let ids = |now| {
                let due = due(&conn, 1, now, 10).unwrap();
                assert_eq!(due_except_send(&conn, 1, now, 10).unwrap().len(), due.len());
                due.iter().map(|action| action.id).collect::<Vec<_>>()
            };
            assert_eq!(ids(1_000), [first, other, second], "{case}");
            bump_attempt(&conn, first, 2_000, "server error").unwrap();
            let due_now = if waits {
                vec![other]
            } else {
                vec![other, second]
            };
            assert_eq!(ids(1_000), due_now, "{case}");
            assert_eq!(ids(2_000), [first, other, second], "{case}");
            assert!(try_claim(&conn, other).unwrap(), "{case}");
            assert_eq!(try_claim(&conn, second).unwrap(), !waits, "{case}");
            assert!(!has_due(&conn, 1, 1_000).unwrap(), "{case}");
            assert!(try_claim(&conn, first).unwrap(), "{case}");
            set_state(&conn, first, "done", None).unwrap();
            assert_eq!(try_claim(&conn, second).unwrap(), waits, "{case}");
        }
    }

    /// Whatever waits for its next try, what is due can go out.
    #[test]
    fn a_change_that_is_due_can_be_claimed() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, message) = testutil::seed_message(&conn, "a@test.dev", "plans", false);
        let changes = [
            ("archive", 0),
            ("mark_read", 0),
            ("star", 0),
            ("add_label", 7),
            ("add_label", 8),
        ];
        for protocol in ["imap", "gmail", "jmap"] {
            set_protocol(&conn, protocol);
            for case in 0..125 {
                let three = [case / 25, case / 5 % 5, case % 5].map(|at| changes[at]);
                conn.execute("DELETE FROM pending_actions", []).unwrap();
                let queued = three.map(|(kind, label)| {
                    let payload = serde_json::json!({ "labelId": label });
                    enqueue(&conn, 1, kind, Some(message), None, &payload, None).unwrap()
                });
                bump_attempt(&conn, queued[0], 2_000, "server error").unwrap();
                for action in due(&conn, 1, 1_000, 10).unwrap() {
                    let claimed = try_claim(&conn, action.id).unwrap();
                    assert!(claimed, "{protocol}, {three:?}, {}", action.kind);
                }
            }
        }
    }

    #[test]
    fn only_what_the_server_gets_now_is_under_way() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, message) = testutil::seed_message(&conn, "sender@test.dev", "Plans", false);
        let now = now_ms();
        let week = now + 7 * 24 * 60 * 60 * 1000;
        let queue = |kind: &str, not_before: Option<i64>| {
            let payload = serde_json::json!({});
            enqueue(&conn, 1, kind, Some(message), None, &payload, not_before).unwrap()
        };
        let account_is = |state: &str| {
            conn.execute("UPDATE accounts SET sync_state = ?1", [state])
                .unwrap();
        };
        let busy = || any_under_way(&conn, now).unwrap();
        assert!(!busy());

        // Scheduled for next week, or held for Flectar Mail Sync, until its
        // time comes.
        for later in [week, HELD] {
            let send = queue("send", Some(later));
            assert!(!busy());
            assert!(any_under_way(&conn, later).unwrap());
            set_state(&conn, send, "inflight", None).unwrap();
            assert!(busy());
            set_state(&conn, send, "done", None).unwrap();
            assert!(!busy());
        }

        // One that waits for its next try, and one that waits for that one.
        let read = queue("mark_read", None);
        assert!(busy());
        bump_attempt(&conn, read, week, "busy").unwrap();
        assert!(!busy());
        let unread = queue("mark_unread", None);
        assert!(!busy());
        set_state(&conn, read, "done", None).unwrap();
        assert!(busy());

        // Due, but its account can't reach the server.
        for state in ["offline", "needs_reauth", "throttled"] {
            account_is(state);
            assert!(!busy(), "{state}");
        }
        set_state(&conn, unread, "inflight", None).unwrap();
        assert!(busy());
        set_state(&conn, unread, "done", None).unwrap();
        account_is("idle");

        // An Empty Trash waits for a move out of Trash queued after it. The
        // move counts while it is due. Once it is for later, neither counts.
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Trash', 'trash')",
            [],
        )
        .unwrap();
        let empty = enqueue_empty_trash(&conn, 1, 2).unwrap();
        assert!(busy());
        let payload = serde_json::json!({ "srcFolderId": 2 });
        let moved = enqueue(&conn, 1, "move", Some(message), None, &payload, None).unwrap();
        assert!(busy());
        bump_attempt(&conn, moved, week, "busy").unwrap();
        assert!(!busy());
        set_state(&conn, moved, "done", None).unwrap();
        assert!(busy());
        set_state(&conn, empty, "done", None).unwrap();

        // The calendar's changes never counted.
        queue("cal_put", None);
        assert!(!busy());
    }

    /// Mail that is only on this device is in its new folder as soon as it is
    /// moved, and goes with it.
    #[test]
    fn mail_moves_into_a_folder_only_on_a_server() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path) VALUES (2, 1, 'Trips')",
            [],
        )
        .unwrap();
        let (_, plans) = testutil::seed_message(&conn, "alice@test.dev", "Plans", false);
        let sides = serde_json::json!({ "srcFolderId": 1, "targetFolderId": 2 });
        enqueue(&conn, 1, "move", Some(plans), None, &sides, None).unwrap();
        for (protocol, moving) in [
            ("imap", vec![plans]),
            ("jmap", vec![plans]),
            ("pop3", vec![]),
        ] {
            conn.execute("UPDATE accounts SET mail_protocol = ?1", [protocol])
                .unwrap();
            assert_eq!(
                messages_moving_into(&conn, 2).unwrap(),
                moving,
                "{protocol}"
            );
        }
    }

    /// The folder of a move is deleted while the server is asked to make it.
    /// Whatever became of that, the move doesn't wait again.
    #[test]
    fn a_move_that_ended_while_it_ran_does_not_wait_again() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, plans) = testutil::seed_message(&conn, "alice@test.dev", "Plans", false);
        let sides = serde_json::json!({ "srcFolderId": 1, "targetFolderId": 2 });
        let moved = enqueue(&conn, 1, "move", Some(plans), None, &sides, None).unwrap();
        let state = || get(&conn, moved).unwrap().unwrap().state;
        assert!(try_claim(&conn, moved).unwrap());
        for again in [bump_attempt, defer_offline] {
            again(&conn, moved, 0, "no answer").unwrap();
            assert_eq!(state(), "pending");
            assert!(try_claim(&conn, moved).unwrap());
        }
        cancel_for_lost_folder(&conn, plans, moved, 2).unwrap();
        for again in [bump_attempt, defer_offline] {
            again(&conn, moved, 0, "no answer").unwrap();
            assert_eq!(state(), "cancelled");
        }
        wait_again(&conn, moved).unwrap();
        assert_eq!(state(), "cancelled");
    }

    /// Mail is leaving a folder tree from the time it is moved, copied or sent
    /// to another account until that is done or has failed.
    #[test]
    fn mail_leaves_a_folder_until_its_move_is_settled() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path)
               VALUES (2, 1, 'Trips'), (3, 1, 'Trips/2026'), (4, 1, 'Projects');",
        )
        .unwrap();
        let (_, plans) = testutil::seed_message(&conn, "alice@test.dev", "Plans", false);
        conn.execute("UPDATE messages SET folder_id = 3 WHERE id = ?1", [plans])
            .unwrap();
        let leaving = || mail_is_leaving(&conn, 1, &HashSet::from([2, 3])).unwrap();
        let queue = |kind: &str, payload: serde_json::Value| {
            enqueue(&conn, 1, kind, Some(plans), None, &payload, None).unwrap()
        };
        let sides =
            |from: i64, to: i64| serde_json::json!({ "srcFolderId": from, "targetFolderId": to });
        assert!(!leaving());
        // Into the tree, within it, elsewhere, or no move at all.
        for (kind, from, to) in [
            ("move", 1, 3),
            ("move", 2, 3),
            ("archive", 1, 4),
            ("mark_read", 3, 4),
        ] {
            let id = queue(kind, sides(from, to));
            assert!(!leaving(), "{kind} from {from} to {to}");
            set_state(&conn, id, "done", None).unwrap();
        }
        for kind in ["archive", "unarchive", "trash", "spam", "not_spam", "move"] {
            for ended in ["done", "failed", "cancelled"] {
                let id = queue(kind, sides(3, 4));
                assert!(leaving(), "{kind}");
                bump_attempt(&conn, id, now_ms() + 60_000, "busy").unwrap();
                assert!(leaving(), "{kind} waiting");
                set_state(&conn, id, "inflight", None).unwrap();
                assert!(leaving(), "{kind} in flight");
                assert!(!mail_is_leaving(&conn, 1, &HashSet::from([2])).unwrap());
                assert!(!mail_is_leaving(&conn, 2, &HashSet::from([3])).unwrap());
                set_state(&conn, id, ended, None).unwrap();
                assert!(!leaving(), "{kind} {ended}");
                set_state(&conn, id, "done", None).unwrap();
            }
        }

        // JMAP names every mailbox of the message. One it stays in, it
        // doesn't leave.
        let in_both = serde_json::json!({ "srcFolderIds": [1, 3], "targetFolderIds": [3, 4] });
        let id = queue("archive", in_both);
        assert!(!leaving());
        set_state(&conn, id, "done", None).unwrap();
        let out = serde_json::json!({ "srcFolderIds": [1, 3], "targetFolderIds": [1, 4] });
        let id = queue("move", out);
        assert!(leaving());
        set_state(&conn, id, "done", None).unwrap();
        let copied = queue("copy", serde_json::json!({ "targetFolderId": 4 }));
        assert!(leaving());
        set_state(&conn, copied, "done", None).unwrap();

        // One that failed is not taken back while a later one waits.
        for ended in ["done", "failed", "cancelled"] {
            let first = queue("move", sides(3, 4));
            let copied = queue("copy", serde_json::json!({ "targetFolderId": 1 }));
            conn.execute("UPDATE messages SET folder_id = 4 WHERE id = ?1", [plans])
                .unwrap();
            let second = queue("move", sides(4, 1));
            set_state(&conn, first, "failed", Some("refused")).unwrap();
            assert!(leaving());
            set_state(&conn, second, "inflight", None).unwrap();
            assert!(leaving());
            set_state(&conn, second, ended, None).unwrap();
            assert!(!leaving(), "{ended}");
            set_state(&conn, copied, "done", None).unwrap();
            conn.execute("UPDATE messages SET folder_id = 3 WHERE id = ?1", [plans])
                .unwrap();
        }

        for is_move in [true, false] {
            let transfer = super::super::transfers::NewTransfer {
                source_message_id: plans,
                source_account_id: 1,
                target_folder_id: 4,
                is_move,
                rfc_message_id: None,
                seen: false,
                flagged: false,
                received_at: None,
            };
            let id = super::super::transfers::insert(&conn, &transfer, 0)
                .unwrap()
                .unwrap();
            for (stage, waits) in [("fetch", true), ("upload", true), ("remove", false)] {
                conn.execute("UPDATE mail_transfers SET stage = ?1", [stage])
                    .unwrap();
                assert_eq!(leaving(), waits, "{stage}");
            }
            super::super::transfers::finish(&conn, id).unwrap();
        }
        assert!(!leaving());

        // Mail that is only on this device is in its new folder already.
        queue("move", sides(3, 4));
        for (protocol, provider, auth, ews_url, waits) in [
            ("imap", "generic", "password", "", true),
            ("jmap", "generic", "password", "", true),
            ("gmail", "gmail", "oauth2", "", true),
            ("exchange", "generic", "password", "https://ews.test", true),
            ("graph", "microsoft", "oauth2", "", true),
            ("pop3", "generic", "password", "", false),
        ] {
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?1, provider = ?2, auth_kind = ?3,
                        ews_url = ?4",
                [protocol, provider, auth, ews_url],
            )
            .unwrap();
            assert_eq!(leaving(), waits, "{protocol}");
        }
    }

    /// Empty Trash waits for each kind of move out of Trash until it is
    /// settled, and the queries that wake its worker say the same (#1336).
    #[test]
    fn empty_trash_waits_until_nothing_is_leaving_trash() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             SELECT 2, 'two@test.dev', provider, auth_kind, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json
             FROM accounts WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role)
               VALUES (2, 1, 'Trash', 'trash'), (3, 2, 'Trash', 'trash');",
        )
        .unwrap();
        let queue = |account: i64, kind: &str, source: i64| {
            let payload = serde_json::json!({ "srcFolderId": source });
            enqueue(&conn, account, kind, None, None, &payload, None).unwrap()
        };
        let empty = queue(1, "empty_trash", 0);
        // Whether it is ready, as every query has it.
        let ready = || {
            let listed = |actions: Vec<PendingAction>| actions.iter().any(|a| a.id == empty);
            let answers = [
                listed(due(&conn, 1, now_ms(), 20).unwrap()),
                listed(due_except_send(&conn, 1, now_ms(), 20).unwrap()),
                empty_trash_ready(&conn, 1, now_ms()).unwrap(),
            ];
            assert!(answers.iter().all(|answer| *answer == answers[0]));
            answers[0]
        };
        assert!(ready());
        // Into Trash, in Trash, or out of another account's.
        for (account, kind, source) in [(1, "trash", 1), (1, "mark_read", 2), (2, "move", 3)] {
            queue(account, kind, source);
            assert!(ready(), "{kind}");
        }
        conn.execute("DELETE FROM pending_actions WHERE id <> ?1", [empty])
            .unwrap();
        for kind in ["archive", "unarchive", "spam", "not_spam", "move"] {
            for ended in ["done", "cancelled"] {
                // Queued after it, it goes out before it, also when a worker
                // already read what is due.
                let moved = queue(1, kind, 2);
                assert!(!ready(), "{kind}");
                assert!(has_due(&conn, 1, now_ms()).unwrap());
                assert!(!try_claim(&conn, empty).unwrap());
                set_state(&conn, moved, "inflight", None).unwrap();
                assert!(!ready(), "{kind} in flight");
                // Nothing to spin on while it waits for its next try.
                bump_attempt(&conn, moved, now_ms() + 60_000, "busy").unwrap();
                assert!(!ready(), "{kind} waiting");
                assert!(!has_due(&conn, 1, now_ms()).unwrap());
                assert!(!has_due_except_send(&conn, 1, now_ms()).unwrap());
                set_state(&conn, moved, ended, None).unwrap();
                assert!(ready(), "{kind} {ended}");
                assert!(has_due(&conn, 1, now_ms()).unwrap());
                assert!(has_due_except_send(&conn, 1, now_ms()).unwrap());
            }
        }

        // One a crash left in flight goes first again.
        let moved = queue(1, "move", 2);
        assert!(try_claim(&conn, moved).unwrap());
        recover_inflight(&conn).unwrap();
        assert!(!try_claim(&conn, empty).unwrap());
        assert!(try_claim(&conn, moved).unwrap());
        // It fails for good, and Empty Trash with it.
        set_state(&conn, moved, "failed", Some("refused")).unwrap();
        let (state, error): (String, String) = conn
            .query_row(
                "SELECT state, last_error FROM pending_actions WHERE id = ?1",
                [empty],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((state.as_str(), error.as_str()), ("failed", "refused"));
        // Asked for again, it goes.
        let again = queue(1, "empty_trash", 0);
        assert!(try_claim(&conn, again).unwrap());
    }

    /// Empty Trash asked for before mail goes to Trash ends when that move
    /// starts, however the move ends, and one asked for later doesn't.
    #[test]
    fn empty_trash_ends_when_later_mail_goes_to_trash() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             SELECT 2, 'two@test.dev', provider, auth_kind, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json
             FROM accounts WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role)
               VALUES (2, 1, 'Trash', 'trash'), (3, 2, 'Trash', 'trash'), (4, 1, 'Spam', 'spam');",
        )
        .unwrap();
        let queue = |account: i64, kind: &str, source: i64, target: i64| {
            let payload = serde_json::json!({ "srcFolderId": source, "targetFolderId": target });
            enqueue(&conn, account, kind, None, None, &payload, None).unwrap()
        };
        let state = |id: i64| get(&conn, id).unwrap().unwrap().state;

        // It waits for a move that is tried again later.
        let earlier = queue(1, "trash", 1, 2);
        let leaving = queue(1, "move", 2, 1);
        let empty = queue(1, "empty_trash", 0, 0);
        bump_attempt(&conn, leaving, now_ms() + 60_000, "busy").unwrap();
        // Deleted before it, deleted in another account, and moved elsewhere.
        assert_eq!(claim(&conn, earlier).unwrap(), Some(vec![]));
        for (account, kind, source, target) in [(2, "trash", 3, 3), (1, "spam", 1, 4)] {
            let other = queue(account, kind, source, target);
            assert_eq!(claim(&conn, other).unwrap(), Some(vec![]), "{kind}");
        }
        // Undone before it started.
        let undone = queue(1, "trash", 1, 2);
        assert!(try_cancel(&conn, undone).unwrap());
        assert_eq!(claim(&conn, undone).unwrap(), None);
        assert_eq!(state(empty), "pending");

        let mut waiting = empty;
        for kind in ["trash", "move", "copy"] {
            let deleted = queue(1, kind, 1, 2);
            assert_eq!(claim(&conn, deleted).unwrap(), Some(vec![waiting]));
            assert_eq!(state(waiting), "failed", "{kind}");
            // A connection lost halfway says nothing of where the mail is.
            defer_offline(&conn, deleted, now_ms(), "offline").unwrap();
            waiting = queue(1, "empty_trash", 0, 0);
            // Asked for after that mail, it may delete it.
            assert_eq!(claim(&conn, deleted).unwrap(), Some(vec![]));
            assert_eq!(state(waiting), "pending");
        }
        set_state(&conn, leaving, "done", None).unwrap();
        assert!(try_claim(&conn, waiting).unwrap());
    }

    /// The folder a message goes to from Trash is gone from the server before
    /// the move ran, so the message is still in Trash there.
    #[test]
    fn empty_trash_ends_when_the_folder_of_a_move_out_of_trash_is_gone() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role)
               VALUES (2, 1, 'Trash', 'trash'), (3, 1, 'Projects', NULL), (4, 1, 'Notes', NULL);",
        )
        .unwrap();
        let (_, message) = testutil::seed_message(&conn, "a@test.dev", "plans", false);
        let listed = |folders: &[&str]| {
            let folders = folders.iter().map(|path| path.to_string()).collect();
            crate::db::repo::folders::mark_missing_on_server(&conn, 1, &folders).unwrap();
        };
        conn.execute("UPDATE messages SET folder_id = 3 WHERE id = ?1", [message])
            .unwrap();
        let payload = serde_json::json!({ "srcFolderId": 2, "targetFolderId": 3 });
        let moved = enqueue(&conn, 1, "move", Some(message), None, &payload, None).unwrap();
        let empty = enqueue(&conn, 1, "empty_trash", None, None, &payload, None).unwrap();
        let state = |id: i64| get(&conn, id).unwrap().unwrap().state;

        // Another folder is gone.
        listed(&["Trash", "Projects"]);
        assert_eq!([state(moved), state(empty)], ["pending", "pending"]);
        listed(&["Trash"]);
        assert_eq!([state(moved), state(empty)], ["cancelled", "failed"]);
    }

    /// So it does when the first move out of Trash failed, and the folder of
    /// the one after it is gone.
    #[test]
    fn empty_trash_ends_when_the_folder_of_a_later_move_is_gone() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role)
               VALUES (2, 1, 'Trash', 'trash'), (3, 1, 'Projects', NULL), (4, 1, 'Notes', NULL);",
        )
        .unwrap();
        let (_, message) = testutil::seed_message(&conn, "a@test.dev", "plans", false);
        let [first, _] = [(2, 3), (3, 4)].map(|(from, to)| {
            let payload = serde_json::json!({ "srcFolderId": from, "targetFolderId": to });
            enqueue(&conn, 1, "move", Some(message), None, &payload, None).unwrap()
        });
        conn.execute("UPDATE messages SET folder_id = 4 WHERE id = ?1", [message])
            .unwrap();
        set_state(&conn, first, "failed", Some("refused")).unwrap();
        let empty = enqueue_empty_trash(&conn, 1, 2).unwrap();
        assert!(!try_claim(&conn, empty).unwrap());
        let listed = ["Trash", "Projects"].map(str::to_owned).into();
        crate::db::repo::folders::mark_missing_on_server(&conn, 1, &listed).unwrap();
        assert_eq!(get(&conn, empty).unwrap().unwrap().state, "failed");
        let row = crate::db::repo::messages::get_row(&conn, message).unwrap();
        assert_eq!(row.unwrap().folder_id, Some(2));
    }

    #[test]
    fn malformed_payload_is_reported_instead_of_becoming_a_null_action() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO pending_actions
             (account_id,kind,payload,state,attempts,created_at)
             VALUES (1,'send','{','pending',0,1)",
            [],
        )
        .unwrap();

        assert!(due(&conn, 1, 1, 20).is_err());
    }

    #[test]
    fn a_send_during_an_upload_waits_for_its_time_and_earlier_changes() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, draft) = testutil::seed_message(&conn, "me@test.dev", "report", false);
        let payload = serde_json::json!({"draftId": draft});
        let save = enqueue(&conn, 1, "save_draft", Some(draft), None, &payload, None).unwrap();
        let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, Some(1_000)).unwrap();

        assert!(claim_independent_send(&conn, 1, 1_000).unwrap().is_none());
        assert!(try_claim(&conn, save).unwrap());
        assert!(claim_independent_send(&conn, 1, 1_000).unwrap().is_none());
        set_state(&conn, save, "done", None).unwrap();
        assert!(claim_independent_send(&conn, 1, 999).unwrap().is_none());
        let claimed = claim_independent_send(&conn, 1, 1_000).unwrap().unwrap();
        assert_eq!(claimed.id, send);
        assert_eq!(get(&conn, send).unwrap().unwrap().state, "inflight");
    }

    /// On JMAP a star ahead of a send can come after it, and whatever changes
    /// the draft waits while it is sent (#1704).
    #[test]
    fn issue_1704_a_star_does_not_hold_a_send_and_changes_wait_for_it() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute("UPDATE accounts SET mail_protocol = 'jmap'", [])
            .unwrap();
        let (_, draft) = testutil::seed_message(&conn, "me@test.dev", "report", false);
        let payload = serde_json::json!({"draftId": draft});
        let queue = |kind: &str| enqueue(&conn, 1, kind, Some(draft), None, &payload, None);
        let star = queue("star").unwrap();
        let send = queue("send").unwrap();
        let save = queue("save_draft").unwrap();

        let claimed = claim_independent_send(&conn, 1, now_ms()).unwrap().unwrap();
        assert_eq!(claimed.id, send);
        assert_eq!(being_sent(&conn, 1).unwrap(), HashSet::from([draft]));
        assert!(!try_claim(&conn, star).unwrap());
        assert!(!try_claim(&conn, save).unwrap());
        set_state(&conn, send, "done", None).unwrap();
        assert!(being_sent(&conn, 1).unwrap().is_empty());
        assert!(try_claim(&conn, star).unwrap());
        assert!(try_claim(&conn, save).unwrap());
    }

    #[test]
    fn smtp_submissions_are_owned_only_by_the_send_queue() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let send = enqueue(
            &conn,
            1,
            "send",
            None,
            None,
            &serde_json::json!({ "draftId": 7 }),
            Some(1_000),
        )
        .unwrap();
        let append = enqueue(
            &conn,
            1,
            "append_sent",
            None,
            None,
            &serde_json::json!({}),
            Some(1_000),
        )
        .unwrap();

        assert_eq!(
            due_sends(&conn, 1, 1_000, 20)
                .unwrap()
                .into_iter()
                .map(|action| action.id)
                .collect::<Vec<_>>(),
            vec![send]
        );
        assert_eq!(
            due_except_send(&conn, 1, 1_000, 20)
                .unwrap()
                .into_iter()
                .map(|action| action.id)
                .collect::<Vec<_>>(),
            vec![append]
        );
        assert!(has_due_sends(&conn, 1, 1_000).unwrap());
        assert!(has_due_except_send(&conn, 1, 1_000).unwrap());
        assert_eq!(next_send_due_at(&conn, 1, 1_000).unwrap(), Some(1_000));
    }

    #[test]
    fn a_send_and_a_change_to_its_draft_take_turns() {
        let later = now_ms() + 60_000;
        for (protocol, provider, sign_in, ews_url, waits) in [
            (
                "exchange",
                "generic",
                "password",
                "https://test.dev/ews",
                true,
            ),
            ("graph", "microsoft", "oauth2", "", true),
            ("imap", "generic", "password", "", false),
        ] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?1, provider = ?2, auth_kind = ?3,
                                     ews_url = ?4",
                [protocol, provider, sign_in, ews_url],
            )
            .unwrap();
            let (_, draft) = testutil::seed_message(&conn, "me@test.dev", "report", false);
            let payload = serde_json::json!({ "draftId": draft });
            let moved = enqueue(&conn, 1, "move", Some(draft), None, &payload, None).unwrap();
            let send = enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
            // Another message's send waits for nothing.
            let other = enqueue(&conn, 1, "send", None, None, &payload, None).unwrap();
            let sends = |now| {
                let due = due_sends(&conn, 1, now, 20).unwrap();
                due.iter().map(|action| action.id).collect::<Vec<_>>()
            };
            let now = now_ms();
            if !waits {
                assert_eq!(sends(now), [send, other]);
                assert!(try_claim(&conn, moved).unwrap() && try_claim(&conn, send).unwrap());
                continue;
            }
            // A move that never went out holds nothing up.
            assert_eq!(sends(now), [send, other]);
            set_state(&conn, other, "done", None).unwrap();
            let held = || {
                assert!(sends(later).is_empty());
                assert!(!has_due_sends(&conn, 1, later).unwrap());
                assert!(!try_claim(&conn, send).unwrap());
                let next = next_send_due_at(&conn, 1, later).unwrap();
                assert_eq!(next, Some(later + HELD_SEND_CHECK_MS));
            };
            // One under way does, and so does one whose answer never came,
            // until its next try and during that.
            assert!(try_claim(&conn, moved).unwrap());
            held();
            note_may_have_run(&conn, moved).unwrap();
            bump_attempt(&conn, moved, later, "no answer").unwrap();
            held();
            assert!(try_claim(&conn, moved).unwrap());
            held();
            // Once it's known where the draft is, the send goes. Should the
            // move come due meanwhile, it waits.
            forget_unsure(&conn, moved).unwrap();
            bump_attempt(&conn, moved, later, "busy").unwrap();
            assert_eq!(sends(now), [send]);
            assert!(try_claim(&conn, send).unwrap());
            assert!(due_except_send(&conn, 1, later, 20).unwrap().is_empty());
            assert!(!has_due_except_send(&conn, 1, later).unwrap());
            assert!(!try_claim(&conn, moved).unwrap());
            bump_attempt(&conn, send, later, "busy").unwrap();
            assert!(has_due_except_send(&conn, 1, later).unwrap());
            assert!(try_claim(&conn, moved).unwrap());
            // Nor does one that failed for good hold it up.
            note_may_have_run(&conn, moved).unwrap();
            set_state(&conn, moved, "failed", Some("refused")).unwrap();
            assert_eq!(sends(later), [send]);
            // A mark gives the draft another version, as a move does.
            let star = enqueue(&conn, 1, "star", Some(draft), None, &payload, None).unwrap();
            assert_eq!(sends(later), [send]);
            assert!(try_claim(&conn, star).unwrap());
            held();
            note_may_have_run(&conn, star).unwrap();
            bump_attempt(&conn, star, later, "no answer").unwrap();
            held();
        }
    }

    #[test]
    fn jmap_reconciliation_guards_only_the_fields_owned_by_local_intent() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, message_id) = testutil::seed_message(&conn, "sender@test.dev", "Subject", false);

        enqueue(
            &conn,
            1,
            "star",
            Some(message_id),
            None,
            &serde_json::json!({}),
            None,
        )
        .unwrap();
        assert_eq!(
            jmap_reconciliation_guards(&conn, message_id).unwrap(),
            (true, false)
        );
        assert!(!has_pending_remote_creation(&conn, message_id).unwrap());

        enqueue(
            &conn,
            1,
            "move",
            Some(message_id),
            None,
            &serde_json::json!({}),
            None,
        )
        .unwrap();
        assert_eq!(
            jmap_reconciliation_guards(&conn, message_id).unwrap(),
            (true, true)
        );

        enqueue(
            &conn,
            1,
            "send",
            Some(message_id),
            None,
            &serde_json::json!({ "draftId": message_id }),
            None,
        )
        .unwrap();
        assert!(has_pending_remote_creation(&conn, message_id).unwrap());
    }

    #[test]
    fn changes_that_a_stopped_worker_was_making_wait_again() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let kinds = ["archive", "star", "send", "mark_read"];
        let [archive, star, send, done] = kinds.map(|kind| {
            let id = enqueue(&conn, 1, kind, None, None, &serde_json::json!({}), None).unwrap();
            assert!(try_claim(&conn, id).unwrap());
            id
        });
        set_state(&conn, done, "done", None).unwrap();
        let state = |id| {
            let action = get(&conn, id).unwrap().unwrap();
            let noted = |mark: &str| action.payload[mark] == true;
            let noted = noted("serverMoved") || noted("serverMarked");
            (action.state, noted)
        };
        // Another account's worker stopped.
        release_account_changes(&conn, 2).unwrap();
        assert_eq!(state(archive).0, "inflight");
        release_account_changes(&conn, 1).unwrap();
        // The server may have made these changes by now.
        assert_eq!(state(archive), ("pending".to_owned(), true));
        assert_eq!(state(star), ("pending".to_owned(), true));
        assert_eq!(state(send).0, "inflight");
        assert_eq!(state(done), ("done".to_owned(), false));
    }

    #[test]
    fn a_send_stopped_after_the_end_of_its_message_is_not_sent_again_by_itself() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let under_way = |kind: &str| {
            let id = enqueue(
                &conn,
                1,
                kind,
                None,
                None,
                &serde_json::json!({"draftId": 9}),
                Some(1_000),
            )
            .unwrap();
            assert!(try_claim(&conn, id).unwrap());
            id
        };
        // The app stopped while each was under way: one before the end of
        // its message went out, one after, and one in a try after the
        // server refused the message at its end.
        let (before, after, retried) = (under_way("send"), under_way("send"), under_way("send"));
        note_end_of_data(&conn, after).unwrap();
        note_end_of_data(&conn, retried).unwrap();
        forget_end_of_data(&conn, retried).unwrap();
        let archive = under_way("archive");

        assert_eq!(recover_inflight(&conn).unwrap(), 4);
        // These never went out: they run again.
        for id in [before, retried, archive] {
            assert_eq!(get(&conn, id).unwrap().unwrap().state, "pending");
        }
        // Undo has to know that the server may have moved the mail.
        let moved = get(&conn, archive).unwrap().unwrap();
        assert_eq!(moved.payload["serverMoved"], true);
        // The server may have taken this one: it ends as possibly sent,
        // never to go out again by itself.
        let ended = get(&conn, after).unwrap().unwrap();
        assert_eq!(ended.state, "failed");
        assert_eq!(ended.payload["uncertain"], true);
        let error: String = conn
            .query_row(
                "SELECT last_error FROM pending_actions WHERE id = ?1",
                [after],
                |row| row.get(0),
            )
            .unwrap();
        assert!(error.contains("check Sent"), "{error}");
        assert!(
            due(&conn, 1, i64::MAX - 1, 10)
                .unwrap()
                .iter()
                .all(|action| action.id != after)
        );
    }

    /// The app stopped after the message ended, or its confirmation never
    /// came: the user is told once, and the draft says so until it is sent
    /// again (#1621).
    #[test]
    fn a_draft_that_may_be_out_is_told_of_until_the_user_knows() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO messages (id, account_id, subject, from_addr, date, is_draft)
             VALUES (9, 1, 'Plans', 'me@example.test', 1, 1)",
            [],
        )
        .unwrap();
        let payload = serde_json::json!({"draftId": 9});
        let send = enqueue(&conn, 1, "send", Some(9), None, &payload, Some(1_000)).unwrap();
        let untold = || untold_uncertain_sends(&conn).unwrap();
        assert!(untold().is_empty() && !draft_may_be_out(&conn, 9).unwrap());

        assert!(try_claim(&conn, send).unwrap());
        note_end_of_data(&conn, send).unwrap();
        recover_inflight(&conn).unwrap();
        let expected = crate::models::UncertainSend {
            action_id: send,
            draft_id: 9,
            subject: "Plans".into(),
        };
        assert_eq!(untold(), std::slice::from_ref(&expected));
        assert!(draft_may_be_out(&conn, 9).unwrap());

        // In Trash it is gone for the user, until they put it back.
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES (90, 1, 'Trash', 'trash');
             UPDATE messages SET folder_id = 90 WHERE id = 9;",
        )
        .unwrap();
        assert!(untold().is_empty());
        conn.execute("UPDATE messages SET folder_id = NULL WHERE id = 9", [])
            .unwrap();
        assert_eq!(untold(), std::slice::from_ref(&expected));

        // Known to the user, but not settled.
        told_of_uncertain_send(&conn, send).unwrap();
        assert!(untold().is_empty() && draft_may_be_out(&conn, 9).unwrap());

        // Sent again, and again without a confirmation: news again.
        queue_send_again(&conn, send, 2_000, &payload).unwrap();
        assert!(untold().is_empty() && !draft_may_be_out(&conn, 9).unwrap());
        fail_uncertain(&conn, send, "no reply").unwrap();
        assert_eq!(untold(), [expected]);

        // One that failed for sure is no such send.
        queue_send_again(&conn, send, 3_000, &payload).unwrap();
        set_state(&conn, send, "failed", Some("refused")).unwrap();
        assert!(untold().is_empty() && !draft_may_be_out(&conn, 9).unwrap());
    }

    /// The save that takes the place of an Email that nobody got gives way to
    /// newer ones, which know as much.
    #[test]
    fn an_email_that_never_went_out_stays_noted_until_its_draft_is_saved() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1;
             INSERT INTO messages (id, account_id, subject, from_addr, date, is_draft, jmap_id)
             VALUES (9, 1, 'Plans', 'me@example.test', 1, 1, 'E1');",
        )
        .unwrap();
        let noted = || is_noted_refused(&conn, 1, "E1").unwrap();
        let only = |save: i64| {
            conn.execute("DELETE FROM pending_actions WHERE id <> ?1", [save])
                .unwrap();
        };
        assert!(!noted());
        replace_refused(&conn, 9, "E1").unwrap();
        assert!(noted() && !is_noted_refused(&conn, 1, "E2").unwrap());
        assert!(draft_upload_queued(&conn, 9).unwrap());
        only(queue_save(&conn, 1, 9, None, None).unwrap());
        assert!(noted());

        // It made way for a send, and the draft is changed after that.
        conn.execute("UPDATE pending_actions SET state = 'cancelled'", [])
            .unwrap();
        let save = queue_save(&conn, 1, 9, None, None).unwrap();
        only(save);
        assert!(noted());

        // Saved, the draft has another Email.
        set_state(&conn, save, "done", None).unwrap();
        only(queue_save(&conn, 1, 9, None, None).unwrap());
        assert!(!noted());

        // Handed over once more, it may go out.
        replace_refused(&conn, 9, "E1").unwrap();
        forget_refused(&conn, 1, "E1").unwrap();
        assert!(!noted());
    }
}
