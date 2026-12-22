use crate::error::Result;
use crate::models::*;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{is_a_file, parse_addrs, parse_json_column, shows_staged_files};

fn summary_from_row(row: &Row) -> rusqlite::Result<ThreadSummary> {
    Ok(ThreadSummary {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        account_email: row.get("account_email")?,
        account_addresses: parse_json_column(&row.get::<_, String>("account_addresses")?, 3)?,
        subject: row.get::<_, Option<String>>("subject")?.unwrap_or_default(),
        snippet: row.get("snippet")?,
        participants: parse_addrs(&row.get::<_, String>("participants_json")?, 6)?,
        sent_to: sent_to(row)?,
        last_message_at: row.get("last_message_at")?,
        message_count: row.get("message_count")?,
        unread_count: row.get("unread_count")?,
        is_starred: row.get::<_, i64>("starred_count")? > 0,
        has_attachments: row.get::<_, i64>("attachment_count")? > 0,
        has_replied: row.get::<_, i64>("has_replied")? > 0,
        high_importance: row.get::<_, i64>("important_count")? > 0,
        snoozed_until: row.get("snoozed_until")?,
        reply_reminder_at: row.get("reply_reminder_at")?,
        reply_reminder_due: row.get::<_, i64>("reply_reminder_due")? != 0,
        labels: parse_id_list(
            &row.get::<_, Option<String>>("label_ids")?
                .unwrap_or_default(),
        ),
        verification_code: row.get("verification_code")?,
        first_attachment: first_attachment(row)?,
        attachment_total: row.get("attachment_total")?,
    })
}

/// The people in the `sent_to` column of a list row: the message's To, else
/// its Cc, else its Bcc, without the account's own addresses. Mail kept on this
/// device has an account without addresses, so its senders count as own too.
/// Empty for mail to oneself, which its sender names.
fn sent_to(row: &Row) -> rusqlite::Result<Vec<Address>> {
    let column = row.as_ref().column_index("sent_to")?;
    let Some(json) = row.get::<_, Option<String>>(column)? else {
        return Ok(Vec::new());
    };
    let mut own: Vec<String> = parse_json_column(&row.get::<_, String>("account_addresses")?, 3)?;
    let senders = parse_addrs(&row.get::<_, String>("participants_json")?, 6)?;
    own.extend(senders.into_iter().map(|sender| sender.email));
    let mut people: [Vec<Address>; 3] = parse_json_column(&json, column)?;
    for list in &mut people {
        list.retain(|person| {
            !own.iter()
                .any(|own| own.eq_ignore_ascii_case(&person.email))
        });
    }
    let named = people.into_iter().find(|list| !list.is_empty());
    Ok(named.unwrap_or_default())
}

/// The `first_attachment` column of a list row. A file of a draft can have no
/// type, thus it gets the type of its name, as the reader gives it.
fn first_attachment(row: &Row) -> rusqlite::Result<Option<AttachmentMeta>> {
    let column = row.as_ref().column_index("first_attachment")?;
    let Some(json) = row.get::<_, Option<String>>(column)? else {
        return Ok(None);
    };
    let (id, filename, mime_type, size, unread) =
        parse_json_column::<(i64, Option<String>, Option<String>, Option<i64>, i64)>(
            &json, column,
        )?;
    let mime_type = match (mime_type, &filename) {
        (None, Some(name)) if crate::draft_files::staged_row_id(id).is_some() => {
            Some(crate::queue::mime_guess_from_name(name))
        }
        (mime_type, _) => mime_type,
    };
    Ok(Some(AttachmentMeta {
        id,
        holds_files: unread != 0
            && crate::mime::holds_files(mime_type.as_deref(), filename.as_deref()),
        filename: filename.map(|name| crate::mime::shown_attachment_name(&name)),
        mime_type,
        size,
        is_inline: false,
        in_body: false,
        inside_message: false,
    }))
}

/// Parse a SQLite `group_concat` result ("1,3,5") into a list of ids.
fn parse_id_list(csv: &str) -> Vec<i64> {
    csv.split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect()
}

/// The tables a conversation's list row is read from, under the names
/// [`build_filter`] uses. The unary plus in the join keeps the planner from
/// starting at the accounts and reaching their conversations through the
/// accounts' index: it then reads every conversation they hold and sorts
/// them, where the timeline's index hands a page over in order. Which of the
/// two it took depended on the statistics it had. A list of one account names
/// that account's row, see [`build_filter`].
macro_rules! thread_tables {
    () => {
        "FROM threads t
    JOIN accounts a ON a.id = +t.account_id
    LEFT JOIN snoozes s ON s.thread_id = t.id"
    };
}

/// SQL that holds for a conversation `t` with a draft whose files the
/// composer staged. `idx_messages_drafts` has only the drafts, thus the list
/// reads no other message of the conversation for it.
macro_rules! has_staged_files {
    () => {
        "EXISTS (
               SELECT 1 FROM messages sm JOIN draft_attachments staged ON staged.draft_id = sm.id
               WHERE sm.thread_id = t.id AND sm.is_draft = 1)"
    };
}

/// A conversation as a list row. `sent_to` has the To, Cc and Bcc of its
/// newest message that names anyone, unless someone else wrote in it. What the
/// account sent from another program can lack `is_outgoing`, so its addresses
/// count as well.
const SUMMARY_SELECT: &str = concat!(
    "
    SELECT t.id, t.account_id, a.email AS account_email,
           COALESCE((SELECT json_group_array(si.email)
                     FROM sender_identities si
                     WHERE si.account_id=t.account_id
                       AND (si.is_primary=1 OR si.verification_status='accepted')), '[]')
             AS account_addresses,
           (SELECT COALESCE(m.local_subject_prefix, '') || m.subject
              FROM messages m WHERE m.thread_id = t.id ORDER BY m.date DESC LIMIT 1) AS subject,
           t.snippet, t.participants_json, t.last_message_at, t.message_count,
           t.unread_count, t.starred_count, t.attachment_count, t.important_count,
           CASE WHEN EXISTS (
               SELECT 1 FROM messages theirs
               WHERE theirs.thread_id = t.id AND theirs.is_outgoing = 0 AND theirs.is_draft = 0
                 AND NOT EXISTS (
                     SELECT 1 FROM sender_identities si
                     WHERE si.account_id = t.account_id
                       AND (si.is_primary = 1 OR si.verification_status = 'accepted')
                       AND si.email = theirs.from_addr COLLATE NOCASE)
           ) THEN NULL ELSE (
               SELECT '[' || ours.to_json || ',' || ours.cc_json || ',' || ours.bcc_json || ']'
               FROM messages ours
               WHERE ours.thread_id = t.id
                 AND (ours.to_json <> '[]' OR ours.cc_json <> '[]' OR ours.bcc_json <> '[]')
               ORDER BY ours.date DESC LIMIT 1
           ) END AS sent_to,
           EXISTS (
               SELECT 1 FROM messages reply
               JOIN message_refs mr ON mr.message_id = reply.id
               WHERE reply.thread_id = t.id
                 AND reply.is_outgoing = 1
                 AND reply.is_draft = 0
           ) AS has_replied,
           s.wake_at AS snoozed_until,
           (SELECT MIN(rr.remind_at) FROM reply_reminders rr WHERE rr.thread_id = t.id)
             AS reply_reminder_at,
           EXISTS (SELECT 1 FROM reply_reminders rr
                   WHERE rr.thread_id = t.id AND rr.due_at IS NOT NULL) AS reply_reminder_due,
           (SELECT group_concat(DISTINCT ml.label_id) FROM message_labels ml
              JOIN messages ml_m ON ml_m.id = ml.message_id
              WHERE ml_m.thread_id = t.id) AS label_ids,
           (SELECT m.verification_code
              FROM messages m WHERE m.thread_id = t.id
              ORDER BY COALESCE(m.internal_date, m.date) DESC LIMIT 1)
             AS verification_code,
           CASE WHEN ",
    has_staged_files!(),
    " THEN
             (SELECT json_array(id, filename, mime_type, size, unread) FROM (
                SELECT f.id, f.filename, f.mime_type, f.size,
                       f.unpacked IS NULL AND f.parent_id IS NULL AS unread,
                       fm.date, COALESCE(f.parent_id, f.id) AS place, f.id AS step
                  FROM messages fm JOIN attachments f ON f.message_id = fm.id
                  WHERE fm.thread_id = t.id AND ",
    is_a_file!("f"),
    "
                    AND NOT ",
    shows_staged_files!("fm"),
    "
                UNION ALL
                SELECT -d.id, d.filename, d.mime_type, NULL, 0, fm.date, d.id, d.id
                  FROM messages fm JOIN draft_attachments d ON d.draft_id = fm.id
                  WHERE fm.thread_id = t.id AND fm.is_draft = 1)
              ORDER BY date DESC, place, step LIMIT 1)
           ELSE
             (SELECT json_array(f.id, f.filename, f.mime_type, f.size,
                               f.unpacked IS NULL AND f.parent_id IS NULL)
                FROM messages fm JOIN attachments f ON f.message_id = fm.id
                WHERE fm.thread_id = t.id AND ",
    is_a_file!("f"),
    "
                ORDER BY fm.date DESC, COALESCE(f.parent_id, f.id), f.id LIMIT 1)
           END AS first_attachment,
           CASE WHEN ",
    has_staged_files!(),
    " THEN
             (SELECT COUNT(*)
                FROM messages fm JOIN attachments f ON f.message_id = fm.id
                WHERE fm.thread_id = t.id AND ",
    is_a_file!("f"),
    "
                  AND NOT ",
    shows_staged_files!("fm"),
    ")
             + (SELECT COUNT(*)
                  FROM messages fm JOIN draft_attachments d ON d.draft_id = fm.id
                  WHERE fm.thread_id = t.id AND fm.is_draft = 1)
           ELSE
             (SELECT COUNT(*)
                FROM messages fm JOIN attachments f ON f.message_id = fm.id
                WHERE fm.thread_id = t.id AND ",
    is_a_file!("f"),
    ")
           END AS attachment_total
    ",
    thread_tables!()
);

pub fn create(
    conn: &Connection,
    account_id: i64,
    gm_thrid: Option<&str>,
    subject_norm: &str,
) -> Result<i64> {
    conn.prepare_cached(
        "INSERT INTO threads (account_id, gm_thrid, subject_norm) VALUES (?1,?2,?3)",
    )?
    .execute(params![account_id, gm_thrid, subject_norm])?;
    Ok(conn.last_insert_rowid())
}

pub fn by_gm_thrid(conn: &Connection, account_id: i64, gm_thrid: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT id FROM threads WHERE account_id = ?1 AND gm_thrid = ?2 LIMIT 1")?
        .query_row(params![account_id, gm_thrid], |r| r.get(0))
        .optional()?)
}

pub fn by_jmap_id(conn: &Connection, account_id: i64, jmap_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT id FROM threads WHERE account_id = ?1 AND jmap_id = ?2 LIMIT 1")?
        .query_row(params![account_id, jmap_id], |row| row.get(0))
        .optional()?)
}

