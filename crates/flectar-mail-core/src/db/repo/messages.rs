use crate::accounts::providers::GMAIL_INCOMING_HOSTS;
use crate::error::{CoreError, Result};
use crate::mime::{MimePlan, PlannedAttachment};
use crate::models::*;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::accounts::IS_SHARED;
use super::parse_addrs;

/// SQL that holds for a message `m` in a folder this device syncs: one not in
/// the JSON array of folder ids in the parameter `$skip` (#253). A JMAP
/// message counts in each of its mailboxes.
macro_rules! in_a_synced_folder {
    ($skip:literal) => {
        concat!(
            "(m.folder_id NOT IN (SELECT value FROM json_each(",
            $skip,
            ")) OR EXISTS (SELECT 1 FROM message_folders mf WHERE mf.message_id = m.id
               AND mf.folder_id NOT IN (SELECT value FROM json_each(",
            $skip,
            "))))"
        )
    };
}

/// Parsed header data ready for insertion (produced by the sync engine).
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub account_id: i64,
    pub folder_id: i64,
    pub uid: Option<i64>,
    pub message_id: Option<String>,
    pub gm_msgid: Option<String>,
    pub gm_thrid: Option<String>,
    pub subject: String,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    /// Where the author asks replies to go; empty when it names none.
    pub reply_to: Vec<Address>,
    pub date: i64,
    pub internal_date: Option<i64>,
    pub is_read: bool,
    pub is_starred: bool,
    pub is_draft: bool,
    pub is_outgoing: bool,
    pub is_automated: bool,
    pub has_attachments: bool,
    pub size: Option<i64>,
    pub snippet: String,
    /// The Message-IDs the message refers to, in the order a reply passes
    /// them on (see `ParsedHeaders::reference_chain`).
    pub references: Vec<String>,
    pub list_unsubscribe: Option<String>,
    pub list_unsubscribe_post: Option<String>,
    /// The List-Id identifier, lowercase (see mime::list_id).
    pub list_id: Option<String>,
    /// The address that takes mail for the list (see mime::list_post).
    pub list_post: Option<String>,
    /// Transmitting party misaligned with From: (see mime::resolve_via):
    /// email or bare DKIM domain, shown as "via" in the UI. None when the
    /// transmitting domain aligns with From:.
    pub sender_addr: Option<String>,
    pub sender_verification: SenderVerification,
    /// Where a read receipt was asked to go (see mime::ParsedHeaders);
    /// empty when the message asks for none.
    pub receipt_to: Vec<Address>,
    /// RFC 8098 section 2.1 wants the user's confirmation first.
    pub receipt_confirm: bool,
    /// A receipt was already sent or declined ($MDNSent, RFC 3503).
    pub receipt_handled: bool,
    pub importance: Importance,
}

#[derive(Debug, Clone)]
pub struct MessageRow {
    pub id: i64,
    pub account_id: i64,
    pub thread_id: Option<i64>,
    pub folder_id: Option<i64>,
    pub uid: Option<i64>,
    pub message_id: Option<String>,
    pub subject: String,
    pub size: Option<i64>,
    pub is_read: bool,
    pub is_starred: bool,
    pub body_state: String,
    pub raw_path: Option<String>,
    pub jmap_id: Option<String>,
    pub jmap_blob_id: Option<String>,
}

fn row_basic(row: &Row) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        thread_id: row.get("thread_id")?,
        folder_id: row.get("folder_id")?,
        uid: row.get("uid")?,
        message_id: row.get("message_id")?,
        subject: row.get("subject")?,
        size: row.get("size")?,
        is_read: row.get::<_, i64>("is_read")? != 0,
        is_starred: row.get::<_, i64>("is_starred")? != 0,
        body_state: row.get("body_state")?,
        raw_path: row.get("raw_path")?,
        jmap_id: row.get("jmap_id")?,
        jmap_blob_id: row.get("jmap_blob_id")?,
    })
}

// These identity lookups sit on sync and body-fetch hot paths. Selecting the
// full messages row also decoded address JSON, snippets, MIME plans, and other
// potentially large text columns that `MessageRow` never reads.
macro_rules! basic_message_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, account_id, thread_id, folder_id, uid, message_id, ",
            "subject, size, is_read, is_starred, body_state, raw_path, ",
            "jmap_id, jmap_blob_id FROM messages ",
            $tail
        )
    };
}

/// The attachment of an account's newest mail since `since` that hasn't
/// downloaded yet and is `largest` bytes at most, with that mail's date,
/// but those in `skip` and the mail of the folders in `skip_folders` (#253).
/// Only parts the server can send alone count.
pub fn next_attachment_to_prefetch(
    conn: &Connection,
    account_id: i64,
    since: Option<i64>,
    largest: i64,
    skip: &[i64],
    skip_folders: &[i64],
) -> Result<Option<(i64, i64)>> {
    let mut stmt = conn.prepare_cached(concat!(
        "SELECT a.id, COALESCE(m.internal_date, m.date) AS sent
         FROM attachments a JOIN messages m ON m.id = a.message_id
         WHERE m.account_id = ?1 AND m.is_draft = 0
           AND a.file_path IS NULL
           AND (a.imap_section IS NOT NULL OR a.jmap_blob_id IS NOT NULL
                OR a.provider_attachment_id IS NOT NULL)
           AND (a.size IS NULL OR a.size <= ?3)
           AND (?2 IS NULL OR COALESCE(m.internal_date, m.date) >= ?2)
           AND ",
        in_a_synced_folder!("?5"),
        " ORDER BY sent DESC, a.id DESC LIMIT ?4"
    ))?;
    let limit = i64::try_from(skip.len().saturating_add(1)).unwrap_or(i64::MAX);
    let skip_folders = serde_json::to_string(skip_folders)?;
    let rows = stmt
        .query_map(
            params![account_id, since, largest, limit, skip_folders],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().find(|(id, _)| !skip.contains(id)))
}

pub fn get_row(conn: &Connection, id: i64) -> Result<Option<MessageRow>> {
    let mut stmt = conn.prepare_cached(basic_message_select!("WHERE id = ?1"))?;
    Ok(stmt.query_row(params![id], row_basic).optional()?)
}

/// Whether the message is in its account's Sent.
pub fn is_in_sent(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages m JOIN folders f ON f.id = m.folder_id
                        WHERE m.id = ?1 AND f.role = 'sent')",
        params![id],
        |row| row.get(0),
    )?)
}

pub fn by_folder_uid(conn: &Connection, folder_id: i64, uid: i64) -> Result<Option<MessageRow>> {
    let mut stmt =
        conn.prepare_cached(basic_message_select!("WHERE folder_id = ?1 AND uid = ?2"))?;
    Ok(stmt
        .query_row(params![folder_id, uid], row_basic)
        .optional()?)
}

/// Who message `id` asks to send its read receipt to (Disposition-
/// Notification-To, RFC 8098): for a draft, its own request.
pub fn receipt_to(conn: &Connection, id: i64) -> Result<Vec<Address>> {
    let json: Option<String> = conn.query_row(
        "SELECT receipt_to FROM messages WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    Ok(match json {
        Some(json) => serde_json::from_str(&json)?,
        None => Vec::new(),
    })
}

/// How important message `id` says it is: for a draft, what it asks for.
pub fn importance(conn: &Connection, id: i64) -> Result<Importance> {
    Ok(Importance::from_i64(conn.query_row(
        "SELECT importance FROM messages WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?))
}

/// The In-Reply-To and References a draft's message carries: from the stored
/// message it replies to, or from the Message-ID kept for a reply to one that
/// is not stored here.
pub fn draft_reply_headers(
    conn: &Connection,
    draft_id: i64,
) -> Result<(Vec<String>, Option<String>)> {
    let (parent_id, header) = conn
        .query_row(
            "SELECT in_reply_to_message_id, in_reply_to_header FROM drafts_meta
              WHERE message_id = ?1",
            params![draft_id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?
        .unwrap_or_default();
    if let Some(parent_id) = parent_id {
        return reply_headers(conn, parent_id);
    }
    Ok(match header.filter(|header| !header.is_empty()) {
        Some(header) => (vec![header.clone()], Some(header)),
        None => (Vec::new(), None),
    })
}

/// Finds the newest draft that answers message `?1`. Those written here say
/// which message they answer. One from another device or app says so in its
/// headers, where the message it answers comes last (RFC 5322 section 3.6.4).
/// The joins keep their order, so that only the few drafts written here are
/// gone through.
const DRAFT_ANSWERING: &str = "
    WITH found (id, by_number) AS (
      SELECT d.message_id, d.in_reply_to_message_id IS NOT NULL
        FROM messages answered
       CROSS JOIN drafts_meta d
       WHERE answered.id = ?1
         AND d.mode IN ('reply', 'reply_all')
         AND (d.in_reply_to_message_id = answered.id
              OR d.in_reply_to_message_id IS NULL
                 AND d.in_reply_to_header = answered.message_id)
      UNION ALL
      SELECT r.message_id, 0
        FROM messages answered
       CROSS JOIN message_refs r ON r.ref_message_id = answered.message_id
       WHERE answered.id = ?1
         AND r.position IS NOT NULL
         AND NOT EXISTS (SELECT 1 FROM message_refs later
                          WHERE later.message_id = r.message_id
                            AND later.position > r.position)
         AND NOT EXISTS (SELECT 1 FROM drafts_meta d
                          WHERE d.message_id = r.message_id
                            AND COALESCE(d.in_reply_to_message_id, d.in_reply_to_header) IS NOT NULL)
    )
    SELECT m.id, m.snippet
      FROM messages answered
     CROSS JOIN found
     CROSS JOIN messages m ON m.id = found.id
     WHERE answered.id = ?1
       AND m.is_draft = 1
       AND (found.by_number OR m.account_id = answered.account_id)
       AND NOT EXISTS (SELECT 1 FROM folders f
                        WHERE f.id = m.folder_id AND f.role IN ('trash', 'spam'))
       AND NOT EXISTS (SELECT 1 FROM pending_actions pa
                        WHERE pa.message_id = m.id AND pa.kind = 'send'
                          AND pa.state IN ('pending', 'inflight'))
     ORDER BY m.date DESC, m.id DESC
     LIMIT 1";

/// The newest draft that answers stored message `id`, and how its text starts:
/// one that is neither in Trash nor waiting to be sent.
pub fn draft_answering(conn: &Connection, id: i64) -> Result<Option<(i64, String)>> {
    Ok(conn
        .prepare_cached(DRAFT_ANSWERING)?
        .query_row(params![id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?)
}

/// The References and In-Reply-To of a reply to stored message `parent_id`:
/// what the parent references, in its order, then its Message-ID (RFC 5322
/// section 3.6.4). Mail stored before that order was kept lists its
/// references by their text.
pub fn reply_headers(conn: &Connection, parent_id: i64) -> Result<(Vec<String>, Option<String>)> {
    let mut stmt = conn.prepare(
        "SELECT ref_message_id FROM message_refs WHERE message_id = ?1
         ORDER BY position, ref_message_id",
    )?;
    let mut references = stmt
        .query_map(params![parent_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut in_reply_to = None;
    if let Some(parent) = get_row(conn, parent_id)?
        && let Some(message_id) = parent.message_id
    {
        references.retain(|reference| *reference != message_id);
        references.push(message_id.clone());
        in_reply_to = Some(message_id);
    }
    Ok((references, in_reply_to))
}

/// Whether stored message `id` names other messages in its References or
/// In-Reply-To.
pub fn has_references(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM message_refs WHERE message_id = ?1)",
        params![id],
        |row| row.get(0),
    )?)
}

/// Find an existing message row for this account by RFC Message-ID. Of
/// several, a draft comes last, as it can have the Message-ID of a message
/// that went out.
pub fn by_message_id(
    conn: &Connection,
    account_id: i64,
    message_id: &str,
) -> Result<Option<MessageRow>> {
    let mut stmt = conn.prepare_cached(basic_message_select!(
        "WHERE account_id = ?1 AND message_id = ?2
         ORDER BY is_draft, relink_pending DESC, uid IS NULL DESC, id LIMIT 1"
    ))?;
    Ok(stmt
        .query_row(params![account_id, message_id], row_basic)
        .optional()?)
}

/// Conservatively adopt a row created by another transport. RFC 8621 allows
/// multiple Emails with the same Message-ID, so Message-ID by itself is not a
/// safe remote identity.
pub fn jmap_adoption_candidate(
    conn: &Connection,
    account_id: i64,
    message_id: &str,
    subject: &str,
    received_at_ms: i64,
    size: i64,
) -> Result<Option<MessageRow>> {
    let mut stmt = conn.prepare_cached(basic_message_select!(
        "WHERE account_id=?1 AND message_id=?2 AND jmap_id IS NULL
           AND subject=?3 AND size=?4
           AND ABS(COALESCE(internal_date,date)-?5) <= 300000
         ORDER BY id LIMIT 2"
    ))?;
    let mut rows = stmt.query_map(
        params![account_id, message_id, subject, size, received_at_ms],
        row_basic,
    )?;
    let candidate = rows.next().transpose()?;
    // Decode the second row too, preserving errors and rejecting ambiguity.
    let ambiguous = rows.next().transpose()?.is_some();
    Ok(if ambiguous { None } else { candidate })
}

/// A message of a JMAP account that no message on the server stands for:
/// mail that an earlier server or protocol of the account left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JmapLeftover {
    pub id: i64,
    pub thread_id: Option<i64>,
    pub raw_path: Option<String>,
    /// When it was received, as far as the earlier server said.
    pub received_at: i64,
}

/// Only mail that came from a server waits for its copy here: the account's
/// own drafts and the sent mail only this device holds are kept, and queued
/// sends are created on the server later.
pub fn jmap_leftovers(conn: &Connection, account_id: i64) -> Result<Vec<JmapLeftover>> {
    let mut stmt = conn.prepare_cached(
        "SELECT m.id, m.thread_id, m.raw_path, COALESCE(m.internal_date, m.date)
         FROM messages m
         WHERE m.account_id = ?1 AND m.jmap_id IS NULL AND m.relink_pending = 1
           AND NOT EXISTS (SELECT 1 FROM drafts_meta d WHERE d.message_id = m.id)",
    )?;
    let rows = stmt
        .query_map(params![account_id], |row| {
            Ok(JmapLeftover {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                raw_path: row.get(2)?,
                received_at: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut leftovers = Vec::with_capacity(rows.len());
    for row in rows {
        if !super::actions::has_pending_remote_creation(conn, row.id)? {
            leftovers.push(row);
        }
    }
    Ok(leftovers)
}

/// Which of `ids`, JMAP Email ids, this account has here.
pub fn stored_jmap_ids(
    conn: &Connection,
    account_id: i64,
    ids: &[String],
) -> Result<std::collections::HashSet<String>> {
    let mut stmt = conn.prepare(
        "SELECT jmap_id FROM messages
         WHERE account_id = ?1 AND jmap_id IN (SELECT value FROM json_each(?2))",
    )?;
    let ids = serde_json::to_string(ids)?;
    let rows = stmt
        .query_map(params![account_id, ids], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// SQL for `$column` of the JMAP mail here in the folder `?1`, received from
/// `?2` on and before `?3`, where those are set.
macro_rules! jmap_mail_in_folder {
    ($column:literal) => {
        concat!(
            "SELECT ",
            $column,
            " FROM messages m
             WHERE m.id IN (SELECT id FROM messages WHERE folder_id = ?1
                            UNION ALL
                            SELECT message_id FROM message_folders WHERE folder_id = ?1)
               AND m.jmap_id IS NOT NULL
               AND (?2 IS NULL OR m.date >= ?2) AND (?3 IS NULL OR m.date < ?3)"
        )
    };
}

/// The Email ids of the JMAP mail here in a folder, received from `since`
/// on and before `until` (#253).
pub fn jmap_ids_in_folder(
    conn: &Connection,
    folder_id: i64,
    since: Option<i64>,
    until: Option<i64>,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(jmap_mail_in_folder!("m.jmap_id"))?;
    let rows = stmt
        .query_map(params![folder_id, since, until], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// When the JMAP mail here in a folder came in, of that received from
/// `since` on.
pub fn jmap_dates_in_folder(
    conn: &Connection,
    folder_id: i64,
    since: Option<i64>,
) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(jmap_mail_in_folder!("m.date"))?;
    let rows = stmt
        .query_map(params![folder_id, since, None::<i64>], |row| {
            row.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The Email ids of the JMAP mail here that is in a folder the server no
/// longer lists, or doesn't let the user read.
pub fn jmap_ids_without_mailbox(conn: &Connection, account_id: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "WITH gone AS (SELECT id FROM folders
                       WHERE account_id = ?1 AND (jmap_id IS NULL OR selectable = 0))
         SELECT m.jmap_id FROM messages m
         WHERE m.id IN (SELECT id FROM messages WHERE folder_id IN (SELECT id FROM gone)
                        UNION ALL
                        SELECT message_id FROM message_folders
                        WHERE folder_id IN (SELECT id FROM gone))
           AND m.jmap_id IS NOT NULL",
    )?;
    let rows = stmt
        .query_map(params![account_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The account's messages that are only in the folders of `folder_ids`, which
/// this device doesn't sync (#253).
pub fn only_in_folders(
    conn: &Connection,
    account_id: i64,
    folder_ids: &[i64],
) -> Result<std::collections::HashSet<i64>> {
    if folder_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let mut stmt = conn.prepare(concat!(
        "SELECT m.id FROM messages m WHERE m.account_id = ?1 AND m.folder_id IS NOT NULL AND NOT ",
        in_a_synced_folder!("?2")
    ))?;
    let folder_ids = serde_json::to_string(folder_ids)?;
    let rows = stmt
        .query_map(params![account_id, folder_ids], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// A JMAP message waiting in one of the background queues: for its
/// attachments to be listed, or for its body (#253).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JmapQueued {
    pub message_id: i64,
    pub remote_id: String,
    pub blob_id: String,
    pub size: i64,
}

/// Repeats the WHERE terms of `idx_messages_jmap_attachments_pending`, so the
/// queue is read from that index.
const JMAP_ATTACHMENT_LISTING_QUEUE: &str = concat!(
    "SELECT m.id, m.jmap_id, m.jmap_blob_id, COALESCE(m.size, 0) FROM messages m
     WHERE m.account_id = ?1 AND m.has_attachments = 1 AND m.body_state <> 'cached'
       AND m.jmap_blob_id IS NOT NULL AND m.jmap_attachments_blob_id IS NOT m.jmap_blob_id
       AND m.jmap_id IS NOT NULL AND ",
    in_a_synced_folder!("?3"),
    " ORDER BY m.date DESC, m.id DESC LIMIT ?2"
);

/// The newest messages of the account whose attachments still need listing,
/// but those only in the folders in `skip_folders`, which this device
/// doesn't sync (#253).
pub fn jmap_attachment_listing_queue(
    conn: &Connection,
    account_id: i64,
    limit: i64,
    skip_folders: &[i64],
) -> Result<Vec<JmapQueued>> {
    let mut stmt = conn.prepare_cached(JMAP_ATTACHMENT_LISTING_QUEUE)?;
    let skip_folders = serde_json::to_string(skip_folders)?;
    let rows = stmt
        .query_map(params![account_id, limit, skip_folders], |row| {
            Ok(JmapQueued {
                message_id: row.get(0)?,
                remote_id: row.get(1)?,
                blob_id: row.get(2)?,
                size: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Repeats the WHERE terms of `idx_messages_jmap_pending_body`, so the queue
/// is read from that index. A body that failed waits as IMAP's do.
const JMAP_BODY_DOWNLOAD_QUEUE: &str = concat!(
    "SELECT m.id, m.jmap_id, m.jmap_blob_id, COALESCE(m.size, 0) FROM messages m
     LEFT JOIN sync_failures sf ON sf.stage = 'content' AND sf.message_id = m.id
     WHERE m.account_id = ?1 AND m.jmap_blob_id IS NOT NULL AND m.body_state = 'none'
       AND m.jmap_id IS NOT NULL
       AND (sf.id IS NULL OR sf.next_retry_at IS NULL OR sf.next_retry_at <= ?3)
       AND (?4 IS NULL OR COALESCE(m.internal_date, m.date) >= ?4) AND ",
    in_a_synced_folder!("?5"),
    " ORDER BY m.date DESC, m.id DESC LIMIT ?2"
);

/// The newest messages of a JMAP account, inside its mail history from
/// `since`, whose bodies download ahead of time: not those only in the
/// folders in `skip_folders`, which this device doesn't sync (#253).
pub fn jmap_body_download_queue(
    conn: &Connection,
    account_id: i64,
    since: Option<i64>,
    limit: i64,
    skip_folders: &[i64],
) -> Result<Vec<JmapQueued>> {
    let mut stmt = conn.prepare_cached(JMAP_BODY_DOWNLOAD_QUEUE)?;
    let skip_folders = serde_json::to_string(skip_folders)?;
    let rows = stmt
        .query_map(
            params![account_id, limit, now_ms(), since, skip_folders],
            |row| {
                Ok(JmapQueued {
                    message_id: row.get(0)?,
                    remote_id: row.get(1)?,
                    blob_id: row.get(2)?,
                    size: row.get(3)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// A Gmail message whose body downloads ahead of time (#253).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmailQueued {
    pub message_id: i64,
    pub gm_msgid: String,
    pub size: i64,
}

/// Repeats the WHERE terms of `idx_messages_gmail_pending_body`, so the queue
/// is read from that index. `?6` picks the Inbox's messages, or everything
/// else but Spam and Trash. A body that failed waits as IMAP's do.
const GMAIL_BODY_DOWNLOAD_QUEUE: &str =
    "SELECT m.id, m.gm_msgid, COALESCE(m.size, 0) FROM messages m
     LEFT JOIN sync_failures sf ON sf.stage = 'content' AND sf.message_id = m.id
     WHERE m.account_id = ?1 AND m.gm_msgid IS NOT NULL AND m.body_state = 'none'
       AND (sf.id IS NULL OR sf.next_retry_at IS NULL OR sf.next_retry_at <= ?3)
       AND (?4 IS NULL OR COALESCE(m.internal_date, m.date) >= ?4)
       AND COALESCE(m.size, 0) <= ?5
       AND (m.folder_id IS NOT NULL AND m.folder_id IN
         (SELECT id FROM folders WHERE account_id = ?1 AND role = 'inbox')) = ?6
       AND (m.folder_id IS NULL OR m.folder_id NOT IN
         (SELECT id FROM folders WHERE account_id = ?1 AND role IN ('spam', 'trash')))
     ORDER BY m.date DESC, m.id DESC LIMIT ?2";

/// Up to `limit` messages of a Gmail account whose bodies download ahead of
/// time: the Inbox's newest first, then the rest newest first, inside the
/// mail history from `since` and up to `largest` bytes. Spam and Trash wait
/// for an open, as do all of them until the account's metadata is in.
pub fn gmail_body_download_queue(
    conn: &Connection,
    account_id: i64,
    since: Option<i64>,
    largest: i64,
    limit: i64,
) -> Result<Vec<GmailQueued>> {
    let metadata_in = conn
        .query_row(
            "SELECT backfill_done FROM gmail_sync_state WHERE account_id = ?1",
            params![account_id],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    if !metadata_in {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare_cached(GMAIL_BODY_DOWNLOAD_QUEUE)?;
    let mut queue = Vec::new();
    for inbox in [true, false] {
        let wanted = limit - queue.len() as i64;
        if wanted <= 0 {
            break;
        }
        let rows = stmt.query_map(
            params![account_id, wanted, now_ms(), since, largest, inbox],
            |row| {
                Ok(GmailQueued {
                    message_id: row.get(0)?,
                    gm_msgid: row.get(1)?,
                    size: row.get(2)?,
                })
            },
        )?;
        for row in rows {
            queue.push(row?);
        }
    }
    Ok(queue)
}

/// When the next body of the account that failed to download gets another try,
/// after `now`.
pub fn next_content_retry(conn: &Connection, account_id: i64, now: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MIN(next_retry_at) FROM sync_failures
         WHERE account_id = ?1 AND stage = 'content' AND next_retry_at > ?2",
        params![account_id, now],
        |row| row.get(0),
    )?)
}

/// Adopt only an exact submission identifier generated by this client.
/// Subject/time similarities are not identity: another client can send a
/// different email with the same headers. Legacy copies without the marker
/// remain separate when their Message-ID was rewritten.
pub fn outgoing_sent_adoption_candidate(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
    submission_id: &str,
) -> Result<Option<MessageRow>> {
    if submission_id.is_empty() {
        return Ok(None);
    }
    let mut stmt = conn.prepare_cached(basic_message_select!(
        "WHERE account_id=?1 AND message_id=?3 AND raw_path IS NOT NULL
           AND ((folder_id=?2 AND is_outgoing=1 AND uid IS NULL)
                OR (is_draft=1 AND EXISTS (SELECT 1 FROM pending_actions
                    WHERE message_id=messages.id AND kind='send' AND state='inflight')))
         ORDER BY id LIMIT 2"
    ))?;
    let mut rows = stmt.query_map(params![account_id, folder_id, submission_id], row_basic)?;
    let candidate = rows.next().transpose()?;
    let ambiguous = rows.next().transpose()?.is_some();
    Ok(if ambiguous { None } else { candidate })
}

/// Stable Gmail API resource lookup. Unlike an RFC Message-ID this is always
/// present, unique within the account and unchanged by labels/moves.
pub fn by_gm_msgid(
    conn: &Connection,
    account_id: i64,
    gm_msgid: &str,
) -> Result<Option<MessageRow>> {
    let mut stmt = conn.prepare_cached(basic_message_select!(
        "WHERE account_id = ?1 AND gm_msgid = ?2 LIMIT 1"
    ))?;
    Ok(stmt
        .query_row(params![account_id, gm_msgid], row_basic)
        .optional()?)
}

pub fn by_jmap_id(conn: &Connection, account_id: i64, jmap_id: &str) -> Result<Option<MessageRow>> {
    let mut stmt = conn.prepare_cached(basic_message_select!(
        "WHERE account_id = ?1 AND jmap_id = ?2 LIMIT 1"
    ))?;
    Ok(stmt
        .query_row(params![account_id, jmap_id], row_basic)
        .optional()?)
}

pub fn set_jmap_remote(
    conn: &Connection,
    id: i64,
    jmap_id: &str,
    blob_id: Option<&str>,
) -> Result<()> {
    conn.prepare_cached("UPDATE messages SET jmap_id = ?2, jmap_blob_id = ?3 WHERE id = ?1")?
        .execute(params![id, jmap_id, blob_id])?;
    Ok(())
}

/// Keep a draft whose text is only here, though the server no longer has the
/// message it was a version of: it becomes a draft of this device, beside
/// what replaced that message there. Returns whether the draft stays.
pub fn keep_unsaved(conn: &Connection, id: i64) -> Result<bool> {
    let replaced: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages m
                        JOIN messages o ON o.account_id = m.account_id
                          AND o.message_id = m.message_id AND o.id <> m.id
                        WHERE m.id = ?1)",
        params![id],
        |row| row.get(0),
    )?;
    if replaced {
        return part_unsaved(conn, id);
    }
    let stays = stays_unsaved(conn, id)?;
    if stays {
        forget_gmail_remote(conn, id)?;
    }
    Ok(stays)
}

/// [`keep_unsaved`] when another message has the draft's Message-ID, or is
/// about to be stored with it. The draft gets a new one, or it would count as
/// sent once the other is.
pub fn part_unsaved(conn: &Connection, id: i64) -> Result<bool> {
    let stays = stays_unsaved(conn, id)?;
    if stays {
        set_apart(conn, id)?;
    }
    Ok(stays)
}

/// [`set_apart`], unless a send of the draft waits: the other devices find a
/// scheduled message by its Message-ID. Returns whether it is apart now.
pub fn set_apart_unless_sending(conn: &Connection, id: i64) -> Result<bool> {
    let sending = super::actions::send_waits(conn, id)?;
    if !sending {
        set_apart(conn, id)?;
    }
    Ok(!sending)
}

/// Make a draft one of its own beside the one Gmail has: it forgets which of
/// Gmail's messages it was, and gets a new Message-ID.
pub fn set_apart(conn: &Connection, id: i64) -> Result<()> {
    forget_gmail_remote(conn, id)?;
    renew_message_id(conn, id)
}

/// Give a draft a new Message-ID. What the server has of it stays its own.
pub fn renew_message_id(conn: &Connection, id: i64) -> Result<()> {
    let (account_id, old): (i64, Option<String>) = conn.query_row(
        "SELECT account_id, message_id FROM messages WHERE id = ?1",
        params![id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let Some(old) = old else {
        return Ok(());
    };
    let domain = old
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain);
    let new: String = conn.query_row(
        "UPDATE messages SET message_id = printf('%s@%s', lower(hex(randomblob(16))), ?2)
         WHERE id = ?1 RETURNING message_id",
        params![id, domain],
        |row| row.get(0),
    )?;
    // Its reply reminder stays with it. The other devices know its send by
    // the Message-ID that is the other message's now, so that ends for them.
    conn.execute(
        "UPDATE reply_reminders SET message_id = ?3 WHERE account_id = ?1 AND message_id = ?2",
        params![account_id, old, new],
    )?;
    super::synced_sends::let_go(conn, id, now_ms())
}

/// Whether the text of a draft is only here, and the user's. An agent's gives
/// way to what the user did to its draft in another app.
fn stays_unsaved(conn: &Connection, id: i64) -> Result<bool> {
    let agents: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM agent_drafts WHERE draft_id = ?1)",
        params![id],
        |row| row.get(0),
    )?;
    Ok(!agents && super::actions::text_is_only_here(conn, id)?)
}

/// Forget which of Gmail's messages a draft was.
fn forget_gmail_remote(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE messages SET gm_msgid = NULL, gmail_draft_id = NULL WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Forget the Email of a message the server no longer has.
pub fn forget_jmap_remote(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE messages SET jmap_id = NULL, jmap_blob_id = NULL WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

pub fn insert(conn: &Connection, m: &NewMessage, thread_id: i64) -> Result<i64> {
    // The body may arrive later; until then the subject and preview are
    // all there is to read, and storing the body reads it again.
    // A code is offered only from a sender the receiving server confirmed:
    // anyone can send mail that looks like a code into a thread.
    let verification_code =
        (!m.is_outgoing && !m.is_draft && m.sender_verification != SenderVerification::None)
            .then(|| crate::verification_code::find(&m.subject, &m.snippet))
            .flatten();
    // Never reuse a message id that was deleted before: side stores such as
    // the calendar database may still refer to it (#1408).
    let floor: i64 = conn
        .prepare_cached("SELECT highest_deleted FROM message_id_floor WHERE singleton = 1")?
        .query_row([], |row| row.get(0))
        .optional()?
        .unwrap_or(0);
    let current_max: i64 = conn
        .prepare_cached("SELECT COALESCE(MAX(id), 0) FROM messages")?
        .query_row([], |row| row.get(0))?;
    let next_id: Option<i64> = (floor > 0 && floor >= current_max)
        .then(|| floor.checked_add(1))
        .flatten();
    conn.prepare_cached(
        "INSERT INTO messages (account_id, thread_id, folder_id, uid, message_id, gm_msgid, gm_thrid,
            subject, from_name, from_addr, to_json, cc_json, bcc_json, date, internal_date,
            is_read, is_starred, is_draft, is_outgoing, is_automated, has_attachments, size, snippet,
            list_unsubscribe, list_unsubscribe_post, sender_addr, sender_verification,
            verification_code, list_id, receipt_to, receipt_confirm, receipt_handled, importance,
            reply_to, id, list_post)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36)",
    )?
    .execute(params![
        m.account_id,
        thread_id,
        m.folder_id,
        m.uid,
        m.message_id,
        m.gm_msgid,
        m.gm_thrid,
        m.subject,
        m.from.as_ref().and_then(|a| a.name.as_deref()),
        m.from.as_ref().map(|a| a.email.as_str()),
        serde_json::to_string(&m.to)?,
        serde_json::to_string(&m.cc)?,
        serde_json::to_string(&m.bcc)?,
        m.date,
        m.internal_date,
        m.is_read as i64,
        m.is_starred as i64,
        m.is_draft as i64,
        m.is_outgoing as i64,
        m.is_automated as i64,
        m.has_attachments as i64,
        m.size,
        m.snippet,
        m.list_unsubscribe,
        m.list_unsubscribe_post,
        m.sender_addr,
        m.sender_verification.as_str(),
        verification_code,
        m.list_id,
        (!m.receipt_to.is_empty())
            .then(|| serde_json::to_string(&m.receipt_to))
            .transpose()?,
        m.receipt_confirm as i64,
        m.receipt_handled as i64,
        m.importance.as_i64(),
        addresses_or_null(&m.reply_to)?,
        next_id,
        m.list_post,
    ])?;
    let id = conn.last_insert_rowid();
    insert_references(conn, id, &m.references)?;
    Ok(id)
}

/// Store the Message-IDs message `id` refers to, in the order a reply
/// passes them on.
pub fn insert_references(conn: &Connection, id: i64, references: &[String]) -> Result<()> {
    let mut statement = conn.prepare_cached(
        "INSERT OR IGNORE INTO message_refs (message_id, ref_message_id, position)
         VALUES (?1, ?2, ?3)",
    )?;
    for (position, reference) in references.iter().enumerate() {
        statement.execute(params![id, reference, position as i64])?;
    }
    Ok(())
}

/// Record that the message's read receipt was sent or declined. Returns
/// whether that's news; the mark is never taken back (RFC 3503).
pub fn mark_receipt_handled(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE messages SET receipt_handled = 1
         WHERE id = ?1 AND receipt_to IS NOT NULL AND receipt_handled = 0",
        params![id],
    )? != 0)
}

/// A message given a UID is linked to the server and no longer waits to be
/// matched with its copy there.
/// Of `ids`, each message's From address, and whether the receiving server
/// confirmed it (its Authentication-Results), which calendar changes the
/// message carries need.
pub fn senders(
    conn: &Connection,
    ids: &[i64],
) -> Result<std::collections::HashMap<i64, (String, bool)>> {
    let mut statement =
        conn.prepare("SELECT from_addr, sender_verification != '' FROM messages WHERE id = ?1")?;
    let mut senders = std::collections::HashMap::new();
    for &id in ids {
        if let Some(sender) = statement
            .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
        {
            senders.insert(id, sender);
        }
    }
    Ok(senders)
}

/// Of `ids`, the messages from people the user knows: someone they have
/// written to or keep in their address book, when the receiving server
/// confirmed the sender (its Authentication-Results), since a From address
/// alone is easy to forge.
pub fn from_known_senders(
    conn: &Connection,
    ids: &[i64],
) -> Result<std::collections::HashSet<i64>> {
    let mut statement = conn.prepare(
        "SELECT m.sender_verification != ''
             AND (EXISTS (SELECT 1 FROM contacts c
                          WHERE c.email = m.from_addr COLLATE NOCASE AND c.send_count > 0)
                  OR EXISTS (SELECT 1 FROM contact_values v
                             WHERE v.kind = 'EMAIL' AND v.value = m.from_addr COLLATE NOCASE))
         FROM messages m WHERE m.id = ?1",
    )?;
    let mut known = std::collections::HashSet::new();
    for &id in ids {
        let yes: Option<bool> = statement.query_row([id], |row| row.get(0)).optional()?;
        if yes == Some(true) {
            known.insert(id);
        }
    }
    Ok(known)
}

/// Of `ids`, the messages whose invitations stay out of the calendar: mail
/// in Spam or Trash or in a folder inside them, as a folder or a label, and
/// mail from a blocked sender.
pub fn kept_from_calendar(
    conn: &Connection,
    ids: &[i64],
) -> Result<std::collections::HashSet<i64>> {
    let away = super::folders::ids_with_role(conn, &[roles::TRASH, roles::SPAM])?;
    let away = super::folders::id_list(&away);
    let mut statement = conn.prepare(&format!(
        "SELECT COALESCE(m.folder_id IN ({away}), 0)
             OR EXISTS (SELECT 1 FROM message_folders mf
                        WHERE mf.message_id = m.id AND +mf.folder_id IN ({away}))
             OR EXISTS (SELECT 1 FROM blocked_senders b WHERE b.address = LOWER(m.from_addr))
         FROM messages m WHERE m.id = ?1"
    ))?;
    let mut kept = std::collections::HashSet::new();
    for &id in ids {
        let out: Option<bool> = statement.query_row([id], |row| row.get(0)).optional()?;
        if out == Some(true) {
            kept.insert(id);
        }
    }
    Ok(kept)
}

/// The stored message that a server's message with this Message-ID is, to link
/// it after a move or a UIDVALIDITY reset and to store it once. Of several,
/// the one still to be linked comes first. A draft has the Message-ID of its
/// last send, and stands for what the server delivered or filed in Sent only
/// while that send is under way. After one that may have gone out, the
/// server's is a message of its own, and the draft stays where it is. `draft`
/// says that the server's message is a draft itself, and `drafts_in` names a
/// folder whose messages can be, though nothing marks them.
pub fn of_server_message(
    conn: &Connection,
    account_id: i64,
    message_id: &str,
    draft: bool,
    drafts_in: Option<i64>,
) -> Result<Option<MessageRow>> {
    let mut stmt = conn.prepare_cached(basic_message_select!(
        "WHERE account_id = ?1 AND message_id = ?2
           AND (?3 OR is_draft = 0
                OR (?4 IS NOT NULL AND (folder_id = ?4 OR relink_pending = 1))
                OR EXISTS (SELECT 1 FROM pending_actions
                           WHERE message_id = messages.id AND kind = 'send'
                             AND state = 'inflight'))
         ORDER BY relink_pending DESC, uid IS NULL DESC, id LIMIT 1"
    ))?;
    Ok(stmt
        .query_row(params![account_id, message_id, draft, drafts_in], row_basic)
        .optional()?)
}

pub fn set_uid_and_folder(
    conn: &Connection,
    id: i64,
    folder_id: i64,
    uid: Option<i64>,
) -> Result<()> {
    conn.execute(
        "UPDATE messages SET folder_id = ?2, uid = ?3,
                relink_pending = CASE WHEN ?3 IS NULL THEN relink_pending ELSE 0 END
         WHERE id = ?1",
        params![id, folder_id, uid],
    )?;
    Ok(())
}

/// The folders a message is in, each with its role: the one it is at home
/// in first, then the others a Gmail or JMAP message is in besides.
pub fn filed_in(conn: &Connection, id: i64) -> Result<Vec<(i64, Option<String>)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT f.id, f.role FROM messages m
         JOIN folders f ON f.id = m.folder_id
              OR f.id IN (SELECT folder_id FROM message_folders WHERE message_id = m.id)
         WHERE m.id = ?1
         ORDER BY f.id != m.folder_id, f.id",
    )?;
    Ok(stmt
        .query_map(params![id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The folders a message is in again once the queued move with this
/// `payload` is taken back, its home first: those the move took it out of,
/// and any it is in now but for those the move put it in.
pub fn filed_before(conn: &Connection, id: i64, payload: &serde_json::Value) -> Result<Vec<i64>> {
    let [before, after] = super::actions::move_sides(payload);
    let left = serde_json::to_string(&(&before - &after))?;
    let joined = serde_json::to_string(&(&after - &before))?;
    let mut stmt = conn.prepare(
        "SELECT f.id FROM folders f
         WHERE f.id IN (SELECT value FROM json_each(?2))
            OR (f.id IN (SELECT folder_id FROM message_folders WHERE message_id = ?1)
                AND f.id NOT IN (SELECT value FROM json_each(?3)))
         ORDER BY f.id != ?4, f.id",
    )?;
    let home = payload["srcFolderId"].as_i64();
    Ok(stmt
        .query_map(params![id, left, joined, home], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// What the server said about the account's mail, or a folder's, no longer
/// holds: another server or protocol took over, or the mailbox was recreated.
/// UIDs go, and the mail that came from a server, drafts written on here since
/// too, waits to be matched by Message-ID with its copy on the current one. The
/// account's own drafts and the sent mail only this device holds keep their
/// place.
pub fn await_relink(conn: &Connection, account_id: i64, folder_id: Option<i64>) -> Result<()> {
    conn.execute(
        "UPDATE messages SET relink_pending = 1
         WHERE account_id = ?1 AND (?2 IS NULL OR folder_id = ?2)
           AND (uid IS NOT NULL OR jmap_id IS NOT NULL OR is_outgoing = 0)
           AND (uid IS NOT NULL
                OR NOT EXISTS (SELECT 1 FROM drafts_meta d WHERE d.message_id = messages.id))",
        params![account_id, folder_id],
    )?;
    conn.execute(
        "UPDATE messages SET uid = NULL
         WHERE account_id = ?1 AND (?2 IS NULL OR folder_id = ?2) AND uid IS NOT NULL",
        params![account_id, folder_id],
    )?;
    Ok(())
}

/// Leaves a draft that was written on here as one of this device alone, once
/// its IMAP server has no such message any more. Returns whether it is one:
/// what was thrown away goes for good.
pub fn detach_edited_draft(conn: &Connection, id: i64) -> Result<bool> {
    let detached = conn.execute(
        "UPDATE messages SET uid = NULL, message_id = NULL
         WHERE id = ?1 AND is_draft = 1
           AND EXISTS (SELECT 1 FROM drafts_meta WHERE message_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM folders f
                           WHERE f.id = messages.folder_id AND f.role = 'trash')",
        [id],
    )?;
    // Nor does an earlier move say that the server has it.
    conn.execute(
        "UPDATE pending_actions SET payload = json_remove(payload, '$.srcUid')
         WHERE message_id = ?1 AND ?2 AND json_extract(payload, '$.srcUid') IS NOT NULL",
        params![id, detached == 1],
    )?;
    Ok(detached == 1)
}

/// When the oldest message of the account still waiting to be matched with
/// its copy on the IMAP server was received, if any waits without work
/// queued for it.
pub fn oldest_relink_pending(conn: &Connection, account_id: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MIN(COALESCE(internal_date, date)) FROM messages
         WHERE account_id = ?1 AND relink_pending = 1
           AND NOT EXISTS (SELECT 1 FROM pending_actions p WHERE p.message_id = messages.id
                           AND p.state IN ('pending', 'inflight'))",
        params![account_id],
        |row| row.get(0),
    )?)
}

/// Removes the mail of an IMAP account that is still waiting to be matched
/// with a copy on the server once every folder has its history: it is no
/// longer on the server. Mail with work queued waits for it to finish. What
/// stays in a folder the server no longer lists, or in one of another
/// protocol, moves to the account's folder for the same purpose, and such
/// folders go once empty. Returns the changed threads and the files of
/// removed bodies.
pub fn drop_unrelinked_imap_mail(
    conn: &Connection,
    account_id: i64,
) -> Result<(Vec<i64>, Vec<String>)> {
    conn.execute(
        "UPDATE messages SET relink_pending = 0
         WHERE account_id = ?1 AND relink_pending = 1
           AND EXISTS (SELECT 1 FROM drafts_meta d WHERE d.message_id = messages.id)",
        params![account_id],
    )?;
    let gone = conn
        .prepare(
            "SELECT id, thread_id, raw_path FROM messages
             WHERE account_id = ?1 AND relink_pending = 1
               AND NOT EXISTS (SELECT 1 FROM pending_actions p WHERE p.message_id = messages.id
                               AND p.state IN ('pending', 'inflight'))",
        )?
        .query_map(params![account_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut thread_ids = Vec::new();
    let mut paths = Vec::new();
    for (id, thread_id, path) in gone {
        delete(conn, id)?;
        if let Some(thread_id) = thread_id
            && !thread_ids.contains(&thread_id)
        {
            thread_ids.push(thread_id);
        }
        paths.extend(path);
    }
    for thread_id in rehome_mail(
        conn,
        account_id,
        "f.missing_on_server = 1 OR f.jmap_id IS NOT NULL",
    )? {
        if !thread_ids.contains(&thread_id) {
            thread_ids.push(thread_id);
        }
    }
    for thread_id in &thread_ids {
        super::threads::recompute(conn, *thread_id)?;
    }
    conn.execute(
        "DELETE FROM folders WHERE account_id = ?1
           AND (missing_on_server = 1 OR jmap_id IS NOT NULL)
           AND NOT EXISTS (SELECT 1 FROM messages WHERE messages.folder_id = folders.id)",
        params![account_id],
    )?;
    Ok((thread_ids, paths))
}

/// Moves the account's mail out of the folders `leaving` selects (as `f`):
/// to the account's folder for the same purpose as the one it is in, or else
/// to Drafts for its drafts and Sent for its sent mail. Mail still waiting
/// for its copy on the server, and mail without such a folder, stays.
/// Returns the threads of mail that moved.
pub(crate) fn rehome_mail(conn: &Connection, account_id: i64, leaving: &str) -> Result<Vec<i64>> {
    let stranded = conn
        .prepare(&format!(
            "SELECT m.id, m.thread_id, f.role,
                    CASE
                      WHEN EXISTS (SELECT 1 FROM drafts_meta d WHERE d.message_id = m.id)
                        THEN 'drafts'
                      WHEN m.is_outgoing = 1 THEN 'sent'
                    END
             FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.account_id = ?1 AND m.relink_pending = 0 AND ({leaving})"
        ))?
        .query_map(params![account_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut thread_ids = Vec::new();
    for (id, thread_id, folder_role, own_role) in stranded {
        let mut home = None;
        for role in [folder_role, own_role].into_iter().flatten() {
            home = super::folders::by_role(conn, account_id, &role)?;
            if home.is_some() {
                break;
            }
        }
        let Some(home) = home else { continue };
        set_uid_and_folder(conn, id, home.id, None)?;
        if let Some(thread_id) = thread_id
            && !thread_ids.contains(&thread_id)
        {
            thread_ids.push(thread_id);
        }
    }
    Ok(thread_ids)
}

pub fn set_flags(conn: &Connection, id: i64, is_read: bool, is_starred: bool) -> Result<()> {
    conn.prepare_cached("UPDATE messages SET is_read = ?2, is_starred = ?3 WHERE id = ?1")?
        .execute(params![id, is_read as i64, is_starred as i64])?;
    Ok(())
}

pub fn set_read(conn: &Connection, id: i64, is_read: bool) -> Result<()> {
    conn.execute(
        "UPDATE messages SET is_read = ?2 WHERE id = ?1",
        params![id, is_read as i64],
    )?;
    Ok(())
}

pub fn set_starred(conn: &Connection, id: i64, is_starred: bool) -> Result<()> {
    conn.execute(
        "UPDATE messages SET is_starred = ?2 WHERE id = ?1",
        params![id, is_starred as i64],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentProgress {
    pub done: u64,
    pub total: u64,
    pub failed: u64,
}

/// Text-content cache progress. Local-only/orphaned rows cannot be fetched from
/// IMAP and therefore must not hold completion open forever.
pub fn content_progress(conn: &Connection, account_id: i64) -> Result<ContentProgress> {
    content_progress_since(conn, account_id, None)
}

pub fn content_progress_since(
    conn: &Connection,
    account_id: i64,
    cutoff_ms: Option<i64>,
) -> Result<ContentProgress> {
    conn.query_row(
        "SELECT
           COALESCE(SUM(a.provider = 'gmail' OR m.body_state = 'cached'), 0),
           COUNT(*),
           COALESCE(SUM(a.provider <> 'gmail' AND m.body_state != 'cached' AND sf.id IS NOT NULL), 0)
         FROM messages m
         JOIN folders f ON f.id = m.folder_id
         JOIN accounts a ON a.id = m.account_id
         LEFT JOIN sync_failures sf
           ON sf.stage = 'content' AND sf.message_id = m.id
         WHERE m.account_id = ?1 AND (
           (a.provider = 'gmail' AND m.gm_msgid IS NOT NULL)
           OR
           (a.provider <> 'gmail' AND m.uid IS NOT NULL AND COALESCE(f.role, '') <> 'all')
         )
           AND (?2 IS NULL OR COALESCE(m.internal_date, m.date) >= ?2)",
        params![account_id, cutoff_ms],
        |r| {
            Ok(ContentProgress {
                done: r.get::<_, i64>(0)? as u64,
                total: r.get::<_, i64>(1)? as u64,
                failed: r.get::<_, i64>(2)? as u64,
            })
        },
    )
    .map_err(Into::into)
}

/// Whether mail of `account_id` since `cutoff_ms` waits for its text to be
/// downloaded in the background: mail [`content_progress_since`] counts as
/// unfinished, short of what is being fetched right now. It is asked after
/// every sync cycle, so it reads the index of waiting mail one folder of the
/// account after another, in the order written, and costs the same whatever
/// the account holds and whatever waits in another one.
pub fn text_waits_since(
    conn: &Connection,
    account_id: i64,
    cutoff_ms: Option<i64>,
) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM accounts a
           CROSS JOIN folders f ON f.account_id = a.id
           CROSS JOIN messages m INDEXED BY idx_messages_pending_body_page
             ON m.folder_id = f.id
           WHERE a.id = ?1 AND a.provider <> 'gmail'
             AND COALESCE(f.role, '') <> 'all'
             AND m.uid IS NOT NULL AND m.body_state = 'none'
             AND (?2 IS NULL OR COALESCE(m.internal_date, m.date) >= ?2))",
        params![account_id, cutoff_ms],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

pub fn set_body_state(conn: &Connection, id: i64, state: &str) -> Result<()> {
    conn.execute(
        "UPDATE messages SET body_state = ?2 WHERE id = ?1",
        params![id, state],
    )?;
    Ok(())
}

/// Claim a body fetch exactly once. Repeated opens while a request is already
/// queued must not enqueue duplicate network work.
pub fn begin_body_fetch(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE messages SET body_state = 'fetching'
         WHERE id = ?1 AND body_state = 'none'",
        [id],
    )? != 0)
}

/// Release a body-fetch claim only if it has not completed in the meantime.
/// Whether it was still open.
pub fn cancel_body_fetch(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE messages SET body_state = 'none'
         WHERE id = ?1 AND body_state = 'fetching'",
        [id],
    )? != 0)
}

/// Those of `ids` whose body isn't being downloaded, or whose message is gone.
pub fn not_fetching(conn: &Connection, ids: Vec<i64>) -> Result<Vec<i64>> {
    let mut fetching = conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1 AND body_state = 'fetching')",
    )?;
    let mut others = Vec::new();
    for id in ids {
        if !fetching.query_row([id], |row| row.get::<_, bool>(0))? {
            others.push(id);
        }
    }
    Ok(others)
}

/// Release every body-fetch claim of an account whose worker stopped, so
/// that opening those messages asks for them again. A body stored in the
/// meantime stays.
pub fn release_account_body_fetches(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE messages SET body_state = 'none'
         WHERE account_id = ?1 AND body_state = 'fetching'",
        [account_id],
    )?;
    Ok(())
}

pub fn set_mime_plan(conn: &Connection, id: i64, plan: Option<&MimePlan>) -> Result<()> {
    let json = plan.map(serde_json::to_string).transpose()?;
    let changed = conn
        .prepare_cached("UPDATE messages SET mime_plan_json = ?2 WHERE id = ?1")?
        .execute(params![id, json])?;
    if changed == 0 {
        return Err(CoreError::NotFound(format!("message {id}")));
    }
    Ok(())
}

pub fn mime_plan(conn: &Connection, id: i64) -> Result<Option<MimePlan>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT mime_plan_json FROM messages WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    json.map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(Into::into)
}

/// Whether `message_id`'s stored attachment rows hold a file, by the rule
/// lists without a body follow ([`super::is_a_file!`]).
pub fn carries_files(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        concat!(
            "SELECT EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = ?1 AND ",
            super::is_a_file!("a"),
            ")"
        ),
        params![message_id],
        |row| row.get(0),
    )?)
}

/// Sets the paperclip of `message_id` by its attachment rows
/// ([`carries_files`]). Says whether that changed it.
pub fn set_has_attachments_from_rows(conn: &Connection, message_id: i64) -> Result<bool> {
    let carries = carries_files(conn, message_id)?;
    Ok(conn.execute(
        "UPDATE messages SET has_attachments = ?2 WHERE id = ?1 AND has_attachments IS NOT ?2",
        params![message_id, carries],
    )? > 0)
}

/// A file inside a winmail.dat, or an Outlook message file (#257).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInside {
    /// Where it is in what holds it, which finds it there again: its index
    /// among a winmail.dat's files; `0` for the message an Outlook message
    /// file holds, and `0.` and its part id there for that message's files.
    pub part_id: String,
    pub name: Option<String>,
    pub mime_type: String,
    pub content_id: Option<String>,
    pub size: i64,
    pub is_inline: bool,
}

/// Records, once, what attachment `container_id` holds (#257): `files`,
/// which then list in its place, or None when it couldn't be read or holds
/// none, so it lists as itself. The `message` an Outlook message file holds
/// shows below the text of its mail ([`show_messages_inside`]) and is found
/// by search. Gives the thread of its message when this changed what lists.
pub fn set_files_inside(
    conn: &mut Connection,
    container_id: i64,
    files: Option<&[FileInside]>,
    message: Option<&crate::mime::EmbeddedMessage>,
) -> Result<Option<i64>> {
    let files = files.filter(|files| !files.is_empty());
    let tx = conn.transaction()?;
    if tx.execute(
        "UPDATE attachments SET unpacked = ?2
         WHERE id = ?1 AND unpacked IS NULL AND parent_id IS NULL",
        params![container_id, files.is_some()],
    )? == 0
    {
        return Ok(None);
    }
    let message_id: i64 = tx.query_row(
        "SELECT message_id FROM attachments WHERE id = ?1",
        [container_id],
        |row| row.get(0),
    )?;
    if let Some(files) = files {
        let mut insert = tx.prepare_cached(
            "INSERT INTO attachments (
               message_id, parent_id, part_id, filename, mime_type, size, content_id, is_inline,
               inside_message
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for file in files {
            insert.execute(params![
                message_id,
                container_id,
                file.part_id,
                file.name,
                file.mime_type,
                file.size,
                file.content_id,
                file.is_inline,
                // The files of the message an Outlook message file holds.
                file.part_id.contains('.'),
            ])?;
        }
        if let Some(message) = message {
            tx.execute(
                "INSERT INTO attachment_messages (attachment_id, message, text) VALUES (?1, ?2, ?3)",
                params![
                    container_id,
                    serde_json::to_string(message)?,
                    crate::mime::message_text(message),
                ],
            )?;
            super::search::index_message(&tx, message_id)?;
        }
    }
    set_has_attachments_from_rows(&tx, message_id)?;
    let thread_id = get_row(&tx, message_id)?.and_then(|row| row.thread_id);
    if let Some(thread_id) = thread_id {
        super::threads::recompute(&tx, thread_id)?;
    }
    tx.commit()?;
    Ok(thread_id)
}

/// What attachment `id` stands for: the files inside it once it's read and
/// holds some (#257), else itself. The files of the message an Outlook
/// message file holds list too, but stay inside that message, as a forward
/// sends it.
pub fn listed_as(conn: &Connection, id: i64) -> Result<Vec<AttachmentMeta>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ATTACHMENT_META_COLUMNS} FROM attachments a
         WHERE a.parent_id = ?1 AND instr(a.part_id, '.') = 0
           AND EXISTS (SELECT 1 FROM attachments p WHERE p.id = ?1 AND p.unpacked = 1)
         UNION ALL
         SELECT {ATTACHMENT_META_COLUMNS} FROM attachments a
         WHERE a.id = ?1 AND {LISTED_ATTACHMENTS}
         ORDER BY 1"
    ))?;
    Ok(stmt
        .query_map([id], |row| attachment_meta_from_row(row, 0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Shows each of `details` with the messages inside the Outlook message
/// files it came with below its text, as its body shows a message forwarded
/// inside it (#257). Only the reader shows them: a body sent, saved or
/// quoted from elsewhere is as it was stored. One whose body isn't here yet
/// waits for it.
pub fn show_messages_inside(conn: &Connection, details: &mut [MessageDetail]) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT am.message FROM attachment_messages am
         JOIN attachments a ON a.id = am.attachment_id
         WHERE a.message_id = ?1 AND a.unpacked = 1
         ORDER BY a.id",
    )?;
    for detail in details {
        if detail.text_body.is_none() && detail.html_body.is_none() {
            continue;
        }
        let messages = stmt
            .query_map([detail.id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter()
            .filter_map(|json| serde_json::from_str(json).ok())
            .collect::<Vec<crate::mime::EmbeddedMessage>>();
        if messages.is_empty() {
            continue;
        }
        let (text, html) =
            crate::mime::with_messages(detail.text_body.take(), detail.html_body.take(), &messages);
        detail.text_body = text;
        detail.html_body = html;
        detail.shows_messages_inside = true;
    }
    Ok(())
}

pub fn store_body(
    conn: &Connection,
    id: i64,
    text_body: Option<&str>,
    html_body: Option<&str>,
    raw_path: Option<&str>,
    has_attachments: bool,
    snippet: Option<&str>,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO message_bodies (message_id, text_body, html_body) VALUES (?1,?2,?3)
         ON CONFLICT(message_id) DO UPDATE SET text_body = excluded.text_body, html_body = excluded.html_body",
    )?
    .execute(params![id, text_body, html_body])?;
    // Kept again by the one storing a body that shows messages below what
    // was written ([`store_written_body`]).
    conn.prepare_cached("DELETE FROM written_bodies WHERE message_id = ?1")?
        .execute([id])?;
    // The full text replaces the preview a code was first looked for in.
    let received: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT subject, snippet FROM messages
             WHERE id = ?1 AND is_outgoing = 0 AND is_draft = 0 AND sender_verification != ''",
        )?
        .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let verification_code = received.and_then(|(subject, stored_snippet)| {
        find_verification_code(
            &subject,
            text_body,
            html_body,
            snippet.unwrap_or(&stored_snippet),
        )
    });
    // Full text is now available: queue the message for semantic embedding.
    // Inference happens off the writer thread (see the embed worker), so this
    // only flips a cheap flag.
    conn.prepare_cached(
        "UPDATE messages SET body_state = 'cached', raw_path = COALESCE(?2, raw_path),
                has_attachments = ?3, snippet = COALESCE(?4, snippet),
                verification_code = ?5, embedding_state = 'pending'
         WHERE id = ?1",
    )?
    .execute(params![
        id,
        raw_path,
        has_attachments as i64,
        snippet,
        verification_code
    ])?;
    Ok(())
}

/// Keeps what message `id`'s body was as written beside the body just
/// stored ([`store_body`]), which shows the messages it carries below that
/// (#455, #257). A reply, a forward, Edit as New and a draft take it
/// ([`written_body`]).
pub fn store_written_body(
    conn: &Connection,
    id: i64,
    written: &crate::mime::WrittenBody,
) -> Result<()> {
    conn.execute(
        "INSERT INTO written_bodies (message_id, text_body, html_body) VALUES (?1, ?2, ?3)
         ON CONFLICT(message_id) DO UPDATE SET text_body = excluded.text_body,
                                               html_body = excluded.html_body",
        params![id, written.text, written.html],
    )?;
    // A code is the reader's to enter only where the sender wrote it, not
    // in a message the mail carries, which was sent to someone else.
    let subject: Option<String> = conn
        .query_row(
            "SELECT subject FROM messages
             WHERE id = ?1 AND is_outgoing = 0 AND is_draft = 0 AND sender_verification != ''",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(subject) = subject {
        conn.execute(
            "UPDATE messages SET verification_code = ?2 WHERE id = ?1",
            params![
                id,
                find_verification_code(
                    &subject,
                    written.text.as_deref(),
                    written.html.as_deref(),
                    "",
                )
            ],
        )?;
    }
    Ok(())
}

/// Whether the kept body of message `m` may have been read from the whole
/// message. A draft keeps what was written here.
pub(crate) const READ_WHOLE: &str = "(m.raw_path IS NOT NULL AND m.is_draft = 0)";

/// The text and HTML of a kept body, from its columns and [`READ_WHOLE`].
pub(crate) fn kept_body(row: &rusqlite::Row) -> rusqlite::Result<(Option<String>, Option<String>)> {
    let (text, mut html): (Option<String>, Option<String>) = (row.get(0)?, row.get(1)?);
    if row.get(2)? {
        html = crate::mime::without_parsed_text(html, text.as_deref());
    }
    Ok((text, html))
}

/// What message `id`'s body was as written, when the body stored shows the
/// messages it carries below that (#257).
pub fn written_body(conn: &Connection, id: i64) -> Result<Option<crate::mime::WrittenBody>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT w.text_body, w.html_body, {READ_WHOLE}
                 FROM written_bodies w JOIN messages m ON m.id = w.message_id
                 WHERE w.message_id = ?1"
            ),
            [id],
            |row| {
                let (text, html) = kept_body(row)?;
                Ok(crate::mime::WrittenBody { text, html })
            },
        )
        .optional()?)
}

/// The country of message `id`'s sender ([`crate::mime::country_of`]).
pub fn sender_country(conn: &Connection, id: i64) -> Result<Option<String>> {
    let sender = conn
        .prepare_cached("SELECT from_addr FROM messages WHERE id = ?1")?
        .query_row([id], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .flatten();
    Ok(sender.as_deref().and_then(crate::mime::country_of))
}

/// Read message `id`'s body again when it's next opened
/// ([`body_to_read_again`]).
pub fn read_body_again_later(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached("INSERT OR IGNORE INTO bodies_to_read_again (message_id) VALUES (?1)")?
        .execute([id])?;
    Ok(())
}

/// A message whose kept body is to be read again (#455), with its account
/// and the original kept on this device, if any.
pub fn body_to_read_again(conn: &Connection, id: i64) -> Result<Option<(i64, Option<String>)>> {
    Ok(conn
        .query_row(
            "SELECT m.account_id, m.raw_path
             FROM bodies_to_read_again b JOIN messages m ON m.id = b.message_id
             WHERE b.message_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// The message's body was read again, or can't be.
pub fn body_read_again(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM bodies_to_read_again WHERE message_id = ?1",
        [id],
    )?;
    Ok(())
}

/// Fetch the message's body from the server again: its MIME plan is rebuilt
/// and its body read anew, while the body kept now still shows.
pub fn fetch_body_again(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE messages SET body_state = 'none', mime_plan_json = NULL
         WHERE id = ?1 AND body_state = 'cached'",
        [id],
    )?;
    body_read_again(conn, id)
}

/// Whether live mail, the user's actions or message bodies are under way: an
/// account syncing, a mail action the server gets now, an IMAP message someone
/// opened, or IMAP bodies downloading ahead. Background work waits for them,
/// and for nothing that can last for days: not for an action that comes due
/// later, nor for bodies no one downloads now, as in an account that is
/// offline or downloads only headers.
pub(crate) fn foreground_busy(conn: &Connection, pace: &crate::sync::pacing::Pace) -> Result<bool> {
    if pace.bodies_download() || super::actions::any_under_way(conn, now_ms())? {
        return Ok(true);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM accounts WHERE sync_state = 'syncing'
            UNION ALL
            SELECT 1 FROM messages WHERE uid IS NOT NULL AND body_state = 'fetching'
         )",
        [],
        |row| row.get(0),
    )?)
}

/// The newest message of each conversation in `?1`, a JSON array of ids,
/// when it is received mail from `?2` on, its body is unread, no code was
/// found in its subject and preview, and no retry of its body waits past
/// `?3`. Each conversation's newest message is looked up first, by its key.
/// The rest then reads those messages or the mail since `?2`, whichever the
/// planner picks, and never a table once for each row of another.
const PENDING_CODE_BODIES_SQL: &str = "
    SELECT m.id, m.account_id, m.subject, m.snippet
    FROM messages m
    LEFT JOIN sync_failures sf ON sf.stage = 'content' AND sf.message_id = m.id
    WHERE m.id IN (
            SELECT (SELECT id FROM messages
                    WHERE thread_id = c.value ORDER BY date DESC LIMIT 1)
            FROM json_each(?1) c)
      AND m.body_state = 'none' AND m.verification_code IS NULL
      AND m.is_outgoing = 0 AND m.is_draft = 0 AND m.date >= ?2
      AND (sf.id IS NULL OR sf.next_retry_at IS NULL OR sf.next_retry_at <= ?3)
    ORDER BY m.date DESC";

/// The newest message of each of `thread_ids` when it is received mail from
/// `since` on, its body is unread, no code was found in its subject and
/// preview, and reading its body has not failed recently:
/// (message, account, subject, snippet), newest first.
pub fn pending_code_bodies(
    conn: &Connection,
    thread_ids: &[i64],
    since: i64,
) -> Result<Vec<(i64, i64, String, String)>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(thread_ids)?;
    let mut stmt = conn.prepare_cached(PENDING_CODE_BODIES_SQL)?;
    let found = stmt
        .query_map(params![ids, since, now_ms()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(found)
}

/// The code a received message asks its reader to enter, read from its full
/// text, or from its preview when the body has none.
pub(crate) fn find_verification_code(
    subject: &str,
    text_body: Option<&str>,
    html_body: Option<&str>,
    snippet: &str,
) -> Option<String> {
    let text = crate::mime::body_text(text_body, html_body);
    crate::verification_code::find(subject, text.as_deref().unwrap_or(snippet))
}

/// Newest non-draft message of a thread that carries a List-Unsubscribe
/// header, if any.
pub fn thread_unsubscribe_message(conn: &Connection, thread_id: i64) -> Result<Option<i64>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM messages
         WHERE thread_id = ?1 AND is_draft = 0 AND list_unsubscribe IS NOT NULL
         ORDER BY date DESC LIMIT 1",
    )?;
    Ok(stmt
        .query_row(params![thread_id], |r| r.get(0))
        .optional()?)
}

/// Thread messages with no stored List-Unsubscribe but a raw MIME file on
/// disk, newest first. Mail synced before the header was part of the IMAP
/// header fetch has a NULL column even when the raw carries the header, so
/// these rows are worth re-reading once before reporting "no unsubscribe link".
pub fn thread_unsubscribe_candidates(
    conn: &Connection,
    thread_id: i64,
) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, raw_path FROM messages
         WHERE thread_id = ?1 AND is_draft = 0
           AND list_unsubscribe IS NULL AND raw_path IS NOT NULL
         ORDER BY date DESC",
    )?;
    let rows = stmt.query_map(params![thread_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// The inbox messages of `message_id`'s account from the same list, itself
/// included, newest first, to archive or throw away: none where either isn't
/// allowed. A list is its List-Id; without one, its sender's address among
/// mail with list fields. Mail stored before List-Id was kept has none, so it
/// goes with each list of its sender.
pub fn list_inbox_messages(conn: &Connection, message_id: i64) -> Result<Vec<i64>> {
    let Some((account_id, list_id, from_addr)) = conn
        .query_row(
            "SELECT account_id, list_id, LOWER(from_addr) FROM messages
             WHERE id = ?1 AND (list_id IS NOT NULL OR list_unsubscribe IS NOT NULL)",
            params![message_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(Vec::new());
    };
    let account = super::rights::of_account(conn, account_id)?;
    if !(account.archive && account.trash) {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT m.id FROM messages m
         WHERE m.account_id = ?1 AND m.is_draft = 0 AND m.is_outgoing = 0
           AND ((?2 IS NOT NULL AND m.list_id = ?2)
                OR (?3 IS NOT NULL AND m.list_id IS NULL AND m.list_unsubscribe IS NOT NULL
                    AND LOWER(m.from_addr) = ?3))
           AND (EXISTS (SELECT 1 FROM folders f
                        WHERE f.id = m.folder_id AND f.role = 'inbox'
                          AND f.can_remove_mail = 1)
                OR EXISTS (SELECT 1 FROM message_folders mf
                           JOIN folders f ON f.id = mf.folder_id
                           WHERE mf.message_id = m.id AND f.role = 'inbox'
                             AND f.can_remove_mail = 1))
         ORDER BY m.date DESC, m.id DESC
         LIMIT 10000",
    )?;
    let rows = stmt.query_map(params![account_id, list_id, from_addr], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// The JSON of `addresses`, or NULL when there are none.
pub(crate) fn addresses_or_null(addresses: &[Address]) -> Result<Option<String>> {
    Ok((!addresses.is_empty())
        .then(|| serde_json::to_string(addresses))
        .transpose()?)
}

/// Keep the Reply-To a whole message carries, for mail stored before it was
/// read with the headers. A message that names none leaves what is stored.
pub fn fill_reply_to(conn: &Connection, id: i64, reply_to: &[Address]) -> Result<()> {
    if let Some(reply_to) = addresses_or_null(reply_to)? {
        conn.execute(
            "UPDATE messages SET reply_to = ?2 WHERE id = ?1",
            params![id, reply_to],
        )?;
    }
    Ok(())
}

/// Keep the list fields a whole message carries: header-only sync stores
/// none for JMAP mail, and none for mail it stored before it read them.
/// The List-Unsubscribe pair is replaced together, and a field the message
/// lacks leaves what is stored.
pub fn fill_list_headers(
    conn: &Connection,
    id: i64,
    list_unsubscribe: Option<&str>,
    list_unsubscribe_post: Option<&str>,
    list_id: Option<&str>,
    list_post: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE messages SET
             list_unsubscribe_post = CASE WHEN ?2 IS NULL THEN list_unsubscribe_post ELSE ?3 END,
             list_unsubscribe = COALESCE(?2, list_unsubscribe),
             list_id = COALESCE(?4, list_id),
             list_post = COALESCE(?5, list_post)
         WHERE id = ?1",
        params![
            id,
            list_unsubscribe,
            list_unsubscribe_post,
            list_id,
            list_post
        ],
    )?;
    Ok(())
}

/// A provider whose servers put their own Authentication-Results field on
/// top of every message they receive, named with an authserv-id of theirs.
/// On mail that reached the account through them, that field is the topmost
/// one, above anything the sender wrote. RFC 8601 has a reader trust the
/// field only from servers it knows to do this (sections 4.1 and 7.1), so on
/// any other server, and with any other authserv-id, nothing in it counts:
/// a sender can write the field too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampingServer {
    /// Gmail writes "mx.google.com".
    Gmail,
    /// Exchange Online writes "mx.microsoft.com", and for years wrote no
    /// authserv-id at all.
    Microsoft,
}

impl StampingServer {
    fn of(provider: Option<&str>, protocol: &str, incoming_host: Option<&str>) -> Option<Self> {
        match provider {
            Some("gmail") => return Some(Self::Gmail),
            Some("microsoft") => return Some(Self::Microsoft),
            _ => {}
        }
        if !matches!(protocol, "imap" | "pop3") {
            return None;
        }
        // The provider's own servers, set up by hand.
        let host = incoming_host?.to_ascii_lowercase();
        match host.as_str() {
            host if GMAIL_INCOMING_HOSTS.contains(&host) => Some(Self::Gmail),
            "outlook.office365.com"
            | "outlook.office.com"
            | "imap-mail.outlook.com"
            | "imap.outlook.com"
            | "pop-mail.outlook.com" => Some(Self::Microsoft),
            _ => None,
        }
    }

    /// Whether a field naming `authserv_id` is this server's.
    fn wrote(self, authserv_id: Option<&str>) -> bool {
        match self {
            Self::Gmail => authserv_id == Some("mx.google.com"),
            Self::Microsoft => matches!(authserv_id, None | Some("mx.microsoft.com")),
        }
    }
}

/// The provider stamping the mail account `account_id` receives, if it is
/// one this app knows.
pub fn stamping_server(conn: &Connection, account_id: i64) -> Result<Option<StampingServer>> {
    let account: Option<(Option<String>, String, Option<String>)> = conn
        .prepare_cached(
            "SELECT provider, mail_protocol, incoming_host FROM accounts WHERE id = ?1",
        )?
        .query_row([account_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    Ok(account.and_then(|(provider, protocol, host)| {
        StampingServer::of(provider.as_deref(), &protocol, host.as_deref())
    }))
}

/// Remember the topmost Authentication-Results field of a message this app
/// is putting in the account itself: an import, or a copy from another
/// account. No server stamps such a copy, so that field was written
/// somewhere else, maybe by its sender.
pub fn note_copied_authentication_results(
    conn: &Connection,
    account_id: i64,
    stamp: Option<&crate::mime::AuthenticationStamp>,
) -> Result<()> {
    for digest in stamp.iter().flat_map(|stamp| &stamp.as_copied) {
        conn.prepare_cached(
            "INSERT OR IGNORE INTO copied_authentication_results (account_id, digest)
             VALUES (?1, ?2)",
        )?
        .execute(params![account_id, &digest[..]])?;
    }
    Ok(())
}

/// Whether the account's server wrote `stamp`, the topmost
/// Authentication-Results field of a message in the account, so that the
/// results in it count.
pub fn vouches(
    conn: &Connection,
    account_id: i64,
    stamp: Option<&crate::mime::AuthenticationStamp>,
) -> Result<bool> {
    let Some(stamp) = stamp else {
        return Ok(false);
    };
    if !stamping_server(conn, account_id)?
        .is_some_and(|server| server.wrote(stamp.authserv_id.as_deref()))
    {
        return Ok(false);
    }
    let mut noted = conn.prepare_cached(
        "SELECT 1 FROM copied_authentication_results WHERE account_id = ?1 AND digest = ?2",
    )?;
    for digest in &stamp.known_by {
        if noted.exists(params![account_id, &digest[..]])? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `verification`, found in the topmost Authentication-Results field
/// `stamp`, as far as the account's server vouches for it.
pub fn vouched(
    conn: &Connection,
    account_id: i64,
    stamp: Option<&crate::mime::AuthenticationStamp>,
    verification: SenderVerification,
) -> Result<SenderVerification> {
    Ok(
        if verification != SenderVerification::None && vouches(conn, account_id, stamp)? {
            verification
        } else {
            SenderVerification::None
        },
    )
}

/// What `headers` of message `id` say of its sender, as far as the server of
/// its account vouches for it. It counts for the address they were read with,
/// so none is left for a message that is stored with another one.
pub fn vouched_for_message(
    conn: &Connection,
    id: i64,
    headers: &crate::mime::ParsedHeaders,
) -> Result<SenderVerification> {
    let sender: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT account_id, from_addr FROM messages WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match (sender, &headers.from) {
        (Some((account_id, Some(shown))), Some(from))
            if from.email.trim().eq_ignore_ascii_case(shown.trim()) =>
        {
            vouched(
                conn,
                account_id,
                headers.authentication_stamp.as_ref(),
                headers.sender_verification,
            )
        }
        _ => Ok(SenderVerification::None),
    }
}

pub fn set_sender_verification(
    conn: &Connection,
    id: i64,
    verification: SenderVerification,
) -> Result<()> {
    conn.execute(
        "UPDATE messages SET sender_verification = ?2 WHERE id = ?1",
        params![id, verification.as_str()],
    )?;
    Ok(())
}

fn normalized_email_domain(email: &str) -> Option<String> {
    let domain = email.rsplit_once('@')?.1.trim().trim_end_matches('.');
    if domain.is_empty() {
        None
    } else {
        Some(domain.to_ascii_lowercase())
    }
}

/// Persist verified BIMI logo data (`BIMI-Indicator` SVG and/or `BIMI-Location`
/// HTTPS URL) for `from_email`'s domain. Ignored unless `verification` is
/// `Bimi` or `Brand`.
pub fn store_bimi_logo(
    conn: &Connection,
    verification: SenderVerification,
    from_email: Option<&str>,
    svg: Option<&str>,
    location: Option<&str>,
) -> Result<()> {
    if !verification.has_bimi() || (svg.is_none() && location.is_none()) {
        return Ok(());
    }
    let Some(domain) = from_email.and_then(normalized_email_domain) else {
        return Ok(());
    };
    let updated_at = chrono::Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO bimi_logos (domain, svg, location, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(domain) DO UPDATE SET
             svg = COALESCE(excluded.svg, bimi_logos.svg),
             location = COALESCE(excluded.location, bimi_logos.location),
             updated_at = excluded.updated_at",
        params![domain, svg, location, updated_at],
    )?;
    Ok(())
}

/// Look up a verified BIMI logo for `domain` (case-insensitive).
pub fn bimi_logo_for_domain(conn: &Connection, domain: &str) -> Result<Option<BimiLogo>> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() {
        return Ok(None);
    }
    conn.query_row(
        "SELECT domain, svg, location FROM bimi_logos WHERE domain = ?1",
        [domain],
        |row| {
            Ok(BimiLogo {
                domain: row.get(0)?,
                svg: row.get(1)?,
                location: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

/// Returns true if a verified BIMI logo is already stored for `email`'s domain.
pub fn has_bimi_logo_for_email(conn: &Connection, email: Option<&str>) -> Result<bool> {
    let Some(domain) = email.and_then(normalized_email_domain) else {
        return Ok(false);
    };
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM bimi_logos WHERE domain = ?1)",
        [domain],
        |row| row.get(0),
    )?;
    Ok(exists)
}

/// Returns true if the mailbox holds at least one received, non-draft message
/// from `domain` whose sender authentication (`dmarc`/`dkim`, Microsoft
/// `compauth`, or `bimi`) was vouched for by the receiving server.
pub fn domain_has_verified_mail(conn: &Connection, domain: &str) -> Result<bool> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() {
        return Ok(false);
    }
    let pattern = format!("%@{domain}");
    let exists: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM messages
             WHERE is_outgoing = 0
               AND is_draft = 0
               AND sender_verification != ''
               AND lower(from_addr) LIKE ?1
         )",
        [pattern],
        |row| row.get(0),
    )?;
    Ok(exists)
}

/// Cache a BIMI logo HTTPS URL discovered via DNS `default._bimi.<domain>`
/// without overwriting any inline `BIMI-Indicator` SVG already stored.
pub fn cache_bimi_location_for_domain(
    conn: &Connection,
    domain: &str,
    location: &str,
) -> Result<()> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() {
        return Ok(());
    }
    let updated_at = chrono::Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO bimi_logos (domain, svg, location, updated_at)
         VALUES (?1, NULL, ?2, ?3)
         ON CONFLICT(domain) DO UPDATE SET
             location = COALESCE(excluded.location, bimi_logos.location),
             updated_at = excluded.updated_at",
        params![domain, location, updated_at],
    )?;
    Ok(())
}

pub struct NewAttachment<'a> {
    pub message_id: i64,
    pub part_id: Option<&'a str>,
    pub filename: Option<&'a str>,
    pub mime_type: Option<&'a str>,
    pub size: Option<i64>,
    pub content_id: Option<&'a str>,
    pub is_inline: bool,
    /// See [`AttachmentMeta::inside_message`].
    pub inside_message: bool,
}

pub fn replace_attachments(
    conn: &Connection,
    message_id: i64,
    atts: &[NewAttachment],
) -> Result<()> {
    #[derive(Debug)]
    struct Existing {
        id: i64,
        part_id: Option<String>,
        filename: Option<String>,
        mime_type: Option<String>,
        size: Option<i64>,
        content_id: Option<String>,
        has_file: bool,
        has_imap_section: bool,
    }

    let existing = {
        let mut stmt = conn.prepare(
            "SELECT id, part_id, filename, mime_type, size, content_id,
                    file_path IS NOT NULL, imap_section IS NOT NULL
             FROM attachments WHERE message_id = ?1 AND parent_id IS NULL ORDER BY id",
        )?;
        let rows = stmt.query_map(params![message_id], |row| {
            Ok(Existing {
                id: row.get(0)?,
                part_id: row.get(1)?,
                filename: row.get(2)?,
                mime_type: row.get(3)?,
                size: row.get(4)?,
                content_id: row.get(5)?,
                has_file: row.get::<_, i64>(6)? != 0,
                has_imap_section: row.get::<_, i64>(7)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut used = std::collections::HashSet::new();

    for a in atts {
        // Full-message parsing uses attachment indexes while BODYSTRUCTURE
        // uses IMAP section ids. Match by the strongest immutable metadata so
        // an explicit-open fallback does not destroy planned row IDs or an
        // attachment file already cached on disk.
        let matched = existing
            .iter()
            .filter(|item| !used.contains(&item.id))
            .filter_map(|item| {
                let score = if a.part_id.is_some() && item.part_id.as_deref() == a.part_id {
                    Some(0)
                } else if a.content_id.is_some() && item.content_id.as_deref() == a.content_id {
                    Some(1)
                } else if a.filename.is_some()
                    && item.filename.as_deref() == a.filename
                    && (a.mime_type.is_none() || item.mime_type.as_deref() == a.mime_type)
                {
                    Some(2)
                } else if a.filename.is_none()
                    && a.content_id.is_none()
                    && item.filename.is_none()
                    && item.content_id.is_none()
                    && item.mime_type.as_deref() == a.mime_type
                    && item.size == a.size
                {
                    Some(3)
                } else {
                    None
                };
                score.map(|score| (score, item.id))
            })
            .min()
            .map(|(_, id)| id);

        if let Some(id) = matched {
            used.insert(id);
            conn.execute(
                "UPDATE attachments
                 SET part_id = ?2, filename = ?3, mime_type = ?4, size = ?5,
                     content_id = ?6, is_inline = ?7, inside_message = ?8
                 WHERE id = ?1",
                params![
                    id,
                    a.part_id,
                    a.filename,
                    a.mime_type,
                    a.size,
                    a.content_id,
                    a.is_inline as i64,
                    a.inside_message,
                ],
            )?;
        } else {
            conn.execute(
                "INSERT INTO attachments (
                   message_id, part_id, filename, mime_type, size, content_id, is_inline,
                   inside_message
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    message_id,
                    a.part_id,
                    a.filename,
                    a.mime_type,
                    a.size,
                    a.content_id,
                    a.is_inline as i64,
                    a.inside_message,
                ],
            )?;
            used.insert(conn.last_insert_rowid());
        }
    }

    // Remove stale, uncached legacy-only descriptors. Planned IMAP rows and
    // downloaded files are intentionally retained if a quirky full parser
    // cannot match them; losing either would break stable UI IDs/offline use.
    for item in existing {
        if !used.contains(&item.id) && !item.has_file && !item.has_imap_section {
            conn.execute("DELETE FROM attachments WHERE id = ?1", params![item.id])?;
        }
    }
    Ok(())
}

pub fn set_attachment_imap_section(
    conn: &Connection,
    attachment_id: i64,
    imap_section: Option<&str>,
) -> Result<()> {
    let changed = conn.execute(
        "UPDATE attachments SET imap_section = ?2 WHERE id = ?1",
        params![attachment_id, imap_section],
    )?;
    if changed == 0 {
        return Err(CoreError::NotFound(format!("attachment {attachment_id}")));
    }
    Ok(())
}

pub fn attachment_by_imap_section(
    conn: &Connection,
    message_id: i64,
    imap_section: &str,
) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM attachments WHERE message_id = ?1 AND imap_section = ?2",
            params![message_id, imap_section],
            |row| row.get(0),
        )
        .optional()?)
}

/// Insert or refresh BODYSTRUCTURE attachment descriptors without replacing
/// rows. Stable IDs and already-downloaded `file_path` values are therefore
/// preserved across header re-syncs and plan upgrades.
///
/// Legacy rows have no `imap_section`; where possible they are adopted by
/// Content-ID, then by filename + MIME type, before a new row is inserted.
pub fn upsert_planned_attachments(
    conn: &Connection,
    message_id: i64,
    attachments: &[PlannedAttachment],
) -> Result<Vec<i64>> {
    let mut ids = Vec::with_capacity(attachments.len());
    for attachment in attachments {
        let existing = conn
            .prepare_cached(
                "SELECT id FROM attachments
                 WHERE message_id = ?1 AND imap_section = ?2",
            )?
            .query_row(params![message_id, attachment.section], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?;

        let legacy = match existing {
            Some(id) => Some(id),
            None if attachment.content_id.is_some() => conn
                .prepare_cached(
                    "SELECT id FROM attachments
                     WHERE message_id = ?1 AND imap_section IS NULL
                       AND parent_id IS NULL AND content_id = ?2
                     ORDER BY (file_path IS NOT NULL) DESC, id
                     LIMIT 1",
                )?
                .query_row(params![message_id, attachment.content_id], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?,
            None => None,
        };
        let legacy = match legacy {
            Some(id) => Some(id),
            None if attachment.filename.is_some() => conn
                .prepare_cached(
                    "SELECT id FROM attachments
                     WHERE message_id = ?1 AND imap_section IS NULL
                       AND parent_id IS NULL AND filename = ?2
                       AND (mime_type = ?3 OR mime_type IS NULL)
                     ORDER BY (file_path IS NOT NULL) DESC, id
                     LIMIT 1",
                )?
                .query_row(
                    params![message_id, attachment.filename, attachment.mime_type],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?,
            None => None,
        };

        let id = if let Some(id) = legacy {
            conn.prepare_cached(
                "UPDATE attachments
                 SET imap_section = ?2,
                     filename = COALESCE(?3, filename),
                     mime_type = COALESCE(?4, mime_type),
                     size = COALESCE(?5, size),
                     content_id = COALESCE(?6, content_id),
                     is_inline = ?7,
                     inside_message = ?8
                 WHERE id = ?1",
            )?
            .execute(params![
                id,
                attachment.section,
                attachment.filename,
                attachment.mime_type,
                attachment.size as i64,
                attachment.content_id,
                attachment.is_inline as i64,
                attachment.message.is_some(),
            ])?;
            id
        } else {
            conn.prepare_cached(
                "INSERT INTO attachments (
                   message_id, filename, mime_type, size, content_id, is_inline, imap_section,
                   inside_message
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?
            .execute(params![
                message_id,
                attachment.filename,
                attachment.mime_type,
                attachment.size as i64,
                attachment.content_id,
                attachment.is_inline as i64,
                attachment.section,
                attachment.message.is_some(),
            ])?;
            conn.last_insert_rowid()
        };
        ids.push(id);
    }
    Ok(ids)
}

/// Remove a message that was expunged remotely.
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM messages_fts WHERE rowid = ?1", params![id])
        .ok();
    conn.execute("DELETE FROM messages WHERE id = ?1", params![id])?;
    Ok(())
}

fn detail_from_row(row: &rusqlite::Row) -> rusqlite::Result<MessageDetail> {
    let subject: String = row.get("subject")?;
    let prefix: String = row.get("local_subject_prefix")?;
    let automation_note = row.get::<_, String>("local_body_note")?;
    let from_name: Option<String> = row.get("from_name")?;
    let text_body: Option<String> = row.get("text_body")?;
    let mut html_body: Option<String> = row.get("html_body")?;
    if row.get("read_whole")? {
        html_body = crate::mime::without_parsed_text(html_body, text_body.as_deref());
    }
    let text_repair = super::text_readings::text_repair(
        row.get("text_repair")?,
        &[
            Some(subject.as_str()),
            from_name.as_deref(),
            text_body.as_deref(),
            html_body.as_deref(),
        ],
    );
    Ok(MessageDetail {
        id: row.get("id")?,
        thread_id: row.get::<_, Option<i64>>("thread_id")?.unwrap_or(0),
        account_id: row.get("account_id")?,
        from: Address {
            name: from_name,
            email: row
                .get::<_, Option<String>>("from_addr")?
                .unwrap_or_default(),
        },
        to: parse_addrs(&row.get::<_, String>("to_json")?, 5)?,
        cc: parse_addrs(&row.get::<_, String>("cc_json")?, 6)?,
        reply_to: match row.get::<_, Option<String>>("reply_to")? {
            Some(json) => parse_addrs(&json, 0)?,
            None => Vec::new(),
        },
        subject: if prefix.is_empty() {
            subject
        } else {
            format!("{prefix}{subject}")
        },
        date: row.get("date")?,
        is_read: row.get::<_, i64>("is_read")? != 0,
        is_starred: row.get::<_, i64>("is_starred")? != 0,
        is_draft: row.get::<_, i64>("is_draft")? != 0,
        is_outgoing: row.get::<_, i64>("is_outgoing")? != 0,
        snippet: row.get("snippet")?,
        body_state: row.get("body_state")?,
        body_failure: None,
        text_body,
        html_body,
        automation_note: (!automation_note.trim().is_empty()).then_some(automation_note),
        attachments: Vec::new(),
        list_unsubscribe: row.get("list_unsubscribe")?,
        list_unsubscribe_post: row.get("list_unsubscribe_post")?,
        list_post: row.get("list_post")?,
        via: row.get("sender_addr")?,
        sender_verification: SenderVerification::from_storage(
            &row.get::<_, String>("sender_verification")?,
        ),
        send_state: row.get("send_state")?,
        send_error: row.get("send_error")?,
        in_spam: row.get("in_spam")?,
        in_drafts: row.get("in_drafts")?,
        in_shared_mailbox: row.get("in_shared_mailbox")?,
        sender_blocked: row.get("sender_blocked")?,
        receipt_request: receipt_request_from_row(row)?,
        returned_receipts: Vec::new(),
        shows_messages_inside: row.get("shows_messages_inside")?,
        text_repair,
    })
}

/// The read receipt a message row asks for, when one may be sent. Requests
/// to the account's own addresses, and those of an account that sends no
/// mail, are left out later, by [`drop_unanswerable_receipt_requests`].
fn receipt_request_from_row(row: &rusqlite::Row) -> rusqlite::Result<Option<ReceiptRequest>> {
    let Some(to) = row.get::<_, Option<String>>("receipt_to")? else {
        return Ok(None);
    };
    let answerable = row.get::<_, i64>("receipt_handled")? == 0
        && row.get::<_, i64>("is_outgoing")? == 0
        && row.get::<_, i64>("is_draft")? == 0
        && !row.get::<_, bool>("in_spam")?
        // Mail the user deleted, or from someone they blocked, tells its
        // sender nothing.
        && !row.get::<_, bool>("in_trash")?
        && !row.get::<_, bool>("sender_blocked")?
        // Lists, newsletters, robots and reports: a receipt would only tell a
        // mass sender, or no one, that the address reads its mail.
        && row.get::<_, i64>("is_automated")? == 0;
    if !answerable {
        return Ok(None);
    }
    let to = parse_addrs(&to, 0)?;
    if to.is_empty() {
        return Ok(None);
    }
    let verified = SenderVerification::from_storage(&row.get::<_, String>("sender_verification")?)
        != SenderVerification::None;
    Ok(Some(ReceiptRequest {
        to,
        needs_confirmation: row.get::<_, i64>("receipt_confirm")? != 0 || !verified,
    }))
}

/// Leave out read receipt requests no receipt can answer. Those to the
/// account's own addresses have no one to tell, one to an address no message
/// can go to reaches no one, and an account that sends no mail, such as local
/// mail or one that only receives (#252), can't send one.
/// Nor does a receipt go out where the server can't keep that it did (RFC
/// 3503 section 3).
fn drop_unanswerable_receipt_requests(
    conn: &Connection,
    details: &mut [MessageDetail],
) -> Result<()> {
    use std::collections::hash_map::Entry;
    // Each account's own addresses, or None when it sends no mail.
    let mut own = std::collections::HashMap::new();
    for detail in details {
        let Some(request) = &detail.receipt_request else {
            continue;
        };
        let addresses = match own.entry(detail.account_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let sends = super::accounts::get_config(conn, detail.account_id)?
                    .is_some_and(|config| config.sends_mail());
                entry.insert(if sends {
                    Some(super::sender_identities::own_addresses(
                        conn,
                        detail.account_id,
                    )?)
                } else {
                    None
                })
            }
        };
        if addresses.as_ref().is_none_or(|addresses| {
            request.to.iter().any(|address| {
                addresses.contains(&address.email) || !crate::mime::plain_address(&address.email)
            })
        }) || !super::rights::can_set_keywords(conn, detail.id)?
        {
            detail.receipt_request = None;
            continue;
        }
        // A copy the user got without being in To or Cc, as a Bcc copy is,
        // asks first. A receipt would tell the sender they received it, which
        // the other recipients weren't meant to know.
        let addressed = detail.to.iter().chain(&detail.cc).any(|address| {
            addresses
                .as_ref()
                .is_some_and(|mine| mine.contains(&address.email))
        });
        if !addressed && let Some(request) = &mut detail.receipt_request {
            request.needs_confirmation = true;
        }
    }
    Ok(())
}

/// Correlated-subquery columns that annotate a draft with the state of its
/// queued send action, so a stuck/failed send stays visible with its error
/// instead of looking like an ordinary draft. `NULL` for anything without an
/// active send action. Kept as a shared fragment so `detail` and
/// `list_for_thread` expose the same columns `detail_from_row` reads.
const SEND_STATE_COLS: &str = "
    (SELECT CASE WHEN pa.state = 'failed' AND json_extract(pa.payload, '$.uncertain') = 1
                 THEN 'uncertain'
                 WHEN pa.state = 'failed' THEN 'failed'
                 WHEN pa.last_error IS NOT NULL THEN 'retrying' ELSE 'queued' END
     FROM pending_actions pa
     WHERE pa.message_id = m.id AND pa.kind = 'send'
       AND pa.state IN ('pending', 'inflight', 'failed')
     ORDER BY pa.id DESC LIMIT 1) AS send_state,
    (SELECT pa.last_error
     FROM pending_actions pa
     WHERE pa.message_id = m.id AND pa.kind = 'send'
       AND pa.state IN ('pending', 'inflight', 'failed')
     ORDER BY pa.id DESC LIMIT 1) AS send_error";

// Message details intentionally omit sync-only identifiers, MIME plans, raw
// paths, and address fields the reader never touches. Besides avoiding large
// unused text values, the explicit projection keeps decoding independent of
// the physical table column order.
fn detail_message_cols() -> String {
    format!(
        "
    m.id AS id, m.thread_id AS thread_id, m.account_id AS account_id,
    m.from_name AS from_name, m.from_addr AS from_addr, m.to_json AS to_json,
    m.cc_json AS cc_json, m.reply_to AS reply_to, m.subject AS subject,
    m.local_subject_prefix AS local_subject_prefix, m.date AS date,
    m.is_read AS is_read, m.is_starred AS is_starred, m.is_draft AS is_draft,
    m.is_outgoing AS is_outgoing, m.snippet AS snippet, m.body_state AS body_state,
    m.local_body_note AS local_body_note, m.list_unsubscribe AS list_unsubscribe,
    m.list_unsubscribe_post AS list_unsubscribe_post, m.list_post AS list_post,
    m.sender_addr AS sender_addr,
    m.sender_verification AS sender_verification, m.is_automated AS is_automated,
    m.receipt_to AS receipt_to, m.receipt_confirm AS receipt_confirm,
    m.receipt_handled AS receipt_handled,
    EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'spam')
        OR EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                   WHERE mf.message_id = m.id AND f.role = 'spam') AS in_spam,
    EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'drafts')
        AS in_drafts,
    EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'trash')
        OR EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                   WHERE mf.message_id = m.id AND f.role = 'trash') AS in_trash,
    EXISTS (SELECT 1 FROM accounts a WHERE a.id = m.account_id AND {IS_SHARED})
        AS in_shared_mailbox,
    EXISTS (SELECT 1 FROM blocked_senders b WHERE b.address = LOWER(m.from_addr))
        AS sender_blocked,
    EXISTS (SELECT 1 FROM written_bodies w WHERE w.message_id = m.id)
        AS shows_messages_inside,
    {READ_WHOLE} AS read_whole,
    {} AS text_repair",
        super::text_readings::STATE_COLUMN
    )
}

/// The columns [`attachment_meta_from_row`] reads, of the attachments
/// table as `a`, and what the reader leaves out and in which order it lists
/// the rest: an attachment whose files show in its place isn't listed, and
/// those files are listed where it would be.
const ATTACHMENT_META_COLUMNS: &str = "a.id, a.filename, a.mime_type, a.size, a.is_inline,
     a.content_id, a.unpacked IS NULL AND a.parent_id IS NULL, a.inside_message";
const LISTED_ATTACHMENTS: &str = "COALESCE(a.unpacked, 0) = 0";
const ATTACHMENT_ORDER: &str = "COALESCE(a.parent_id, a.id), a.id";

/// An attachment from its columns ([`ATTACHMENT_META_COLUMNS`]), from
/// `first_col`.
fn attachment_meta_from_row(
    row: &rusqlite::Row,
    first_col: usize,
) -> rusqlite::Result<AttachmentMeta> {
    let filename: Option<String> = row.get(first_col + 1)?;
    let mime_type: Option<String> = row.get(first_col + 2)?;
    let is_inline = row.get::<_, i64>(first_col + 4)? != 0;
    let content_id: Option<String> = row.get(first_col + 5)?;
    let unread = row.get::<_, i64>(first_col + 6)? != 0;
    Ok(AttachmentMeta {
        id: row.get(first_col)?,
        holds_files: unread && crate::mime::holds_files(mime_type.as_deref(), filename.as_deref()),
        // The files of the message an Outlook message file holds, which
        // come after that message (`message_file_inside`).
        inside_message: row.get::<_, i64>(first_col + 7)? != 0,
        // Cleaned at read time, so rows stored by older versions show the
        // same name as new ones.
        filename: filename.map(|name| crate::mime::shown_attachment_name(&name)),
        in_body: !crate::mime::is_file_part(is_inline, content_id.as_deref(), mime_type.as_deref()),
        mime_type,
        size: row.get(first_col + 3)?,
        is_inline,
    })
}

/// A message as an export writes it.
pub struct ExportedMessage {
    pub id: i64,
    pub raw_path: Option<String>,
    pub is_draft: bool,
    pub is_read: bool,
    pub is_starred: bool,
    pub date: i64,
    pub from: String,
}

/// A folder's messages for an export, oldest first.
pub fn in_folder_for_export(conn: &Connection, folder_id: i64) -> Result<Vec<ExportedMessage>> {
    let mut statement = conn.prepare(
        "SELECT id, raw_path, is_draft, is_read, is_starred, date, COALESCE(from_addr, '')
         FROM messages WHERE folder_id = ?1 ORDER BY date, id",
    )?;
    Ok(statement
        .query_map([folder_id], |row| {
            Ok(ExportedMessage {
                id: row.get(0)?,
                raw_path: row.get(1)?,
                is_draft: row.get::<_, i64>(2)? != 0,
                is_read: row.get::<_, i64>(3)? != 0,
                is_starred: row.get::<_, i64>(4)? != 0,
                date: row.get(5)?,
                from: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn detail(conn: &Connection, id: i64) -> Result<MessageDetail> {
    let columns = detail_message_cols();
    let sql = format!(
        "SELECT {columns}, b.text_body, b.html_body, {SEND_STATE_COLS}
         FROM messages m LEFT JOIN message_bodies b ON b.message_id = m.id
         WHERE m.id = ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut detail = stmt
        .query_row(params![id], detail_from_row)
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("message {id}")))?;

    let mut astmt = conn.prepare(&format!(
        "SELECT {ATTACHMENT_META_COLUMNS} FROM attachments a
         WHERE a.message_id = ?1 AND {LISTED_ATTACHMENTS}
         ORDER BY {ATTACHMENT_ORDER}"
    ))?;
    let atts = astmt.query_map(params![id], |row| attachment_meta_from_row(row, 0))?;
    for a in atts {
        detail.attachments.push(a?);
    }
    drop_unanswerable_receipt_requests(conn, std::slice::from_mut(&mut detail))?;
    super::returned_receipts::attach(conn, std::slice::from_mut(&mut detail))?;
    Ok(detail)
}

/// A file that the composer or an agent attached to a draft. The file is in
/// the app's staging area until the draft is sent.
pub struct StagedAttachment {
    pub id: i64,
    pub file_path: String,
    pub filename: String,
    pub mime_type: Option<String>,
}

/// The files attached to draft `draft_id`, in the order of attachment.
/// `detail` does not give them: they are not parts of a stored message.
pub fn staged_attachments(conn: &Connection, draft_id: i64) -> Result<Vec<StagedAttachment>> {
    let mut statement = conn.prepare(
        "SELECT id, file_path, filename, mime_type
         FROM draft_attachments WHERE draft_id = ?1 ORDER BY id",
    )?;
    Ok(statement
        .query_map(params![draft_id], |row| {
            Ok(StagedAttachment {
                id: row.get(0)?,
                file_path: row.get(1)?,
                filename: row.get(2)?,
                mime_type: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The path of the staged file with this `draft_attachments` row.
pub fn staged_attachment_path(conn: &Connection, row_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT file_path FROM draft_attachments WHERE id = ?1",
            params![row_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Notes draft `id`, which just went out as it was written, to be read again
/// from the server when it carries a message, so that its sent copy shows
/// that message below its text as a received one does (#257). Sending over
/// SMTP reads the message it sent instead. Before the draft's files are let
/// go ([`take_draft_attachment_paths`]).
pub fn read_sent_draft_again(conn: &Connection, id: i64) -> Result<()> {
    let files = conn
        .prepare(
            "SELECT filename, mime_type FROM draft_attachments WHERE draft_id = ?1
             UNION ALL
             SELECT COALESCE(filename, ''), mime_type FROM attachments
             WHERE message_id = ?1 AND inside_message = 0",
        )?
        .query_map([id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // A file sent without a type goes out with the one its name gives it.
    let carries = files.into_iter().any(|(filename, mime_type)| {
        crate::mime::is_message_type(
            &mime_type.unwrap_or_else(|| crate::queue::mime_guess_from_name(&filename)),
        )
    });
    // Read from the server: an original the draft kept may be from before it
    // was changed here. One showing what it carries already is as it went.
    if carries {
        conn.execute(
            "INSERT OR IGNORE INTO bodies_to_read_again (message_id)
             SELECT id FROM messages
             WHERE id = ?1 AND raw_path IS NULL
               AND NOT EXISTS (SELECT 1 FROM written_bodies WHERE message_id = ?1)",
            [id],
        )?;
    }
    Ok(())
}

/// Remove composer staging rows and return their app-managed file paths so the
/// caller can delete them after the surrounding transaction commits.
pub fn take_draft_attachment_paths(conn: &Connection, draft_id: i64) -> Result<Vec<String>> {
    let paths = {
        let mut statement = conn
            .prepare("SELECT file_path FROM draft_attachments WHERE draft_id = ?1 ORDER BY id")?;
        statement
            .query_map(params![draft_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    conn.execute(
        "DELETE FROM draft_attachments WHERE draft_id = ?1",
        params![draft_id],
    )?;
    Ok(paths)
}

pub fn latest_in_thread(conn: &Connection, thread_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM messages WHERE thread_id = ?1 ORDER BY date DESC, id DESC LIMIT 1",
            params![thread_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Whether folder `f` decides what an AI agent may read of message `m`. Every
/// folder does except Gmail's All Mail: every Gmail message is in it, Spam
/// and Trash included, so it can neither show a message nor hide one.
pub(crate) const DECIDES_FOR_AGENTS: &str = "NOT (COALESCE(f.role, '') = 'all'
     AND EXISTS (SELECT 1 FROM accounts fa
                 WHERE fa.id = m.account_id AND fa.provider = 'gmail'))";

/// The folders that decide whether an AI agent may read `message_id`: its
/// folder and every other folder or label it's in, Gmail's All Mail aside.
/// An agent may read the message only when it may read each of them.
pub fn agent_folder_ids(conn: &Connection, message_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT f.id FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ?1 AND {DECIDES_FOR_AGENTS}
         UNION
         SELECT f.id FROM messages m
         JOIN message_folders mf ON mf.message_id = m.id
         JOIN folders f ON f.id = mf.folder_id
         WHERE m.id = ?1 AND {DECIDES_FOR_AGENTS}
         ORDER BY 1"
    ))?;
    let ids = stmt
        .query_map(params![message_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(ids)
}

pub fn list_for_thread(conn: &Connection, thread_id: i64) -> Result<Vec<MessageDetail>> {
    let columns = detail_message_cols();
    let sql = format!(
        "SELECT {columns}, b.text_body, b.html_body, {SEND_STATE_COLS}
         FROM messages m LEFT JOIN message_bodies b ON b.message_id = m.id
         WHERE m.thread_id = ?1
         ORDER BY m.date ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut out = stmt
        .query_map(params![thread_id], detail_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if out.is_empty() {
        return Ok(out);
    }

    let mut astmt = conn.prepare(&format!(
        "SELECT a.message_id, {ATTACHMENT_META_COLUMNS}
         FROM attachments a JOIN messages m ON m.id = a.message_id
         WHERE m.thread_id = ?1 AND {LISTED_ATTACHMENTS}
         ORDER BY {ATTACHMENT_ORDER}"
    ))?;
    let mut by_message: std::collections::HashMap<i64, Vec<AttachmentMeta>> =
        std::collections::HashMap::new();
    let atts = astmt.query_map(params![thread_id], |row| {
        Ok((row.get::<_, i64>(0)?, attachment_meta_from_row(row, 1)?))
    })?;
    for a in atts {
        let (mid, meta) = a?;
        by_message.entry(mid).or_default().push(meta);
    }
    for m in &mut out {
        if let Some(atts) = by_message.remove(&m.id) {
            m.attachments = atts;
        }
    }
    drop_unanswerable_receipt_requests(conn, &mut out)?;
    super::returned_receipts::attach(conn, &mut out)?;
    Ok(out)
}

/// Conversation headers and snippets without materializing stored bodies or
/// attachment rows. The reader uses this for its virtualized thread timeline
/// and loads only the expanded message body separately.
pub fn list_outline_for_thread(conn: &Connection, thread_id: i64) -> Result<Vec<MessageDetail>> {
    let columns = detail_message_cols();
    let sql = format!(
        "SELECT {columns}, NULL AS text_body, NULL AS html_body, {SEND_STATE_COLS}
         FROM messages m
         WHERE m.thread_id = ?1
         ORDER BY m.date ASC, m.id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut out = stmt
        .query_map(params![thread_id], detail_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop_unanswerable_receipt_requests(conn, &mut out)?;
    super::returned_receipts::attach(conn, &mut out)?;
    Ok(out)
}

/// All (id, uid) pairs currently mapped in a folder - used for expunge reconciliation.
pub fn uids_in_folder(conn: &Connection, folder_id: i64) -> Result<Vec<(i64, i64)>> {
    let mut stmt =
        conn.prepare("SELECT id, uid FROM messages WHERE folder_id = ?1 AND uid IS NOT NULL")?;
    let rows = stmt
        .query_map(params![folder_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The messages kept here of these UIDs in a folder, each one's id by UID.
pub fn by_uids(
    conn: &Connection,
    folder_id: i64,
    uids: &[u32],
) -> Result<std::collections::HashMap<u32, i64>> {
    let mut stmt =
        conn.prepare_cached("SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2")?;
    let mut found = std::collections::HashMap::new();
    for uid in uids {
        if let Some(id) = stmt
            .query_row(params![folder_id, uid], |row| row.get::<_, i64>(0))
            .optional()?
        {
            found.insert(*uid, id);
        }
    }
    Ok(found)
}

pub fn max_uid_in_folder(conn: &Connection, folder_id: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(uid), 0) FROM messages WHERE folder_id = ?1",
        params![folder_id],
        |r| r.get(0),
    )?)
}

/// The text of message body `b` as it was written, with `written_bodies` `w`
/// joined to it (#257).
const WRITTEN_TEXT: &str = "CASE WHEN w.message_id IS NULL THEN b.text_body ELSE w.text_body END";

/// The user's own sent messages with bodies, newest first - the corpus for
/// learning their writing voice. `(id, subject, text_body)`.
pub fn list_sent_bodies(
    conn: &Connection,
    account_id: Option<i64>,
    limit: i64,
) -> Result<Vec<(i64, String, String)>> {
    let (acc_sql, bind): (&str, Vec<Box<dyn rusqlite::types::ToSql>>) = match account_id {
        Some(id) => ("AND m.account_id = ?2", vec![Box::new(limit), Box::new(id)]),
        None => ("", vec![Box::new(limit)]),
    };
    // What the user wrote, without the messages a forward of theirs carried
    // (#257).
    let sql = format!(
        "SELECT m.id, m.subject, {WRITTEN_TEXT}
         FROM messages m
         JOIN folders f ON f.id = m.folder_id AND f.role = 'sent'
         JOIN message_bodies b ON b.message_id = m.id
         LEFT JOIN written_bodies w ON w.message_id = m.id
         WHERE m.is_draft = 0 AND {WRITTEN_TEXT} <> '' {acc_sql}
         ORDER BY m.date DESC LIMIT ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    let rows = stmt
        .query_map(params_ref.as_slice(), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Of `ids`, return those that are the user's own sent (non-draft) messages,
/// preserving the input order. Used to keep only self-authored few-shot hits.
pub fn filter_sent(conn: &Connection, ids: &[i64]) -> Result<Vec<i64>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let id_list = ids
        .iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT m.id FROM messages m
         JOIN folders f ON f.id = m.folder_id AND f.role = 'sent'
         WHERE m.is_draft = 0 AND m.id IN ({id_list})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let sent: std::collections::HashSet<i64> = stmt
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids.iter().copied().filter(|id| sent.contains(id)).collect())
}

/// Messages in a folder still lacking bodies, newest first.
pub fn missing_bodies(conn: &Connection, folder_id: i64, limit: i64) -> Result<Vec<(i64, i64)>> {
    missing_bodies_at(conn, folder_id, limit, now_ms(), None)
}

pub fn missing_bodies_since(
    conn: &Connection,
    folder_id: i64,
    limit: i64,
    cutoff_ms: Option<i64>,
) -> Result<Vec<(i64, i64)>> {
    missing_bodies_at(conn, folder_id, limit, now_ms(), cutoff_ms)
}

/// `folder_id`'s messages, with their UIDs, whose rules wait for a body
/// not yet here (#238).
pub fn rules_waiting_in(conn: &Connection, folder_id: i64) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT id, uid FROM messages
         WHERE folder_id = ?1 AND uid IS NOT NULL AND rules_waiting IS NOT NULL
           AND body_state <> 'cached'
         ORDER BY uid",
    )?;
    let rows = stmt.query_map(params![folder_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// One newest-first page for background body planning. The `(date, id)`
/// cursor remains stable when many messages have the same timestamp.
pub fn missing_bodies_page_since(
    conn: &Connection,
    folder_id: i64,
    limit: i64,
    cutoff_ms: Option<i64>,
    cursor: Option<(i64, i64)>,
) -> Result<Vec<(i64, i64, i64)>> {
    let (before_date, before_id) = cursor.unwrap_or((i64::MAX, i64::MAX));
    let mut stmt = conn.prepare(
        "SELECT m.id, m.uid, m.date
         FROM messages m
         JOIN folders f ON f.id = m.folder_id
         JOIN accounts a ON a.id = m.account_id
         LEFT JOIN sync_failures sf
           ON sf.stage = 'content' AND sf.message_id = m.id
         WHERE m.folder_id = ?1 AND m.uid IS NOT NULL AND m.body_state = 'none'
           AND (a.provider = 'gmail' OR COALESCE(f.role, '') <> 'all')
           AND (sf.id IS NULL OR sf.next_retry_at IS NULL OR sf.next_retry_at <= ?3)
           AND (?4 IS NULL OR COALESCE(m.internal_date, m.date) >= ?4)
           AND (m.date, m.id) < (?5, ?6)
         ORDER BY m.date DESC, m.id DESC LIMIT ?2",
    )?;
    Ok(stmt
        .query_map(
            params![
                folder_id,
                limit,
                now_ms(),
                cutoff_ms,
                before_date,
                before_id
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn missing_bodies_at(
    conn: &Connection,
    folder_id: i64,
    limit: i64,
    now: i64,
    cutoff_ms: Option<i64>,
) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.uid
         FROM messages m
         JOIN folders f ON f.id = m.folder_id
         JOIN accounts a ON a.id = m.account_id
         LEFT JOIN sync_failures sf
           ON sf.stage = 'content' AND sf.message_id = m.id
         WHERE m.folder_id = ?1 AND m.uid IS NOT NULL AND m.body_state = 'none'
           AND (a.provider = 'gmail' OR COALESCE(f.role, '') <> 'all')
           AND (sf.id IS NULL OR sf.next_retry_at IS NULL OR sf.next_retry_at <= ?3)
           AND (?4 IS NULL OR COALESCE(m.internal_date, m.date) >= ?4)
         ORDER BY m.date DESC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![folder_id, limit, now, cutoff_ms], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{repo::sync_failures, testutil};

    /// Invitations in a folder that was moved into Trash as a whole stay out
    /// of the calendar like those in Trash (#1622), also when it is one of
    /// several the message is in.
    #[test]
    fn invitations_in_folders_inside_trash_and_spam_stay_out_of_the_calendar() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        testutil::seed_folders_inside_trash(&conn);
        let (_, message) = testutil::seed_message(&conn, "ana@example.org", "Lunch", false);
        let kept = |home: Option<i64>, others: &[i64]| {
            conn.execute(
                "DELETE FROM message_folders WHERE message_id = ?1",
                [message],
            )
            .unwrap();
            for folder in others {
                conn.execute(
                    "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, ?2)",
                    [message, *folder],
                )
                .unwrap();
            }
            conn.execute(
                "UPDATE messages SET folder_id = ?1 WHERE id = ?2",
                params![home, message],
            )
            .unwrap();
            kept_from_calendar(&conn, &[message])
                .unwrap()
                .contains(&message)
        };
        let inside = |folder: i64| !(7..=10).contains(&folder);
        for folder in 2..=11 {
            assert_eq!(kept(Some(folder), &[]), inside(folder), "{folder}");
            assert_eq!(kept(Some(1), &[1, folder]), inside(folder), "{folder}");
        }
        // Mail in no folder is in none of them, and may be from a blocked sender.
        assert!(!kept(None, &[]));
        conn.execute(
            "INSERT INTO blocked_senders (address, blocked_at) VALUES ('ana@example.org', 0)",
            [],
        )
        .unwrap();
        assert!(kept(None, &[]));
    }

    /// The topmost Authentication-Results field of a message whose one field
    /// is `field`.
    fn stamp(field: &str) -> Option<crate::mime::AuthenticationStamp> {
        crate::mime::parse_header_block(
            format!("Authentication-Results: {field}\r\nFrom: a@example.com\r\n\r\n").as_bytes(),
        )
        .unwrap()
        .authentication_stamp
    }

    #[test]
    fn a_message_is_answered_by_its_newest_draft_that_is_not_on_its_way() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id,account_id,path,role)
             VALUES (91,1,'My drafts','drafts'), (92,1,'My trash','trash');
             INSERT INTO threads (id,account_id,subject_norm) VALUES (9,1,'plan');
             INSERT INTO messages (id,account_id,thread_id,folder_id,uid,message_id,subject,from_addr,date,is_draft,snippet)
             VALUES (90,1,9,91,90,'plan@mail.test','Plan','a@mail.test',1,0,''),
                    (93,1,9,91,93,'one@mail.test','Re: Plan','me@test.dev',2,1,'By its number'),
                    (94,1,9,91,94,'two@mail.test','Re: Plan','me@test.dev',3,1,'By its header'),
                    (95,1,9,91,95,'three@mail.test','Fwd: Plan','me@test.dev',4,1,'Forwarded'),
                    (96,1,9,92,96,'four@mail.test','Re: Plan','me@test.dev',5,1,'Deleted'),
                    (97,1,9,91,97,'five@mail.test','Re: Plan','me@test.dev',6,1,'On its way');
             INSERT INTO drafts_meta (message_id,mode,in_reply_to_message_id,in_reply_to_header)
             VALUES (93,'reply',90,NULL), (94,'reply_all',NULL,'plan@mail.test'),
                    (95,'forward',90,NULL), (96,'reply',90,NULL), (97,'reply',90,NULL);
             INSERT INTO pending_actions (account_id,message_id,kind,payload,state,created_at)
             VALUES (1,97,'send','{}','pending',1);",
        )
        .unwrap();
        let answer = || draft_answering(&conn, 90).unwrap();
        assert_eq!(answer(), Some((94, "By its header".into())));
        conn.execute("DELETE FROM messages WHERE id = 94", [])
            .unwrap();
        assert_eq!(answer(), Some((93, "By its number".into())));
        // One that couldn't be sent waits for the user again.
        conn.execute("UPDATE pending_actions SET state = 'failed'", [])
            .unwrap();
        assert_eq!(answer(), Some((97, "On its way".into())));
        assert_eq!(draft_answering(&conn, 93).unwrap(), None);
    }

    /// A reply left in Drafts on another device comes with its headers alone.
    #[test]
    fn a_draft_from_the_server_answers_the_message_its_references_end_with() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
             SELECT 2,'two@test.dev',provider,auth_kind,'two',incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json
               FROM accounts WHERE id = 1;
             INSERT INTO folders (id,account_id,path,role)
             VALUES (91,1,'My drafts','drafts'), (92,2,'Drafts','drafts');
             INSERT INTO threads (id,account_id,subject_norm) VALUES (9,1,'plan'), (8,2,'plan');
             INSERT INTO messages (id,account_id,thread_id,folder_id,uid,message_id,subject,from_addr,date,is_draft,snippet)
             VALUES (90,1,9,91,90,'plan@mail.test','Plan','a@mail.test',1,0,''),
                    (91,1,9,91,91,'later@mail.test','Re: Plan','b@mail.test',2,0,''),
                    (93,1,9,91,93,'one@mail.test','Re: Plan','me@test.dev',3,1,'From the phone'),
                    (94,1,9,91,94,'two@mail.test','Re: Plan','me@test.dev',4,1,'To the later one'),
                    (95,2,8,92,95,'three@mail.test','Re: Plan','two@test.dev',5,1,'Of another account'),
                    (96,1,9,91,96,'four@mail.test','Re: Plan','a@mail.test',6,0,'No draft');",
        )
        .unwrap();
        let refer = |id: i64, references: &[&str]| {
            let references: Vec<_> = references
                .iter()
                .map(|id| format!("{id}@mail.test"))
                .collect();
            insert_references(&conn, id, &references).unwrap();
        };
        refer(93, &["root", "plan"]);
        refer(94, &["plan", "later"]);
        refer(95, &["plan"]);
        refer(96, &["plan"]);
        let answer = |id| draft_answering(&conn, id).unwrap().map(|(draft, _)| draft);
        assert_eq!(answer(90), Some(93));
        assert_eq!(answer(91), Some(94));
        // Changed here, it still answers the same message.
        conn.execute(
            "INSERT INTO drafts_meta (message_id,mode) VALUES (93,'draft')",
            [],
        )
        .unwrap();
        assert_eq!(answer(90), Some(93));
        // What was noted here counts before the headers.
        conn.execute(
            "UPDATE drafts_meta SET mode = 'reply', in_reply_to_message_id = 91 WHERE message_id = 93",
            [],
        )
        .unwrap();
        assert_eq!(answer(90), None);
    }

    /// It is asked for every message that opens.
    #[test]
    fn looking_for_a_messages_draft_goes_through_no_mail() {
        let conn = testutil::conn();
        let plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {DRAFT_ANSWERING}"))
            .unwrap()
            .query_map(params![1], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let scans: Vec<_> = plan
            .iter()
            .filter(|step| step.starts_with("SCAN"))
            .collect();
        // The drafts written here, and what was found.
        assert_eq!(scans, ["SCAN d", "SCAN found"], "{plan:?}");
        assert!(
            plan.iter().any(|step| step.contains("idx_refs_lookup")),
            "{plan:?}"
        );
    }

    #[test]
    fn store_bimi_logo_persists_only_verified_and_merges_fields() {
        let conn = testutil::conn();
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"/>";
        let loc = "https://brand.example/logo.svg";

        // Unverified or domain-only senders must not write a BIMI logo.
        store_bimi_logo(
            &conn,
            SenderVerification::None,
            Some("alerts@brand.example"),
            Some(svg),
            Some(loc),
        )
        .unwrap();
        store_bimi_logo(
            &conn,
            SenderVerification::Domain,
            Some("alerts@brand.example"),
            Some(svg),
            Some(loc),
        )
        .unwrap();
        assert_eq!(bimi_logo_for_domain(&conn, "brand.example").unwrap(), None);

        // Verified BIMI stores the inline SVG.
        store_bimi_logo(
            &conn,
            SenderVerification::Bimi,
            Some("Alerts@Brand.Example."),
            Some(svg),
            None,
        )
        .unwrap();
        let logo = bimi_logo_for_domain(&conn, "BRAND.EXAMPLE")
            .unwrap()
            .unwrap();
        assert_eq!(logo.domain, "brand.example");
        assert_eq!(logo.svg.as_deref(), Some(svg));
        assert_eq!(logo.location, None);

        // A later verified Brand message with only BIMI-Location keeps the SVG.
        store_bimi_logo(
            &conn,
            SenderVerification::Brand,
            Some("news@brand.example"),
            None,
            Some(loc),
        )
        .unwrap();
        let merged = bimi_logo_for_domain(&conn, "brand.example")
            .unwrap()
            .unwrap();
        assert_eq!(merged.svg.as_deref(), Some(svg));
        assert_eq!(merged.location.as_deref(), Some(loc));
        assert!(has_bimi_logo_for_email(&conn, Some("x@brand.example")).unwrap());
    }

    #[test]
    fn a_reply_passes_on_its_parents_references_in_their_order() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        // References out of the order of their text, the parent's own ID
        // among them, and an In-Reply-To they lack.
        let raw = b"From: alice@example.com\r\n\
            To: me@test.dev\r\n\
            Subject: Re: Plans\r\n\
            Message-ID: <parent@mail.test>\r\n\
            In-Reply-To: <other@mail.test>\r\n\
            References: <root@mail.test> <parent@mail.test> <alpha@mail.test>\r\n\
            Date: 01 Sep 2026 12:00:00 +0000\r\n\
            \r\n\
            body\r\n";
        let parsed = crate::mime::parse_message(raw).unwrap();
        let parent = crate::sync::ingest::Importer::new(&conn, 1)
            .unwrap()
            .insert(
                &conn,
                &parsed.headers,
                &crate::sync::ingest::Delivery {
                    folder_id: 1,
                    folder_role: Some("inbox"),
                    uid: Some(1),
                    received_ms: None,
                    seen: false,
                    flagged: false,
                    draft: false,
                    has_attachments: false,
                    size: None,
                    receipt_handled: false,
                },
            )
            .unwrap()
            .message_id;
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(
            reply_headers(&conn, parent).unwrap(),
            (
                ids(&[
                    "root@mail.test",
                    "alpha@mail.test",
                    "other@mail.test",
                    "parent@mail.test"
                ]),
                Some("parent@mail.test".into())
            )
        );

        // References kept before their order was have none, and go by their
        // text.
        conn.execute(
            "UPDATE message_refs SET position = NULL WHERE message_id = ?1",
            [parent],
        )
        .unwrap();
        assert_eq!(
            reply_headers(&conn, parent).unwrap().0,
            ids(&[
                "alpha@mail.test",
                "other@mail.test",
                "root@mail.test",
                "parent@mail.test"
            ])
        );
    }

    /// A body that shows the messages its mail carries says so: their
    /// senders aren't the one the user may have allowed remote images from.
    #[test]
    fn a_detail_says_whether_its_body_shows_messages_inside() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO messages (account_id, folder_id, subject, from_addr, date,
                                   is_read, is_draft, is_outgoing)
             VALUES (1, 1, 'Fwd: Offer', 'news@shop.example', 1, 1, 0, 0)",
            [],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        store_body(&conn, id, Some("See below"), None, None, false, None).unwrap();
        assert!(!detail(&conn, id).unwrap().shows_messages_inside);
        store_written_body(
            &conn,
            id,
            &crate::mime::WrittenBody {
                text: Some("See below".into()),
                html: None,
            },
        )
        .unwrap();
        assert!(detail(&conn, id).unwrap().shows_messages_inside);
    }

    #[test]
    fn only_gmail_and_microsoft_vouch_for_the_field_on_top() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let domain = SenderVerification::Domain;
        let none = SenderVerification::None;
        let set = |sql: &str| {
            c.execute(sql, []).unwrap();
        };
        let google = stamp("mx.google.com; dmarc=pass header.from=example.com");
        // A server not known to put its own field on everything it receives
        // may leave the sender's on top.
        assert_eq!(stamping_server(&c, 1).unwrap(), None);
        assert_eq!(vouched(&c, 1, google.as_ref(), domain).unwrap(), none);

        // Gmail, set up by hand.
        set("UPDATE accounts SET incoming_host = 'IMAP.gmail.com' WHERE id = 1");
        assert_eq!(stamping_server(&c, 1).unwrap(), Some(StampingServer::Gmail));
        assert_eq!(vouched(&c, 1, google.as_ref(), domain).unwrap(), domain);
        assert_eq!(vouched(&c, 1, google.as_ref(), none).unwrap(), none);
        // Its field names it, and no other.
        for field in [
            "mx.test.dev; dmarc=pass header.from=example.com",
            "mx.google.com.test.dev; dmarc=pass header.from=example.com",
            "dmarc=pass header.from=example.com",
        ] {
            assert_eq!(
                vouched(&c, 1, stamp(field).as_ref(), domain).unwrap(),
                none,
                "{field}"
            );
        }
        assert_eq!(vouched(&c, 1, None, domain).unwrap(), none);
        set(
            "UPDATE accounts SET mail_protocol = 'pop3', incoming_host = 'pop.gmail.com' WHERE id = 1",
        );
        assert_eq!(stamping_server(&c, 1).unwrap(), Some(StampingServer::Gmail));
        // A JMAP server is never Gmail's, whatever host it was given.
        set("UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1");
        assert_eq!(stamping_server(&c, 1).unwrap(), None);

        // Microsoft's field names it, with a version, or long named nothing.
        set(
            "UPDATE accounts SET mail_protocol = 'imap', incoming_host = 'outlook.office365.com' WHERE id = 1",
        );
        assert_eq!(
            stamping_server(&c, 1).unwrap(),
            Some(StampingServer::Microsoft)
        );
        for field in [
            "mx.microsoft.com 1; dmarc=pass header.from=example.com",
            "MX.Microsoft.com; dmarc=pass header.from=example.com",
            "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=example.com",
        ] {
            assert_eq!(
                vouched(&c, 1, stamp(field).as_ref(), domain).unwrap(),
                domain,
                "{field}"
            );
        }
        assert_eq!(vouched(&c, 1, google.as_ref(), domain).unwrap(), none);

        // Signed in with Google or Microsoft, whatever the host.
        set(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail', incoming_host = 'h' WHERE id = 1",
        );
        assert_eq!(stamping_server(&c, 1).unwrap(), Some(StampingServer::Gmail));
        set("UPDATE accounts SET provider = 'microsoft', mail_protocol = 'imap' WHERE id = 1");
        assert_eq!(
            stamping_server(&c, 1).unwrap(),
            Some(StampingServer::Microsoft)
        );
    }

    #[test]
    fn a_copy_this_app_put_in_the_account_vouches_for_nothing() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        c.execute(
            "UPDATE accounts SET incoming_host = 'imap.gmail.com' WHERE id = 1",
            [],
        )
        .unwrap();
        let domain = SenderVerification::Domain;
        let copied = stamp(
            "mx.google.com; dkim=pass header.i=@bank.example; dmarc=pass header.from=bank.example",
        );
        note_copied_authentication_results(&c, 1, copied.as_ref()).unwrap();
        // Again, as when the same message is imported twice.
        note_copied_authentication_results(&c, 1, copied.as_ref()).unwrap();
        note_copied_authentication_results(&c, 1, None).unwrap();
        // However the server folds it.
        let refolded = stamp(concat!(
            "MX.google.com;\r\n\tdkim=pass header.i=@bank.example;\r\n",
            " dmarc=pass (p=REJECT) header.from=bank.example",
        ));
        assert_eq!(
            refolded.as_ref().map(|stamp| &stamp.as_copied),
            copied.as_ref().map(|stamp| &stamp.as_copied)
        );
        assert_eq!(
            vouched(&c, 1, refolded.as_ref(), domain).unwrap(),
            SenderVerification::None
        );
        // Gmail's field on the rest of the account's mail still counts.
        let delivered = stamp(
            "mx.google.com; dkim=pass header.i=@shop.example; dmarc=pass header.from=shop.example",
        );
        assert_eq!(vouched(&c, 1, delivered.as_ref(), domain).unwrap(), domain);
        // As does the same field on mail Gmail delivered to another account.
        c.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
             incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (2, 'you@test.dev', 'generic', 'password', 'you', 'imap.gmail.com', 993,
                     'smtp.gmail.com', 587, 0, 'imap', '{}')",
            [],
        )
        .unwrap();
        assert_eq!(vouched(&c, 2, copied.as_ref(), domain).unwrap(), domain);
    }

    #[test]
    fn a_copy_leaves_other_mail_with_the_same_field_verified() {
        const DATE: &str = "Date: Mon, 7 Dec 2026 10:00:00 +0000\r\n";
        const LATER: &str = "Date: Tue, 8 Dec 2026 10:00:00 +0000\r\n";
        const ID: &str = "Message-ID: <One@shop.example>\r\n";
        const OTHER_ID: &str = "Message-ID: <two@shop.example>\r\n";
        // Microsoft's field is the same on all of a sender's mail.
        let mail = |headers: &str| {
            let raw = format!(
                "Authentication-Results: spf=pass (sender IP is 192.0.2.1) \
                 smtp.mailfrom=shop.example; dkim=pass (signature was verified) \
                 header.d=shop.example;dmarc=pass action=none header.from=shop.example;\
                 compauth=pass reason=100\r\n{headers}From: news@shop.example\r\n\r\n"
            );
            crate::mime::parse_header_block(raw.as_bytes()).unwrap()
        };
        // Whether the account still trusts `delivered` after `copied` was
        // put in it.
        let trusted = |copied: &str, delivered: &str| {
            let c = testutil::conn();
            testutil::seed_account(&c);
            c.execute("UPDATE accounts SET provider = 'microsoft'", [])
                .unwrap();
            let delivered = mail(delivered);
            let vouched = || {
                let stamp = delivered.authentication_stamp.as_ref();
                vouched(&c, 1, stamp, delivered.sender_verification).unwrap()
            };
            assert_eq!(vouched(), SenderVerification::Domain);
            let copied = mail(copied).authentication_stamp;
            note_copied_authentication_results(&c, 1, copied.as_ref()).unwrap();
            vouched() == SenderVerification::Domain
        };
        let copy = format!("{ID}{DATE}");
        // Another message, then the copy itself, however it is folded.
        assert!(trusted(&copy, &format!("{OTHER_ID}{LATER}")));
        assert!(!trusted(&copy, &copy));
        assert!(!trusted(
            &copy,
            "Message-Id:\r\n <one@shop.example>\r\nDate: Mon, 7 Dec 2026 11:00:00 +0100\r\n"
        ));
        // The server replaced one of the two, dropped it or added another.
        for changed in [
            format!("{OTHER_ID}{DATE}"),
            format!("{ID}{LATER}"),
            DATE.to_owned(),
            ID.to_owned(),
            String::new(),
            format!("{OTHER_ID}{ID}{DATE}"),
            format!("{OTHER_ID}{ID}{LATER}"),
        ] {
            assert!(!trusted(&copy, &changed), "{changed}");
        }
        // A copy that lacks a plain Message-ID or Date may get one of the
        // server's, so its field counts nowhere in the account.
        for odd in [
            DATE.to_owned(),
            ID.to_owned(),
            String::new(),
            format!("{ID}{OTHER_ID}{DATE}"),
            format!("{ID}{DATE}{LATER}"),
            format!("{ID}Date: soon\r\n"),
            format!("Message-ID:\r\n{DATE}"),
            format!("Message-ID: one@shop.example\r\n{DATE}"),
            format!("Message-ID: <one>\r\n{DATE}"),
            format!("Message-ID: <one two@shop.example>\r\n{DATE}"),
            format!("Message-ID: <one@shop.example> (a)\r\n{DATE}"),
            format!("Message-ID: <\"one\"@shop.example>\r\n{DATE}"),
            format!("Message-ID: <{}@shop.example>\r\n{DATE}", "a".repeat(250)),
        ] {
            assert!(!trusted(&odd, &format!("{OTHER_ID}{LATER}")), "{odd}");
        }
    }

    /// The attachment to download ahead of time is the newest mail's that
    /// hasn't downloaded, inside the history, not too large, and not one
    /// that failed (#253).
    #[test]
    fn the_next_attachment_to_download_is_the_newest_mails() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let message = |date: i64, draft: bool| -> i64 {
            conn.execute(
                "INSERT INTO messages (account_id, folder_id, subject, from_addr, date,
                                       is_read, is_draft, is_outgoing)
                 VALUES (1, 1, 'Files', 'a@example.com', ?1, 1, ?2, 0)",
                params![date, draft],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let attachment = |message_id: i64, size: i64, cached: bool, section: Option<&str>| -> i64 {
            conn.execute(
                "INSERT INTO attachments (message_id, filename, size, file_path, imap_section)
                 VALUES (?1, 'a.pdf', ?2, ?3, ?4)",
                params![message_id, size, cached.then_some("/cache/a.pdf"), section],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let old = message(1_000, false);
        let new = message(5_000, false);
        let draft = message(9_000, true);
        let old_file = attachment(old, 10, false, Some("2"));
        let new_file = attachment(new, 10, false, Some("2"));
        attachment(new, 10, true, Some("3"));
        attachment(new, 10_000, false, Some("4"));
        attachment(new, 10, false, None);
        attachment(draft, 10, false, Some("2"));
        let next = |since, skip: &[i64]| {
            next_attachment_to_prefetch(&conn, 1, since, 1_000, skip, &[]).unwrap()
        };

        assert_eq!(next(None, &[]), Some((new_file, 5_000)));
        assert_eq!(next(None, &[new_file]), Some((old_file, 1_000)));
        // Outside the history, an older one waits.
        assert_eq!(next(Some(2_000), &[new_file]), None);
        assert_eq!(next(None, &[new_file, old_file]), None);

        // A JMAP server sends a part as its blob.
        let jmap = message(7_000, false);
        conn.execute(
            "INSERT INTO attachments (message_id, filename, size, jmap_blob_id)
             VALUES (?1, 'b.pdf', 10, 'blob-b')",
            [jmap],
        )
        .unwrap();
        let jmap_file = conn.last_insert_rowid();
        assert_eq!(next(None, &[]), Some((jmap_file, 7_000)));
        // The mail of a folder the account doesn't sync waits too.
        assert_eq!(
            next_attachment_to_prefetch(&conn, 1, None, 1_000, &[], &[1]).unwrap(),
            None
        );
    }

    /// Gmail keeps the label DRAFT on a draft in Trash, which is out of
    /// Drafts all the same.
    #[test]
    fn a_gmail_draft_in_trash_is_not_in_drafts() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role)
             VALUES (10, 1, 'DRAFT', 'drafts'), (11, 1, 'TRASH', 'trash');",
        )
        .unwrap();
        let (_, draft) = testutil::seed_message(&conn, "me@example.com", "Plans", false);
        conn.execute(
            "UPDATE messages SET is_draft = 1, folder_id = 10 WHERE id = ?1",
            [draft],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO message_folders (message_id, folder_id) VALUES (?1, 10)",
            [draft],
        )
        .unwrap();
        assert!(detail(&conn, draft).unwrap().in_drafts);

        conn.execute("UPDATE messages SET folder_id = 11 WHERE id = ?1", [draft])
            .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO message_folders (message_id, folder_id) VALUES (?1, 11)",
            [draft],
        )
        .unwrap();
        let labels: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM message_folders WHERE message_id = ?1",
                [draft],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(labels, 2, "it carries both labels");
        assert!(!detail(&conn, draft).unwrap().in_drafts);
    }

    /// Mail only in folders this device leaves out of its sync waits until
    /// it's opened, and mail in a synced folder too downloads (#253).
    #[test]
    fn jmap_bodies_of_left_out_folders_wait() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, jmap_id) VALUES (10, 1, 'Lists', 'lists')",
            [],
        )
        .unwrap();
        let message = |date: i64, folders: &[i64]| -> i64 {
            conn.execute(
                "INSERT INTO messages (account_id, folder_id, subject, from_addr, date, size,
                                       jmap_id, jmap_blob_id, body_state)
                 VALUES (1, ?2, 'Mail', 'a@example.com', ?1, 100, 'remote-' || ?1,
                         'blob-' || ?1, 'none')",
                params![date, folders[0]],
            )
            .unwrap();
            let id = conn.last_insert_rowid();
            for folder in folders {
                conn.execute(
                    "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, ?2)",
                    params![id, folder],
                )
                .unwrap();
            }
            id
        };
        let inbox = message(1_000, &[1]);
        let lists = message(2_000, &[10]);
        // Listed first in Lists, as JMAP may.
        let both = message(3_000, &[10, 1]);
        let queue = |skip: &[i64]| -> Vec<i64> {
            jmap_body_download_queue(&conn, 1, None, 10, skip)
                .unwrap()
                .into_iter()
                .map(|body| body.message_id)
                .collect()
        };
        assert_eq!(queue(&[]), [both, lists, inbox]);
        assert_eq!(queue(&[10]), [both, inbox]);
        assert_eq!(
            only_in_folders(&conn, 1, &[10]).unwrap(),
            std::collections::HashSet::from([lists])
        );
        assert!(only_in_folders(&conn, 1, &[]).unwrap().is_empty());
        assert_eq!(
            jmap_ids_in_folder(&conn, 10, None, None).unwrap().len(),
            2,
            "Lists holds its own mail and the mail it shares"
        );
        assert_eq!(
            stored_jmap_ids(&conn, 1, &["remote-1000".into(), "elsewhere".into()]).unwrap(),
            std::collections::HashSet::from(["remote-1000".to_owned()])
        );
    }

    /// A JMAP account's bodies download newest first, inside its history,
    /// and one that failed waits for its retry (#253).
    #[test]
    fn jmap_bodies_download_newest_first() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let message = |date: i64, blob: Option<&str>, state: &str| -> i64 {
            conn.execute(
                "INSERT INTO messages (account_id, folder_id, subject, from_addr, date, size,
                                       jmap_id, jmap_blob_id, body_state)
                 VALUES (1, 1, 'Mail', 'a@example.com', ?1, 100, 'remote-' || ?1, ?2, ?3)",
                params![date, blob, state],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let old = message(1_000, Some("blob-old"), "none");
        let new = message(5_000, Some("blob-new"), "none");
        // Opening, already here, or not from a JMAP server.
        message(6_000, Some("blob-open"), "fetching");
        message(7_000, Some("blob-read"), "cached");
        message(8_000, None, "none");
        let queue = |since| -> Vec<i64> {
            jmap_body_download_queue(&conn, 1, since, 10, &[])
                .unwrap()
                .into_iter()
                .map(|body| body.message_id)
                .collect()
        };

        assert_eq!(queue(None), [new, old]);
        assert_eq!(
            jmap_body_download_queue(&conn, 1, None, 1, &[]).unwrap(),
            [JmapQueued {
                message_id: new,
                remote_id: "remote-5000".into(),
                blob_id: "blob-new".into(),
                size: 100,
            }]
        );
        // Outside the history, an older one waits.
        assert_eq!(queue(Some(2_000)), [new]);
        sync_failures::record_content(&conn, new, Some(now_ms() + 60_000), "omitted").unwrap();
        assert_eq!(queue(None), [old]);
    }

    /// A Gmail account's bodies download from its Inbox first, then newest
    /// first, inside its history, once its metadata is in (#253).
    #[test]
    fn gmail_bodies_download_from_the_inbox_first() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
               (2, 1, '[Gmail]/Spam', 'spam'), (3, 1, '[Gmail]/Trash', 'trash'),
               (4, 1, 'Archive', 'archive');",
        )
        .unwrap();
        let message = |folder: Option<i64>, date: i64, size: i64, state: &str| -> i64 {
            conn.execute(
                "INSERT INTO messages (account_id, folder_id, subject, from_addr, date, size,
                                       gm_msgid, body_state)
                 VALUES (1, ?1, 'Mail', 'a@example.com', ?2, ?3, 'g' || ?2, ?4)",
                params![folder, date, size, state],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let inbox_old = message(Some(1), 2_000, 100, "none");
        let archived_old = message(Some(4), 1_000, 100, "none");
        let archived_new = message(Some(4), 5_000, 100, "none");
        let unfiled = message(None, 3_000, 100, "none");
        // Spam, Trash, too large, opening or already here.
        message(Some(2), 9_000, 100, "none");
        message(Some(3), 9_001, 100, "none");
        message(Some(4), 9_002, 10_000, "none");
        message(Some(4), 9_003, 100, "fetching");
        message(Some(4), 9_004, 100, "cached");
        let queue = |since, limit| -> Vec<i64> {
            gmail_body_download_queue(&conn, 1, since, 1_000, limit)
                .unwrap()
                .into_iter()
                .map(|body| body.message_id)
                .collect()
        };

        // Nothing until the metadata backfill is done.
        assert!(queue(None, 10).is_empty());
        conn.execute(
            "INSERT INTO gmail_sync_state (account_id, generation, backfill_done, updated_at)
             VALUES (1, 1, 1, 0)",
            [],
        )
        .unwrap();
        assert_eq!(
            queue(None, 10),
            [inbox_old, archived_new, unfiled, archived_old]
        );
        assert_eq!(queue(None, 2), [inbox_old, archived_new]);
        assert_eq!(
            gmail_body_download_queue(&conn, 1, None, 1_000, 1).unwrap(),
            [GmailQueued {
                message_id: inbox_old,
                gm_msgid: "g2000".into(),
                size: 100,
            }]
        );
        // Outside the history, older ones wait.
        assert_eq!(queue(Some(2_500), 10), [archived_new, unfiled]);
        // One that failed waits for its retry.
        sync_failures::record_content(&conn, inbox_old, Some(now_ms() + 60_000), "omitted")
            .unwrap();
        assert_eq!(queue(None, 10), [archived_new, unfiled, archived_old]);
    }

    #[test]
    fn missing_body_pages_cover_equal_timestamps_without_repeating_ids() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (thread, _) = testutil::seed_message(&conn, "sender@example.com", "Subject", false);
        for uid in 2..=7 {
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject, date)
                 VALUES (?1, 1, 1, ?2, 'page-' || ?2, 'Subject', 1000)",
                params![thread, uid],
            )
            .unwrap();
        }
        let mut cursor = None;
        let mut ids = Vec::new();
        loop {
            let page = missing_bodies_page_since(&conn, 1, 2, None, cursor).unwrap();
            if page.is_empty() {
                break;
            }
            cursor = page.last().map(|(id, _, date)| (*date, *id));
            ids.extend(page.into_iter().map(|(id, _, _)| id));
        }
        assert_eq!(ids.len(), 7);
        assert!(ids.windows(2).all(|pair| pair[0] > pair[1]));
        let plan = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT m.id, m.uid, m.date FROM messages m
                 JOIN folders f ON f.id = m.folder_id
                 JOIN accounts a ON a.id = m.account_id
                 LEFT JOIN sync_failures sf ON sf.stage = 'content' AND sf.message_id = m.id
                 WHERE m.folder_id = 1 AND m.uid IS NOT NULL AND m.body_state = 'none'
                   AND (a.provider = 'gmail' OR COALESCE(f.role, '') <> 'all')
                   AND (sf.id IS NULL OR sf.next_retry_at IS NULL OR sf.next_retry_at <= 0)
                   AND (m.date, m.id) < (1000, 9999)
                 ORDER BY m.date DESC, m.id DESC LIMIT 2",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("idx_messages_pending_body_page")
                    && step.contains("date<?")),
            "unexpected body-page plan: {plan:?}"
        );
    }

    #[test]
    fn missing_body_page_defers_recorded_failure_without_a_memory_skip_set() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, failed_id) = testutil::seed_message(&conn, "sender@example.com", "Subject", false);
        let first = missing_bodies_page_since(&conn, 1, 2, None, None).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, failed_id);

        sync_failures::record_content(&conn, failed_id, Some(now_ms() + 60_000), "omitted")
            .unwrap();
        assert!(
            missing_bodies_page_since(&conn, 1, 2, None, None)
                .unwrap()
                .is_empty()
        );
        sync_failures::clear_content(&conn, failed_id).unwrap();
        assert_eq!(
            missing_bodies_page_since(&conn, 1, 2, None, None).unwrap()[0].0,
            failed_id
        );
    }

    #[test]
    fn preview_selects_only_the_newest_message_without_fetching_history() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (thread, old) = testutil::seed_message(&conn, "sender@example.com", "Subject", false);
        conn.execute("UPDATE messages SET date = 1 WHERE id = ?1", [old])
            .unwrap();
        for uid in 100..200 {
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject, from_addr, date)
                 VALUES (?1, 1, 1, ?2, 'preview-' || ?2, 'Subject', 'sender@example.com', 2)",
                params![thread, uid],
            ).unwrap();
        }
        let newest = conn.last_insert_rowid();
        assert_eq!(latest_in_thread(&conn, thread).unwrap(), Some(newest));
        assert_eq!(latest_in_thread(&conn, -1).unwrap(), None);
        assert!(begin_body_fetch(&conn, newest).unwrap());
        let claimed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE body_state = 'fetching'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(claimed, 1);
    }

    fn received(subject: &str, snippet: &str, is_outgoing: bool) -> NewMessage {
        NewMessage {
            account_id: 1,
            folder_id: 1,
            uid: None,
            message_id: None,
            gm_msgid: None,
            gm_thrid: None,
            subject: subject.into(),
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
            date: 1000,
            internal_date: None,
            is_read: false,
            is_starred: false,
            is_draft: false,
            is_outgoing,
            is_automated: true,
            has_attachments: false,
            size: None,
            snippet: snippet.into(),
            references: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            list_id: None,
            list_post: None,
            sender_addr: None,
            sender_verification: SenderVerification::Domain,
            receipt_to: Vec::new(),
            receipt_confirm: false,
            receipt_handled: false,
            importance: Importance::Normal,
        }
    }

    #[test]
    fn verification_codes_follow_the_text_a_message_shows() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm) VALUES (10, 1, 'code')",
            [],
        )
        .unwrap();
        let code = |id: i64| -> Option<String> {
            conn.query_row(
                "SELECT verification_code FROM messages WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
        };

        // A preview that shows the code is enough until the body arrives.
        let previewed = insert(
            &conn,
            &received("Your Acme code", "Your verification code is 482913", false),
            10,
        )
        .unwrap();
        assert_eq!(code(previewed).as_deref(), Some("482913"));
        // A sender the receiving server didn't confirm offers none, in its
        // preview or its body: anyone can send a code into a thread.
        let mut unconfirmed = received(
            "Re: Your Acme code",
            "Your verification code is 111111",
            false,
        );
        unconfirmed.sender_verification = SenderVerification::None;
        let unconfirmed = insert(&conn, &unconfirmed, 10).unwrap();
        assert_eq!(code(unconfirmed), None);
        store_body(
            &conn,
            unconfirmed,
            Some("Your verification code is 111111"),
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(code(unconfirmed), None);
        // Sent mail never offers a code, even one it quotes.
        let sent = insert(
            &conn,
            &received(
                "Re: Your Acme code",
                "Your verification code is 482913",
                true,
            ),
            10,
        )
        .unwrap();
        assert_eq!(code(sent), None);
        store_body(
            &conn,
            sent,
            Some("Your verification code is 482913"),
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(code(sent), None);

        // The full text replaces what the preview showed.
        let cut_off = insert(
            &conn,
            &received(
                "Please verify your device",
                "To complete the sign in, enter the",
                false,
            ),
            10,
        )
        .unwrap();
        assert_eq!(code(cut_off), None);
        store_body(
            &conn,
            cut_off,
            None,
            Some(
                "<p>To complete the sign in, enter the verification code.</p>\
                 <p>Verification code: 551203</p>",
            ),
            None,
            false,
            Some("To complete the sign in, enter the verification code."),
        )
        .unwrap();
        assert_eq!(code(cut_off).as_deref(), Some("551203"));
        store_body(
            &conn,
            previewed,
            Some("Thanks for joining Acme."),
            None,
            None,
            false,
            Some("Thanks for joining Acme."),
        )
        .unwrap();
        assert_eq!(code(previewed), None);
    }

    #[test]
    fn code_bodies_are_read_early_only_for_recent_received_mail_without_one() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let now = now_ms();
        let since = now - 24 * 60 * 60 * 1000;
        let seed = |date: i64, update: &str| {
            let (thread, message) =
                testutil::seed_message(&conn, "noreply@acme.test", "Verify your device", true);
            conn.execute(
                "UPDATE messages SET date = ?2 WHERE id = ?1",
                params![message, date],
            )
            .unwrap();
            if !update.is_empty() {
                conn.execute(
                    &format!("UPDATE messages SET {update} WHERE id = ?1"),
                    [message],
                )
                .unwrap();
            }
            (thread, message)
        };
        let (fresh, fresh_message) = seed(now, "");
        let (old, _) = seed(since - 1, "");
        let (sent, _) = seed(now, "is_outgoing = 1");
        let (coded, _) = seed(now, "verification_code = '482913'");
        let (read, _) = seed(now, "body_state = 'cached'");
        // The newest message of a conversation decides, here the answer sent
        // to a message that would otherwise be read.
        let (answered, _) = seed(now - 1, "");
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
                                   date, is_outgoing)
             VALUES (?1, 1, 1, 9000, 'answer', 'Re: Verify your device', ?2, 1)",
            params![answered, now],
        )
        .unwrap();
        let threads = [fresh, old, sent, coded, read, answered];
        let wanted = pending_code_bodies(&conn, &threads, since).unwrap();
        assert_eq!(
            wanted
                .iter()
                .map(|(message, account, ..)| (*message, *account))
                .collect::<Vec<_>>(),
            [(fresh_message, 1)]
        );

        // A body that failed to download waits for its retry.
        sync_failures::record_content(&conn, fresh_message, Some(now + 60_000), "omitted").unwrap();
        assert!(
            pending_code_bodies(&conn, &threads, since)
                .unwrap()
                .is_empty()
        );
    }

    /// `count` conversations of one received message each, with ids from
    /// `first` on and dates a millisecond apart from `date` on. A message
    /// has its conversation's id.
    fn seed_conversations(conn: &Connection, first: i64, count: i64, date: i64) {
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?2 - 1)
             INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             SELECT ?1 + i, 1, 'verify your device', 1, ?3 + i FROM n",
            params![first, count, date],
        )
        .unwrap();
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?2 - 1)
             INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                                   subject, from_addr, date)
             SELECT ?1 + i, ?1 + i, 1, 1, ?1 + i, 'mid-' || (?1 + i), 'Verify your device',
                    'noreply@acme.test', ?3 + i FROM n",
            params![first, count, date],
        )
        .unwrap();
    }

    /// The lookup runs on every mail change. With statistics from before a
    /// batch of new mail, an earlier form of it read every conversation once
    /// for each recent message, which kept the reader busy for seconds.
    #[test]
    fn code_bodies_are_found_in_steps_that_follow_the_mail_asked_about() {
        use rusqlite::StatementStatus;
        const NEW_MAIL: i64 = 3_000;
        let now = now_ms();
        let since = now - 24 * 60 * 60 * 1000;
        for (statistics, before, after) in [
            ("no statistics", false, false),
            ("statistics from before the new mail", true, false),
            ("current statistics", false, true),
        ] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            seed_conversations(&conn, 1, 200, since - 30 * 24 * 60 * 60 * 1000);
            if before {
                conn.execute_batch("ANALYZE").unwrap();
            }
            seed_conversations(&conn, 10_001, NEW_MAIL, now - 60_000);
            if after {
                conn.execute_batch("ANALYZE").unwrap();
            }
            for asked in [1, 200, 500] {
                // The newest conversations, newest first.
                let newest = (0..asked)
                    .map(|back| 10_000 + NEW_MAIL - back)
                    .collect::<Vec<_>>();
                let found = pending_code_bodies(&conn, &newest, since).unwrap();
                assert_eq!(
                    found
                        .iter()
                        .map(|(message, ..)| *message)
                        .collect::<Vec<_>>(),
                    newest,
                    "{statistics}"
                );
                // The statement the lookup ran counts the steps it took.
                // Reading a row takes about twenty of them.
                let lookup = conn.prepare_cached(PENDING_CODE_BODIES_SQL).unwrap();
                assert_eq!(lookup.reset_status(StatementStatus::Run), 1);
                let steps = i64::from(lookup.reset_status(StatementStatus::VmStep));
                assert!(
                    steps <= 100 * (asked + NEW_MAIL),
                    "{steps} steps for {asked} conversations with {statistics}"
                );
            }
        }
    }

    #[test]
    fn body_fetch_claim_deduplicates_and_can_be_released() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, message_id) = testutil::seed_message(&conn, "sender@test.dev", "Subject", false);

        assert!(begin_body_fetch(&conn, message_id).unwrap());
        assert!(!begin_body_fetch(&conn, message_id).unwrap());
        cancel_body_fetch(&conn, message_id).unwrap();
        assert!(begin_body_fetch(&conn, message_id).unwrap());
    }

    /// A release that comes after the body was stored leaves it stored.
    #[test]
    fn releasing_a_claim_keeps_a_stored_body() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, message_id) = testutil::seed_message(&conn, "sender@test.dev", "Subject", false);
        let state = |conn: &Connection| -> String {
            conn.query_row(
                "SELECT body_state FROM messages WHERE id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .unwrap()
        };

        assert!(begin_body_fetch(&conn, message_id).unwrap());
        set_body_state(&conn, message_id, "cached").unwrap();
        cancel_body_fetch(&conn, message_id).unwrap();
        assert_eq!(state(&conn), "cached");
        release_account_body_fetches(&conn, 1).unwrap();
        assert_eq!(state(&conn), "cached");
    }

    #[test]
    fn releasing_an_account_frees_only_its_claims() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, first) = testutil::seed_message(&conn, "a@test.dev", "One", false);
        let (_, second) = testutil::seed_message(&conn, "b@test.dev", "Two", false);
        let (_, third) = testutil::seed_message(&conn, "c@test.dev", "Three", false);
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
             incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             SELECT 2, 'other@test.dev', provider, auth_kind, username, incoming_host,
                    incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json
               FROM accounts WHERE id = 1",
            [],
        )
        .unwrap();
        conn.execute("UPDATE messages SET account_id = 2 WHERE id = ?1", [third])
            .unwrap();
        for id in [first, second, third] {
            assert!(begin_body_fetch(&conn, id).unwrap());
        }
        set_body_state(&conn, second, "cached").unwrap();

        release_account_body_fetches(&conn, 1).unwrap();
        let states = conn
            .prepare("SELECT body_state FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(states, ["none", "cached", "fetching"]);
    }

    /// The batched list_for_thread must return exactly what per-message
    /// detail() calls would, in date order, across the body/attachment
    /// combinations: cached body + attachments, cached body only, no body.
    #[test]
    fn list_for_thread_matches_per_message_detail() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (thread_id, first_id) = testutil::seed_message(&c, "a@test.dev", "Subject", false);
        let mut ids = vec![first_id];
        for i in 2..=3 {
            c.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id,
                 subject, from_addr, date, is_read, is_draft, is_outgoing)
                 VALUES (?1, 1, 1, ?2, 'mid-x-' || ?2, 'Subject', 'a@test.dev', ?3, 0, 0, 0)",
                params![thread_id, 100 + i, 1000 + i],
            )
            .unwrap();
            ids.push(c.last_insert_rowid());
        }
        store_body(
            &c,
            ids[0],
            Some("plain"),
            Some("<p>html</p>"),
            None,
            true,
            None,
        )
        .unwrap();
        store_body(&c, ids[1], Some("only text"), None, None, false, None).unwrap();
        // ids[2] stays body_state = 'none'.
        c.execute(
            "INSERT INTO attachments (message_id, filename, mime_type, size, is_inline, imap_section)
             VALUES (?1, 'a.png', 'image/png', 10, 1, '2'), (?1, 'b.pdf', 'application/pdf', 20, 0, '3')",
            params![ids[0]],
        )
        .unwrap();

        let batched = list_for_thread(&c, thread_id).unwrap();
        assert_eq!(batched.len(), 3);
        let looped: Vec<MessageDetail> =
            batched.iter().map(|m| detail(&c, m.id).unwrap()).collect();
        for (b, l) in batched.iter().zip(&looped) {
            assert_eq!(b.id, l.id);
            assert_eq!(b.text_body, l.text_body);
            assert_eq!(b.html_body, l.html_body);
            assert_eq!(b.body_state, l.body_state);
            assert_eq!(b.attachments.len(), l.attachments.len());
            for (ba, la) in b.attachments.iter().zip(&l.attachments) {
                assert_eq!(ba.id, la.id);
                assert_eq!(ba.filename, la.filename);
                assert_eq!(ba.is_inline, la.is_inline);
            }
        }
        // Date order preserved.
        let dates: Vec<i64> = batched.iter().map(|m| m.date).collect();
        let mut sorted = dates.clone();
        sorted.sort_unstable();
        assert_eq!(dates, sorted);
    }

    #[test]
    fn thread_outline_keeps_headers_but_omits_body_and_attachments() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (thread_id, message_id) =
            testutil::seed_message(&c, "sender@test.dev", "Subject", false);
        store_body(
            &c,
            message_id,
            Some("plain body"),
            Some("<p>rich body</p>"),
            None,
            true,
            None,
        )
        .unwrap();
        c.execute(
            "INSERT INTO attachments (message_id, filename, mime_type, size, is_inline)
             VALUES (?1, 'report.pdf', 'application/pdf', 42, 0)",
            [message_id],
        )
        .unwrap();

        let outline = list_outline_for_thread(&c, thread_id).unwrap();

        assert_eq!(outline.len(), 1);
        assert_eq!(outline[0].id, message_id);
        assert_eq!(outline[0].subject, "Subject");
        assert_eq!(outline[0].body_state, "cached");
        assert!(outline[0].text_body.is_none());
        assert!(outline[0].html_body.is_none());
        assert!(outline[0].attachments.is_empty());
    }

    /// A thread whose rows predate the List-Unsubscribe header fetch offers no
    /// stored header, but its cached raws are candidates for recovery; once one
    /// is backfilled it becomes the thread's unsubscribe target.
    #[test]
    fn unsubscribe_target_falls_back_to_raw_candidates() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (thread_id, msg_id) = testutil::seed_message(&c, "news@test.dev", "Weekly", false);
        assert_eq!(thread_unsubscribe_message(&c, thread_id).unwrap(), None);
        // No raw on disk yet: nothing to re-read.
        assert!(
            thread_unsubscribe_candidates(&c, thread_id)
                .unwrap()
                .is_empty()
        );

        store_body(
            &c,
            msg_id,
            Some("hi"),
            None,
            Some("/cache/x.eml"),
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            thread_unsubscribe_candidates(&c, thread_id).unwrap(),
            vec![(msg_id, "/cache/x.eml".to_string())]
        );

        fill_list_headers(
            &c,
            msg_id,
            Some("<https://x.dev/u>"),
            Some("List-Unsubscribe=One-Click"),
            Some("news.x.dev"),
            Some("news@x.dev"),
        )
        .unwrap();
        assert_eq!(
            thread_unsubscribe_message(&c, thread_id).unwrap(),
            Some(msg_id)
        );
        // Backfilled rows drop out of the candidate list.
        assert!(
            thread_unsubscribe_candidates(&c, thread_id)
                .unwrap()
                .is_empty()
        );
        let d = detail(&c, msg_id).unwrap();
        assert_eq!(d.list_unsubscribe.as_deref(), Some("<https://x.dev/u>"));
        assert_eq!(
            d.list_unsubscribe_post.as_deref(),
            Some("List-Unsubscribe=One-Click")
        );
        // A message without the fields keeps what is stored.
        fill_list_headers(&c, msg_id, None, None, None, None).unwrap();
        let d = detail(&c, msg_id).unwrap();
        assert_eq!(d.list_unsubscribe.as_deref(), Some("<https://x.dev/u>"));
        assert_eq!(d.list_post.as_deref(), Some("news@x.dev"));
        let list_id: Option<String> = c
            .query_row(
                "SELECT list_id FROM messages WHERE id = ?1",
                [msg_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(list_id.as_deref(), Some("news.x.dev"));
    }

    #[test]
    fn a_lists_inbox_mail_is_found_by_list_id_or_by_sender() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Archive', 'archive');
             INSERT INTO folders (id, account_id, path, role) VALUES (3, 1, '[Gmail]/All Mail', 'all');",
        )
        .unwrap();
        let message = |from: &str, list_id: Option<&str>, unsubscribe: bool, date: i64| {
            let (_, id) = testutil::seed_message(&conn, from, "News", true);
            conn.execute(
                "UPDATE messages SET list_id = ?2, date = ?3,
                     list_unsubscribe = CASE WHEN ?4 THEN '<https://x.example/u>' END
                 WHERE id = ?1",
                params![id, list_id, date, unsubscribe],
            )
            .unwrap();
            id
        };
        let newest = message("news@x.example", Some("news.x.example"), true, 3000);
        // Another sender on the same list, as in a discussion list.
        let member = message("member@y.example", Some("news.x.example"), false, 2000);
        // Stored before List-Id was kept: matched by its sender.
        let legacy = message("NEWS@x.example", None, true, 1000);
        let archived = message("news@x.example", Some("news.x.example"), true, 2500);
        conn.execute(
            "UPDATE messages SET folder_id = 2 WHERE id = ?1",
            [archived],
        )
        .unwrap();
        // In the inbox through a label, as Gmail and JMAP file it.
        let labelled = message("news@x.example", Some("news.x.example"), true, 1500);
        conn.execute(
            "UPDATE messages SET folder_id = 3 WHERE id = ?1",
            [labelled],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 1)",
            [labelled],
        )
        .unwrap();
        let other_list = message("news@x.example", Some("deals.x.example"), true, 2200);
        let personal = message("news@x.example", None, false, 2100);
        let draft = message("news@x.example", Some("news.x.example"), true, 2600);
        conn.execute("UPDATE messages SET is_draft = 1 WHERE id = ?1", [draft])
            .unwrap();

        assert_eq!(
            list_inbox_messages(&conn, newest).unwrap(),
            vec![newest, member, labelled, legacy]
        );
        // Mail sent without List-Id stands for its sender's list mail.
        assert_eq!(list_inbox_messages(&conn, legacy).unwrap(), vec![legacy]);
        // Which list older mail came from is unknown, so it goes with each
        // list of its sender.
        assert_eq!(
            list_inbox_messages(&conn, other_list).unwrap(),
            vec![other_list, legacy]
        );
        assert!(list_inbox_messages(&conn, personal).unwrap().is_empty());

        // Mail that can't leave the inbox, or has nowhere to go, isn't there
        // to be cleared from it.
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap';
             INSERT INTO folders (id, account_id, path, role) VALUES (4, 1, 'Trash', 'trash');
             UPDATE folders SET jmap_id = 'folder-' || id;",
        )
        .unwrap();
        for (limit, allowed) in [
            ("can_remove_mail = 0 WHERE id = 1", false),
            ("can_remove_mail = 1 WHERE id = 1", true),
            ("can_add_mail = 0 WHERE id = 4", false),
        ] {
            conn.execute_batch(&format!("UPDATE folders SET {limit}"))
                .unwrap();
            let found = list_inbox_messages(&conn, legacy).unwrap();
            assert_eq!(!found.is_empty(), allowed, "{limit}");
        }
    }

    #[test]
    fn content_progress_counts_only_remotely_fetchable_messages() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, cached_id) = testutil::seed_message(&c, "one@test.dev", "Cached", false);
        let (_, missing_id) = testutil::seed_message(&c, "two@test.dev", "Missing", false);
        c.execute(
            "UPDATE messages SET body_state = 'cached' WHERE id = ?1",
            params![cached_id],
        )
        .unwrap();
        // Neither local drafts nor rows detached from a remote UID are
        // actionable by the body/content pool.
        c.execute(
            "INSERT INTO messages (account_id, subject, date, is_draft, folder_id, uid)
             VALUES (1, 'Local', 1, 1, NULL, NULL),
                    (1, 'No UID', 2, 0, 1, NULL)",
            [],
        )
        .unwrap();
        // Generic IMAP accounts intentionally skip a special-use All folder;
        // rows left there by an older build must not hold progress open.
        c.execute_batch(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 1, 'All', 'all');
             INSERT INTO messages (account_id, subject, date, folder_id, uid)
             VALUES (1, 'Skipped duplicate', 3, 2, 9)",
        )
        .unwrap();
        sync_failures::record_content_at(&c, missing_id, None, "decode", 10).unwrap();

        assert_eq!(
            content_progress(&c, 1).unwrap(),
            ContentProgress {
                done: 1,
                total: 2,
                failed: 1,
            }
        );
        assert!(text_waits_since(&c, 1, None).unwrap());

        c.execute(
            "UPDATE messages SET date = CASE id WHEN ?1 THEN 100 ELSE 200 END
             WHERE id IN (?1, ?2)",
            params![cached_id, missing_id],
        )
        .unwrap();
        assert_eq!(
            content_progress_since(&c, 1, Some(150)).unwrap(),
            ContentProgress {
                done: 0,
                total: 1,
                failed: 1,
            }
        );
        // The downloads are woken for mail the count takes as unfinished,
        // and for no other: not for mail from before the account's history,
        // not for another account's, and not for what is being fetched.
        assert!(text_waits_since(&c, 1, Some(150)).unwrap());
        assert!(!text_waits_since(&c, 1, Some(250)).unwrap());
        assert!(!text_waits_since(&c, 2, None).unwrap());
        c.execute(
            "UPDATE messages SET body_state = 'fetching' WHERE id = ?1",
            params![missing_id],
        )
        .unwrap();
        assert!(!text_waits_since(&c, 1, None).unwrap());
        c.execute(
            "UPDATE messages SET body_state = 'none' WHERE id = ?1",
            params![missing_id],
        )
        .unwrap();
        // Gmail's mail counts as finished however it is kept.
        c.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail';
             UPDATE messages SET gm_msgid = 'g' || id WHERE uid IS NOT NULL",
        )
        .unwrap();
        let progress = content_progress(&c, 1).unwrap();
        assert_eq!((progress.done, progress.total), (3, 3));
        assert!(!text_waits_since(&c, 1, None).unwrap());
    }

    #[test]
    fn jmap_adoption_never_relies_on_message_id_alone() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (thread_id, message_id) = testutil::seed_message(&c, "one@test.dev", "Subject", false);
        let rfc_message_id = format!("mid-{thread_id}");
        c.execute(
            "UPDATE messages SET size=1234,internal_date=1000 WHERE id=?1",
            params![message_id],
        )
        .unwrap();
        assert_eq!(
            jmap_adoption_candidate(&c, 1, &rfc_message_id, "Subject", 1000, 1234)
                .unwrap()
                .map(|row| row.id),
            Some(message_id)
        );
        assert!(
            jmap_adoption_candidate(&c, 1, &rfc_message_id, "Other", 1000, 1234)
                .unwrap()
                .is_none()
        );
        c.execute(
            "INSERT INTO messages(account_id,folder_id,message_id,subject,date,internal_date,size)
             VALUES(1,1,?1,'Subject',1000,1000,1234)",
            params![rfc_message_id],
        )
        .unwrap();
        assert!(
            jmap_adoption_candidate(&c, 1, &format!("mid-{thread_id}"), "Subject", 1000, 1234)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn jmap_attachment_listing_queue_reads_its_partial_index() {
        let c = testutil::conn();
        let plan = c
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {JMAP_ATTACHMENT_LISTING_QUEUE}"
            ))
            .unwrap()
            .query_map(params![1, 10, "[]"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("idx_messages_jmap_attachments_pending"),
            "{plan}"
        );
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }

    #[test]
    fn sent_adoption_does_not_guess_from_subject_and_time() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        testutil::seed_message(&c, "me@test.dev", "Status", false);
        c.execute("UPDATE messages SET is_outgoing=1, uid=NULL, message_id='local-a', raw_path='sent.eml', date=1000000", []).unwrap();
        assert!(
            outgoing_sent_adoption_candidate(&c, 1, 1, "webmail-b")
                .unwrap()
                .is_none()
        );
        assert!(
            outgoing_sent_adoption_candidate(&c, 1, 1, "")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn sent_adoption_requires_unique_local_submission_in_this_account_and_folder() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, id) = testutil::seed_message(&c, "me@test.dev", "Subject", false);
        c.execute("UPDATE messages SET is_outgoing=1, uid=NULL, message_id='submission-a', raw_path='sent.eml'", []).unwrap();
        assert_eq!(
            outgoing_sent_adoption_candidate(&c, 1, 1, "submission-a")
                .unwrap()
                .map(|r| r.id),
            Some(id)
        );
        for (account, folder) in [(2, 1), (1, 2)] {
            assert!(
                outgoing_sent_adoption_candidate(&c, account, folder, "submission-a")
                    .unwrap()
                    .is_none()
            );
        }
        for update in ["uid=42", "is_outgoing=0", "raw_path=NULL"] {
            c.execute(&format!("UPDATE messages SET {update}"), [])
                .unwrap();
            assert!(
                outgoing_sent_adoption_candidate(&c, 1, 1, "submission-a")
                    .unwrap()
                    .is_none()
            );
            c.execute(
                "UPDATE messages SET uid=NULL, is_outgoing=1, raw_path='sent.eml'",
                [],
            )
            .unwrap();
        }
        let (_, second) = testutil::seed_message(&c, "me@test.dev", "Subject", false);
        c.execute("UPDATE messages SET uid=NULL, is_outgoing=1, raw_path='other.eml', message_id='submission-a' WHERE id=?1", [second]).unwrap();
        assert!(
            outgoing_sent_adoption_candidate(&c, 1, 1, "submission-a")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn missing_bodies_obeys_content_retry_deadlines_and_all_folder_policy() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, no_failure) = testutil::seed_message(&c, "one@test.dev", "No failure", false);
        let (_, future) = testutil::seed_message(&c, "two@test.dev", "Future retry", false);
        let (_, due) = testutil::seed_message(&c, "three@test.dev", "Due retry", false);
        let (_, no_deadline) =
            testutil::seed_message(&c, "four@test.dev", "Retry without deadline", false);
        const NOW: i64 = 1_000;
        sync_failures::record_content_at(&c, future, Some(NOW + 1), "fetch", 10).unwrap();
        sync_failures::record_content_at(&c, due, Some(NOW), "fetch", 10).unwrap();
        sync_failures::record_content_at(&c, no_deadline, None, "decode", 10).unwrap();

        let eligible = missing_bodies_at(&c, 1, 20, NOW, None).unwrap();
        let eligible: std::collections::HashSet<i64> =
            eligible.into_iter().map(|(id, _)| id).collect();
        assert_eq!(
            eligible,
            std::collections::HashSet::from([no_failure, due, no_deadline])
        );
        assert!(!eligible.contains(&future));

        c.execute(
            "UPDATE messages SET date = CASE id WHEN ?1 THEN 100 ELSE 200 END
             WHERE id IN (?1, ?2)",
            params![no_failure, due],
        )
        .unwrap();
        let bounded = missing_bodies_at(&c, 1, 20, NOW, Some(150)).unwrap();
        assert!(!bounded.iter().any(|(id, _)| *id == no_failure));
        assert!(bounded.iter().any(|(id, _)| *id == due));

        // Generic IMAP accounts must not download duplicate content from the
        // special-use All folder. Gmail keeps All Mail as its canonical copy.
        c.execute(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 1, 'All', 'all')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO messages (account_id, folder_id, uid, subject, date)
             VALUES (1, 2, 99, 'All copy', 2)",
            [],
        )
        .unwrap();
        assert!(missing_bodies_at(&c, 2, 20, NOW, None).unwrap().is_empty());
        c.execute(
            "UPDATE accounts SET provider = 'gmail', auth_kind = 'oauth2',
                    mail_protocol = 'gmail'
             WHERE id = 1",
            [],
        )
        .unwrap();
        assert_eq!(missing_bodies_at(&c, 2, 20, NOW, None).unwrap().len(), 1);
    }

    #[test]
    fn mime_plan_and_imap_section_roundtrip_without_replacing_legacy_ids() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, message_id) = testutil::seed_message(&c, "a@test.dev", "MIME", false);
        let plan = MimePlan {
            version: crate::mime::MIME_PLAN_VERSION,
            text_sections: vec![crate::mime::PlannedTextSection {
                section: "1".into(),
                kind: crate::mime::TextSectionKind::Plain,
                mime_type: "text/plain".into(),
                charset: Some("utf-8".into()),
                transfer_encoding: "quoted-printable".into(),
                size: 42,
                message: None,
                whole_body: false,
            }],
            attachments: Vec::new(),
            messages: Vec::new(),
        };
        set_mime_plan(&c, message_id, Some(&plan)).unwrap();
        assert_eq!(mime_plan(&c, message_id).unwrap(), Some(plan.clone()));

        c.execute(
            "INSERT INTO attachments (message_id, part_id, filename, mime_type, file_path)
             VALUES (?1, 'legacy-2', 'a.pdf', 'application/pdf', '/cache/a.pdf')",
            params![message_id],
        )
        .unwrap();
        let attachment_id = c.last_insert_rowid();
        let planned = PlannedAttachment {
            section: "2".into(),
            filename: Some("a.pdf".into()),
            mime_type: "application/pdf".into(),
            size: 900,
            content_id: None,
            is_inline: false,
            transfer_encoding: "base64".into(),
            message: None,
            whole_body: false,
        };
        assert_eq!(
            upsert_planned_attachments(&c, message_id, std::slice::from_ref(&planned)).unwrap(),
            vec![attachment_id]
        );
        assert_eq!(
            upsert_planned_attachments(&c, message_id, &[planned]).unwrap(),
            vec![attachment_id]
        );
        assert_eq!(
            attachment_by_imap_section(&c, message_id, "2").unwrap(),
            Some(attachment_id)
        );
        replace_attachments(
            &c,
            message_id,
            &[NewAttachment {
                message_id,
                part_id: Some("0"),
                filename: Some("a.pdf"),
                mime_type: Some("application/pdf"),
                size: Some(900),
                content_id: None,
                is_inline: false,
                inside_message: false,
            }],
        )
        .unwrap();
        let legacy: (String, String, i64) = c
            .query_row(
                "SELECT part_id, file_path, size FROM attachments WHERE id = ?1",
                params![attachment_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(legacy, ("0".into(), "/cache/a.pdf".into(), 900));
        assert_eq!(
            attachment_by_imap_section(&c, message_id, "2").unwrap(),
            Some(attachment_id)
        );
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM attachments WHERE message_id = ?1",
                params![message_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1
        );
    }

    /// The files of a message that is one of the files go where it goes,
    /// as each way of listing files says (#257).
    #[test]
    fn issue_257_files_inside_a_message_are_marked_as_each_listing_says() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, message_id) = testutil::seed_message(&c, "a@test.dev", "Fwd", false);
        let file = |part_id, filename, mime_type, inside_message| NewAttachment {
            message_id,
            part_id: Some(part_id),
            filename: Some(filename),
            mime_type: Some(mime_type),
            size: Some(90),
            content_id: None,
            is_inline: false,
            inside_message,
        };
        replace_attachments(
            &c,
            message_id,
            &[
                file("0", "Original.eml", "message/rfc822", false),
                file("0.0", "plan.pdf", "application/pdf", true),
            ],
        )
        .unwrap();
        let planned = |section: &str, message| PlannedAttachment {
            section: section.into(),
            filename: Some(format!("{section}.pdf")),
            mime_type: "application/pdf".into(),
            size: 9,
            content_id: None,
            is_inline: false,
            transfer_encoding: "base64".into(),
            message,
            whole_body: false,
        };
        upsert_planned_attachments(
            &c,
            message_id,
            &[planned("3", None), planned("2.2", Some(0))],
        )
        .unwrap();
        let listed: Vec<_> = detail(&c, message_id)
            .unwrap()
            .attachments
            .into_iter()
            .map(|file| (file.filename.unwrap(), file.inside_message))
            .collect();
        assert_eq!(
            listed,
            [
                ("Original.eml".to_owned(), false),
                ("plan.pdf".to_owned(), true),
                ("3.pdf".to_owned(), false),
                ("2.2.pdf".to_owned(), true),
            ]
        );
    }

    /// What was written is kept beside a body that shows the messages it
    /// carries, and goes when the body is stored anew or let go (#257).
    #[test]
    fn issue_257_a_written_body_goes_with_the_body_it_was_kept_beside() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, id) = testutil::seed_message(&c, "a@test.dev", "Fwd", false);
        let written = crate::mime::WrittenBody {
            text: Some("Own.".into()),
            html: None,
        };
        store_body(&c, id, Some("Own.\n\nForwarded."), None, None, true, None).unwrap();
        store_written_body(&c, id, &written).unwrap();
        assert_eq!(written_body(&c, id).unwrap(), Some(written.clone()));
        // A body stored anew is as it was written, unless it says otherwise.
        store_body(&c, id, Some("Other."), None, None, false, None).unwrap();
        assert_eq!(written_body(&c, id).unwrap(), None);
        // A body let go takes what was written with it.
        store_written_body(&c, id, &written).unwrap();
        c.execute("DELETE FROM message_bodies WHERE message_id = ?1", [id])
            .unwrap();
        assert_eq!(written_body(&c, id).unwrap(), None);
    }

    /// A code in a message the mail carries was sent to someone else, so
    /// only what the sender wrote offers one (#257).
    #[test]
    fn issue_257_a_code_in_a_carried_message_is_not_offered() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm) VALUES (10, 1, 'fwd')",
            [],
        )
        .unwrap();
        let code = |id: i64| -> Option<String> {
            conn.query_row(
                "SELECT verification_code FROM messages WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
        };
        let carried = "See below.\n\nFrom: Acme\nSubject: Your Acme code\n\n\
                       Your verification code is 482913";
        let id = insert(&conn, &received("Fwd: Acme", "See below.", false), 10).unwrap();
        store_body(&conn, id, Some(carried), None, None, true, Some(carried)).unwrap();
        assert_eq!(code(id).as_deref(), Some("482913"));
        let written = |text: &str| crate::mime::WrittenBody {
            text: Some(text.into()),
            html: None,
        };
        store_written_body(&conn, id, &written("See below.")).unwrap();
        assert_eq!(code(id), None);
        // One the sender wrote still counts.
        store_body(&conn, id, Some(carried), None, None, true, Some(carried)).unwrap();
        store_written_body(&conn, id, &written("Your verification code is 551203")).unwrap();
        assert_eq!(code(id).as_deref(), Some("551203"));
    }

    /// A draft that went out as it was written is read again from the
    /// server when it carries a message, so that its sent copy shows that
    /// message below its text (#257).
    #[test]
    fn issue_257_a_sent_draft_carrying_a_message_is_read_again() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let sent = |subject: &str, filename: &str, mime_type: Option<&str>| -> i64 {
            let (_, id) = testutil::seed_message(&c, "me@test.dev", subject, false);
            c.execute(
                "INSERT INTO draft_attachments (draft_id, file_path, filename, mime_type)
                 VALUES (?1, 'staged', ?2, ?3)",
                params![id, filename, mime_type],
            )
            .unwrap();
            id
        };
        let read_again = |id: i64| {
            read_sent_draft_again(&c, id).unwrap();
            body_to_read_again(&c, id).unwrap().is_some()
        };
        assert!(read_again(sent("Fwd", "Lunch.eml", Some("message/rfc822"))));
        // A file sent without a type goes with the one its name gives it.
        assert!(read_again(sent("Fwd 2", "Lunch.EML", None)));
        assert!(!read_again(sent(
            "Plan",
            "plan.pdf",
            Some("application/pdf")
        )));
        // An original the draft kept may be from before it was changed here.
        let kept = sent("Fwd 3", "Lunch.eml", Some("message/rfc822"));
        c.execute(
            "UPDATE messages SET raw_path = '/drafts/kept.eml' WHERE id = ?1",
            [kept],
        )
        .unwrap();
        assert!(!read_again(kept));
        // A body that shows what it carries already is as it went.
        let shown = sent("Fwd 4", "Lunch.eml", Some("message/rfc822"));
        store_body(&c, shown, Some("Own.\n\nLunch."), None, None, true, None).unwrap();
        let written = crate::mime::WrittenBody {
            text: Some("Own.".into()),
            html: None,
        };
        store_written_body(&c, shown, &written).unwrap();
        assert!(!read_again(shown));
    }

    #[test]
    fn local_automation_annotations_are_exposed_without_rewriting_source_fields() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_thread_id, message_id) =
            testutil::seed_message(&c, "billing@vendor.test", "July invoice", false);
        c.execute(
            "UPDATE messages SET local_subject_prefix = '[FINANCE] ',
                                 local_body_note = 'Send to accounts payable.'
             WHERE id = ?1",
            params![message_id],
        )
        .unwrap();

        let shown = detail(&c, message_id).unwrap();
        assert_eq!(shown.subject, "[FINANCE] July invoice");
        assert_eq!(
            shown.automation_note.as_deref(),
            Some("Send to accounts payable.")
        );
        let stored: String = c
            .query_row(
                "SELECT subject FROM messages WHERE id = ?1",
                params![message_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, "July invoice");
    }

    fn relink_pending(conn: &Connection, id: i64) -> bool {
        conn.query_row(
            "SELECT relink_pending FROM messages WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn the_copy_waiting_for_the_server_is_linked_first() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, linked) = testutil::seed_message(&conn, "sender@example.com", "Copy", false);
        let (_, moved) = testutil::seed_message(&conn, "sender@example.com", "Copy", false);
        let (_, waiting) = testutil::seed_message(&conn, "sender@example.com", "Copy", false);
        conn.execute("UPDATE messages SET message_id = 'same@example.com'", [])
            .unwrap();
        conn.execute(
            "UPDATE messages SET uid = NULL WHERE id IN (?1, ?2)",
            params![moved, waiting],
        )
        .unwrap();
        let first = |conn: &Connection| {
            by_message_id(conn, 1, "same@example.com")
                .unwrap()
                .unwrap()
                .id
        };
        assert_eq!(first(&conn), moved);

        conn.execute(
            "UPDATE messages SET relink_pending = 1 WHERE id = ?1",
            params![waiting],
        )
        .unwrap();
        assert_eq!(first(&conn), waiting);
        // A move keeps it waiting; only a UID links it.
        set_uid_and_folder(&conn, waiting, 1, None).unwrap();
        assert!(relink_pending(&conn, waiting));
        set_uid_and_folder(&conn, waiting, 1, Some(40)).unwrap();
        assert!(!relink_pending(&conn, waiting));
        assert_eq!(first(&conn), moved);
        assert!(!relink_pending(&conn, linked));
    }

    #[test]
    fn mail_still_waiting_once_the_history_is_complete_goes() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Sent', 'sent');
             INSERT INTO folders (id, account_id, path, role) VALUES (3, 1, 'Drafts', 'drafts');
             INSERT INTO folders (id, account_id, path, role, missing_on_server)
             VALUES (4, 1, 'Sent Messages', 'sent', 1);
             INSERT INTO folders (id, account_id, path, jmap_id) VALUES (5, 1, 'Notes', 'notes');
             INSERT INTO folders (id, account_id, path, missing_on_server) VALUES (6, 1, 'Gone', 1);",
        )
        .unwrap();
        let seed = |subject: &str, folder_id: i64, waiting: bool, received: i64| {
            let (thread_id, id) =
                testutil::seed_message(&conn, "sender@example.com", subject, false);
            conn.execute(
                "UPDATE messages SET folder_id = ?2, uid = NULL, relink_pending = ?3,
                        internal_date = ?4, raw_path = ?5
                 WHERE id = ?1",
                params![id, folder_id, waiting, received, format!("{subject}.eml")],
            )
            .unwrap();
            (thread_id, id)
        };
        let (gone_thread, gone) = seed("gone", 1, true, 5_000);
        let (_, busy) = seed("busy", 6, true, 1_000);
        let (_, draft) = seed("draft", 5, true, 3_000);
        let (_, sent_copy) = seed("sent", 4, false, 2_000);
        let (_, linked) = testutil::seed_message(&conn, "sender@example.com", "linked", false);
        let linked_uid = get_row(&conn, linked).unwrap().unwrap().uid;
        conn.execute(
            "INSERT INTO drafts_meta (message_id) VALUES (?1)",
            params![draft],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET is_outgoing = 1 WHERE id = ?1",
            params![sent_copy],
        )
        .unwrap();
        crate::db::repo::actions::enqueue(
            &conn,
            1,
            "star",
            Some(busy),
            None,
            &serde_json::json!({}),
            None,
        )
        .unwrap();

        // Mail with work queued waits for it, however old.
        assert_eq!(oldest_relink_pending(&conn, 1).unwrap(), Some(3_000));
        let (threads, paths) = drop_unrelinked_imap_mail(&conn, 1).unwrap();
        assert_eq!(paths, ["gone.eml"]);
        assert!(threads.contains(&gone_thread));
        assert!(get_row(&conn, gone).unwrap().is_none());

        let folder_of = |id: i64| get_row(&conn, id).unwrap().unwrap().folder_id;
        assert_eq!(folder_of(busy), Some(6));
        assert!(relink_pending(&conn, busy));
        assert_eq!(folder_of(draft), Some(3));
        assert!(!relink_pending(&conn, draft));
        assert_eq!(folder_of(sent_copy), Some(2));
        assert_eq!(folder_of(linked), Some(1));
        assert_eq!(get_row(&conn, linked).unwrap().unwrap().uid, linked_uid);
        let folders = conn
            .prepare("SELECT id FROM folders ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(folders, [1, 2, 3, 6]);
        assert_eq!(oldest_relink_pending(&conn, 1).unwrap(), None);
    }

    /// A winmail.dat on its own, as a full parse of message `message_id`
    /// stores it (#257).
    fn parse_winmail(conn: &Connection, message_id: i64) {
        replace_attachments(
            conn,
            message_id,
            &[NewAttachment {
                message_id,
                part_id: Some("0"),
                filename: Some("winmail.dat"),
                mime_type: Some("application/ms-tnef"),
                size: Some(900),
                content_id: None,
                is_inline: false,
                inside_message: false,
            }],
        )
        .unwrap();
    }

    fn listed(conn: &Connection, message_id: i64) -> Vec<(Option<String>, bool)> {
        detail(conn, message_id)
            .unwrap()
            .attachments
            .into_iter()
            .map(|file| (file.filename, file.holds_files))
            .collect()
    }

    /// A winmail.dat read once lists the files inside it in its place, by
    /// their places in it. A full parse of its message leaves them, and they
    /// go with it (#257).
    #[test]
    fn a_winmail_dat_lists_the_files_inside_it_in_its_place() {
        let mut c = testutil::conn();
        testutil::seed_account(&c);
        let (thread_id, message_id) =
            testutil::seed_message(&c, "sender@example.com", "Report", false);
        parse_winmail(&c, message_id);
        let container: i64 = c
            .query_row(
                "SELECT id FROM attachments WHERE message_id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(listed(&c, message_id), [(Some("winmail.dat".into()), true)]);
        let first = |c: &Connection| {
            crate::db::repo::threads::get_summary(c, thread_id)
                .unwrap()
                .unwrap()
                .first_attachment
                .unwrap()
        };
        assert!(first(&c).holds_files);

        let files = [
            FileInside {
                part_id: "0".into(),
                name: Some("report.pdf".into()),
                mime_type: "application/pdf".into(),
                content_id: None,
                size: 15,
                is_inline: false,
            },
            FileInside {
                part_id: "1".into(),
                name: None,
                mime_type: "application/octet-stream".into(),
                content_id: Some("image001.png@01DB4F2A".into()),
                size: 3,
                is_inline: false,
            },
        ];
        assert_eq!(
            set_files_inside(&mut c, container, Some(&files), None).unwrap(),
            Some(thread_id)
        );
        // It's read once.
        assert_eq!(
            set_files_inside(&mut c, container, None, None).unwrap(),
            None
        );
        assert_eq!(
            listed(&c, message_id),
            [(Some("report.pdf".into()), false), (None, false)]
        );
        let places = c
            .prepare("SELECT part_id, size FROM attachments WHERE parent_id = ?1 ORDER BY id")
            .unwrap()
            .query_map([container], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(places, [("0".into(), 15), ("1".into(), 3)]);
        assert_eq!(
            listed_as(&c, container)
                .unwrap()
                .into_iter()
                .map(|file| file.filename)
                .collect::<Vec<_>>(),
            [Some("report.pdf".into()), None]
        );
        let shown = first(&c);
        assert_eq!(shown.filename.as_deref(), Some("report.pdf"));
        assert!(!shown.holds_files);
        assert!(carries_files(&c, message_id).unwrap());

        // A full parse again keeps them.
        parse_winmail(&c, message_id);
        assert_eq!(listed(&c, message_id).len(), 2);
        // Without the winmail.dat, they're gone.
        c.execute("DELETE FROM attachments WHERE id = ?1", [container])
            .unwrap();
        assert!(listed(&c, message_id).is_empty());
        assert!(!carries_files(&c, message_id).unwrap());
    }

    /// A winmail.dat that can't be read, or holds no files, lists as itself,
    /// as any other file (#257).
    #[test]
    fn a_winmail_dat_without_files_lists_as_itself() {
        for files in [None, Some(Vec::new())] {
            let mut c = testutil::conn();
            testutil::seed_account(&c);
            let (thread_id, message_id) =
                testutil::seed_message(&c, "sender@example.com", "Rich text", false);
            parse_winmail(&c, message_id);
            set_has_attachments_from_rows(&c, message_id).unwrap();
            let container: i64 = c
                .query_row(
                    "SELECT id FROM attachments WHERE message_id = ?1",
                    [message_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                set_files_inside(&mut c, container, files.as_deref(), None).unwrap(),
                Some(thread_id)
            );
            assert_eq!(
                listed(&c, message_id),
                [(Some("winmail.dat".into()), false)]
            );
            assert_eq!(
                listed_as(&c, container)
                    .unwrap()
                    .into_iter()
                    .map(|file| file.id)
                    .collect::<Vec<_>>(),
                [container]
            );
            assert!(carries_files(&c, message_id).unwrap());
        }
    }

    #[test]
    fn deleted_newest_message_id_is_not_reused() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (thread_id, first_id) =
            testutil::seed_message(&c, "sender@example.com", "Invite", false);
        c.execute("DELETE FROM messages WHERE id = ?1", [first_id])
            .unwrap();
        let next = received("Follow-up", "hello", false);
        let second_id = insert(&c, &next, thread_id).unwrap();
        assert_eq!(second_id, first_id + 1);
    }

    #[test]
    fn removing_an_account_raises_the_message_id_floor() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, deleted_id) = testutil::seed_message(&c, "sender@example.com", "Invite", false);
        super::super::accounts::delete(&c, 1).unwrap();

        c.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (2,'other@example.test','generic','password','other','h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2,2,'INBOX','inbox')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO threads (account_id, subject_norm, unread_count, last_message_at)
             VALUES (2, 'new', 1, 1000)",
            [],
        )
        .unwrap();
        let thread_id = c.last_insert_rowid();
        let mut msg = received("New", "body", false);
        msg.account_id = 2;
        msg.folder_id = 2;
        let next_id = insert(&c, &msg, thread_id).unwrap();
        assert!(next_id > deleted_id, "expected {next_id} > {deleted_id}");
    }

    /// Draft 1 of Gmail, whose last action, `kind`, failed for good after it
    /// stopped or was its save. Another message has its Message-ID. A send
    /// can fail once Gmail has the text, as `uploaded` says.
    fn unsaved_beside(kind: &str, uploaded: bool, other_is_draft: bool) -> Connection {
        let c = testutil::conn();
        testutil::seed_account(&c);
        c.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail';
             INSERT INTO threads (id, account_id, subject_norm) VALUES (7, 1, 'plans');
             INSERT INTO messages (id, thread_id, account_id, folder_id, gm_msgid,
                 gmail_draft_id, message_id, subject, date, is_draft, body_state)
               VALUES (1, 7, 1, 1, 'M1', 'D', 'plans@test.dev', 'Plans', 1, 1, 'cached'),
                      (2, 7, 1, 1, 'M2', NULL, 'plans@test.dev', 'Plans', 2, 1, 'none');",
        )
        .unwrap();
        c.execute(
            "UPDATE messages SET is_draft = ?1 WHERE id = 2",
            [other_is_draft],
        )
        .unwrap();
        let save = super::super::actions::queue_save(&c, 1, 1, Some(7), None).unwrap();
        let state = if kind == "send" {
            "cancelled"
        } else {
            "failed"
        };
        super::super::actions::set_state(&c, save, state, None).unwrap();
        if kind == "send" {
            let payload = serde_json::json!({ "draftId": 1 });
            let send =
                super::super::actions::enqueue(&c, 1, kind, Some(1), Some(7), &payload, None)
                    .unwrap();
            super::super::actions::set_state(&c, send, "failed", None).unwrap();
        }
        if uploaded {
            super::super::actions::saves_are_up(&c, 1).unwrap();
        }
        c
    }

    #[test]
    fn a_text_that_is_only_here_stays_beside_what_replaced_it() {
        for (kind, uploaded, other_is_draft, stays) in [
            ("save_draft", false, true, true),
            ("send", false, true, true),
            ("save_draft", false, false, true),
            // Another device sent what Gmail had before.
            ("send", false, false, true),
            // Its own send, which went out after all.
            ("send", true, false, false),
        ] {
            let c = unsaved_beside(kind, uploaded, other_is_draft);
            super::super::reply_reminders::set(&c, 1, "plans@test.dev", 9_000).unwrap();
            assert_eq!(keep_unsaved(&c, 1).unwrap(), stays, "{kind}");
            let (gm_msgid, draft_id, message_id): (Option<String>, Option<String>, String) = c
                .query_row(
                    "SELECT gm_msgid, gmail_draft_id, message_id FROM messages WHERE id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!((gm_msgid.is_none(), draft_id.is_none()), (stays, stays));
            // With the same Message-ID, it would count as sent with the other.
            assert_eq!(message_id != "plans@test.dev", stays);
            assert!(message_id.ends_with("@test.dev"));
            let reminds_of: String = c
                .query_row("SELECT message_id FROM reply_reminders", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(reminds_of, message_id);
        }
    }

    #[test]
    fn an_agents_text_gives_way_to_what_the_user_wrote() {
        let c = unsaved_beside("save_draft", false, true);
        super::super::agent_drafts::record(&c, 1, "Test agent").unwrap();
        assert!(!keep_unsaved(&c, 1).unwrap());
    }

    #[test]
    fn a_draft_alone_with_its_message_id_keeps_it() {
        let c = unsaved_beside("save_draft", false, true);
        delete(&c, 2).unwrap();
        assert!(keep_unsaved(&c, 1).unwrap());
        let row = get_row(&c, 1).unwrap().unwrap();
        assert_eq!(row.message_id.as_deref(), Some("plans@test.dev"));
        assert!(by_gm_msgid(&c, 1, "M1").unwrap().is_none());
    }
}