pub fn create_jmap(
    conn: &Connection,
    account_id: i64,
    jmap_id: &str,
    subject_norm: &str,
) -> Result<i64> {
    conn.prepare_cached(
        "INSERT INTO threads (account_id, jmap_id, subject_norm) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![account_id, jmap_id, subject_norm])?;
    Ok(conn.last_insert_rowid())
}

/// Threads of an account's messages that refer to a Message-ID. CROSS JOIN has
/// SQLite start with the references. Until the store has statistics, as in a
/// first sync, it could start with the account's mail instead, and read all of
/// it for each message stored.
const BY_REFERENCE: &str = "SELECT DISTINCT m.thread_id, m.subject FROM message_refs mr
     CROSS JOIN messages m ON m.id = mr.message_id
     WHERE m.account_id = ?1 AND mr.ref_message_id = ?2 AND m.thread_id IS NOT NULL
       AND m.id IS NOT ?3";

/// Thread of the first message whose subject `accepts` takes, among those
/// that share a Message-ID in `refs`: the message with that ID, then the
/// messages that refer to it, for each ID in turn. Message `besides`, the one
/// to place when it is stored already, counts for none.
pub fn by_references(
    conn: &Connection,
    account_id: i64,
    refs: &[String],
    besides: Option<i64>,
    accepts: impl Fn(&str) -> bool,
) -> Result<Option<i64>> {
    let mut by_id = conn.prepare_cached(
        "SELECT DISTINCT m.thread_id, m.subject FROM messages m
         WHERE m.account_id = ?1 AND m.message_id = ?2 AND m.thread_id IS NOT NULL
           AND m.id IS NOT ?3",
    )?;
    let mut by_reference = conn.prepare_cached(BY_REFERENCE)?;
    for r in refs {
        for statement in [&mut by_id, &mut by_reference] {
            let mut rows = statement.query(params![account_id, r, besides])?;
            while let Some(row) = rows.next()? {
                if accepts(&row.get::<_, String>(1)?) {
                    return Ok(Some(row.get(0)?));
                }
            }
        }
    }
    Ok(None)
}

/// Bring a conversation back to the top of its lists, as if its newest
/// message arrived at `at`: a snooze ended, or nobody replied in time.
pub fn resurface(conn: &Connection, thread_id: i64, at: i64) -> Result<()> {
    conn.execute(
        "UPDATE threads SET resurfaced_at = MAX(COALESCE(resurfaced_at, 0), ?2) WHERE id = ?1",
        params![thread_id, at],
    )?;
    recompute(conn, thread_id)
}

/// Put a conversation that came back where its own mail places it again.
pub fn settle(conn: &Connection, thread_id: i64) -> Result<()> {
    let changed = conn.execute(
        "UPDATE threads SET resurfaced_at = NULL WHERE id = ?1 AND resurfaced_at IS NOT NULL",
        params![thread_id],
    )?;
    if changed > 0 {
        recompute(conn, thread_id)?;
    }
    Ok(())
}

/// Recompute a thread's denormalized aggregates from its messages.
pub fn recompute(conn: &Connection, thread_id: i64) -> Result<()> {
    let exists: Option<i64> = conn
        .prepare_cached("SELECT COUNT(*) FROM messages WHERE thread_id = ?1")?
        .query_row(params![thread_id], |r| r.get(0))
        .optional()?;
    if exists.unwrap_or(0) == 0 {
        conn.prepare_cached("DELETE FROM threads WHERE id = ?1")?
            .execute(params![thread_id])?;
        return Ok(());
    }
    conn.prepare_cached(
        "UPDATE threads SET
            last_message_at = MAX((SELECT COALESCE(MAX(date),0) FROM messages WHERE thread_id = ?1),
                                  COALESCE(resurfaced_at, 0)),
            message_count   = (SELECT COUNT(*) FROM messages WHERE thread_id = ?1),
            unread_count    = (SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND is_read = 0 AND is_draft = 0),
            starred_count   = (SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND is_starred = 1),
            attachment_count= (SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND has_attachments = 1),
            important_count = (SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND importance > 0),
            snippet         = COALESCE((SELECT snippet FROM messages WHERE thread_id = ?1 ORDER BY date DESC LIMIT 1), '')
         WHERE id = ?1",
    )?
    .execute(params![thread_id])?;
    // Participants: distinct senders, most recent first, capped at 5.
    let mut stmt = conn.prepare_cached(
        "SELECT from_name, from_addr, MAX(date) FROM messages
         WHERE thread_id = ?1 AND from_addr IS NOT NULL
         GROUP BY LOWER(from_addr) ORDER BY MAX(date) DESC LIMIT 5",
    )?;
    let parts = stmt
        .query_map(params![thread_id], |r| {
            Ok(Address {
                name: r.get(0)?,
                email: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    conn.prepare_cached("UPDATE threads SET participants_json = ?2 WHERE id = ?1")?
        .execute(params![thread_id, serde_json::to_string(&parts)?])?;
    Ok(())
}

pub fn get_summary(conn: &Connection, thread_id: i64) -> Result<Option<ThreadSummary>> {
    let sql = format!("{SUMMARY_SELECT} WHERE t.id = ?1");
    let mut stmt = conn.prepare_cached(&sql)?;
    Ok(stmt
        .query_row(params![thread_id], summary_from_row)
        .optional()?)
}

/// Summaries for many threads in one query, returned in `thread_ids` order.
/// Ids that no longer exist are silently skipped. Plain `prepare` (not
/// cached): the placeholder arity varies per call and would pollute the
/// statement cache.
pub fn get_summaries(conn: &Connection, thread_ids: &[i64]) -> Result<Vec<ThreadSummary>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = thread_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let sql = format!("{SUMMARY_SELECT} WHERE t.id IN ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            rusqlite::params_from_iter(thread_ids.iter()),
            summary_from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut by_id: std::collections::HashMap<i64, ThreadSummary> =
        rows.into_iter().map(|t| (t.id, t)).collect();
    Ok(thread_ids
        .iter()
        .filter_map(|id| by_id.remove(id))
        .collect())
}

/// Which inbox tab to filter to. Overlay tabs (Split/AutoLabel) read the single
/// resolved `threads.routed_tab` so a thread appears in exactly one; the
/// Important/Other defaults catch everything still unrouted. Manual (user)
/// labels are a cross-cutting filter, not a routed tab.
pub enum TabFilter {
    Important,
    Other,
    AutoLabel(i64),
    ManualLabel(i64),
}

pub struct ListArgs {
    pub view: View,
    pub tab: Option<TabFilter>,
    pub account_id: Option<i64>,
    /// Restrict to a set of accounts, such as a mail profile's; an empty set
    /// lists nothing. Combines with `account_id`.
    pub account_ids: Option<Vec<i64>>,
    /// Restrict to threads with a message in this folder (user-folder view).
    pub folder_id: Option<i64>,
    pub cursor: Option<ThreadCursor>,
    pub limit: i64,
    /// Which end of the timeline pages start from. Cursors continue in the
    /// order of the page that gave them.
    pub order: ListOrder,
}

impl ListOrder {
    /// The SQL direction of this order's timeline.
    const fn direction(self) -> &'static str {
        match self {
            Self::NewestFirst => "DESC",
            Self::OldestFirst => "ASC",
        }
    }

    /// The comparison that keeps rows past a keyset cursor in this order.
    const fn past(self) -> &'static str {
        match self {
            Self::NewestFirst => "<",
            Self::OldestFirst => ">",
        }
    }
}

/// Important/Other follows the newest incoming message. Requiring every
/// historical message to have the same type made mixed threads match neither
/// tab (for example, an automated notification followed by a human reply).
const HUMAN_BUCKET: &str = "(SELECT m.is_automated FROM messages m
        WHERE m.thread_id = t.id AND m.is_draft = 0 AND m.is_outgoing = 0
        ORDER BY m.date DESC, m.id DESC LIMIT 1) = 0";

const AUTO_BUCKET: &str = "(SELECT m.is_automated FROM messages m
        WHERE m.thread_id = t.id AND m.is_draft = 0 AND m.is_outgoing = 0
        ORDER BY m.date DESC, m.id DESC LIMIT 1) = 1";

/// A send queued for a time the user chose, not just the undo-send window:
/// waiting, under way, or failed and waiting for the user.
pub(super) const SCHEDULED_SEND: &str =
    "pa.kind = 'send' AND pa.state IN ('pending', 'inflight', 'failed')
    AND json_extract(pa.payload, '$.scheduled') = 1";

/// Message `m` is a draft in Drafts. Its own folder decides, not its Gmail
/// labels: Gmail keeps the DRAFT label of a draft in Trash. A scheduled draft
/// waits in Scheduled instead, as in Gmail.
pub(super) fn in_drafts() -> String {
    format!(
        "m.is_draft = 1
         AND EXISTS (SELECT 1 FROM folders home
                     WHERE home.id = m.folder_id AND home.role = '{}')
         AND NOT EXISTS (SELECT 1 FROM pending_actions pa
                         WHERE pa.message_id = m.id AND {SCHEDULED_SEND})",
        roles::DRAFTS
    )
}

/// Message `m` is in neither Trash nor Spam as their lists show mail: no
/// folder of either role holds it, and in a Gmail or JMAP account no other
/// folder or label of either role holds it. Starred lists only such mail.
pub(super) fn not_in_trash_or_spam() -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM folders home
                     WHERE home.id = m.folder_id AND home.role IN ('{trash}', '{spam}'))
         AND NOT (EXISTS (SELECT 1 FROM accounts ma
                          WHERE ma.id = m.account_id
                            AND (ma.provider = 'gmail' OR ma.mail_protocol = 'jmap'))
                  AND EXISTS (SELECT 1 FROM message_folders mf
                              JOIN folders lf ON lf.id = mf.folder_id
                              WHERE mf.message_id = m.id AND lf.role IN ('{trash}', '{spam}')))",
        trash = roles::TRASH,
        spam = roles::SPAM,
    )
}

/// What the rows of a mail-list scope are read for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// One page of the timeline, in its order, from the cursor on.
    Page,
    /// The part of such a page that is this account's mail, for a list of
    /// several accounts: see [`merged_page_sql`].
    PagePart(i64),
    /// All that the scope holds, to count it or to name its rows.
    All,
}

/// The WHERE clause for one mail-list scope. Conversations match when any of
/// their messages does; messages match on their own folders, flags and labels.
/// Snooze and tab routing belong to the conversation in both groupings, so a
/// message list joins each message's thread as `t`. A page of conversations
/// starts past `args.cursor`; a page of messages adds its own.
fn build_filter(
    args: &ListArgs,
    grouping: MailGrouping,
    reading: Reading,
) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
    let mut where_clauses: Vec<String> = Vec::new();
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let messages = grouping == MailGrouping::Messages;

    let role_exists = |role: &str, bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>| {
        bind.push(Box::new(role.to_string()));
        if messages {
            return format!(
                "(EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = ?{0})
                  OR ((a.provider = 'gmail' OR a.mail_protocol = 'jmap') AND EXISTS (
                        SELECT 1 FROM message_folders mf
                        JOIN folders f ON f.id = mf.folder_id
                        WHERE mf.message_id = m.id AND f.role = ?{0}
                  )))",
                bind.len(),
            );
        }
        format!(
            "(EXISTS (SELECT 1 FROM messages m JOIN folders f ON f.id = m.folder_id
                      WHERE m.thread_id = t.id AND f.role = ?{0})
              OR EXISTS (
                    SELECT 1 FROM messages m
                    JOIN accounts ma ON ma.id = m.account_id
                     AND (ma.provider = 'gmail' OR ma.mail_protocol = 'jmap')
                    JOIN message_folders mf ON mf.message_id = m.id
                    JOIN folders f ON f.id = mf.folder_id
                    WHERE m.thread_id = t.id AND f.role = ?{0}
              ))",
            bind.len(),
        )
    };

    match args.view {
        // A conversation nobody replied to in time is back in the inbox.
        View::Inbox if messages => {
            let c = role_exists(roles::INBOX, &mut bind);
            where_clauses.push(format!(
                "({c} OR EXISTS (SELECT 1 FROM reply_reminders rr
                   WHERE rr.account_id = m.account_id AND rr.message_id = m.message_id
                     AND rr.due_at IS NOT NULL))"
            ));
            where_clauses.push("s.thread_id IS NULL".into());
        }
        View::Inbox => {
            let c = role_exists(roles::INBOX, &mut bind);
            where_clauses.push(format!(
                "({c} OR EXISTS (SELECT 1 FROM reply_reminders rr
                   WHERE rr.thread_id = t.id AND rr.due_at IS NOT NULL))"
            ));
            where_clauses.push("s.thread_id IS NULL".into());
        }
        // A star doesn't list mail in Trash or Spam here: a conversation
        // needs a starred message outside them.
        View::Starred if messages => {
            where_clauses.push(format!("m.is_starred = 1 AND {}", not_in_trash_or_spam()))
        }
        View::Starred => where_clauses.push(format!(
            "t.starred_count > 0
             AND EXISTS (SELECT 1 FROM messages m
                         WHERE m.thread_id = t.id AND m.is_starred = 1 AND {})",
            not_in_trash_or_spam()
        )),
        View::Snoozed => where_clauses.push("s.thread_id IS NOT NULL".into()),
        // From the few scheduled sends and the mail in a server's Scheduled
        // mailbox, rather than every conversation.
        View::Scheduled if messages => where_clauses.push(format!(
            "m.id IN (SELECT pa.message_id FROM pending_actions pa
                        JOIN messages draft ON draft.id = pa.message_id
                        WHERE draft.is_draft = 1 AND {SCHEDULED_SEND}
                      UNION
                      SELECT held.id FROM folders f
                        JOIN messages held ON held.folder_id = f.id
                        WHERE f.role = '{}')",
            roles::SCHEDULED
        )),
        View::Scheduled => where_clauses.push(format!(
            "t.id IN (SELECT m.thread_id FROM pending_actions pa
                        JOIN messages m ON m.id = pa.message_id
                        WHERE m.is_draft = 1 AND {SCHEDULED_SEND}
                      UNION
                      SELECT m.thread_id FROM folders f
                        JOIN messages m ON m.folder_id = f.id
                        WHERE f.role = '{}')",
            roles::SCHEDULED
        )),
        View::Sent => {
            let c = role_exists(roles::SENT, &mut bind);
            where_clauses.push(c);
        }
        View::Drafts if messages => where_clauses.push(in_drafts()),
        View::Drafts => where_clauses.push(format!(
            "EXISTS (SELECT 1 FROM messages m WHERE m.thread_id = t.id AND {})",
            in_drafts()
        )),
        View::Done => {
            let c = role_exists(roles::ARCHIVE, &mut bind);
            let inbox = role_exists(roles::INBOX, &mut bind);
            where_clauses.push(c);
            where_clauses.push(format!("NOT {inbox}"));
        }
        View::Trash => {
            let c = role_exists(roles::TRASH, &mut bind);
            where_clauses.push(c);
        }
        View::Spam => {
            let c = role_exists(roles::SPAM, &mut bind);
            where_clauses.push(c);
        }
        View::All => {}
    }

    let account_column = if messages {
        "m.account_id"
    } else {
        "t.account_id"
    };
    // A page of one account's mail is read from that account's index, which
    // is in the timeline's order. Naming the account's own row has it found
    // once, before its mail: the join of a page cannot lead from the mail to
    // it, see [`thread_tables!`].
    let page = reading != Reading::All;
    if let Some(acc) = args.account_id {
        bind.push(Box::new(acc));
        let account = bind.len();
        where_clauses.push(if page {
            format!("{account_column} = ?{account} AND a.id = ?{account}")
        } else {
            format!("{account_column} = ?{account}")
        });
    }
    if let Reading::PagePart(account) = reading {
        // The parts of a page differ in nothing but this id, so it is
        // written out and they share every bound value.
        where_clauses.push(format!("{account_column} = {account} AND a.id = {account}"));
    } else if let Some(account_ids) = &args.account_ids {
        let clause = super::search::account_set_clause(account_column, account_ids, &mut bind);
        where_clauses.push(match account_ids.as_slice() {
            [_] if page => {
                let row = super::search::account_set_clause("a.id", account_ids, &mut bind);
                format!("{clause} AND {row}")
            }
            // A page of more accounts than are read one by one, see
            // [`merged_accounts`], is read along the timeline, which ends
            // when the page is full. The unary plus keeps the accounts'
            // index out of it: through that index the planner reads all the
            // mail those accounts hold and sorts it.
            [_, _, ..] if page => format!("+{clause}"),
            _ => clause,
        });
    }
    match &args.tab {
        Some(TabFilter::Important) => where_clauses.push(format!(
            "(t.routed_tab = 'important'
              OR ((t.routed_tab IS NULL OR t.routed_tab = 'pending') AND ({HUMAN_BUCKET})))"
        )),
        Some(TabFilter::Other) => where_clauses.push(format!(
            "(t.routed_tab = 'other'
              OR ((t.routed_tab IS NULL OR t.routed_tab = 'pending') AND ({AUTO_BUCKET})))"
        )),
        Some(TabFilter::AutoLabel(id)) => {
            bind.push(Box::new(format!("label:{id}")));
            where_clauses.push(format!("t.routed_tab = ?{}", bind.len()));
        }
        Some(TabFilter::ManualLabel(id)) if messages => {
            bind.push(Box::new(*id));
            where_clauses.push(format!(
                "EXISTS (SELECT 1 FROM message_labels ml
                         WHERE ml.message_id = m.id AND ml.label_id = ?{})",
                bind.len()
            ));
        }
        Some(TabFilter::ManualLabel(id)) => {
            bind.push(Box::new(*id));
            where_clauses.push(format!(
                "EXISTS (SELECT 1 FROM message_labels ml JOIN messages m ON m.id = ml.message_id
                         WHERE m.thread_id = t.id AND ml.label_id = ?{})",
                bind.len()
            ));
        }
        None => {}
    }
    if let Some(folder_id) = args.folder_id
        && messages
    {
        bind.push(Box::new(folder_id));
        where_clauses.push(format!(
            "(m.folder_id = ?{0}
              OR ((a.provider = 'gmail' OR a.mail_protocol = 'jmap') AND EXISTS (
                    SELECT 1 FROM message_folders mf
                    WHERE mf.message_id = m.id AND mf.folder_id = ?{0}
              )))",
            bind.len()
        ));
    } else if let Some(folder_id) = args.folder_id {
        bind.push(Box::new(folder_id));
        where_clauses.push(format!(
            "EXISTS (SELECT 1 FROM messages m
                     WHERE m.thread_id = t.id AND (
                       m.folder_id = ?{0}
                       OR (
                         EXISTS (SELECT 1 FROM accounts ma
                                 WHERE ma.id = m.account_id
                                   AND (ma.provider = 'gmail' OR ma.mail_protocol = 'jmap'))
                         AND EXISTS (SELECT 1 FROM message_folders mf
                                     WHERE mf.message_id = m.id AND mf.folder_id = ?{0})
                       )
                     ))",
            bind.len()
        ));
    }
    if page
        && !messages
        && let Some(cur) = args.cursor
    {
        bind.push(Box::new(cur.last_message_at));
        let timestamp_parameter = bind.len();
        bind.push(Box::new(cur.thread_id));
        let id_parameter = bind.len();
        where_clauses.push(format!(
            "(t.last_message_at, t.id) {} (?{timestamp_parameter}, ?{id_parameter})",
            args.order.past()
        ));
    }

    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", where_clauses.join(" AND "))
    };
    (where_sql, bind)
}

pub fn list(conn: &Connection, args: &ListArgs) -> Result<ThreadPage> {
    let (sql, bind) = list_sql(args);

    let mut stmt = conn.prepare(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    let mut threads = stmt
        .query_map(params_ref.as_slice(), summary_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let next_cursor = if threads.len() as i64 > args.limit {
        threads.truncate(args.limit as usize);
        threads.last().map(|thread| ThreadCursor {
            last_message_at: thread.last_message_at,
            thread_id: thread.id,
        })
    } else {
        None
    };
    Ok(ThreadPage {
        threads,
        next_cursor,
    })
}

/// The most accounts whose mail a page reads one by one. A statement names
/// each of them, and takes longer to prepare with every one.
const MERGED_ACCOUNTS: usize = 32;

/// The accounts of a list of several, when a page reads their mail one by
/// one: see [`merged_page_sql`].
fn merged_accounts(args: &ListArgs) -> Option<Vec<i64>> {
    if args.account_id.is_some() {
        return None;
    }
    let mut accounts = args.account_ids.clone()?;
    accounts.sort_unstable();
    accounts.dedup();
    (2..=MERGED_ACCOUNTS)
        .contains(&accounts.len())
        .then_some(accounts)
}

/// One page of the mail of several accounts. Each of `parts` finds one
/// account's rows through that account's own index, which is in the
/// timeline's order, so SQLite merges them as it reads and stops when the
/// page is full: what a page costs follows what it shows. Read along the
/// whole timeline instead, a page of accounts with little mail, or a list's
/// last page, went on to the timeline's end to learn that no more rows
/// follow, through all the mail of every other account.
///
/// `row` is the alias of the listed table and `time` the column the
/// timeline orders by. The rows are then read by their ids. The unary plus
/// has those few rows sorted, where naming the columns would offer the
/// timeline's index for the order, and with it the walk this avoids.
fn merged_page_sql(
    select: &str,
    tables: &str,
    (row, time): (&str, &str),
    parts: &[String],
    order: ListOrder,
    limit: i64,
) -> String {
    let direction = order.direction();
    let parts = parts
        .iter()
        .map(|where_sql| format!("SELECT {row}.id, {time} {tables} {where_sql}"))
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    format!(
        "{select} WHERE {row}.id IN (
             SELECT id FROM ({parts} ORDER BY 2 {direction}, 1 {direction} LIMIT {}))
         ORDER BY +{time} {direction}, +{row}.id {direction}",
        limit + 1
    )
}

fn list_sql(args: &ListArgs) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
    if let Some(accounts) = merged_accounts(args) {
        // Every part binds the same values in the same places.
        let mut bind = Vec::new();
        let mut parts = Vec::with_capacity(accounts.len());
        for account in accounts {
            let (where_sql, shared) = build_filter(
                args,
                MailGrouping::Conversations,
                Reading::PagePart(account),
            );
            parts.push(where_sql);
            bind = shared;
        }
        let sql = merged_page_sql(
            SUMMARY_SELECT,
            thread_tables!(),
            ("t", "t.last_message_at"),
            &parts,
            args.order,
            args.limit,
        );
        return (sql, bind);
    }
    let (where_sql, bind) = build_filter(args, MailGrouping::Conversations, Reading::Page);
    let direction = args.order.direction();
    (
        format!(
            "{SUMMARY_SELECT} {where_sql}
             ORDER BY t.last_message_at {direction}, t.id {direction} LIMIT {}",
            args.limit + 1
        ),
        bind,
    )
}

/// When a list row's timeline puts it: a conversation's latest message, or
/// a message's own date. None for a row that is gone.
pub fn row_time(conn: &Connection, grouping: MailGrouping, id: i64) -> Result<Option<i64>> {
    let sql = match grouping {
        MailGrouping::Conversations => "SELECT last_message_at FROM threads WHERE id = ?1",
        MailGrouping::Messages => "SELECT date FROM messages WHERE id = ?1",
    };
    Ok(conn.query_row(sql, [id], |row| row.get(0)).optional()?)
}

/// Query-plan details for the exact list shape, including its cursor/filter.
pub fn list_query_plan(conn: &Connection, args: &ListArgs) -> Result<Vec<String>> {
    let (sql, bind) = list_sql(args);
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    Ok(stmt
        .query_map(params_ref.as_slice(), |row| row.get(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Count the exact result set represented by `ListArgs` without materializing
/// thread summaries or walking cursor pages. Keeping this on the same filter
/// builder as `list` prevents sidebar totals from drifting from list contents.
pub fn count(conn: &Connection, args: &ListArgs) -> Result<usize> {
    let (where_sql, bind) = build_filter(args, MailGrouping::Conversations, Reading::All);
    let sql = format!(
        "SELECT COUNT(*)
         FROM threads t
         JOIN accounts a ON a.id = t.account_id
         LEFT JOIN snoozes s ON s.thread_id = t.id
         {where_sql}"
    );
    let params_ref: Vec<&dyn rusqlite::types::ToSql> =
        bind.iter().map(|value| value.as_ref()).collect();
    let count = conn.query_row(&sql, params_ref.as_slice(), |row| row.get::<_, i64>(0))?;
    Ok(count.max(0) as usize)
}

fn message_summary_from_row(row: &Row) -> rusqlite::Result<MessageSummary> {
    Ok(MessageSummary {
        id: row.get("id")?,
        thread_id: row.get("thread_id")?,
        account_id: row.get("account_id")?,
        account_email: row.get("account_email")?,
        account_addresses: parse_json_column(&row.get::<_, String>("account_addresses")?, 4)?,
        subject: row.get("subject")?,
        snippet: row.get("snippet")?,
        from: Address {
            name: row.get("from_name")?,
            email: row
                .get::<_, Option<String>>("from_addr")?
                .unwrap_or_default(),
        },
        to: parse_addrs(&row.get::<_, String>("to_json")?, 9)?,
        date: row.get("date")?,
        is_read: row.get::<_, i64>("is_read")? != 0,
        is_starred: row.get::<_, i64>("is_starred")? != 0,
        is_draft: row.get::<_, i64>("is_draft")? != 0,
        is_outgoing: row.get::<_, i64>("is_outgoing")? != 0,
        has_attachments: row.get::<_, i64>("has_attachments")? != 0,
        has_replied: row.get::<_, i64>("has_replied")? != 0,
        high_importance: row.get::<_, i64>("importance")? > 0,
        snoozed_until: row.get("snoozed_until")?,
        reply_reminder_at: row.get("reply_reminder_at")?,
        reply_reminder_due: row.get::<_, i64>("reply_reminder_due")? != 0,
        labels: parse_id_list(
            &row.get::<_, Option<String>>("label_ids")?
                .unwrap_or_default(),
        ),
        verification_code: row.get("verification_code")?,
        first_attachment: first_attachment(row)?,
        attachment_total: row.get("attachment_total")?,
    })
}

/// The tables a message's list row is read from: its conversation is joined
/// as `t` for the conversation-level filters `build_filter` shares between
/// groupings, and its account as in [`thread_tables!`].
macro_rules! message_tables {
    () => {
        "FROM messages m
    JOIN threads t ON t.id = m.thread_id
    JOIN accounts a ON a.id = +m.account_id
    LEFT JOIN snoozes s ON s.thread_id = m.thread_id"
    };
}

/// A message as a list row. A CROSS JOIN is read in the order written: an
/// answer is looked up after the reference that names the message, not once
/// for each of the account's mail.
const MESSAGE_SUMMARY_SELECT: &str = concat!(
    "
    SELECT m.id, m.thread_id, m.account_id, a.email AS account_email,
           COALESCE((SELECT json_group_array(si.email)
                     FROM sender_identities si
                     WHERE si.account_id = m.account_id
                       AND (si.is_primary = 1 OR si.verification_status = 'accepted')), '[]')
             AS account_addresses,
           COALESCE(m.local_subject_prefix, '') || m.subject AS subject,
           m.snippet, m.from_name, m.from_addr, m.to_json, m.date,
           m.is_read, m.is_starred, m.is_draft, m.is_outgoing, m.has_attachments, m.importance,
           (m.message_id IS NOT NULL AND EXISTS (
               SELECT 1 FROM message_refs mr
               CROSS JOIN messages reply ON reply.id = mr.message_id
               WHERE mr.ref_message_id = m.message_id
                 AND reply.account_id = m.account_id
                 AND reply.is_outgoing = 1
                 AND reply.is_draft = 0
           )) AS has_replied,
           s.wake_at AS snoozed_until,
           (SELECT rr.remind_at FROM reply_reminders rr
              WHERE rr.account_id = m.account_id AND rr.message_id = m.message_id)
             AS reply_reminder_at,
           EXISTS (SELECT 1 FROM reply_reminders rr
                   WHERE rr.account_id = m.account_id AND rr.message_id = m.message_id
                     AND rr.due_at IS NOT NULL) AS reply_reminder_due,
           (SELECT group_concat(ml.label_id) FROM message_labels ml
              WHERE ml.message_id = m.id) AS label_ids,
           m.verification_code,
           COALESCE(
               (SELECT json_array(-d.id, d.filename, d.mime_type, NULL, 0)
                  FROM draft_attachments d WHERE d.draft_id = m.id AND m.is_draft = 1
                  ORDER BY d.id LIMIT 1),
               (SELECT json_array(f.id, f.filename, f.mime_type, f.size,
                                  f.unpacked IS NULL AND f.parent_id IS NULL)
                  FROM attachments f
                  WHERE f.message_id = m.id AND ",
    is_a_file!("f"),
    "
                  ORDER BY COALESCE(f.parent_id, f.id), f.id LIMIT 1)) AS first_attachment,
           COALESCE(
               NULLIF((SELECT COUNT(*) FROM draft_attachments d
                         WHERE d.draft_id = m.id AND m.is_draft = 1), 0),
               (SELECT COUNT(*) FROM attachments f
                  WHERE f.message_id = m.id AND ",
    is_a_file!("f"),
    ")) AS attachment_total
    ",
    message_tables!()
);

/// One page of the message timeline for the scope in `args`, in
/// `args.order`. `args.cursor` is ignored; messages page by `cursor`.
pub fn list_messages(
    conn: &Connection,
    args: &ListArgs,
    cursor: Option<MessageCursor>,
) -> Result<MessagePage> {
    let (sql, bind) = list_messages_sql(args, cursor);
    let mut stmt = conn.prepare(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    let mut messages = stmt
        .query_map(params_ref.as_slice(), message_summary_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_cursor = if messages.len() as i64 > args.limit {
        messages.truncate(args.limit as usize);
        messages.last().map(|message| MessageCursor {
            date: message.date,
            message_id: message.id,
        })
    } else {
        None
    };
    Ok(MessagePage {
        messages,
        next_cursor,
    })
}

fn list_messages_sql(
    args: &ListArgs,
    cursor: Option<MessageCursor>,
) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
    // Rows past the cursor, whose values come after the filter's own.
    let past_cursor = |where_sql: String, bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>| {
        let Some(cursor) = cursor else {
            return where_sql;
        };
        bind.push(Box::new(cursor.date));
        let date_parameter = bind.len();
        bind.push(Box::new(cursor.message_id));
        let id_parameter = bind.len();
        let clause = format!(
            "(m.date, m.id) {} (?{date_parameter}, ?{id_parameter})",
            args.order.past()
        );
        if where_sql.is_empty() {
            format!("WHERE {clause}")
        } else {
            format!("{where_sql} AND {clause}")
        }
    };
    if let Some(accounts) = merged_accounts(args) {
        let mut bind = Vec::new();
        let mut parts = Vec::with_capacity(accounts.len());
        for account in accounts {
            let (where_sql, mut shared) =
                build_filter(args, MailGrouping::Messages, Reading::PagePart(account));
            parts.push(past_cursor(where_sql, &mut shared));
            bind = shared;
        }
        let sql = merged_page_sql(
            MESSAGE_SUMMARY_SELECT,
            message_tables!(),
            ("m", "m.date"),
            &parts,
            args.order,
            args.limit,
        );
        return (sql, bind);
    }
    let (where_sql, mut bind) = build_filter(args, MailGrouping::Messages, Reading::Page);
    let where_sql = past_cursor(where_sql, &mut bind);
    let direction = args.order.direction();
    (
        format!(
            "{MESSAGE_SUMMARY_SELECT} {where_sql}
             ORDER BY m.date {direction}, m.id {direction} LIMIT {}",
            args.limit + 1
        ),
        bind,
    )
}

/// The unread messages this device keeps that a mail list shows, newest
/// first.
pub fn unread_message_ids(conn: &Connection, args: &ListArgs) -> Result<Vec<i64>> {
    let (where_sql, bind) = build_filter(args, MailGrouping::Messages, Reading::All);
    let filter = if where_sql.is_empty() {
        "WHERE m.is_read = 0".to_owned()
    } else {
        format!("{where_sql} AND m.is_read = 0")
    };
    let sql = format!(
        "SELECT m.id FROM messages m
         JOIN threads t ON t.id = m.thread_id
         JOIN accounts a ON a.id = m.account_id
         LEFT JOIN snoozes s ON s.thread_id = m.thread_id
         {filter}
         ORDER BY m.date DESC, m.id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    Ok(stmt
        .query_map(params_ref.as_slice(), |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Query-plan details for the message list, including its cursor and filter.
pub fn list_messages_query_plan(
    conn: &Connection,
    args: &ListArgs,
    cursor: Option<MessageCursor>,
) -> Result<Vec<String>> {
    let (sql, bind) = list_messages_sql(args, cursor);
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    Ok(stmt
        .query_map(params_ref.as_slice(), |row| row.get(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Summaries for many messages in one query, returned in `message_ids` order.
/// Ids that no longer exist, or have no conversation yet, are skipped.
pub fn get_message_summaries(
    conn: &Connection,
    message_ids: &[i64],
) -> Result<Vec<MessageSummary>> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = message_ids
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("{MESSAGE_SUMMARY_SELECT} WHERE m.id IN ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            rusqlite::params_from_iter(message_ids.iter()),
            message_summary_from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut by_id: std::collections::HashMap<i64, MessageSummary> =
        rows.into_iter().map(|m| (m.id, m)).collect();
    Ok(message_ids
        .iter()
        .filter_map(|id| by_id.remove(id))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_reports_only_sent_replies_as_replied() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (thread_id, _) =
            crate::db::testutil::seed_message(&conn, "sender@example.com", "Update", false);

        assert!(!get_summary(&conn, thread_id).unwrap().unwrap().has_replied);

        let insert_message = |uid: i64,
                              message_id: &str,
                              is_draft: bool,
                              is_outgoing: bool,
                              references_original: bool| {
            let from_addr = if is_outgoing {
                "me@test.dev"
            } else {
                "sender@example.com"
            };
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
                 from_addr, date, is_read, is_draft, is_outgoing)
                 VALUES (?1, 1, 1, ?2, ?3, 'Re: Update', ?4, 1100, 1, ?5, ?6)",
                params![
                    thread_id,
                    uid,
                    message_id,
                    from_addr,
                    is_draft as i64,
                    is_outgoing as i64
                ],
            )
            .unwrap();
            if references_original {
                let reply_id = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO message_refs (message_id, ref_message_id) VALUES (?1, 'mid-1')",
                    params![reply_id],
                )
                .unwrap();
            }
        };

        insert_message(2, "incoming-reply-mid", false, false, true);
        assert!(!get_summary(&conn, thread_id).unwrap().unwrap().has_replied);

        insert_message(3, "draft-reply-mid", true, true, true);
        assert!(!get_summary(&conn, thread_id).unwrap().unwrap().has_replied);

        insert_message(4, "sent-new-message-mid", false, true, false);
        assert!(!get_summary(&conn, thread_id).unwrap().unwrap().has_replied);

        insert_message(5, "sent-reply-mid", false, true, true);
        recompute(&conn, thread_id).unwrap();

        assert!(get_summary(&conn, thread_id).unwrap().unwrap().has_replied);
    }

    /// Whom a conversation's row names until someone else has written in it.
    #[test]
    fn a_conversation_only_the_user_wrote_in_names_whom_it_went_to() {
        const ME: &str = "me@test.dev";
        const SENT: (bool, bool) = (true, false);
        const DRAFT: (bool, bool) = (true, true);
        const RECEIVED: (bool, bool) = (false, false);
        // From, whether it's outgoing and a draft, then To, Cc and Bcc.
        type Mail<'a> = (&'a str, (bool, bool), [&'a [&'a str]; 3]);
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT OR REPLACE INTO sender_identities (account_id, email, is_primary,
                                                       verification_status)
             VALUES (1, 'me@test.dev', 1, 'accepted'), (1, 'alias@test.dev', 0, 'accepted'),
                    (1, 'claimed@test.dev', 0, 'pending')",
        )
        .unwrap();
        let named =
            |mails: &[Mail]| {
                conn.execute(
                    "INSERT INTO threads (account_id, subject_norm) VALUES (1, 'plans')",
                    [],
                )
                .unwrap();
                let thread = conn.last_insert_rowid();
                for (index, (from, (outgoing, draft), people)) in mails.iter().enumerate() {
                    let [to, cc, bcc] = people.map(|list| {
                        let list = list.iter().map(|email| Address {
                            name: None,
                            email: (*email).into(),
                        });
                        serde_json::to_string(&list.collect::<Vec<_>>()).unwrap()
                    });
                    conn.execute(
                    "INSERT INTO messages (thread_id, account_id, folder_id, subject, from_addr,
                                           is_outgoing, is_draft, to_json, cc_json, bcc_json, date)
                     VALUES (?1, 1, 1, 'Plans', ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![thread, from, outgoing, draft, to, cc, bcc, 1000 + index as i64],
                )
                .unwrap();
                }
                recompute(&conn, thread).unwrap();
                let sent_to = get_summary(&conn, thread).unwrap().unwrap().sent_to;
                Vec::from_iter(sent_to.into_iter().map(|person| person.email))
            };

        let to_ann: Mail = (ME, SENT, [&["ann@x.test"], &["cc@x.test"], &[]]);
        assert_eq!(named(&[to_ann]), ["ann@x.test"]);
        assert_eq!(
            named(&[(ME, SENT, [&[], &["cc@x.test"], &[]])]),
            ["cc@x.test"]
        );
        // A mailing goes to its sender, and to everyone else in Bcc.
        let mailing: Mail = (ME, SENT, [&[ME], &[], &["b@x.test", "c@x.test"]]);
        assert_eq!(named(&[mailing]), ["b@x.test", "c@x.test"]);
        // Only to oneself: the sender names it.
        assert!(named(&[(ME, SENT, [&["ME@test.dev"], &[], &[]])]).is_empty());
        assert!(named(&[(ME, SENT, [&["alias@test.dev"], &[], &[]])]).is_empty());

        // The newest message tells, unless it's a draft for no one yet.
        let to_ben: Mail = ("alias@test.dev", SENT, [&["ben@x.test", ME], &[], &[]]);
        assert_eq!(named(&[to_ann, to_ben]), ["ben@x.test"]);
        let empty: Mail = (ME, DRAFT, [&[], &[], &[]]);
        assert_eq!(named(&[to_ann, empty]), ["ann@x.test"]);
        assert!(named(&[empty]).is_empty());
        assert_eq!(
            named(&[(ME, DRAFT, [&["ann@x.test"], &[], &[]])]),
            ["ann@x.test"]
        );

        // Sent from another program, or as an address not confirmed yet.
        let elsewhere: Mail = ("Me@Test.dev", RECEIVED, [&["ann@x.test"], &[], &[]]);
        assert_eq!(named(&[elsewhere]), ["ann@x.test"]);
        let claimed: Mail = ("claimed@test.dev", SENT, [&["ann@x.test"], &[], &[]]);
        assert_eq!(named(&[claimed]), ["ann@x.test"]);

        // Someone else wrote, before or after.
        let from_ann: Mail = ("ann@x.test", RECEIVED, [&[ME, "carl@x.test"], &[], &[]]);
        for mails in [
            &[from_ann][..],
            &[to_ann, from_ann],
            &[from_ann, to_ann],
            &[from_ann, (ME, DRAFT, [&["ann@x.test"], &[], &[]])],
        ] {
            assert!(named(mails).is_empty());
        }

        // Mail kept on this device: its account has no address.
        conn.execute("DELETE FROM sender_identities", []).unwrap();
        assert_eq!(named(&[to_ann, to_ben]), ["ben@x.test"]);
        assert!(named(&[(ME, SENT, [&[ME], &[], &[]])]).is_empty());
        assert!(named(&[from_ann]).is_empty());
    }

    #[test]
    fn summary_takes_the_code_the_server_received_last() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (thread_id, real) =
            crate::db::testutil::seed_message(&conn, "noreply@acme.test", "Your code", true);
        conn.execute(
            "UPDATE messages SET verification_code = '111111', internal_date = 2000 WHERE id = ?1",
            [real],
        )
        .unwrap();
        // A Date its sender set in the future doesn't make a message newer.
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, internal_date, verification_code)
             VALUES (?1, 1, 1, 2, 'forged-code', 'Re: Your code', 'x@evil.test', 9999, 1500, '999999')",
            [thread_id],
        )
        .unwrap();
        assert_eq!(
            get_summary(&conn, thread_id)
                .unwrap()
                .unwrap()
                .verification_code
                .as_deref(),
            Some("111111")
        );
    }

    #[test]
    fn summary_offers_the_newest_message_code() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (thread_id, first) =
            crate::db::testutil::seed_message(&conn, "noreply@acme.test", "Your code", true);
        conn.execute(
            "UPDATE messages SET verification_code = '111111' WHERE id = ?1",
            [first],
        )
        .unwrap();
        let code = || {
            get_summary(&conn, thread_id)
                .unwrap()
                .unwrap()
                .verification_code
        };
        assert_eq!(code().as_deref(), Some("111111"));

        // A newer code replaces the one before it.
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, verification_code)
             VALUES (?1, 1, 1, 2, 'second-code', 'Your code', 'noreply@acme.test', 1100, '222222')",
            [thread_id],
        )
        .unwrap();
        assert_eq!(code().as_deref(), Some("222222"));

        // A reply after it leaves the row without one.
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_outgoing)
             VALUES (?1, 1, 1, 3, 'reply', 'Re: Your code', 'me@test.dev', 1200, 1)",
            [thread_id],
        )
        .unwrap();
        assert_eq!(code(), None);
    }

    #[test]
    fn summary_offers_the_newest_file() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (thread_id, first) =
            crate::db::testutil::seed_message(&conn, "billing@acme.test", "Invoice", false);
        let summary = || get_summary(&conn, thread_id).unwrap().unwrap();
        let add_file = |message_id: i64, name: &str, size: Option<i64>, inline: bool| {
            conn.execute(
                "INSERT INTO attachments (message_id, filename, mime_type, size, is_inline)
                 VALUES (?1, ?2, 'application/pdf', ?3, ?4)",
                params![message_id, name, size, inline],
            )
            .unwrap();
            conn.last_insert_rowid()
        };

        // Images the body shows through `cid:` links belong to it.
        conn.execute(
            "INSERT INTO attachments (message_id, filename, mime_type, size, content_id, is_inline)
             VALUES (?1, 'logo.png', 'image/png', 900, 'logo@acme.test', 1)",
            [first],
        )
        .unwrap();
        assert!(summary().first_attachment.is_none());
        assert_eq!(summary().attachment_total, 0);

        let invoice = add_file(first, "invoice.pdf", Some(52_000), false);
        // An inline file the body doesn't show is a file all the same.
        add_file(first, "terms.pdf", Some(8_000), true);
        let file = summary().first_attachment.unwrap();
        assert_eq!(file.id, invoice);
        assert_eq!(file.filename.as_deref(), Some("invoice.pdf"));
        assert_eq!(file.mime_type.as_deref(), Some("application/pdf"));
        assert_eq!(file.size, Some(52_000));
        assert!(!file.is_inline);
        assert_eq!(summary().attachment_total, 2);

        // A newer message's file leads, and the count spans the thread.
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date)
             VALUES (?1, 1, 1, 2, 'receipt', 'Re: Invoice', 'billing@acme.test', 1100)",
            [thread_id],
        )
        .unwrap();
        let receipt = add_file(conn.last_insert_rowid(), "receipt.pdf", None, false);
        let file = summary().first_attachment.unwrap();
        assert_eq!(file.id, receipt);
        assert_eq!(file.size, None);
        assert_eq!(summary().attachment_total, 3);

        // A synced file keeps its stored type, also when it has none. Only a
        // file of a draft gets the type of its name.
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date)
             VALUES (?1, 1, 1, 3, 'scan', 'Re: Invoice', 'billing@acme.example', 1200)",
            [thread_id],
        )
        .unwrap();
        let scan_message = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO attachments (message_id, filename, mime_type, is_inline)
             VALUES (?1, 'scan.pdf', NULL, 0)",
            [scan_message],
        )
        .unwrap();
        let file = summary().first_attachment.unwrap();
        assert_eq!(file.filename.as_deref(), Some("scan.pdf"));
        assert_eq!(file.mime_type, None);
        let [row] = get_message_summaries(&conn, &[scan_message])
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(row.first_attachment.unwrap().mime_type, None);
    }

    #[test]
    fn scalar_count_matches_the_unpaginated_list_filter() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        for subject in ["one", "two", "three"] {
            crate::db::testutil::seed_message(&conn, "sender@example.com", subject, false);
        }

        let args = ListArgs {
            view: View::Inbox,
            tab: None,
            account_id: Some(1),
            account_ids: None,
            folder_id: Some(1),
            cursor: None,
            limit: 2,
            order: ListOrder::NewestFirst,
        };
        let page = list(&conn, &args).unwrap();

        assert_eq!(page.threads.len(), 2);
        assert!(page.next_cursor.is_some());
        assert_eq!(count(&conn, &args).unwrap(), 3);
    }

    #[test]
    fn account_sets_list_and_count_only_their_accounts() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (first, _) = crate::db::testutil::seed_message(&conn, "a@one.dev", "one", false);
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (2,'me2@test.dev','generic','password','me2','h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2,2,'INBOX','inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             VALUES (99, 2, 'two', 1, 1000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read, is_automated, is_draft, is_outgoing)
             VALUES (99, 2, 2, 99, 'mid-99', 'two', 'b@two.dev', 1000, 0, 0, 0, 0)",
            [],
        )
        .unwrap();

        let listed = |account_ids: Option<Vec<i64>>| {
            let args = ListArgs {
                view: View::Inbox,
                tab: None,
                account_id: None,
                account_ids,
                folder_id: None,
                cursor: None,
                limit: 50,
                order: ListOrder::NewestFirst,
            };
            let mut ids = list(&conn, &args)
                .unwrap()
                .threads
                .iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>();
            ids.sort();
            assert_eq!(count(&conn, &args).unwrap(), ids.len());
            ids
        };
        assert_eq!(listed(None), vec![first, 99]);
        assert_eq!(listed(Some(vec![2])), vec![99]);
        assert_eq!(listed(Some(vec![1, 2])), vec![first, 99]);
        assert_eq!(listed(Some(Vec::new())), Vec::<i64>::new());
    }

    #[test]
    fn keyset_cursor_never_skips_threads_with_the_same_timestamp() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        for subject in ["one", "two", "three"] {
            crate::db::testutil::seed_message(&conn, "sender@example.com", subject, false);
        }

        let first = list(
            &conn,
            &ListArgs {
                view: View::Inbox,
                tab: None,
                account_id: None,
                account_ids: None,
                folder_id: None,
                cursor: None,
                limit: 2,
                order: ListOrder::NewestFirst,
            },
        )
        .unwrap();
        let second = list(
            &conn,
            &ListArgs {
                view: View::Inbox,
                tab: None,
                account_id: None,
                account_ids: None,
                folder_id: None,
                cursor: first.next_cursor,
                limit: 2,
                order: ListOrder::NewestFirst,
            },
        )
        .unwrap();

        let ids = first
            .threads
            .iter()
            .chain(second.threads.iter())
            .map(|thread| thread.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec![3, 2, 1]);
        assert!(second.next_cursor.is_none());
    }

    #[test]
    fn account_keyset_cursor_seeks_the_recent_index() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        for subject in ["one", "two", "three"] {
            crate::db::testutil::seed_message(&conn, "sender@example.com", subject, false);
        }
        let args = ListArgs {
            view: View::Inbox,
            tab: None,
            account_id: Some(1),
            account_ids: None,
            folder_id: None,
            cursor: Some(ThreadCursor {
                last_message_at: i64::MAX,
                thread_id: i64::MAX,
            }),
            limit: 2,
            order: ListOrder::NewestFirst,
        };
        let plan = list_query_plan(&conn, &args).unwrap();
        assert!(
            plan.iter().any(|line| {
                line.contains("idx_threads_recent") && line.contains("last_message_at<?")
            }),
            "keyset cursor must seek by account and timestamp: {plan:?}"
        );
    }

    /// The list finds the files of drafts through the index of drafts, and
    /// reads no message row of the other conversations for their files.
    #[test]
    fn the_list_finds_the_files_of_drafts_without_the_other_messages() {
        let conn = crate::db::testutil::conn();
        let plan = list_query_plan(&conn, &scope(View::Inbox)).unwrap();
        let count = |step: &str| plan.iter().filter(|line| line.contains(step)).count();
        assert_eq!(
            count("SEARCH sm USING COVERING INDEX idx_messages_drafts"),
            2,
            "{plan:?}"
        );
        assert_eq!(
            count("SEARCH fm USING COVERING INDEX idx_messages_thread "),
            2,
            "{plan:?}"
        );
    }

    /// Whom a conversation went to is looked up among its own messages, in
    /// the order of their dates.
    #[test]
    fn the_list_finds_whom_mail_went_to_in_its_conversation() {
        let conn = crate::db::testutil::conn();
        let plan = list_query_plan(&conn, &scope(View::Sent)).unwrap();
        for step in ["SEARCH theirs", "SEARCH ours"] {
            let step = format!("{step} USING INDEX idx_messages_thread (thread_id=?)");
            assert!(plan.contains(&step), "{step}: {plan:?}");
        }
    }

    #[test]
    fn starred_leaves_out_mail_in_trash_and_spam() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
             (2, 1, 'Trash', 'trash'), (3, 1, 'Junk', 'spam');
             INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                   incoming_port, smtp_host, smtp_port, created_at,
                                   mail_protocol, settings_json)
             SELECT 2, 'gmail@test.dev', 'gmail', auth_kind, 'gmail', incoming_host,
                    incoming_port, smtp_host, smtp_port, created_at, 'gmail', settings_json
             FROM accounts WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES
             (4, 2, '[Gmail]/All Mail', 'all'), (5, 2, '[Gmail]/Trash', 'trash');",
        )
        .unwrap();
        // A starred message in the inbox, in Trash, in Spam, and in a Gmail
        // account's All Mail with the Trash label.
        let starred = |subject: &str, account: i64, folder: i64| {
            let (thread_id, message_id) =
                crate::db::testutil::seed_message(&conn, "sender@example.com", subject, false);
            conn.execute(
                "UPDATE messages SET account_id = ?1, folder_id = ?2, is_starred = 1
                 WHERE id = ?3",
                params![account, folder, message_id],
            )
            .unwrap();
            conn.execute(
                "UPDATE threads SET account_id = ?1 WHERE id = ?2",
                params![account, thread_id],
            )
            .unwrap();
            recompute(&conn, thread_id).unwrap();
            (thread_id, message_id)
        };
        let (kept, kept_message) = starred("Kept", 1, 1);
        let (trashed, _) = starred("Trashed", 1, 2);
        let (junk, _) = starred("Junk", 1, 3);
        let (labelled, labelled_message) = starred("Labelled", 2, 4);
        conn.execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 5)",
            [labelled_message],
        )
        .unwrap();
        // A reply in Trash leaves its conversation in Starred, whose star is
        // on a message outside Trash.
        let (own_thread, reply) =
            crate::db::testutil::seed_message(&conn, "sender@example.com", "Re: Kept", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, folder_id = 2 WHERE id = ?2",
            params![kept, reply],
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        recompute(&conn, kept).unwrap();

        let thread_ids = |view| {
            let mut ids = list(&conn, &scope(view))
                .unwrap()
                .threads
                .iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            ids
        };
        assert_eq!(thread_ids(View::Starred), [kept]);
        assert_eq!(count(&conn, &scope(View::Starred)).unwrap(), 1);
        assert_eq!(message_ids(&conn, &scope(View::Starred)), [kept_message]);
        // The mail keeps its stars where Trash and Spam list it.
        assert_eq!(thread_ids(View::Trash), [kept, trashed, labelled]);
        assert_eq!(thread_ids(View::Spam), [junk]);
    }

    /// A conversation whose first message is in the inbox and whose reply was
    /// archived. Returns (thread, inbox message, archived reply).
    fn conversation_across_folders(conn: &Connection) -> (i64, i64, i64) {
        crate::db::testutil::seed_account(conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Archive', 'archive')",
            [],
        )
        .unwrap();
        let (thread_id, inbox) =
            crate::db::testutil::seed_message(conn, "sender@example.com", "Plans", false);
        let (own_thread, reply) =
            crate::db::testutil::seed_message(conn, "sender@example.com", "Re: Plans", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, folder_id = 2, date = 2000, is_starred = 1,
                                 uid = 10000 + id
             WHERE id = ?2",
            params![thread_id, reply],
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        recompute(conn, thread_id).unwrap();
        (thread_id, inbox, reply)
    }

    fn scope(view: View) -> ListArgs {
        ListArgs {
            view,
            tab: None,
            account_id: None,
            account_ids: None,
            folder_id: None,
            cursor: None,
            limit: 50,
            order: ListOrder::NewestFirst,
        }
    }

    /// Accounts 1 to `accounts`, each with an inbox that has its account's id.
    fn seed_accounts(conn: &Connection, accounts: i64) {
        crate::db::testutil::seed_account(conn);
        for account in 2..=accounts {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                 SELECT ?1, 'me' || ?1 || '@test.dev', provider, auth_kind, 'me' || ?1,
                        incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                        mail_protocol, settings_json
                 FROM accounts WHERE id = 1",
                [account],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role) VALUES (?1, ?1, 'INBOX', 'inbox')",
                [account],
            )
            .unwrap();
        }
    }

    /// `count` conversations of one inbox message each, with ids from `first`
    /// on, a second apart and dealt to the accounts 1 to `accounts` in turn.
    /// A message has its conversation's id.
    fn seed_inbox_mail(conn: &Connection, first: i64, count: i64, accounts: i64) {
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?2 - 1)
             INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             SELECT ?1 + i, 1 + i % ?3, 'plans', 1, 1000 * (?1 + i) FROM n",
            rusqlite::params![first, count, accounts],
        )
        .unwrap();
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?2 - 1)
             INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                                   subject, from_addr, date)
             SELECT ?1 + i, ?1 + i, 1 + i % ?3, 1 + i % ?3, ?1 + i, 'mid-' || (?1 + i), 'Plans',
                    'sender@example.com', 1000 * (?1 + i) FROM n",
            rusqlite::params![first, count, accounts],
        )
        .unwrap();
    }

    /// Runs `sql` to its end. Returns the ids it listed and the steps the
    /// virtual machine took.
    fn listed_in_steps(
        conn: &Connection,
        (sql, bind): (String, Vec<Box<dyn rusqlite::types::ToSql>>),
    ) -> (Vec<i64>, i64) {
        let mut statement = conn.prepare(&sql).unwrap();
        let bound: Vec<&dyn rusqlite::types::ToSql> =
            bind.iter().map(|value| value.as_ref()).collect();
        let ids = statement
            .query_map(bound.as_slice(), |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<i64>>>()
            .unwrap();
        let steps = statement.get_status(rusqlite::StatementStatus::VmStep);
        (ids, i64::from(steps))
    }

    /// One conversation of one message in the inbox of `account`, with the
    /// id and time [`seed_inbox_mail`] would give it.
    fn seed_inbox_conversation(conn: &Connection, id: i64, account: i64) {
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             VALUES (?1, ?2, 'plans', 1, 1000 * ?1)",
            [id, account],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                                   subject, from_addr, date)
             VALUES (?1, ?1, ?2, ?2, ?1, 'mid-' || ?1, 'Plans', 'sender@example.com', 1000 * ?1)",
            [id, account],
        )
        .unwrap();
    }

    /// Storing a message looks for others that refer to the same mail. That
    /// took reading all of the account's mail until the store had statistics,
    /// so a first sync slowed down with each message.
    #[test]
    fn looking_up_a_reference_reads_only_what_refers_to_it() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        seed_inbox_mail(&conn, 1, 500, 1);
        let start = ["start@example.com".to_owned()];
        crate::db::repo::messages::insert_references(&conn, 7, &start).unwrap();
        let found = by_references(&conn, 1, &start, None, |_| true).unwrap();
        assert_eq!(found, Some(7));
        let lookup = conn.prepare_cached(BY_REFERENCE).unwrap();
        let steps = lookup.get_status(rusqlite::StatementStatus::VmStep);
        assert!((1..100).contains(&steps), "{steps} steps");
    }

    /// A page ends when it is full and takes the steps of what it shows. It
    /// is read along the timeline, or for a list of several accounts merged
    /// from each account's own part of it. With no statistics, with
    /// statistics of a part of each index, or with those of a smaller store,
    /// earlier forms read every conversation or message of the accounts
    /// asked about and sorted them, and looked for a message's answer among
    /// all its account's mail. Read along the timeline, a list of accounts
    /// with little mail went through all the mail of the other accounts.
    #[test]
    fn a_page_takes_the_steps_of_what_it_shows_whatever_the_statistics() {
        // Accounts 1 to `ACCOUNTS` share the mail. One more has three
        // conversations, and the last has none.
        const ACCOUNTS: i64 = 4;
        const QUIET: i64 = 5;
        const EMPTY: i64 = 6;
        const QUIET_MAIL: [i64; 3] = [5_001, 5_002, 20_001];
        const EARLIER: i64 = 200;
        const MAIL: i64 = 4_000;
        const PAGE: usize = 20;
        // Showing a row takes a few hundred steps, and passing a row of an
        // account that was not asked about a handful.
        const STEPS_A_ROW: i64 = 2_000;
        let account_of = |id: i64| {
            if QUIET_MAIL.contains(&id) {
                QUIET
            } else {
                1 + (id - 1) % ACCOUNTS
            }
        };
        for statistics in [
            "no statistics",
            "statistics of a part of each index",
            "statistics from a smaller store",
            "current statistics",
        ] {
            let conn = crate::db::testutil::conn();
            seed_accounts(&conn, EMPTY);
            seed_inbox_mail(&conn, 1, EARLIER, ACCOUNTS);
            if statistics == "statistics from a smaller store" {
                conn.execute_batch("ANALYZE").unwrap();
            }
            seed_inbox_mail(&conn, 10_001, MAIL, ACCOUNTS);
            for id in QUIET_MAIL {
                seed_inbox_conversation(&conn, id, QUIET);
            }
            match statistics {
                "statistics of a part of each index" => conn
                    .execute_batch(
                        "PRAGMA analysis_limit = 100; ANALYZE; PRAGMA analysis_limit = 0",
                    )
                    .unwrap(),
                "current statistics" => conn.execute_batch("ANALYZE").unwrap(),
                _ => {}
            }
            let mut mail = (1..=EARLIER)
                .chain(10_001..=10_000 + MAIL)
                .chain(QUIET_MAIL)
                .collect::<Vec<_>>();
            mail.sort_unstable();
            type Asked = (&'static str, Option<i64>, Option<Vec<i64>>);
            let asked: [Asked; 9] = [
                ("all accounts", None, None),
                ("one account", Some(2), None),
                ("a set of one account", None, Some(vec![3])),
                ("two accounts", None, Some(vec![1, 2])),
                ("two accounts, one named twice", None, Some(vec![2, 1, 2])),
                ("one account of a set", Some(2), Some(vec![1, 2])),
                (
                    "an account with little mail and one with none",
                    None,
                    Some(vec![QUIET, EMPTY]),
                ),
                (
                    "an account with much mail and one with none",
                    None,
                    Some(vec![1, EMPTY]),
                ),
                (
                    "more accounts than are read one by one",
                    None,
                    Some((1..=MERGED_ACCOUNTS as i64 + 1).collect()),
                ),
            ];
            for (accounts, account_id, account_ids) in asked {
                for order in [ListOrder::NewestFirst, ListOrder::OldestFirst] {
                    let what = format!("{accounts}, {order:?}, with {statistics}");
                    let holds = |id: &i64| {
                        let account = account_of(*id);
                        account_id.is_none_or(|asked| asked == account)
                            && account_ids
                                .as_ref()
                                .is_none_or(|asked| asked.contains(&account))
                    };
                    let timeline: Vec<i64> = match order {
                        ListOrder::NewestFirst => {
                            mail.iter().rev().copied().filter(holds).collect()
                        }
                        ListOrder::OldestFirst => mail.iter().copied().filter(holds).collect(),
                    };
                    let args = |cursor| ListArgs {
                        account_id,
                        account_ids: account_ids.clone(),
                        cursor,
                        limit: PAGE as i64,
                        order,
                        ..scope(View::Inbox)
                    };
                    let check = |sql, expected: &[i64], page: &str| {
                        let (listed, steps) = listed_in_steps(&conn, sql);
                        assert_eq!(listed, expected, "{page} of {what}");
                        let allowed = STEPS_A_ROW * expected.len().max(1) as i64;
                        assert!(steps <= allowed, "{steps} steps for {page} of {what}");
                    };
                    // A page asks for one row more, to know of a next page.
                    let first = &timeline[..timeline.len().min(PAGE + 1)];
                    check(list_sql(&args(None)), first, "a page");
                    check(
                        list_messages_sql(&args(None), None),
                        first,
                        "a page of the messages",
                    );
                    // The page after the last row shown: none, for a list
                    // that ends with it.
                    let shown = timeline.len().min(PAGE);
                    let Some(last) = shown.checked_sub(1).map(|index| timeline[index]) else {
                        continue;
                    };
                    let second = &timeline[shown..timeline.len().min(shown + PAGE + 1)];
                    let cursor = ThreadCursor {
                        last_message_at: 1000 * last,
                        thread_id: last,
                    };
                    check(list_sql(&args(Some(cursor))), second, "a second page");
                    let cursor = MessageCursor {
                        date: 1000 * last,
                        message_id: last,
                    };
                    check(
                        list_messages_sql(&args(None), Some(cursor)),
                        second,
                        "a second page of the messages",
                    );
                }
            }
        }
    }

    /// The pages of a list of several accounts go on from one another to the
    /// list's end, with every row once and in the timeline's order.
    #[test]
    fn pages_of_several_accounts_go_through_all_their_mail() {
        const MAIL: i64 = 60;
        const PAGE: i64 = 7;
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 4);
        seed_inbox_mail(&conn, 1, MAIL, 3);
        for order in [ListOrder::NewestFirst, ListOrder::OldestFirst] {
            // Accounts 1 and 3 hold two of every three conversations, and
            // account 4 holds none.
            let mut expected = (1..=MAIL)
                .filter(|id| (id - 1) % 3 != 1)
                .collect::<Vec<_>>();
            if order == ListOrder::NewestFirst {
                expected.reverse();
            }
            let args = |cursor| ListArgs {
                account_ids: Some(vec![4, 3, 1]),
                cursor,
                limit: PAGE,
                order,
                ..scope(View::Inbox)
            };

            let mut conversations = Vec::new();
            let mut cursor = None;
            loop {
                let page = list(&conn, &args(cursor)).unwrap();
                assert!(page.threads.len() as i64 <= PAGE);
                conversations.extend(page.threads.iter().map(|thread| thread.id));
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(conversations, expected, "{order:?}");

            let mut messages = Vec::new();
            let mut cursor = None;
            loop {
                let page = list_messages(&conn, &args(None), cursor).unwrap();
                assert!(page.messages.len() as i64 <= PAGE);
                messages.extend(page.messages.iter().map(|message| message.id));
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(messages, expected, "messages, {order:?}");
        }
    }

    fn message_ids(conn: &Connection, args: &ListArgs) -> Vec<i64> {
        list_messages(conn, args, None)
            .unwrap()
            .messages
            .iter()
            .map(|message| message.id)
            .collect()
    }

    #[test]
    fn messages_list_on_their_own_folders_and_flags() {
        let conn = crate::db::testutil::conn();
        let (thread_id, inbox, reply) = conversation_across_folders(&conn);

        // The conversation is in the inbox and starred as a whole; each
        // message is only where it is itself.
        assert_eq!(list(&conn, &scope(View::Inbox)).unwrap().threads.len(), 1);
        assert_eq!(message_ids(&conn, &scope(View::Inbox)), [inbox]);
        assert_eq!(message_ids(&conn, &scope(View::Done)), [reply]);
        assert_eq!(message_ids(&conn, &scope(View::Starred)), [reply]);
        assert_eq!(message_ids(&conn, &scope(View::All)), [reply, inbox]);
        let archive = ListArgs {
            folder_id: Some(2),
            ..scope(View::All)
        };
        assert_eq!(message_ids(&conn, &archive), [reply]);

        let row = list_messages(&conn, &scope(View::Inbox), None)
            .unwrap()
            .messages
            .remove(0);
        assert_eq!(row.thread_id, thread_id);
        assert_eq!(row.subject, "Plans");
        assert_eq!(row.from.email, "sender@example.com");
        assert!(!row.is_read);
        assert!(!row.is_starred);
    }

    #[test]
    fn messages_follow_their_conversation_snooze_and_routing() {
        let conn = crate::db::testutil::conn();
        let (thread_id, inbox, _) = conversation_across_folders(&conn);
        conn.execute(
            "UPDATE threads SET routed_tab = 'other' WHERE id = ?1",
            [thread_id],
        )
        .unwrap();
        let other = ListArgs {
            tab: Some(TabFilter::Other),
            ..scope(View::Inbox)
        };
        assert_eq!(message_ids(&conn, &other), [inbox]);
        let important = ListArgs {
            tab: Some(TabFilter::Important),
            ..scope(View::Inbox)
        };
        assert!(message_ids(&conn, &important).is_empty());

        crate::db::repo::snoozes::set(&conn, thread_id, 1, i64::MAX, Some(1)).unwrap();
        assert!(message_ids(&conn, &scope(View::Inbox)).is_empty());
        assert_eq!(message_ids(&conn, &scope(View::Snoozed)).len(), 2);
    }

    #[test]
    fn manual_labels_list_only_the_labelled_message() {
        let conn = crate::db::testutil::conn();
        let (_, inbox, _) = conversation_across_folders(&conn);
        conn.execute(
            "INSERT INTO labels (id, name, color, keyword, position, is_auto, scope, owner_account_id, origin)
             VALUES (7, 'Work', '#000000', 'work', 0, 0, 'account', 1, 'user')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_labels (message_id, label_id) VALUES (?1, 7)",
            [inbox],
        )
        .unwrap();
        let labelled = ListArgs {
            tab: Some(TabFilter::ManualLabel(7)),
            ..scope(View::All)
        };
        assert_eq!(message_ids(&conn, &labelled), [inbox]);
        assert_eq!(list(&conn, &labelled).unwrap().threads.len(), 1);
        let row = list_messages(&conn, &labelled, None)
            .unwrap()
            .messages
            .remove(0);
        assert_eq!(row.labels, [7]);
    }

    #[test]
    fn message_pages_continue_after_their_cursor() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let mut ids = Vec::new();
        for (index, subject) in ["one", "two", "three"].into_iter().enumerate() {
            let (_, id) = crate::db::testutil::seed_message(&conn, "a@b.dev", subject, false);
            // Two messages share a date; the id breaks the tie.
            conn.execute(
                "UPDATE messages SET date = ?1 WHERE id = ?2",
                params![1000 + (index as i64).min(1), id],
            )
            .unwrap();
            ids.push(id);
        }
        let args = ListArgs {
            limit: 2,
            ..scope(View::Inbox)
        };
        let first = list_messages(&conn, &args, None).unwrap();
        let first_ids = first.messages.iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(first_ids, [ids[2], ids[1]]);
        let second = list_messages(&conn, &args, first.next_cursor).unwrap();
        assert_eq!(
            second.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            [ids[0]]
        );
        assert!(second.next_cursor.is_none());

        let plan = list_messages_query_plan(
            &conn,
            &ListArgs {
                account_id: Some(1),
                ..args
            },
            first.next_cursor,
        )
        .unwrap();
        assert!(
            plan.iter()
                .any(|line| line.contains("idx_messages_account_recent")),
            "account pages seek the message timeline index: {plan:?}"
        );
    }

    #[test]
    fn a_rows_time_is_its_place_in_the_timeline() {
        let conn = crate::db::testutil::conn();
        let threads = conversations_at_four_times(&conn);
        let time = |grouping, id| row_time(&conn, grouping, id).unwrap();
        assert_eq!(time(MailGrouping::Conversations, threads[3]), Some(1000));
        assert_eq!(time(MailGrouping::Messages, 1), Some(3000));
        assert_eq!(time(MailGrouping::Conversations, 404), None);
        assert_eq!(time(MailGrouping::Messages, 404), None);
    }

    /// Four conversations whose latest mail came at 3000, 2000, 2000 and 1000,
    /// in the order they were stored.
    fn conversations_at_four_times(conn: &Connection) -> Vec<i64> {
        crate::db::testutil::seed_account(conn);
        let mut threads = Vec::new();
        for (date, subject) in [
            (3000, "one"),
            (2000, "two"),
            (2000, "three"),
            (1000, "four"),
        ] {
            let (thread, message) =
                crate::db::testutil::seed_message(conn, "a@b.dev", subject, false);
            conn.execute(
                "UPDATE messages SET date = ?1 WHERE id = ?2",
                params![date, message],
            )
            .unwrap();
            recompute(conn, thread).unwrap();
            threads.push(thread);
        }
        threads
    }

    #[test]
    fn oldest_first_pages_run_forward_from_the_oldest_conversation() {
        let conn = crate::db::testutil::conn();
        let threads = conversations_at_four_times(&conn);
        let page = |cursor| {
            list(
                &conn,
                &ListArgs {
                    cursor,
                    limit: 2,
                    order: ListOrder::OldestFirst,
                    ..scope(View::Inbox)
                },
            )
            .unwrap()
        };
        let first = page(None);
        let second = page(first.next_cursor);
        let listed = first
            .threads
            .iter()
            .chain(&second.threads)
            .map(|thread| thread.id)
            .collect::<Vec<_>>();
        // The two at the same time keep the order of their ids.
        assert_eq!(listed, [threads[3], threads[1], threads[2], threads[0]]);
        assert!(second.next_cursor.is_none());

        let plan = |order| {
            list_query_plan(
                &conn,
                &ListArgs {
                    account_id: Some(1),
                    cursor: first.next_cursor,
                    order,
                    ..scope(View::Inbox)
                },
            )
            .unwrap()
        };
        let oldest_first = plan(ListOrder::OldestFirst);
        assert!(
            oldest_first.iter().any(|line| {
                line.contains("idx_threads_recent") && line.contains("last_message_at>?")
            }),
            "oldest first pages seek the timeline index: {oldest_first:?}"
        );
        // Reading the index from its other end is all that changes: no sort.
        let newest_first = plan(ListOrder::NewestFirst)
            .into_iter()
            .map(|line| line.replace("last_message_at<?", "last_message_at>?"))
            .collect::<Vec<_>>();
        assert_eq!(oldest_first, newest_first);
    }

    #[test]
    fn oldest_first_message_pages_run_forward_from_the_oldest_message() {
        let conn = crate::db::testutil::conn();
        conversations_at_four_times(&conn);
        let dates = |cursor| {
            let page = list_messages(
                &conn,
                &ListArgs {
                    limit: 3,
                    order: ListOrder::OldestFirst,
                    ..scope(View::Inbox)
                },
                cursor,
            )
            .unwrap();
            let dates = page
                .messages
                .iter()
                .map(|message| (message.date, message.id))
                .collect::<Vec<_>>();
            (dates, page.next_cursor)
        };
        let (first, cursor) = dates(None);
        let (second, last) = dates(cursor);
        assert_eq!(first, [(1000, 4), (2000, 2), (2000, 3)]);
        assert_eq!(second, [(3000, 1)]);
        assert!(last.is_none());

        let plan = |order| {
            list_messages_query_plan(
                &conn,
                &ListArgs {
                    account_id: Some(1),
                    order,
                    ..scope(View::Inbox)
                },
                cursor,
            )
            .unwrap()
        };
        let oldest_first = plan(ListOrder::OldestFirst);
        assert!(
            oldest_first
                .iter()
                .any(|line| line.contains("idx_messages_account_recent") && line.contains("date>?")),
            "oldest first pages seek the message timeline index: {oldest_first:?}"
        );
        let newest_first = plan(ListOrder::NewestFirst)
            .into_iter()
            .map(|line| line.replace("date<?", "date>?"))
            .collect::<Vec<_>>();
        assert_eq!(oldest_first, newest_first);
    }

    #[test]
    fn jmap_emails_appear_in_every_folder_membership_while_imap_uses_primary() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET provider = 'generic', mail_protocol = 'jmap' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES
                 (2, 1, 'Spam', 'spam'),
                 (3, 1, 'Project', NULL);",
        )
        .unwrap();

        let (spam_thread, spam_msg) =
            crate::db::testutil::seed_message(&conn, "a@example.test", "Spam and project", false);
        let (inbox_thread, inbox_msg) =
            crate::db::testutil::seed_message(&conn, "b@example.test", "Inbox and project", false);
        conn.execute_batch(&format!(
            "UPDATE messages SET folder_id = 3, is_starred = 1 WHERE id = {spam_msg};
             INSERT INTO message_folders (message_id, folder_id) VALUES
                 ({spam_msg}, 2),
                 ({spam_msg}, 3),
                 ({inbox_msg}, 1),
                 ({inbox_msg}, 3);"
        ))
        .unwrap();
        recompute(&conn, spam_thread).unwrap();
        recompute(&conn, inbox_thread).unwrap();

        let thread_ids = |args: &ListArgs| -> Vec<i64> {
            let mut ids = list(&conn, args)
                .unwrap()
                .threads
                .into_iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            ids
        };
        let message_ids = |args: &ListArgs| -> Vec<i64> {
            let mut ids = list_messages(&conn, args, None)
                .unwrap()
                .messages
                .into_iter()
                .map(|message| message.id)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            ids
        };
        let folder_scope = |folder_id: i64| ListArgs {
            folder_id: Some(folder_id),
            ..scope(View::All)
        };

        // Both views list each email under every mailbox it belongs to.
        assert_eq!(thread_ids(&scope(View::Spam)), [spam_thread]);
        assert_eq!(message_ids(&scope(View::Spam)), [spam_msg]);
        assert_eq!(thread_ids(&scope(View::Inbox)), [inbox_thread]);
        assert_eq!(message_ids(&scope(View::Inbox)), [inbox_msg]);
        assert_eq!(thread_ids(&folder_scope(3)), [spam_thread, inbox_thread]);
        assert_eq!(message_ids(&folder_scope(3)), [spam_msg, inbox_msg]);
        // Combined view lists each item once.
        assert_eq!(thread_ids(&scope(View::All)), [spam_thread, inbox_thread]);
        assert_eq!(message_ids(&scope(View::All)), [spam_msg, inbox_msg]);
        // Starred excludes a starred JMAP message that also belongs to Spam.
        assert!(thread_ids(&scope(View::Starred)).is_empty());
        assert!(message_ids(&scope(View::Starred)).is_empty());

        // Removing the Spam membership leaves it in Project and brings it back to Starred.
        conn.execute(
            "DELETE FROM message_folders WHERE message_id = ?1 AND folder_id = 2",
            [spam_msg],
        )
        .unwrap();
        assert!(thread_ids(&scope(View::Spam)).is_empty());
        assert!(message_ids(&scope(View::Spam)).is_empty());
        assert_eq!(thread_ids(&folder_scope(3)), [spam_thread, inbox_thread]);
        assert_eq!(message_ids(&folder_scope(3)), [spam_msg, inbox_msg]);
        assert_eq!(thread_ids(&scope(View::Starred)), [spam_thread]);
        assert_eq!(message_ids(&scope(View::Starred)), [spam_msg]);

        // An IMAP account ignores extra message_folders rows.
        conn.execute(
            "UPDATE accounts SET provider = 'generic', mail_protocol = 'imap' WHERE id = 1",
            [],
        )
        .unwrap();
        assert_eq!(thread_ids(&folder_scope(3)), [spam_thread]);
        assert_eq!(message_ids(&folder_scope(3)), [spam_msg]);
    }
}
