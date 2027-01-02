use crate::error::Result;
use crate::models::*;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{is_a_file, parse_addrs, parse_json_column, shows_staged_files};

fn summary_from_row(row: &Row) -> rusqlite::Result<ThreadSummary> {
    let account_addresses: Vec<String> =
        parse_json_column(&row.get::<_, String>("account_addresses")?, 3)?;
    let participants = parse_addrs(&row.get::<_, String>("participants_json")?, 6)?;
    Ok(ThreadSummary {
        id: row.get("id")?,
        link: super::messages::link(row.get("header_id")?, false),
        account_id: row.get("account_id")?,
        account_email: row.get("account_email")?,
        sent_to: sent_to(row, &account_addresses, &participants)?,
        account_addresses,
        subject: row.get::<_, Option<String>>("subject")?.unwrap_or_default(),
        snippet: row.get("snippet")?,
        participants,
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
        rights: RowRights::ALL,
        in_trash: InTrash::None,
        archivable: Archivable::None,
        unwanted: false,
        listed: ShownCounts::default(),
    })
}

/// The people in the `sent_to` column of a list row: the message's To, else
/// its Cc, else its Bcc, without the account's own addresses. Mail kept on this
/// device has an account without addresses, so its `senders` count as own too.
/// Empty for mail to oneself, which its sender names, and for a row without
/// the column's lists.
fn sent_to(row: &Row, own: &[String], senders: &[Address]) -> rusqlite::Result<Vec<Address>> {
    let column = row.as_ref().column_index("sent_to")?;
    let Some(json) = row.get::<_, Option<String>>(column)? else {
        return Ok(Vec::new());
    };
    let mut people: [Vec<Address>; 3] = parse_json_column(&json, column)?;
    for list in &mut people {
        list.retain(|person| {
            !own.iter()
                .chain(senders.iter().map(|sender| &sender.email))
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
/// [`build_filter`] uses. A CROSS JOIN is read in the order written: a page
/// follows the timeline in the index it names and looks up the account of
/// each row. With either left to it, the planner could read every
/// conversation the accounts hold and sort them. That depended on the
/// statistics it had, and those go on counting one account after others are
/// added, since they are only taken again once a table has grown tenfold.
macro_rules! thread_tables {
    ($($index:literal)?) => {
        concat!(
            "threads t",
            $(" INDEXED BY ", $index,)?
            "
    CROSS JOIN accounts a ON a.id = t.account_id
    LEFT JOIN snoozes s ON s.thread_id = t.id"
        )
    };
}

/// The tables a message's list row is read from: its conversation is joined
/// as `t` for the conversation-level filters `build_filter` shares between
/// groupings. They are read in this order, see [`thread_tables!`]. A folder's
/// filter needs the account alone, thus most messages of other folders are
/// passed without a look at their conversation.
macro_rules! message_tables {
    ($($index:literal)?) => {
        concat!(
            "messages m",
            $(" INDEXED BY ", $index,)?
            "
    CROSS JOIN accounts a ON a.id = m.account_id
    CROSS JOIN threads t ON t.id = m.thread_id
    LEFT JOIN snoozes s ON s.thread_id = m.thread_id"
        )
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
           (SELECT m.message_id FROM messages m WHERE m.thread_id = t.id AND m.is_draft = 0
              ORDER BY m.date DESC, m.id DESC LIMIT 1) AS header_id,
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
    FROM ",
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

/// The conversations whose newest mail is from `since` on, newest first.
pub fn with_mail_since(conn: &Connection, since: i64) -> Result<Vec<i64>> {
    let mut statement = conn.prepare_cached(
        "SELECT id FROM threads WHERE last_message_at >= ?1 ORDER BY last_message_at DESC",
    )?;
    let threads = statement
        .query_map([since], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(threads)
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

fn find_places_of_threads(conn: &Connection, rows: &mut [ThreadSummary]) -> Result<()> {
    find_places(conn, MailGrouping::Conversations, rows, |row| {
        let found = Found {
            in_trash: &mut row.in_trash,
            archivable: &mut row.archivable,
            unwanted: &mut row.unwanted,
            listed: Some(&mut row.listed),
        };
        (row.id, found, &mut row.rights)
    })
}

/// Where [`find_places`] writes how much of a row's mail is in Trash, what it
/// has to archive, whether any of it is unwanted and, for a conversation, how
/// many of its messages each kind of list is about.
struct Found<'a> {
    in_trash: &'a mut InTrash,
    archivable: &'a mut Archivable,
    unwanted: &'a mut bool,
    listed: Option<&'a mut ShownCounts>,
}

/// Set what [`Found`] has of list rows, each row given by its id and where the
/// answers go. A message has
/// something left to throw away where the Trash action finds a folder to take
/// it from: any of a JMAP message's, and another one's home. Archive looks in
/// the same folders. Rows with nothing but drafts in Drafts, and maybe in
/// Trash, get the rights those have.
fn find_places<T>(
    conn: &Connection,
    grouping: MailGrouping,
    rows: &mut [T],
    parts: impl Fn(&mut T) -> (i64, Found<'_>, &mut RowRights),
) -> Result<()> {
    type Places = (InTrash, Archivable, bool, bool, bool, ShownCounts);
    let ids = rows.iter_mut().map(|row| parts(row).0).collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(());
    }
    let found = conn
        .prepare_cached(&places_sql(conn, grouping)?)?
        .query_map(params![serde_json::to_string(&ids)?], |row| {
            let in_trash = match (row.get(1)?, row.get(2)?) {
                (false, _) => InTrash::None,
                (true, true) => InTrash::Part,
                (true, false) => InTrash::All,
            };
            let unsent = row.get(6)?;
            let archivable = match (row.get(5)?, row.get(3)?, row.get(4)?) {
                (true, _, _) => Archivable::Never,
                _ if unsent => Archivable::None,
                (false, true, _) => Archivable::Inbox,
                (false, false, true) => Archivable::Elsewhere,
                (false, false, false) => Archivable::None,
            };
            let listed = ShownCounts([row.get(9)?, row.get(10)?, row.get(11)?]);
            let places = (
                in_trash,
                archivable,
                row.get(8)?,
                unsent,
                row.get(7)?,
                listed,
            );
            Ok((row.get(0)?, places))
        })?
        .collect::<rusqlite::Result<std::collections::HashMap<i64, Places>>>()?;
    for row in rows {
        let (id, to, rights) = parts(row);
        let (thrown_away, to_archive, unwelcome, unsent, uses_labels, listed) =
            found.get(&id).copied().unwrap_or_default();
        (*to.in_trash, *to.archivable, *to.unwanted) = (thrown_away, to_archive, unwelcome);
        if let Some(counts) = to.listed {
            *counts = listed;
        }
        if unsent {
            // One in Trash as well still leaves that.
            *rights = rights.for_drafts(uses_labels && thrown_away == InTrash::None);
        }
    }
    Ok(())
}

/// For each [`ShownMail`], in its order, whether message `m` is of it. Folders
/// inside Trash and Spam count as those, as for [`not_in_trash_or_spam`].
fn listed_sql(conn: &Connection, spam: &[i64]) -> Result<[String; 3]> {
    let trash = super::folders::ids_with_role(conn, &[roles::TRASH])?;
    let within = |folders: &[i64]| {
        let folders = format!("IN ({})", super::folders::id_list(folders));
        filed_in(&folders, "+mf.folder_id")
    };
    let away = [trash.as_slice(), spam].concat();
    Ok([
        outside(&super::folders::id_list(&away)),
        within(&trash),
        within(spam),
    ])
}

/// Which messages of a conversation the list of a folder is about. One inside
/// Trash or Spam is as those are, by the rule that [`listed_sql`] counts by.
pub fn shown_in_folder(conn: &Connection, folder_id: i64) -> Result<ShownMail> {
    for (role, mail) in [
        (roles::TRASH, ShownMail::Trash),
        (roles::SPAM, ShownMail::Spam),
    ] {
        if super::folders::ids_with_role(conn, &[role])?.contains(&folder_id) {
            return Ok(mail);
        }
    }
    Ok(ShownMail::Kept)
}

/// The statement of [`find_places`], which takes the ids of the rows.
fn places_sql(conn: &Connection, grouping: MailGrouping) -> Result<String> {
    let spam = super::folders::ids_with_role(conn, &[roles::SPAM])?;
    // A row of one message has nothing to count.
    let listed = match grouping {
        MailGrouping::Conversations => listed_sql(conn, &spam)?.map(|of| format!("SUM({of})")),
        MailGrouping::Messages => ["0", "0", "0"].map(str::to_owned),
    }
    .join(", ");
    // A draft stays in Drafts. Other mail there goes when it is chosen itself.
    let (key, in_drafts) = match grouping {
        MailGrouping::Conversations => ("thread_id", ""),
        MailGrouping::Messages => ("id", "OR home.role IS 'drafts' AND m.is_draft = 0"),
    };
    let filed = |role: &str| {
        format!(
            "EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                     WHERE mf.message_id = m.id AND f.role {role})"
        )
    };
    // The + has it look up a message's few folders among the user's own, not
    // the message in each of those. A message in no folder has nothing to
    // archive, and its NULL would fail the whole list. The one before the
    // account has it start from the rows and not from the accounts: with the
    // statistics of a store that was empty at the launch, as after a first
    // sync, it read all mail of an account for one row.
    Ok(format!(
        "SELECT m.{key},
                MAX(home.role IS 'trash' OR {in_trash}) AS thrown_away,
                MAX(home.id IS NOT NULL AND home.role IS NOT 'trash'
                    OR a.mail_protocol = 'jmap' AND {not_in_trash}) AS remains,
                MAX(home.role IS 'inbox'
                    OR a.mail_protocol = 'jmap' AND {in_inbox}) AS in_inbox,
                MAX(CASE a.mail_protocol
                    WHEN 'gmail' THEN 0
                    WHEN 'jmap' THEN NOT {put_away} AND NOT EXISTS
                        (SELECT 1 FROM message_folders mf
                         WHERE mf.message_id = m.id AND +mf.folder_id IN {archived})
                        AND EXISTS
                        (SELECT 1 FROM message_folders mf
                         WHERE mf.message_id = m.id AND +mf.folder_id IN {own})
                    ELSE COALESCE(home.id IN {own}, 0) END
                    {in_drafts}) AS elsewhere,
                MAX(a.mail_protocol = 'local') AS on_device,
                MIN(m.is_draft AND (home.role IS 'drafts' OR home.role IS 'trash'))
                    AND MAX(home.role IS 'drafts') AS unsent,
                MAX(a.mail_protocol = 'gmail') AS uses_labels,
                MAX(COALESCE(home.id IN ({spam}), 0) OR EXISTS
                    (SELECT 1 FROM message_folders mf
                     WHERE mf.message_id = m.id AND +mf.folder_id IN ({spam})) OR EXISTS
                    (SELECT 1 FROM blocked_senders b
                     WHERE b.address = LOWER(m.from_addr))) AS unwanted,
                {listed}
         FROM messages m
         JOIN accounts a ON a.id = +m.account_id
         LEFT JOIN folders home ON home.id = m.folder_id
         WHERE m.{key} IN (SELECT value FROM json_each(?1))
         GROUP BY m.{key}",
        in_trash = filed("= 'trash'"),
        spam = super::folders::id_list(&spam),
        not_in_trash = filed("IS NOT 'trash'"),
        in_inbox = filed("= 'inbox'"),
        own = super::folders::own_sql(),
        put_away = filed("IN ('trash', 'spam')"),
        archived = super::folders::ARCHIVED,
    ))
}

/// Reads the details of every row in a JSON list of ids at once. SQLite takes
/// the columns outside the aggregates from the message with the highest MAX,
/// which is the latest one the list is of, or else the latest of all: 2^52
/// milliseconds are far past any date.
fn row_details_sql(grouping: MailGrouping) -> String {
    let key = match grouping {
        MailGrouping::Conversations => "thread_id",
        MailGrouping::Messages => "id",
    };
    let listed = in_any("SELECT value FROM json_each(?2)");
    format!(
        "SELECT row, to_json, folder_id, SUM(size) FILTER (WHERE listed OR NOT ?4), listed,
                MAX(date + listed * 4503599627370496)
         FROM (SELECT m.{key} AS row, m.to_json, m.folder_id, m.size, m.date,
                      (?3 AND m.is_draft = 1
                       AND EXISTS (SELECT 1 FROM pending_actions pa
                                   WHERE pa.message_id = m.id AND {SCHEDULED_SEND}))
                      OR {listed} AS listed
               FROM messages m
               WHERE m.{key} IN (SELECT value FROM json_each(?1)))
         GROUP BY row"
    )
}

/// What only the columns of a list show of the rows `ids`, by their ids.
pub fn row_details(
    conn: &Connection,
    grouping: MailGrouping,
    ids: &[i64],
    listed: &ListedMail,
) -> Result<std::collections::HashMap<i64, RowDetails>> {
    let details = conn
        .prepare_cached(&row_details_sql(grouping))?
        .query_map(
            params![
                serde_json::to_string(ids)?,
                serde_json::to_string(&listed.folders)?,
                listed.scheduled,
                listed.alone
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    RowDetails {
                        to: parse_addrs(&row.get::<_, String>(1)?, 1)?,
                        folder_id: row.get(2)?,
                        size: row.get(3)?,
                        listed: row.get(4)?,
                    },
                ))
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(details)
}

pub fn get_summary(conn: &Connection, thread_id: i64) -> Result<Option<ThreadSummary>> {
    Ok(get_summaries(conn, &[thread_id])?.pop())
}

/// Summaries for many threads in one query, returned in `thread_ids` order.
/// Ids that no longer exist are silently skipped. The ids are one value, so
/// that a page and a single conversation share a statement. Compared with
/// `?1` itself, `t.id` had SQLite prepare it again for each conversation.
pub fn get_summaries(conn: &Connection, thread_ids: &[i64]) -> Result<Vec<ThreadSummary>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!("{SUMMARY_SELECT} WHERE t.id IN (SELECT value FROM json_each(?1))");
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt
        .query_map(
            params![serde_json::to_string(thread_ids)?],
            summary_from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    super::rights::limit_threads(conn, &mut rows)?;
    find_places_of_threads(conn, &mut rows)?;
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
#[derive(Clone)]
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

    /// The comparison that keeps rows up to a place in this order.
    const fn until(self) -> &'static str {
        match self {
            Self::NewestFirst => ">=",
            Self::OldestFirst => "<=",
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

/// The drafts that conversation `thread_id` has in Drafts, those that wait in
/// Scheduled included.
pub fn drafts_of(conn: &Connection, thread_id: i64) -> Result<Vec<i64>> {
    let mut statement = conn.prepare_cached(
        "SELECT m.id FROM messages m JOIN folders home ON home.id = m.folder_id
         WHERE m.thread_id = ?1 AND m.is_draft = 1 AND home.role = ?2 ORDER BY m.id",
    )?;
    let drafts = statement
        .query_map(params![thread_id, roles::DRAFTS], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(drafts)
}

/// The messages that conversation `thread_id` has in Scheduled, as that lists
/// them.
pub fn scheduled_of(conn: &Connection, thread_id: i64) -> Result<Vec<i64>> {
    let mut statement = conn.prepare_cached(&format!(
        "SELECT m.id FROM messages m
         WHERE m.thread_id = ?1
           AND (m.is_draft = 1
                AND EXISTS (SELECT 1 FROM pending_actions pa
                            WHERE pa.message_id = m.id AND {SCHEDULED_SEND})
                OR EXISTS (SELECT 1 FROM folders home
                           WHERE home.id = m.folder_id AND home.role = ?2))
         ORDER BY m.id"
    ))?;
    let scheduled = statement
        .query_map(params![thread_id, roles::SCHEDULED], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(scheduled)
}

/// Message `m` is in one of `folders` as their lists show mail: a folder of
/// its own or, in a Gmail or JMAP account, another folder or label. `folders`
/// completes a comparison with a folder's id, `= ?2` or `IN (SELECT ...)`.
///
/// Whether any mail has one of `folders` as such another folder is looked up
/// once for the whole statement. Without any, as in all other accounts, a
/// list passes the mail of other folders without a look at their accounts and
/// links, in half the time. Mail without a folder of its own is in none of
/// them, rather than NULL.
fn in_folders(folders: &str) -> String {
    filed_in(folders, "mf.folder_id")
}

/// [`in_folders`], with the column that finds another folder of a message:
/// `mf.folder_id` tries each of `folders`, `+mf.folder_id` reads the few that
/// the message has, which is faster where `folders` can be many.
fn filed_in(folders: &str, column: &str) -> String {
    format!(
        "(COALESCE(m.folder_id {folders}, 0)
          OR (EXISTS (SELECT 1 FROM message_folders mf WHERE mf.folder_id {folders})
              AND EXISTS (SELECT 1 FROM message_folders mf
                          WHERE mf.message_id = m.id AND {column} {folders})
              AND EXISTS (SELECT 1 FROM accounts ma
                          WHERE ma.id = m.account_id
                            AND (ma.provider = 'gmail' OR ma.mail_protocol = 'jmap'))))"
    )
}

/// Message `m` is in neither Trash nor Spam, nor in a folder inside them.
/// Starred, Sent and the labels list only such mail, which can keep its star,
/// its labels and, in a Gmail or JMAP account, its place in Sent when it is
/// thrown away.
pub(crate) fn not_in_trash_or_spam() -> String {
    outside(&super::folders::ids_with_role_sql(&[
        roles::TRASH,
        roles::SPAM,
    ]))
}

/// The same with the ids of those folders in `away`: a query for them, or the
/// ids themselves in a statement that runs once for each conversation.
pub(super) fn outside(away: &str) -> String {
    let away = format!("IN ({away})");
    format!("NOT {}", filed_in(&away, "+mf.folder_id"))
}

/// The messages that the star of a conversation can go to, the newest by date
/// first: those in neither Trash nor Spam, as Starred lists only such mail,
/// or all of them when it has no others.
pub fn starrable(conn: &Connection, thread_id: i64) -> Result<Vec<i64>> {
    let away = super::folders::id_list(&super::folders::trash_and_spam(conn)?);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT m.id, {} FROM messages m
         WHERE m.thread_id = ?1 AND m.is_draft = 0
         ORDER BY m.date DESC, m.id DESC",
        outside(&away)
    ))?;
    let mut messages = stmt
        .query_map([thread_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, bool)>>>()?;
    if messages.iter().any(|(_, kept)| *kept) {
        messages.retain(|(_, kept)| *kept);
    }
    Ok(messages.into_iter().map(|(id, _)| id).collect())
}

/// Message `m` is in Sent as its list shows mail.
fn in_sent() -> String {
    let sent = format!(
        "SELECT f.id FROM folders f WHERE f.role = '{}'",
        roles::SENT
    );
    format!("{} AND {}", in_any(&sent), not_in_trash_or_spam())
}

/// Message `m` is in one of the folders with the ids in `folders`, a query or
/// the ids themselves.
pub(super) fn in_any(folders: &str) -> String {
    in_folders(&format!("IN ({folders})"))
}

/// Message `m` is listed under the label with the id `label`. Its folders are
/// looked up only once it has the label: a list passes much mail without it.
fn with_label(label: &str) -> String {
    format!(
        "CASE WHEN EXISTS (SELECT 1 FROM message_labels ml
                           WHERE ml.message_id = m.id AND ml.label_id = {label})
              THEN {} ELSE 0 END",
        not_in_trash_or_spam()
    )
}

/// The WHERE clause for one mail-list scope. Conversations match when any of
/// their messages does; messages match on their own folders, flags and labels.
/// Snooze and tab routing belong to the conversation in both groupings, so a
/// message list joins each message's thread as `t`. A page adds its cursor,
/// and leaves out all but one account in `part`: see [`page_ids_sql`].
fn build_filter(
    args: &ListArgs,
    grouping: MailGrouping,
    part: Option<i64>,
) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
    let mut where_clauses: Vec<String> = Vec::new();
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let messages = grouping == MailGrouping::Messages;

    // What a message of the conversation has to be.
    let listed = |message: String| {
        if messages {
            message
        } else {
            format!("EXISTS (SELECT 1 FROM messages m WHERE m.thread_id = t.id AND {message})")
        }
    };
    let in_role = |role: &'static str, bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>| {
        bind.push(Box::new(role));
        let folders = format!(
            "IN (SELECT f.id FROM folders f WHERE f.role = ?{})",
            bind.len()
        );
        listed(in_folders(&folders))
    };

    match args.view {
        // A conversation nobody replied to in time is back in the inbox.
        View::Inbox if messages => {
            let c = in_role(roles::INBOX, &mut bind);
            where_clauses.push(format!(
                "({c} OR EXISTS (SELECT 1 FROM reply_reminders rr
                   WHERE rr.account_id = m.account_id AND rr.message_id = m.message_id
                     AND rr.due_at IS NOT NULL))"
            ));
            where_clauses.push("s.thread_id IS NULL".into());
        }
        View::Inbox => {
            let c = in_role(roles::INBOX, &mut bind);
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
        // mailbox, rather than every conversation. The index that finds the
        // mail of a folder is named: with most mail in one folder, the
        // planner goes through all of it in an index of the conversations.
        View::Scheduled if messages => where_clauses.push(format!(
            "m.id IN (SELECT pa.message_id FROM pending_actions pa
                        CROSS JOIN messages draft ON draft.id = pa.message_id
                        WHERE draft.is_draft = 1 AND {SCHEDULED_SEND}
                      UNION
                      SELECT held.id FROM folders f
                        CROSS JOIN messages held INDEXED BY idx_messages_folder_uid
                                ON held.folder_id = f.id
                        WHERE f.role = '{}')",
            roles::SCHEDULED
        )),
        View::Scheduled => where_clauses.push(format!(
            "t.id IN (SELECT m.thread_id FROM pending_actions pa
                        CROSS JOIN messages m ON m.id = pa.message_id
                        WHERE m.is_draft = 1 AND {SCHEDULED_SEND}
                      UNION
                      SELECT m.thread_id FROM folders f
                        CROSS JOIN messages m INDEXED BY idx_messages_folder_uid
                                ON m.folder_id = f.id
                        WHERE f.role = '{}')",
            roles::SCHEDULED
        )),
        View::Sent => where_clauses.push(listed(in_sent())),
        View::Drafts => where_clauses.push(listed(in_drafts())),
        View::Done => {
            let c = listed(in_folders(&format!("IN {}", super::folders::ARCHIVED)));
            let inbox = in_role(roles::INBOX, &mut bind);
            where_clauses.push(c);
            where_clauses.push(format!("NOT {inbox}"));
        }
        View::Trash => {
            let c = in_role(roles::TRASH, &mut bind);
            where_clauses.push(c);
        }
        View::Spam => {
            let c = in_role(roles::SPAM, &mut bind);
            where_clauses.push(c);
        }
        View::All => {}
    }

    let account_column = if messages {
        "m.account_id"
    } else {
        "t.account_id"
    };
    if let Some(account) = args.account_id {
        // Written out: SQLite prepares a statement again once it is told the
        // account, to plan by how much mail that has.
        where_clauses.push(format!("{account_column} = {account}"));
    }
    if let Some(account) = part {
        // The parts of a page differ in nothing but this id, so it is
        // written out and they share every bound value.
        where_clauses.push(format!("{account_column} = {account}"));
    } else if let Some(account_ids) = &args.account_ids {
        where_clauses.push(super::search::account_set_clause(
            account_column,
            account_ids,
            &mut bind,
        ));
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
        Some(TabFilter::ManualLabel(id)) => {
            bind.push(Box::new(*id));
            where_clauses.push(listed(with_label(&format!("?{}", bind.len()))));
        }
        None => {}
    }
    if let Some(folder_id) = args.folder_id {
        bind.push(Box::new(folder_id));
        where_clauses.push(listed(in_folders(&format!("= ?{}", bind.len()))));
    }

    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", where_clauses.join(" AND "))
    };
    (where_sql, bind)
}

pub fn list(conn: &Connection, args: &ListArgs) -> Result<ThreadPage> {
    // All of the page is of the same moment, also while mail is stored.
    let conn = &conn.unchecked_transaction()?;
    let (_, mut ids) = find_page(conn, args, thread_cursor(args), MailGrouping::Conversations)?;
    let more = ids.len() as i64 > args.limit;
    ids.truncate(args.limit as usize);
    let threads = get_summaries(conn, &ids)?;
    let last = threads.last().filter(|_| more);
    Ok(ThreadPage {
        next_cursor: last.map(|thread| ThreadCursor {
            last_message_at: thread.last_message_at,
            thread_id: thread.id,
        }),
        threads,
    })
}

/// The time and id a page of conversations starts past.
fn thread_cursor(args: &ListArgs) -> Option<(i64, i64)> {
    args.cursor
        .map(|cursor| (cursor.last_message_at, cursor.thread_id))
}

/// The same for a page of messages.
fn message_cursor(cursor: Option<MessageCursor>) -> Option<(i64, i64)> {
    cursor.map(|cursor| (cursor.date, cursor.message_id))
}

/// Where a page finds its rows.
#[derive(Clone, Copy, Debug)]
enum PageFrom {
    /// Along the timeline of all mail until the page is full, but no further
    /// than this row's place in it.
    Timeline { until: Option<(i64, i64)> },
    /// Among what holds the list's mail.
    HeldBy(HeldBy),
}

/// The ids of a page's rows in the list's order, with one more if more rows
/// follow, and where they were found.
///
/// A page along the timeline takes the time of the mail it passes until it is
/// full. For a list with little mail, or with none of late, that was all the
/// mail there is. What holds such a list finds its mail without the rest, but
/// has all of it looked up and sorted. Which is faster shows only on the way.
/// So a page goes along the timeline for the time the lookups would take, and
/// does those if it isn't full by then: at most about twice the time of the
/// faster way, or a few times that while mail is still read from the disk.
fn find_page(
    conn: &Connection,
    args: &ListArgs,
    cursor: Option<(i64, i64)>,
    grouping: MailGrouping,
) -> Result<(PageFrom, Vec<i64>)> {
    let read = |cursor, from, limit| -> Result<Vec<i64>> {
        let (sql, bind) = page_ids_sql(args, cursor, grouping, from, limit);
        let mut stmt = conn.prepare(&super::folders::with_ids(conn, sql)?)?;
        let params_ref: Vec<&dyn rusqlite::types::ToSql> =
            bind.iter().map(|b| b.as_ref()).collect();
        Ok(stmt
            .query_map(params_ref.as_slice(), |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let mut ids = Vec::new();
    let mut reached = cursor;
    // Goes on along the timeline from where it got to, for the time of so
    // many lookups or to its end. Returns whether the page ends there.
    let mut go_on = |lookups: Option<i64>| -> Result<bool> {
        let until = match lookups {
            Some(lookups) => {
                let rows = lookups * PASSED_IN_A_LOOKUP;
                nth_row(conn, args, reached, grouping, rows)?
            }
            None => None,
        };
        let missing = args.limit + 1 - ids.len() as i64;
        ids.extend(read(reached, PageFrom::Timeline { until }, missing)?);
        reached = until;
        Ok(until.is_none() || ids.len() as i64 > args.limit)
    };
    // Most lists fill their page here. No list that can fill one takes fewer
    // lookups, so how much this one holds doesn't matter yet.
    let mut lookups = args.limit + 1;
    let mut ended = go_on(Some(lookups))?;
    if !ended {
        if let Some((held_by, held)) = HeldBy::little(conn, args, grouping)? {
            while !ended && lookups < held {
                let more = (held - lookups).min(3 * lookups);
                ended = go_on(Some(more))?;
                lookups += more;
            }
            if !ended {
                let from = PageFrom::HeldBy(held_by);
                return Ok((from, read(cursor, from, args.limit + 1)?));
            }
        } else {
            go_on(None)?;
        }
    }
    Ok((PageFrom::Timeline { until: reached }, ids))
}

/// The row that `rows` others come before in the timeline a page goes along,
/// past the cursor, if it is that long. That is the timeline of the accounts
/// the list is of, whose mail can end long before that of the others.
fn nth_row(
    conn: &Connection,
    args: &ListArgs,
    cursor: Option<(i64, i64)>,
    grouping: MailGrouping,
    rows: i64,
) -> Result<Option<(i64, i64)>> {
    let (table, of_one, of_all, row, time) = match grouping {
        MailGrouping::Conversations => (
            "threads t",
            "idx_threads_recent",
            "idx_threads_last_msg",
            "t",
            "t.last_message_at",
        ),
        MailGrouping::Messages => (
            "messages m",
            "idx_messages_account_recent",
            "idx_messages_recent",
            "m",
            "m.date",
        ),
    };
    let one = match (args.account_id, args.account_ids.as_deref()) {
        (Some(account), _) | (None, Some(&[account])) => Some(vec![account]),
        _ => None,
    };
    let mut past = String::new();
    let mut bind = Vec::new();
    if let Some((at, id)) = cursor {
        past = format!(" AND ({time}, {row}.id) {} (?1, ?2)", args.order.past());
        bind = vec![at, id];
    }
    let part = |index: &str, of: &str| {
        format!("SELECT {time}, {row}.id FROM {table} INDEXED BY {index} WHERE {of}{past}")
    };
    // The same parts [`page_ids_sql`] merges.
    let parts = match one.or_else(|| merged_accounts(args)) {
        Some(accounts) => accounts
            .iter()
            .map(|account| part(of_one, &format!("{row}.account_id = {account}")))
            .collect::<Vec<_>>()
            .join(" UNION ALL "),
        None => part(of_all, "TRUE"),
    };
    let direction = args.order.direction();
    let sql = format!("{parts} ORDER BY 1 {direction}, 2 {direction} LIMIT 1 OFFSET {rows}");
    Ok(conn
        .query_row(&sql, rusqlite::params_from_iter(bind), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?)
}

/// The most accounts whose mail a page reads one by one. A statement names
/// each of them, and takes longer to prepare with every one.
const MERGED_ACCOUNTS: usize = 32;

/// The accounts of a list of several, when a page reads their mail one by
/// one: see [`page_ids_sql`].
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

/// How many conversations or messages a page can pass along the timeline in
/// the time it takes to look one up elsewhere and sort it. In memory that is
/// about 6. From a disk it is up to 100, since the lookups are scattered.
const PASSED_IN_A_LOOKUP: i64 = 16;

/// A list is read from what holds it if that is at most one in this many of
/// all messages. Looking up more from a disk takes longer than the whole
/// timeline.
const ALL_FOR_ONE_HELD: i64 = 100;

/// What holds all the mail of a list, and finds it without the other mail
/// there is.
#[derive(Clone, Copy, Debug)]
enum HeldBy {
    Folder(i64),
    Role(&'static str),
    /// The Archives with their folders by date.
    Archive,
    ManualLabel(i64),
    AutoLabel(i64),
    Stars,
    Snoozes,
    /// The sends that wait for their time, and a server's Scheduled mailbox.
    Schedule,
}

impl HeldBy {
    /// All that hold the mail of the list `args` asks for.
    fn of(args: &ListArgs) -> impl Iterator<Item = Self> {
        let tab = match args.tab {
            Some(TabFilter::ManualLabel(id)) => Some(Self::ManualLabel(id)),
            Some(TabFilter::AutoLabel(id)) => Some(Self::AutoLabel(id)),
            Some(TabFilter::Important | TabFilter::Other) | None => None,
        };
        let view = match args.view {
            View::Inbox => Some(Self::Role(roles::INBOX)),
            View::Starred => Some(Self::Stars),
            View::Snoozed => Some(Self::Snoozes),
            View::Scheduled => Some(Self::Schedule),
            View::Sent => Some(Self::Role(roles::SENT)),
            View::Drafts => Some(Self::Role(roles::DRAFTS)),
            View::Done => Some(Self::Archive),
            View::Trash => Some(Self::Role(roles::TRASH)),
            View::Spam => Some(Self::Role(roles::SPAM)),
            View::All => None,
        };
        let place = args.folder_id.map(Self::Folder).or(view);
        tab.into_iter().chain(place)
    }

    /// The first of them that holds little, and how much, see [`find_page`].
    /// The newest message's id stands for how many messages there are, which
    /// would take long to count. What is held is counted up to one too many.
    fn little(
        conn: &Connection,
        args: &ListArgs,
        grouping: MailGrouping,
    ) -> Result<Option<(Self, i64)>> {
        let newest: Option<i64> =
            conn.query_row("SELECT MAX(id) FROM messages", [], |row| row.get(0))?;
        let most = newest.unwrap_or(0) / ALL_FOR_ONE_HELD;
        for held_by in Self::of(args) {
            let mut bind = Vec::new();
            let (_, ids) = held_by.ids_sql(grouping, &mut bind);
            let ids = super::folders::with_ids(conn, ids)?;
            let params_ref: Vec<&dyn rusqlite::types::ToSql> =
                bind.iter().map(|value| value.as_ref()).collect();
            let held: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM ({ids} LIMIT {})", most + 1),
                params_ref.as_slice(),
                |row| row.get(0),
            )?;
            if held <= most {
                return Ok(Some((held_by, held)));
            }
        }
        Ok(None)
    }

    /// SQL for the ids of what it holds, and whether those are conversations
    /// or messages. For a list of messages, what holds conversations gives
    /// all of their messages, since each of them has to be looked at. A
    /// message that is also linked to its own folder comes twice. The mail of
    /// accounts the list leaves out is among them: in stores of the first
    /// versions, a conversation can have a message of another account.
    fn ids_sql(
        self,
        grouping: MailGrouping,
        bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
    ) -> (MailGrouping, String) {
        let conversations = |ids: &str| match grouping {
            MailGrouping::Conversations => (grouping, ids.to_owned()),
            MailGrouping::Messages => (
                grouping,
                format!("SELECT m.id FROM ({ids}) h CROSS JOIN messages m ON m.thread_id = h.id"),
            ),
        };
        let folders = match self {
            Self::Folder(id) => {
                bind.push(Box::new(id));
                format!("f.id = ?{}", bind.len())
            }
            Self::Role(role) => {
                bind.push(Box::new(role));
                format!("f.role = ?{}", bind.len())
            }
            Self::Archive => format!("f.id IN {}", super::folders::ARCHIVED),
            Self::ManualLabel(id) => {
                bind.push(Box::new(id));
                let label = bind.len();
                return (
                    MailGrouping::Messages,
                    format!(
                        "SELECT ml.message_id AS id FROM message_labels ml
                         WHERE ml.label_id = ?{label}"
                    ),
                );
            }
            Self::AutoLabel(id) => {
                bind.push(Box::new(format!("label:{id}")));
                let tab = bind.len();
                return conversations(&format!(
                    "SELECT t.id FROM threads t WHERE t.routed_tab = ?{tab}"
                ));
            }
            Self::Stars => {
                return conversations(
                    "SELECT t.id FROM threads t INDEXED BY idx_threads_starred
                     WHERE t.starred_count > 0",
                );
            }
            Self::Snoozes => return conversations("SELECT s.thread_id AS id FROM snoozes s"),
            Self::Schedule => {
                let (held, mailboxes) = Self::Role(roles::SCHEDULED).ids_sql(grouping, bind);
                return (
                    held,
                    format!(
                        "{mailboxes}
                         UNION ALL
                         SELECT pa.message_id FROM pending_actions pa WHERE {SCHEDULED_SEND}"
                    ),
                );
            }
        };
        (
            MailGrouping::Messages,
            format!(
                "SELECT m.id FROM folders f CROSS JOIN messages m ON m.folder_id = f.id
                 WHERE {folders}
                 UNION ALL
                 SELECT mf.message_id
                 FROM folders f CROSS JOIN message_folders mf ON mf.folder_id = f.id
                 WHERE {folders}"
            ),
        )
    }

    /// SQL for the ids of the rows a list can have of what it holds, each
    /// once. The list's filter still applies to them.
    fn rows_sql(
        self,
        grouping: MailGrouping,
        bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
    ) -> String {
        let (held, ids) = self.ids_sql(grouping, bind);
        let rows = if held == grouping {
            format!("SELECT DISTINCT h.id FROM ({ids}) h")
        } else {
            format!(
                "SELECT DISTINCT m.thread_id AS id
                 FROM ({ids}) h CROSS JOIN messages m ON m.id = h.id"
            )
        };
        // What nobody replied to in time is in the inbox too.
        match (self, grouping) {
            (Self::Role(roles::INBOX), MailGrouping::Conversations) => format!(
                "{rows}
                 UNION
                 SELECT rr.thread_id FROM reply_reminders rr WHERE rr.due_at IS NOT NULL"
            ),
            (Self::Role(roles::INBOX), MailGrouping::Messages) => format!(
                "{rows}
                 UNION
                 SELECT m.id FROM reply_reminders rr
                 CROSS JOIN messages m
                    ON m.account_id = rr.account_id AND m.message_id = rr.message_id
                 WHERE rr.due_at IS NOT NULL"
            ),
            _ => rows,
        }
    }
}

/// SQL for the ids of a page's rows, or of those still missing, see
/// [`find_page`].
///
/// A list of several accounts is merged from parts. Each finds one account's
/// rows through that account's own index, which is in the timeline's order,
/// so SQLite merges them as it reads and stops when the page is full: what a
/// page costs follows what it shows. Read along the whole timeline instead, a
/// page of accounts with little mail, or a list's last page, went on to the
/// timeline's end to learn that no more rows follow, through all the mail of
/// every other account.
fn page_ids_sql(
    args: &ListArgs,
    cursor: Option<(i64, i64)>,
    grouping: MailGrouping,
    from: PageFrom,
    limit: i64,
) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
    // The timeline of one account, that of all, and no order.
    let ([of_one, of_all, tables], row, time) = match grouping {
        MailGrouping::Conversations => (
            [
                thread_tables!("idx_threads_recent"),
                thread_tables!("idx_threads_last_msg"),
                thread_tables!(),
            ],
            "t",
            "t.last_message_at",
        ),
        MailGrouping::Messages => (
            [
                message_tables!("idx_messages_account_recent"),
                message_tables!("idx_messages_recent"),
                message_tables!(),
            ],
            "m",
            "m.date",
        ),
    };
    // A row's place in the timeline against another's.
    let place = |(at, id): (i64, i64), compare, bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>| {
        bind.push(Box::new(at));
        bind.push(Box::new(id));
        let bound = bind.len();
        format!("({time}, {row}.id) {compare} (?{}, ?{bound})", bound - 1)
    };
    let filter = |part| {
        let (mut where_sql, mut bind) = build_filter(args, grouping, part);
        let mut and = |clause: String| {
            where_sql += if where_sql.is_empty() {
                "WHERE "
            } else {
                " AND "
            };
            where_sql += &clause;
        };
        if let Some(shown) = cursor {
            and(place(shown, args.order.past(), &mut bind));
        }
        if let PageFrom::Timeline { until: Some(last) } = from {
            and(place(last, args.order.until(), &mut bind));
        }
        (where_sql, bind)
    };
    let (parts, bind) = if let PageFrom::HeldBy(held_by) = from {
        // The CROSS JOIN leads from what is held to the listed table, as in
        // [`thread_tables!`].
        let (where_sql, mut bind) = filter(None);
        let rows = held_by.rows_sql(grouping, &mut bind);
        let part = format!("({rows}) held CROSS JOIN {tables} {where_sql} AND {row}.id = held.id");
        (vec![part], bind)
    } else if let Some(accounts) = merged_accounts(args) {
        // Every part binds the same values in the same places.
        let mut bind = Vec::new();
        let mut parts = Vec::with_capacity(accounts.len());
        for account in accounts {
            let (where_sql, shared) = filter(Some(account));
            parts.push(format!("{of_one} {where_sql}"));
            bind = shared;
        }
        (parts, bind)
    } else {
        let one_account =
            args.account_id.is_some() || matches!(args.account_ids.as_deref(), Some([_]));
        let timeline = if one_account { of_one } else { of_all };
        let (where_sql, bind) = filter(None);
        (vec![format!("{timeline} {where_sql}")], bind)
    };
    let parts = parts
        .iter()
        .map(|part| format!("SELECT {row}.id, {time} FROM {part}"))
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let direction = args.order.direction();
    let sql = format!("{parts} ORDER BY 2 {direction}, 1 {direction} LIMIT {limit}");
    (sql, bind)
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

/// Query-plan details for how a page finds its rows, with its filter and
/// cursor.
pub fn list_query_plan(conn: &Connection, args: &ListArgs) -> Result<Vec<String>> {
    page_plan(conn, args, thread_cursor(args), MailGrouping::Conversations)
}

fn page_plan(
    conn: &Connection,
    args: &ListArgs,
    cursor: Option<(i64, i64)>,
    grouping: MailGrouping,
) -> Result<Vec<String>> {
    let (from, _) = find_page(conn, args, cursor, grouping)?;
    let (sql, bind) = page_ids_sql(args, cursor, grouping, from, args.limit + 1);
    query_plan(conn, (super::folders::with_ids(conn, sql)?, bind))
}

fn query_plan(
    conn: &Connection,
    (sql, bind): (String, Vec<Box<dyn rusqlite::types::ToSql>>),
) -> Result<Vec<String>> {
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
    let (where_sql, bind) = build_filter(args, MailGrouping::Conversations, None);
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
    let account_addresses: Vec<String> =
        parse_json_column(&row.get::<_, String>("account_addresses")?, 4)?;
    let from = Address {
        name: row.get("from_name")?,
        email: row
            .get::<_, Option<String>>("from_addr")?
            .unwrap_or_default(),
    };
    Ok(MessageSummary {
        id: row.get("id")?,
        link: super::messages::link(row.get("header_id")?, row.get("is_draft")?),
        thread_id: row.get("thread_id")?,
        account_id: row.get("account_id")?,
        account_email: row.get("account_email")?,
        subject: row.get("subject")?,
        snippet: row.get("snippet")?,
        sent_to: sent_to(row, &account_addresses, std::slice::from_ref(&from))?,
        from,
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
        rights: RowRights::ALL,
        in_trash: InTrash::None,
        archivable: Archivable::None,
        unwanted: false,
    })
}

/// A message as a list row. A CROSS JOIN is read in the order written: an
/// answer is looked up after the reference that names the message, not once
/// for each of the account's mail. `sent_to` has the To, Cc and Bcc of mail
/// the account sent and of drafts, told as in [`SUMMARY_SELECT`].
const MESSAGE_SUMMARY_SELECT: &str = concat!(
    "
    SELECT m.id, m.thread_id, m.account_id, a.email AS account_email,
           COALESCE((SELECT json_group_array(si.email)
                     FROM sender_identities si
                     WHERE si.account_id = m.account_id
                       AND (si.is_primary = 1 OR si.verification_status = 'accepted')), '[]')
             AS account_addresses,
           COALESCE(m.local_subject_prefix, '') || m.subject AS subject,
           m.snippet, m.from_name, m.from_addr, m.to_json,
           CASE WHEN m.is_outgoing = 1 OR m.is_draft = 1 OR EXISTS (
               SELECT 1 FROM sender_identities si
               WHERE si.account_id = m.account_id
                 AND (si.is_primary = 1 OR si.verification_status = 'accepted')
                 AND si.email = m.from_addr COLLATE NOCASE
           ) THEN '[' || m.to_json || ',' || m.cc_json || ',' || m.bcc_json || ']' END AS sent_to,
           m.date, m.message_id AS header_id,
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
    FROM ",
    message_tables!()
);

/// One page of the message timeline for the scope in `args`, in
/// `args.order`. `args.cursor` is ignored; messages page by `cursor`.
pub fn list_messages(
    conn: &Connection,
    args: &ListArgs,
    cursor: Option<MessageCursor>,
) -> Result<MessagePage> {
    // One moment for all of the page, as in `list`.
    let conn = &conn.unchecked_transaction()?;
    let (_, mut ids) = find_page(conn, args, message_cursor(cursor), MailGrouping::Messages)?;
    let more = ids.len() as i64 > args.limit;
    ids.truncate(args.limit as usize);
    let messages = get_message_summaries(conn, &ids)?;
    let last = messages.last().filter(|_| more);
    Ok(MessagePage {
        next_cursor: last.map(|message| MessageCursor {
            date: message.date,
            message_id: message.id,
        }),
        messages,
    })
}

/// The unread messages this device keeps that a mail list shows, newest
/// first.
pub fn unread_message_ids(conn: &Connection, args: &ListArgs) -> Result<Vec<i64>> {
    let (where_sql, bind) = build_filter(args, MailGrouping::Messages, None);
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

/// The same for a page of messages, see [`list_query_plan`].
pub fn list_messages_query_plan(
    conn: &Connection,
    args: &ListArgs,
    cursor: Option<MessageCursor>,
) -> Result<Vec<String>> {
    page_plan(conn, args, message_cursor(cursor), MailGrouping::Messages)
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
    let mut rows = stmt
        .query_map(
            rusqlite::params_from_iter(message_ids.iter()),
            message_summary_from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    super::rights::limit_messages(conn, &mut rows)?;
    find_places(conn, MailGrouping::Messages, &mut rows, |row| {
        let found = Found {
            in_trash: &mut row.in_trash,
            archivable: &mut row.archivable,
            unwanted: &mut row.unwanted,
            listed: None,
        };
        (row.id, found, &mut row.rights)
    })?;
    let mut by_id: std::collections::HashMap<i64, MessageSummary> =
        rows.into_iter().map(|m| (m.id, m)).collect();
    Ok(message_ids
        .iter()
        .filter_map(|id| by_id.remove(id))
        .collect())
}

/// The messages of a conversation that a list about `mail` has, or all of them
/// when it has none, as list rows of their own, oldest first. They are as many
/// as [`ThreadSummary::message_count_in`] says.
pub fn list_thread_messages(
    conn: &Connection,
    thread_id: i64,
    mail: ShownMail,
) -> Result<Vec<MessageSummary>> {
    let spam = super::folders::ids_with_role(conn, &[roles::SPAM])?;
    let listed = &listed_sql(conn, &spam)?[mail as usize];
    let mut messages = conn
        .prepare_cached(&format!(
            "SELECT m.id, {listed} FROM messages m WHERE m.thread_id = ?1 ORDER BY m.date, m.id"
        ))?
        .query_map(params![thread_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, bool)>>>()?;
    if messages.iter().any(|(_, listed)| *listed) {
        messages.retain(|(_, listed)| *listed);
    }
    let ids: Vec<_> = messages.into_iter().map(|(id, _)| id).collect();
    get_message_summaries(conn, &ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversation_s_messages_are_rows_of_their_own() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (thread_id, first) =
            crate::db::testutil::seed_message(&conn, "sender@example.com", "Update", false);
        let (_, elsewhere) =
            crate::db::testutil::seed_message(&conn, "other@example.com", "Lunch", false);
        let insert =
            |uid: i64, date: i64, read: bool, starred: bool| {
                conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
                 from_addr, date, is_read, is_starred)
                 VALUES (?1, 1, 1, ?2, ?3, 'Re: Update', 'second@example.com', ?4, ?5, ?6)",
                params![thread_id, uid, format!("mid-{uid}@test"), date, read, starred],
            )
            .unwrap();
                conn.last_insert_rowid()
            };
        let newest = insert(8, i64::MAX - 1, true, true);
        let oldest = insert(9, 1, false, false);

        let rows = list_thread_messages(&conn, thread_id, ShownMail::Kept).unwrap();

        let ids: Vec<_> = rows.iter().map(|row| row.id).collect();
        assert_eq!(ids, [oldest, first, newest]);
        assert!(!ids.contains(&elsewhere));
        assert!(rows.iter().all(|row| row.thread_id == thread_id));
        assert_eq!(
            rows.iter()
                .map(|row| (row.is_read, row.is_starred))
                .collect::<Vec<_>>()[2],
            (true, true)
        );
        assert!(!rows[0].is_read);
    }

    /// A list opens the messages it is about, and its row says how many those
    /// are, whatever the server calls a folder.
    #[test]
    fn a_conversation_opens_the_messages_its_list_is_about() {
        // The folders each message is in, its home first: the Inbox (1), Trash
        // (2), Spam (3), a folder inside Trash (4) and one of the user's (5).
        type Filed = &'static [&'static [i64]];
        let cases: [(&str, Filed, [&[usize]; 3]); 6] = [
            ("imap", &[&[1], &[5]], [&[0, 1], &[0, 1], &[0, 1]]),
            (
                "imap",
                &[&[1], &[2], &[5], &[3], &[4]],
                [&[0, 2], &[1, 4], &[3]],
            ),
            ("imap", &[&[2], &[2]], [&[0, 1], &[0, 1], &[0, 1]]),
            ("gmail", &[&[2, 5], &[5, 1]], [&[1], &[0], &[0, 1]]),
            ("jmap", &[&[1, 2], &[5]], [&[1], &[0], &[0, 1]]),
            ("jmap", &[&[3, 2], &[1]], [&[1], &[0], &[0]]),
        ];
        for (protocol, filed, opens) in cases {
            let conn = crate::db::testutil::conn();
            crate::db::testutil::seed_account(&conn);
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role, parent_id) VALUES
                 (2, 1, 'Trash', 'trash', NULL), (3, 1, 'Spam', 'spam', NULL),
                 (4, 1, 'Trash/Old', NULL, 2), (5, 1, 'Project', NULL, NULL);",
            )
            .unwrap();
            let provider = match protocol {
                "gmail" => protocol,
                _ => "generic",
            };
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?1, provider = ?2",
                [protocol, provider],
            )
            .unwrap();
            let mut thread = None;
            let messages = filed.iter().enumerate().map(|(n, folders)| {
                let (own, message) = crate::db::testutil::seed_message(
                    &conn,
                    "ana@example.org",
                    &format!("Plans {n}"),
                    false,
                );
                let thread = *thread.get_or_insert(own);
                conn.execute(
                    "UPDATE messages SET thread_id = ?2, folder_id = ?3, uid = NULL WHERE id = ?1",
                    params![message, thread, folders[0]],
                )
                .unwrap();
                super::super::gmail::set_message_folders(&conn, message, folders).unwrap();
                message
            });
            let messages = messages.collect::<Vec<_>>();
            let thread = thread.unwrap();
            recompute(&conn, thread).unwrap();
            let row = get_summary(&conn, thread).unwrap().unwrap();
            let lists = [ShownMail::Kept, ShownMail::Trash, ShownMail::Spam];
            let folders = [1, 2, 3, 4, 5].map(|id| shown_in_folder(&conn, id).unwrap());
            let [kept, trash, spam] = lists;
            assert_eq!(folders, [kept, trash, spam, trash, kept]);
            for (mail, opens) in lists.into_iter().zip(opens) {
                let named = format!("{protocol} {filed:?} in {mail:?}");
                let rows = list_thread_messages(&conn, thread, mail).unwrap();
                let listed = rows.iter().map(|row| row.id).collect::<Vec<_>>();
                let opens = opens.iter().map(|n| messages[*n]).collect::<Vec<_>>();
                assert_eq!(listed, opens, "{named}");
                assert_eq!(row.message_count_in(mail), opens.len() as i64, "{named}");
            }
        }
    }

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

    /// Whom a message's own row names, with conversations off.
    #[test]
    fn a_sent_message_names_whom_it_went_to() {
        const ME: &str = "me@test.dev";
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT OR REPLACE INTO sender_identities (account_id, email, is_primary,
                                                       verification_status)
             VALUES (1, 'me@test.dev', 1, 'accepted'), (1, 'alias@test.dev', 0, 'accepted');
             INSERT INTO threads (id, account_id, subject_norm) VALUES (70, 1, 'plans')",
        )
        .unwrap();
        // From, whether it's outgoing and a draft, then To, Cc and Bcc.
        let named = |from: &str, outgoing: bool, draft: bool, people: [&[&str]; 3]| {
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
                 VALUES (70, 1, 1, 'Plans', ?1, ?2, ?3, ?4, ?5, ?6, 1000)",
                params![from, outgoing, draft, to, cc, bcc],
            )
            .unwrap();
            let [row] = get_message_summaries(&conn, &[conn.last_insert_rowid()])
                .unwrap()
                .try_into()
                .unwrap();
            Vec::from_iter(row.sent_to.into_iter().map(|person| person.email))
        };

        let everyone: [&[&str]; 3] = [&["ann@x.test", ME], &["cc@x.test"], &["b@x.test"]];
        assert_eq!(named(ME, true, false, everyone), ["ann@x.test"]);
        let cc: [&[&str]; 3] = [&[], &["cc@x.test"], &["b@x.test"]];
        assert_eq!(named(ME, true, false, cc), ["cc@x.test"]);
        // To the sender, and to everyone else in Bcc.
        let mailing: [&[&str]; 3] = [&["ME@test.dev"], &[], &["b@x.test", "c@x.test"]];
        assert_eq!(named(ME, true, false, mailing), ["b@x.test", "c@x.test"]);
        assert_eq!(named(ME, true, true, mailing), ["b@x.test", "c@x.test"]);
        // Sent from another program.
        assert_eq!(named("Alias@Test.dev", false, false, cc), ["cc@x.test"]);
        // Only to oneself, and a draft for no one yet: the sender names them.
        assert!(named(ME, true, false, [&["alias@test.dev"], &[], &[]]).is_empty());
        assert!(named(ME, true, true, [&[], &[], &[]]).is_empty());
        // From someone else.
        assert!(named("ann@x.test", false, false, [&[ME], &["cc@x.test"], &[]]).is_empty());

        // Mail kept on this device: its account has no address.
        conn.execute("DELETE FROM sender_identities", []).unwrap();
        assert_eq!(named(ME, true, false, mailing), ["b@x.test", "c@x.test"]);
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
        let plan = query_plan(&conn, conversations_sql(&args, ALONG_THE_TIMELINE)).unwrap();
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
        let plan = query_plan(&conn, rows_sql(MailGrouping::Conversations, &[1, 2])).unwrap();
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
        let plan = query_plan(&conn, rows_sql(MailGrouping::Conversations, &[1, 2])).unwrap();
        for step in ["SEARCH theirs", "SEARCH ours"] {
            let step = format!("{step} USING INDEX idx_messages_thread (thread_id=?)");
            assert!(plan.contains(&step), "{step}: {plan:?}");
        }
    }

    /// After a first sync the planner still has the statistics of the store
    /// as it was at the launch, empty. What a row has in Trash is looked up in
    /// its own mail then too, not in all mail of the account.
    #[test]
    fn a_rows_places_are_found_by_its_id_after_a_first_sync() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        conn.execute_batch("PRAGMA optimize=0x10002;").unwrap();
        seed_inbox_mail(&conn, 1, 200, 1);
        for (grouping, found) in [
            (
                MailGrouping::Conversations,
                "SEARCH m USING INDEX idx_messages_thread (thread_id=?)",
            ),
            (
                MailGrouping::Messages,
                "SEARCH m USING INTEGER PRIMARY KEY (rowid=?)",
            ),
        ] {
            let ids: Vec<Box<dyn rusqlite::types::ToSql>> = vec![Box::new("[7]")];
            let plan = query_plan(&conn, (places_sql(&conn, grouping).unwrap(), ids)).unwrap();
            assert!(
                plan.iter().any(|step| step == found),
                "{grouping:?}: {plan:?}"
            );
        }
    }

    /// The query for the details of the rows `ids` in the list of folder 1.
    fn details_of(
        ids: String,
        grouping: MailGrouping,
    ) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
        let folders = Box::new("[1]".to_owned());
        (
            row_details_sql(grouping),
            vec![Box::new(ids), folders, Box::new(false), Box::new(false)],
        )
    }

    /// The columns read their rows' own messages, all rows in one query.
    #[test]
    fn the_columns_of_a_page_are_one_look_among_its_messages() {
        let conn = crate::db::testutil::conn();
        for (grouping, search) in [
            (
                MailGrouping::Conversations,
                "SEARCH m USING INDEX idx_messages_thread (thread_id=?)",
            ),
            (
                MailGrouping::Messages,
                "SEARCH m USING INTEGER PRIMARY KEY (rowid=?)",
            ),
        ] {
            let plan = query_plan(&conn, details_of("[1,2]".into(), grouping)).unwrap();
            assert!(plan.iter().any(|step| step == search), "{plan:?}");
            assert!(!plan.iter().any(|step| step == "SCAN m"), "{plan:?}");
        }
    }

    /// So the columns cost a page the same however much other mail there is.
    #[test]
    fn the_columns_of_a_page_take_the_steps_of_its_rows() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        // One more than the page: past the last entry of an index there is
        // nothing to compare, which saves a step.
        seed_inbox_mail(&conn, 1, 51, 1);
        let ids = serde_json::to_string(&(1..=50).collect::<Vec<i64>>()).unwrap();
        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            let read = || listed_in_steps(&conn, details_of(ids.clone(), grouping));
            let alone = read();
            assert_eq!(alone.0.len(), 50);
            seed_inbox_mail(&conn, 10_000 * (1 + grouping as i64), 5_000, 1);
            assert_eq!(read(), alone, "{grouping:?}");
        }
    }

    #[test]
    fn a_conversations_columns_are_of_its_latest_message_and_its_whole_size() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES (7, 1, 'Sent', 'sent');
             INSERT INTO threads (id, account_id, subject_norm, last_message_at)
             VALUES (1, 1, 'plans', 30), (2, 1, 'trip', 5);
             INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                                   to_json, date, size)
             VALUES (1, 1, 1, 7, 1, 'reply', '[{\"name\":\"Ada\",\"email\":\"ada@example.com\"}]', 30, 200),
                    (2, 1, 1, 1, 2, 'first', '[{\"name\":null,\"email\":\"me@test.dev\"}]', 10, 1000),
                    (3, 1, 1, 1, 3, 'unsized', '[]', 20, NULL),
                    (4, 2, 1, 1, 4, 'other', '[]', 5, NULL);",
        )
        .unwrap();

        let ada = Address {
            name: Some("Ada".into()),
            email: "ada@example.com".into(),
        };
        let everywhere = ListedMail::default();
        let read = |ids: &[i64], listed: &ListedMail| {
            row_details(&conn, MailGrouping::Conversations, ids, listed).unwrap()
        };
        let conversations = read(&[1, 2, 404], &everywhere);
        assert_eq!(
            conversations,
            std::collections::HashMap::from([
                (
                    1,
                    RowDetails {
                        to: vec![ada],
                        folder_id: Some(7),
                        size: Some(1200),
                        listed: false,
                    }
                ),
                (
                    2,
                    RowDetails {
                        to: Vec::new(),
                        folder_id: Some(1),
                        size: None,
                        listed: false,
                    }
                ),
            ])
        );
        let messages = row_details(&conn, MailGrouping::Messages, &[2], &everywhere).unwrap();
        assert_eq!(messages[&2].size, Some(1000));
        assert_eq!(messages[&2].to[0].email, "me@test.dev");

        // The list of a folder shows the latest message there, and the size
        // of the conversation all the same.
        let folder = |alone| ListedMail {
            folders: vec![1],
            scheduled: false,
            alone,
        };
        conn.execute("DELETE FROM messages WHERE id = 3", [])
            .unwrap();
        let inbox = &read(&[1], &folder(false))[&1];
        assert_eq!(inbox.to[0].email, "me@test.dev");
        assert_eq!((inbox.folder_id, inbox.size), (Some(1), Some(1200)));
        assert!(inbox.listed);

        // A row of Drafts or Scheduled has the size of what it stands for.
        assert_eq!(read(&[1], &folder(true))[&1].size, Some(1000));
        // Beside the draft that waits is one that nobody scheduled.
        conn.execute_batch(
            r#"UPDATE messages SET is_draft = 1;
               INSERT INTO pending_actions (account_id, kind, message_id, payload, state,
                                            not_before, created_at)
               VALUES (1, 'send', 1, '{"scheduled":true}', 'pending', 0, 0);"#,
        )
        .unwrap();
        let waiting = ListedMail {
            scheduled: true,
            alone: true,
            ..ListedMail::default()
        };
        let scheduled = &read(&[1], &waiting)[&1];
        assert_eq!(scheduled.to[0].email, "ada@example.com");
        assert_eq!(scheduled.size, Some(200));
    }

    /// Gmail and JMAP keep a message in more than one folder.
    #[test]
    fn columns_find_the_message_a_list_has_through_another_folder() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        conn.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES (8, 1, 'Travel', NULL);
             INSERT INTO threads (id, account_id, subject_norm, last_message_at)
             VALUES (1, 1, 'trip', 30);
             INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id, date, size)
             VALUES (1, 1, 1, 1, 1, 'filed', 10, 5), (2, 1, 1, 1, 2, 'later', 30, 7);
             INSERT INTO message_folders (message_id, folder_id) VALUES (1, 8);",
        )
        .unwrap();
        let travel = ListedMail {
            folders: vec![8],
            alone: true,
            ..ListedMail::default()
        };
        let details = row_details(&conn, MailGrouping::Conversations, &[1], &travel).unwrap();
        assert!(details[&1].listed);
        assert_eq!(details[&1].size, Some(5));
    }

    /// A row says whether any of its mail is in Spam, wherever its list is
    /// from, or from a sender who is blocked.
    #[test]
    fn a_row_says_whether_any_of_its_mail_is_unwanted() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
             (2, 1, 'Spam', 'spam'), (3, 1, 'Project', NULL);
             INSERT INTO folders (id, account_id, path, parent_id) VALUES (4, 1, 'Spam/2026', 2);",
        )
        .unwrap();
        let (thread, first) =
            crate::db::testutil::seed_message(&conn, "Ana@example.org", "Plans", false);
        let (_, second) =
            crate::db::testutil::seed_message(&conn, "ben@example.org", "Re: Plans", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?2 WHERE id = ?1",
            params![second, thread],
        )
        .unwrap();
        // The conversation's row, then those of its two messages.
        let unwanted = || {
            let row = get_summary(&conn, thread).unwrap().unwrap();
            let rows = get_summaries(&conn, &[thread]).unwrap();
            assert_eq!(rows[0].unwanted, row.unwanted);
            let messages = get_message_summaries(&conn, &[first, second]).unwrap();
            // The open message says the same of Spam.
            let detail = |id| super::super::messages::detail(&conn, id).unwrap();
            let blocked = detail(first).sender_blocked;
            assert_eq!(messages[0].unwanted, detail(first).in_spam || blocked);
            assert_eq!(messages[1].unwanted, detail(second).in_spam);
            [row.unwanted, messages[0].unwanted, messages[1].unwanted]
        };
        let file = |folder: i64, labels: &[i64]| {
            conn.execute(
                "UPDATE messages SET folder_id = ?2, uid = NULL WHERE id = ?1",
                params![second, folder],
            )
            .unwrap();
            super::super::gmail::set_message_folders(&conn, second, labels).unwrap();
        };
        assert_eq!(unwanted(), [false; 3]);
        file(2, &[2]);
        assert_eq!(unwanted(), [true, false, true]);
        // Its home is a label, and Spam is another.
        file(3, &[3, 2]);
        assert_eq!(unwanted(), [true, false, true]);
        // So is a folder inside Spam, as a home and as a label.
        file(4, &[4]);
        assert_eq!(unwanted(), [true, false, true]);
        file(3, &[3, 4]);
        assert_eq!(unwanted(), [true, false, true]);
        file(3, &[3]);
        assert_eq!(unwanted(), [false; 3]);
        conn.execute_batch(
            "INSERT INTO blocked_senders (address, blocked_at) VALUES ('ana@example.org', 1)",
        )
        .unwrap();
        assert_eq!(unwanted(), [true, true, false]);
    }

    /// A row says how much of its mail is in Trash, which is all of it where
    /// the Trash action would change nothing.
    #[test]
    fn a_row_says_how_much_of_its_mail_is_in_trash() {
        // The folders each message of a conversation is in, its home first,
        // in the Inbox (1), Trash (2) and a folder or label (3).
        type Filed = &'static [&'static [i64]];
        let cases: [(&str, Filed, InTrash); 9] = [
            ("imap", &[&[1]], InTrash::None),
            ("imap", &[&[3]], InTrash::None),
            ("imap", &[&[2]], InTrash::All),
            ("imap", &[&[2], &[2]], InTrash::All),
            ("imap", &[&[1], &[2]], InTrash::Part),
            // Gmail's mail in Trash keeps its labels.
            ("gmail", &[&[2, 3]], InTrash::All),
            ("jmap", &[&[1, 3]], InTrash::None),
            ("jmap", &[&[2]], InTrash::All),
            // It is in another folder too, which it can still leave.
            ("jmap", &[&[2, 3]], InTrash::Part),
        ];
        for (protocol, filed, in_trash) in cases {
            let mut conn = crate::db::testutil::conn();
            crate::db::testutil::seed_account(&conn);
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role) VALUES
                 (2, 1, 'Trash', 'trash'), (3, 1, 'Project', NULL);",
            )
            .unwrap();
            let provider = if protocol == "gmail" {
                protocol
            } else {
                "generic"
            };
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?1, provider = ?2",
                [protocol, provider],
            )
            .unwrap();
            if protocol == "jmap" {
                conn.execute("UPDATE folders SET jmap_id = 'F' || id", [])
                    .unwrap();
            }
            let mut messages = Vec::new();
            let mut thread = 0;
            for (n, folders) in filed.iter().enumerate() {
                let (own, message) = crate::db::testutil::seed_message(
                    &conn,
                    "ana@example.org",
                    &format!("Plans {n}"),
                    false,
                );
                if n == 0 {
                    thread = own;
                }
                conn.execute(
                    "UPDATE messages SET thread_id = ?2, folder_id = ?3, uid = NULL WHERE id = ?1",
                    params![message, thread, folders[0]],
                )
                .unwrap();
                super::super::gmail::set_message_folders(&conn, message, folders).unwrap();
                messages.push(message);
            }
            let named = format!("{protocol} {filed:?}");
            let row = get_summary(&conn, thread).unwrap().unwrap();
            assert_eq!(row.in_trash, in_trash, "{named}");
            let rows = get_summaries(&conn, &[thread]).unwrap();
            assert_eq!(rows[0].in_trash, in_trash, "{named}");
            if let [message] = messages[..] {
                let rows = get_message_summaries(&conn, &[message]).unwrap();
                assert_eq!(rows[0].in_trash, in_trash, "{named}");
            }
            let trash = crate::models::ActionKind::Trash;
            let moved = crate::apply_thread_action(&mut conn, thread, None, trash, None).unwrap();
            assert_eq!(
                moved.actions.is_empty(),
                in_trash == InTrash::All,
                "{named}"
            );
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

    /// A folder deleted elsewhere can sit in Trash as a whole, with its mail
    /// still in it (#1622).
    #[test]
    fn starred_leaves_out_mail_in_folders_inside_trash_and_spam() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        crate::db::testutil::seed_folders_inside_trash(&conn);
        let starred = |folder: i64| {
            let (thread_id, message_id) =
                crate::db::testutil::seed_message(&conn, "sender@example.com", "Starred", false);
            conn.execute(
                "UPDATE messages SET folder_id = ?1, is_starred = 1 WHERE id = ?2",
                [folder, message_id],
            )
            .unwrap();
            recompute(&conn, thread_id).unwrap();
            (folder, thread_id, message_id)
        };
        let all = (2..=11).map(starred).collect::<Vec<_>>();
        let kept = all.iter().filter(|(folder, ..)| (7..=10).contains(folder));
        let (threads, messages): (Vec<_>, Vec<_>) = kept.map(|(_, t, m)| (*t, *m)).unzip();

        let mut listed = list(&conn, &scope(View::Starred))
            .unwrap()
            .threads
            .iter()
            .map(|thread| thread.id)
            .collect::<Vec<_>>();
        listed.sort_unstable();
        assert_eq!(listed, threads);
        assert_eq!(count(&conn, &scope(View::Starred)).unwrap(), 4);
        let mut listed = message_ids(&conn, &scope(View::Starred));
        listed.sort_unstable();
        assert_eq!(listed, messages);
        // The folder itself still shows its mail.
        for (folder, thread, _) in all {
            let folder = ListArgs {
                folder_id: Some(folder),
                ..scope(View::All)
            };
            assert_eq!(list(&conn, &folder).unwrap().threads[0].id, thread);
        }
    }

    /// Mail in Trash and Spam keeps its labels, and in a Gmail account its
    /// place in Sent, but neither list shows it.
    #[test]
    fn labels_and_sent_leave_out_mail_in_trash_and_spam() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail';
             INSERT INTO folders (id, account_id, path, role) VALUES
             (2, 1, 'TRASH', 'trash'), (3, 1, 'SPAM', 'spam'), (4, 1, 'SENT', 'sent'),
             (5, 1, 'All Mail', 'all');
             INSERT INTO labels (id, name, keyword) VALUES (90, 'Plans', 'Plans');",
        )
        .unwrap();
        let labelled = |subject: &str, folders: &[i64]| {
            let (thread, message) =
                crate::db::testutil::seed_message(&conn, "ana@example.org", subject, false);
            conn.execute(
                "UPDATE messages SET folder_id = ?1, uid = NULL WHERE id = ?2",
                params![folders[0], message],
            )
            .unwrap();
            super::super::gmail::set_message_folders(&conn, message, folders).unwrap();
            conn.execute(
                "INSERT INTO message_labels (message_id, label_id) VALUES (?1, 90)",
                [message],
            )
            .unwrap();
            (thread, message)
        };
        let (kept, kept_message) = labelled("Kept", &[5, 4]);
        labelled("Trashed", &[2, 4]);
        labelled("Junk", &[3, 4]);
        // One deleted message leaves the rest of its conversation listed.
        let (own_thread, reply) = labelled("Re: Kept", &[2, 4]);
        conn.execute(
            "UPDATE messages SET thread_id = ?1 WHERE id = ?2",
            params![kept, reply],
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        recompute(&conn, kept).unwrap();

        let mut label = scope(View::All);
        label.tab = Some(TabFilter::ManualLabel(90));
        for (name, args) in [("label", label), ("Sent", scope(View::Sent))] {
            let threads = list(&conn, &args).unwrap().threads;
            let threads = threads.iter().map(|thread| thread.id).collect::<Vec<_>>();
            assert_eq!(threads, [kept], "{name}");
            assert_eq!(count(&conn, &args).unwrap(), 1, "{name}");
            assert_eq!(message_ids(&conn, &args), [kept_message], "{name}");
        }
    }

    /// A JMAP account with folders inside Trash and Spam, and an unread
    /// message in each folder from 2 to 11 that is in Sent (12) too and has the
    /// label 90. Returns the (thread, message) that neither is in.
    fn mail_in_folders_inside_trash(conn: &Connection) -> Vec<(i64, i64)> {
        crate::db::testutil::seed_account(conn);
        crate::db::testutil::seed_folders_inside_trash(conn);
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap';
             INSERT INTO folders (id, account_id, path, role) VALUES (12, 1, 'Sent', 'sent');
             INSERT INTO labels (id, name, keyword) VALUES (90, 'Plans', 'Plans');",
        )
        .unwrap();
        let mail = (2..=11).map(|folder| (folder, filed_and_labelled(conn, &[folder, 12])));
        let mail = mail.collect::<Vec<_>>();
        let kept = mail.iter().filter(|(folder, _)| (7..=10).contains(folder));
        kept.map(|(_, ids)| *ids).collect()
    }

    /// An unread message with the label 90 in `folders`, the first its home.
    fn filed_and_labelled(conn: &Connection, folders: &[i64]) -> (i64, i64) {
        let (thread, message) =
            crate::db::testutil::seed_message(conn, "ana@example.org", "Plans", false);
        super::super::gmail::set_message_folders(conn, message, folders).unwrap();
        conn.execute(
            "UPDATE messages SET folder_id = ?1, uid = NULL WHERE id = ?2",
            params![folders[0], message],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_labels (message_id, label_id) VALUES (?1, 90)",
            [message],
        )
        .unwrap();
        (thread, message)
    }

    /// Asserts that the list `args` shows just the mail in `kept`.
    fn assert_lists(conn: &Connection, args: &ListArgs, kept: &[(i64, i64)]) {
        let (mut threads, messages): (Vec<_>, Vec<_>) = kept.iter().copied().unzip();
        threads.sort_unstable();
        threads.dedup();
        let listed = list(conn, args).unwrap().threads;
        let mut listed = listed.iter().map(|thread| thread.id).collect::<Vec<_>>();
        listed.sort_unstable();
        assert_eq!(listed, threads);
        assert_eq!(count(conn, args).unwrap(), threads.len());
        let mut listed = message_ids(conn, args);
        listed.sort_unstable();
        assert_eq!(listed, messages);
    }

    /// Mail in a folder that was moved into Trash as a whole keeps its labels,
    /// but a label doesn't list or count it (#1622).
    #[test]
    fn labels_leave_out_mail_in_folders_inside_trash_and_spam() {
        let conn = crate::db::testutil::conn();
        let kept = mail_in_folders_inside_trash(&conn);
        let mut label = scope(View::All);
        label.tab = Some(TabFilter::ManualLabel(90));
        assert_lists(&conn, &label, &kept);
        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            let badges = super::super::counts::mailbox_badge_counts(&conn, grouping).unwrap();
            assert_eq!(badges[0].labels, [(90, 4)], "{grouping:?}");
        }
    }

    /// In a JMAP account such mail can be in Sent as well, which leaves it out
    /// too (#1622), but for the rest of its conversation.
    #[test]
    fn sent_leaves_out_mail_in_folders_inside_trash_and_spam() {
        let conn = crate::db::testutil::conn();
        let mut kept = mail_in_folders_inside_trash(&conn);
        let sent = |conn: &Connection| {
            [MailGrouping::Conversations, MailGrouping::Messages].map(|grouping| {
                super::super::counts::mailbox_badge_counts(conn, grouping).unwrap()[0].sent
            })
        };
        assert_lists(&conn, &scope(View::Sent), &kept);
        assert_eq!(sent(&conn), [4, 4]);

        // One conversation has other mail in Sent, and one only in Projects.
        for other in [12, 9] {
            let (thread, _) = filed_and_labelled(&conn, &[3, 12]);
            let (own_thread, reply) = filed_and_labelled(&conn, &[other]);
            conn.execute(
                "UPDATE messages SET thread_id = ?1 WHERE id = ?2",
                params![thread, reply],
            )
            .unwrap();
            conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
                .unwrap();
            recompute(&conn, thread).unwrap();
            if other == 12 {
                kept.push((thread, reply));
            }
        }
        assert_lists(&conn, &scope(View::Sent), &kept);
        assert_eq!(sent(&conn), [5, 5]);
    }

    /// A row tells what it has to archive: mail in the Inbox, else mail in the
    /// user's own folders. In Drafts it is that only for its own row, and a
    /// draft there has nothing.
    #[test]
    fn rows_tell_what_they_have_to_archive() {
        use Archivable::{Elsewhere, Inbox, None as Nothing};
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
             (2, 1, 'Archive', 'archive'), (3, 1, 'Projects', NULL), (4, 1, 'Sent', 'sent'),
             (5, 1, 'Drafts', 'drafts'), (6, 1, 'Trash', 'trash'), (7, 1, 'Spam', 'spam');
             INSERT INTO folders (id, account_id, path, parent_id) VALUES
             (8, 1, 'Trash/Old', 6), (9, 1, 'Trash/Old/Plans', 8), (10, 1, 'Archive/2024', 2),
             (11, 1, 'Sent/2024', 4), (12, 1, 'INBOX/Projects', 1), (13, 1, 'Projects/Old', 3);
             INSERT INTO folders (id, account_id, path, parent_id, detected_role) VALUES
             (14, 1, 'Archives', NULL, 'archive'), (15, 1, 'Archives/2023', 14, NULL);",
        )
        .unwrap();
        let (thread, message) =
            crate::db::testutil::seed_message(&conn, "ana@example.org", "Plans", false);
        let filed = |folders: &[i64]| {
            conn.execute(
                "UPDATE messages SET folder_id = ?1 WHERE id = ?2",
                params![folders[0], message],
            )
            .unwrap();
            super::super::gmail::set_message_folders(&conn, message, folders).unwrap();
            conn.execute(
                "UPDATE messages SET folder_id = ?1 WHERE id = ?2",
                params![folders[0], message],
            )
            .unwrap();
            let conversation = get_summary(&conn, thread).unwrap().unwrap();
            let row = get_message_summaries(&conn, &[message]).unwrap().remove(0);
            (conversation.archivable, row.archivable)
        };
        let homes = [
            (1, Inbox, Inbox),
            (2, Nothing, Nothing),
            (3, Elsewhere, Elsewhere),
            (4, Nothing, Nothing),
            (5, Nothing, Elsewhere),
            (6, Nothing, Nothing),
            (7, Nothing, Nothing),
        ];
        // Folders below one with a role go with that, but for the Inbox.
        let below = [
            (8, Nothing),
            (9, Nothing),
            (10, Nothing),
            (11, Nothing),
            (12, Elsewhere),
            (13, Elsewhere),
            // The server's archive, where another folder was chosen for it.
            (14, Nothing),
            (15, Nothing),
        ];
        for (folder, conversation, row) in homes {
            assert_eq!(filed(&[folder]), (conversation, row), "{folder}");
        }
        for (folder, has) in below {
            assert_eq!(filed(&[folder]), (has, has), "{folder}");
        }
        conn.execute_batch("UPDATE accounts SET mail_protocol = 'jmap'")
            .unwrap();
        for (folder, has) in below {
            assert_eq!(filed(&[folder]), (has, has), "{folder}");
        }
        assert_eq!(filed(&[3, 1]), (Inbox, Inbox));
        conn.execute_batch("UPDATE messages SET is_draft = 1")
            .unwrap();
        for folders in [&[5][..], &[5, 3]] {
            assert_eq!(filed(folders), (Nothing, Nothing), "{folders:?}");
        }
        assert_eq!(filed(&[3]), (Elsewhere, Elsewhere));
        conn.execute_batch("UPDATE messages SET is_draft = 0")
            .unwrap();
        assert_eq!(filed(&[4, 3]), (Elsewhere, Elsewhere));
        assert_eq!(filed(&[3, 2]), (Nothing, Nothing));
        conn.execute_batch("UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail'")
            .unwrap();
        assert_eq!(filed(&[1]), (Inbox, Inbox));
        assert_eq!(filed(&[3]), (Nothing, Nothing));

        // Any of a conversation's mail counts, the Inbox first.
        conn.execute_batch("UPDATE accounts SET mail_protocol = 'imap', provider = 'generic'")
            .unwrap();
        filed(&[3]);
        let (own_thread, reply) =
            crate::db::testutil::seed_message(&conn, "ana@example.org", "Re: Plans", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, uid = 10000 WHERE id = ?2",
            params![thread, reply],
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        recompute(&conn, thread).unwrap();
        let rows = get_message_summaries(&conn, &[message, reply]).unwrap();
        assert_eq!(rows[0].archivable, Elsewhere);
        assert_eq!(rows[1].archivable, Inbox);
        let conversation = get_summary(&conn, thread).unwrap().unwrap();
        assert_eq!(conversation.archivable, Inbox);
    }

    /// A draft in Drafts goes neither to Archive nor to Spam, and in Gmail to
    /// no other folder. Its row says so, and that of a conversation with no
    /// other mail.
    #[test]
    fn rows_of_drafts_tell_where_those_can_go() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
             (2, 1, 'Drafts', 'drafts'), (3, 1, 'Trash', 'trash'), (4, 1, 'Project', NULL);",
        )
        .unwrap();
        let (thread, first) =
            crate::db::testutil::seed_message(&conn, "me@example.org", "Plans", false);
        let (own, second) =
            crate::db::testutil::seed_message(&conn, "me@example.org", "Re: Plans", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, uid = 10000 WHERE id = ?2",
            params![thread, second],
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = ?1", [own])
            .unwrap();
        recompute(&conn, thread).unwrap();
        let all = RowRights::ALL;
        let (kept, labeled) = (all.for_drafts(false), all.for_drafts(true));
        // The folder of each message, whether each is a draft, and what the
        // conversation and the first message allow.
        let cases = [
            ("imap", [2, 2], [true, true], kept, kept),
            ("imap", [2, 1], [true, false], all, kept),
            ("imap", [2, 4], [true, true], all, kept),
            ("imap", [4, 4], [true, true], all, all),
            ("imap", [3, 3], [true, true], all, all),
            ("gmail", [2, 2], [true, true], labeled, labeled),
            // What is in Trash can still be deleted for good.
            ("gmail", [2, 3], [true, true], kept, labeled),
        ];
        for (protocol, folders, drafts, conversation, row) in cases {
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?1,
                        provider = CASE ?1 WHEN 'gmail' THEN 'gmail' ELSE 'generic' END",
                [protocol],
            )
            .unwrap();
            for (message, (folder, draft)) in [first, second].iter().zip(folders.iter().zip(drafts))
            {
                conn.execute(
                    "UPDATE messages SET folder_id = ?1, is_draft = ?2 WHERE id = ?3",
                    params![folder, draft, message],
                )
                .unwrap();
            }
            let case = format!("{protocol} {folders:?}");
            let summary = get_summary(&conn, thread).unwrap().unwrap();
            assert_eq!(summary.rights, conversation, "{case}");
            let rows = get_message_summaries(&conn, &[first]).unwrap();
            assert_eq!(rows[0].rights, row, "{case}");
        }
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
        add_accounts(conn, accounts);
    }

    /// Accounts 2 to `accounts`, as [`seed_accounts`] adds them.
    fn add_accounts(conn: &Connection, accounts: i64) {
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

    /// To the timeline's end.
    const ALONG_THE_TIMELINE: PageFrom = PageFrom::Timeline { until: None };

    type Statement = (String, Vec<Box<dyn rusqlite::types::ToSql>>);

    fn conversations_sql(args: &ListArgs, from: PageFrom) -> Statement {
        page_ids_sql(
            args,
            thread_cursor(args),
            MailGrouping::Conversations,
            from,
            args.limit + 1,
        )
    }

    fn messages_sql(args: &ListArgs, cursor: Option<MessageCursor>, from: PageFrom) -> Statement {
        page_ids_sql(
            args,
            message_cursor(cursor),
            MailGrouping::Messages,
            from,
            args.limit + 1,
        )
    }

    /// What a page reads once it knows its rows.
    fn rows_sql(grouping: MailGrouping, ids: &[i64]) -> Statement {
        let (select, row) = match grouping {
            MailGrouping::Conversations => (SUMMARY_SELECT, "t"),
            MailGrouping::Messages => (MESSAGE_SUMMARY_SELECT, "m"),
        };
        let ids = ids.iter().map(i64::to_string).collect::<Vec<_>>();
        let sql = format!("{select} WHERE {row}.id IN ({})", ids.join(","));
        (sql, Vec::new())
    }

    /// Runs `sql` to its end. Returns the ids it listed and the steps the
    /// virtual machine took.
    fn listed_in_steps(conn: &Connection, (sql, bind): Statement) -> (Vec<i64>, i64) {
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

    /// A page's statement has the ids of the folders written in, not the
    /// queries for them, and lists the same mail.
    #[test]
    fn a_page_with_the_folder_ids_written_in_lists_the_same() {
        let conn = crate::db::repo::counts::tests::varied_mailbox();
        // Folders inside Trash and Spam, and an Archive divided by date.
        conn.execute_batch(
            "UPDATE accounts SET settings_json = json_set(settings_json, '$.archivedByDate', 1)
             WHERE id = 1;
             INSERT INTO folders (id, account_id, path, parent_id, delimiter) VALUES
             (30, 1, 'Trash/Old', 5, '/'), (31, 1, 'Trash/Old/Plans', 30, '/'),
             (32, 1, 'Junk/Lists', 4, '/'), (33, 1, 'Archive/2024', 3, '/'),
             (34, 1, 'Archive/2024/2024-05', 33, '/');
             UPDATE messages SET folder_id = 30 + id % 5 WHERE account_id = 1 AND id % 3 = 0;",
        )
        .unwrap();
        let mut lists = Vec::from(
            [
                View::All,
                View::Inbox,
                View::Starred,
                View::Snoozed,
                View::Sent,
                View::Drafts,
                View::Done,
                View::Trash,
                View::Spam,
            ]
            .map(scope),
        );
        for label in [20, 21] {
            let mut labelled = scope(View::All);
            labelled.tab = Some(TabFilter::ManualLabel(label));
            lists.push(labelled);
        }
        for by_date in [true, false] {
            if !by_date {
                conn.execute_batch("UPDATE accounts SET settings_json = '{}'")
                    .unwrap();
            }
            for list in &lists {
                for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
                    let from = PageFrom::Timeline { until: None };
                    let mut pages = vec![from];
                    pages.extend(HeldBy::of(list).map(PageFrom::HeldBy));
                    for from in pages {
                        let name = format!("{:?} {grouping:?} {from:?}", list.view);
                        let page = || page_ids_sql(list, None, grouping, from, 1_000);
                        let (sql, bind) = page();
                        let sql = crate::db::repo::folders::with_ids(&conn, sql).unwrap();
                        assert!(!sql.contains("WITH "), "{name}: {sql}");
                        let (found, _) = listed_in_steps(&conn, (sql, bind));
                        assert_eq!(found, listed_in_steps(&conn, page()).0, "{name}");
                    }
                }
            }
        }
    }

    /// SQLite prepares the statement for the rows of a page once, not again
    /// for each conversation it is asked about.
    #[test]
    fn the_statement_for_a_conversation_is_prepared_once() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        seed_inbox_mail(&conn, 1, 20, 1);
        for id in 1..=20 {
            assert_eq!(get_summary(&conn, id).unwrap().unwrap().id, id);
        }
        assert_eq!(get_summary(&conn, 21).unwrap().map(|row| row.id), None);
        let sql = format!("{SUMMARY_SELECT} WHERE t.id IN (SELECT value FROM json_each(?1))");
        let statement = conn.prepare_cached(&sql).unwrap();
        assert!(statement.get_status(rusqlite::StatementStatus::Run) >= 21);
        let again = statement.get_status(rusqlite::StatementStatus::RePrepare);
        assert_eq!(again, 0);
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
    /// all its account's mail. So did statistics from before the second
    /// account was added, for every account but the first. Read along the
    /// timeline, a list of accounts with little mail went through all the
    /// mail of the other accounts.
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
            "statistics from a store with one account",
            "statistics from a smaller store",
            "current statistics",
        ] {
            let conn = crate::db::testutil::conn();
            crate::db::testutil::seed_account(&conn);
            if statistics == "statistics from a store with one account" {
                seed_inbox_mail(&conn, 1, EARLIER, 1);
                conn.execute_batch("ANALYZE; DELETE FROM messages; DELETE FROM threads")
                    .unwrap();
            }
            add_accounts(&conn, EMPTY);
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
                    let check = |sql, grouping, expected: &[i64], page: &str| {
                        let (listed, mut steps) = listed_in_steps(&conn, sql);
                        assert_eq!(listed, expected, "{page} of {what}");
                        steps += listed_in_steps(&conn, rows_sql(grouping, &listed)).1;
                        let allowed = STEPS_A_ROW * expected.len().max(1) as i64;
                        assert!(steps <= allowed, "{steps} steps for {page} of {what}");
                    };
                    // A page asks for one row more, to know of a next page.
                    let first = &timeline[..timeline.len().min(PAGE + 1)];
                    let (threads, messages) = (MailGrouping::Conversations, MailGrouping::Messages);
                    check(
                        conversations_sql(&args(None), ALONG_THE_TIMELINE),
                        threads,
                        first,
                        "a page",
                    );
                    check(
                        messages_sql(&args(None), None, ALONG_THE_TIMELINE),
                        messages,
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
                    check(
                        conversations_sql(&args(Some(cursor)), ALONG_THE_TIMELINE),
                        threads,
                        second,
                        "a second page",
                    );
                    let cursor = MessageCursor {
                        date: 1000 * last,
                        message_id: last,
                    };
                    check(
                        messages_sql(&args(None), Some(cursor), ALONG_THE_TIMELINE),
                        messages,
                        second,
                        "a second page of the messages",
                    );
                }
            }
        }
    }

    /// The scheduled messages of the conversations are those Scheduled lists
    /// without conversations: drafts whose send waits, and mail in a server's
    /// Scheduled mailbox.
    #[test]
    fn a_conversations_scheduled_messages_are_those_scheduled_lists() {
        let conn = crate::db::repo::counts::tests::varied_mailbox();
        conn.execute_batch(
            "INSERT INTO pending_actions (account_id, kind, message_id, payload, created_at)
             SELECT account_id, 'send', id, json_object('scheduled', id % 3 > 0), 1
             FROM messages WHERE is_draft = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES (18, 1, 'Later', 'scheduled');
             UPDATE messages SET folder_id = 18 WHERE account_id = 1 AND id % 13 = 0;",
        )
        .unwrap();
        let everything = ListArgs {
            limit: 100_000,
            ..scope(View::Scheduled)
        };
        let page = messages_sql(&everything, None, ALONG_THE_TIMELINE);
        let mut listed = listed_in_steps(&conn, page).0;
        listed.sort_unstable();
        let threads = conn
            .prepare("SELECT id FROM threads")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<i64>>>()
            .unwrap();
        let mut found = Vec::new();
        for thread in threads {
            found.extend(scheduled_of(&conn, thread).unwrap());
        }
        found.sort_unstable();
        assert_eq!(found, listed);
        let drafts = "SELECT COUNT(*) FROM messages WHERE id = ?1 AND is_draft = 1";
        let is_draft = |id: &&i64| conn.query_row(drafts, [**id], |row| row.get(0)).unwrap();
        let drafts = listed.iter().filter(is_draft).count();
        assert!(0 < drafts && drafts < listed.len());
    }

    /// Every kind of list that something holds the mail of.
    fn held_scopes(folders: &[i64], manual: &[i64], auto: &[i64]) -> Vec<ListArgs> {
        let mut scopes = [
            View::Inbox,
            View::Starred,
            View::Snoozed,
            View::Scheduled,
            View::Sent,
            View::Drafts,
            View::Done,
            View::Trash,
            View::Spam,
        ]
        .map(scope)
        .into_iter()
        .collect::<Vec<_>>();
        let manual = manual.iter().map(|id| TabFilter::ManualLabel(*id));
        let auto = auto.iter().map(|id| TabFilter::AutoLabel(*id));
        for tab in [TabFilter::Important, TabFilter::Other]
            .into_iter()
            .chain(manual)
            .chain(auto)
        {
            for view in [View::Inbox, View::All] {
                scopes.push(ListArgs {
                    tab: Some(tab.clone()),
                    ..scope(view)
                });
            }
        }
        scopes.extend(folders.iter().map(|folder| ListArgs {
            folder_id: Some(*folder),
            ..scope(View::All)
        }));
        scopes
    }

    /// A list shows the same rows in the same order, whether it is read
    /// along the timeline or from what holds its mail.
    #[test]
    fn a_list_shows_the_same_from_what_holds_its_mail() {
        let conn = crate::db::repo::counts::tests::varied_mailbox();
        // Some mail nobody replied to in time, once without its message and
        // once without its conversation, mail linked to other folders, and
        // sends that wait, in Drafts and in a server's Scheduled mailbox.
        conn.execute_batch(
            "UPDATE messages SET message_id = 'mid-' || id;
             INSERT INTO reply_reminders (sync_id, account_id, message_id, remind_at, due_at,
                                          thread_id)
             SELECT printf('%032x', id), account_id, CASE WHEN id % 5 THEN message_id ELSE 'gone' END,
                    1, CASE WHEN id % 3 THEN 2 END, CASE WHEN id % 7 THEN thread_id END
             FROM messages WHERE id % 11 = 0
             ON CONFLICT DO NOTHING;
             INSERT INTO message_folders (message_id, folder_id)
             SELECT id, 1 + id % 10 FROM messages WHERE account_id = 1 AND id % 4 = 0;
             INSERT INTO pending_actions (account_id, kind, message_id, payload, created_at)
             SELECT account_id, 'send', id, json_object('scheduled', id % 3 > 0), 1
             FROM messages WHERE is_draft = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES (18, 1, 'Later', 'scheduled');
             UPDATE messages SET folder_id = 18 WHERE account_id = 1 AND id % 13 = 0;",
        )
        .unwrap();
        let mut shown = 0;
        for protocol in ["imap", "jmap"] {
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?1 WHERE id = 1",
                [protocol],
            )
            .unwrap();
            for asked in held_scopes(&[1, 4, 8, 14, 17], &[20, 21], &[1, 3]) {
                for (account_id, account_ids) in [
                    (None, None),
                    (Some(1), None),
                    (Some(2), None),
                    (None, Some(vec![1])),
                    (None, Some(vec![2, 1])),
                ] {
                    for order in [ListOrder::NewestFirst, ListOrder::OldestFirst] {
                        let args = |cursor, limit| ListArgs {
                            view: asked.view,
                            tab: asked.tab.clone(),
                            account_id,
                            account_ids: account_ids.clone(),
                            folder_id: asked.folder_id,
                            cursor,
                            limit,
                            order,
                        };
                        let ids = |sql| listed_in_steps(&conn, sql).0;
                        for held_by in HeldBy::of(&args(None, 1)) {
                            let what = format!("{:?} from {held_by:?}, {protocol}", asked.view);
                            let held = PageFrom::HeldBy(held_by);
                            let list = |cursor, limit, from| {
                                ids(conversations_sql(&args(cursor, limit), from))
                            };
                            let all = list(None, 1_000, ALONG_THE_TIMELINE);
                            assert_eq!(list(None, 1_000, held), all, "{what}");
                            shown += all.len();
                            // A page that starts past a row and ends before the last one.
                            if let Some(&row) = all.get(all.len() / 3) {
                                let time = row_time(&conn, MailGrouping::Conversations, row);
                                let last_message_at = time.unwrap().unwrap();
                                let cursor = Some(ThreadCursor {
                                    last_message_at,
                                    thread_id: row,
                                });
                                let along = list(cursor, 5, ALONG_THE_TIMELINE);
                                assert_eq!(list(cursor, 5, held), along, "{what}, past a row");
                                // All up to that row.
                                let until = Some((last_message_at, row));
                                let up_to = list(None, 1_000, PageFrom::Timeline { until });
                                assert_eq!(up_to[..], all[..=all.len() / 3], "{what}, up to a row");
                            }

                            let list = |cursor, limit, from| {
                                ids(messages_sql(&args(None, limit), cursor, from))
                            };
                            let all = list(None, 1_000, ALONG_THE_TIMELINE);
                            assert_eq!(list(None, 1_000, held), all, "messages of {what}");
                            shown += all.len();
                            if let Some(&row) = all.get(all.len() / 3) {
                                let time = row_time(&conn, MailGrouping::Messages, row);
                                let cursor = Some(MessageCursor {
                                    date: time.unwrap().unwrap(),
                                    message_id: row,
                                });
                                let along = list(cursor, 5, ALONG_THE_TIMELINE);
                                let from_held = list(cursor, 5, held);
                                assert_eq!(from_held, along, "messages of {what}, past a row");
                                let until = cursor.map(|last| (last.date, last.message_id));
                                let up_to = list(None, 1_000, PageFrom::Timeline { until });
                                assert_eq!(up_to[..], all[..=all.len() / 3], "messages of {what}");
                            }
                        }
                    }
                }
            }
        }
        assert!(shown > 10_000, "{shown} rows");
    }

    /// A page that its folder, label or tab can't fill takes the steps of the
    /// mail those hold, however much other mail there is. Along the timeline
    /// it went to the end of that.
    #[test]
    fn a_list_of_little_mail_does_not_read_the_rest() {
        const HELD: i64 = 12;
        for analyzed in [false, true] {
            let conn = crate::db::testutil::conn();
            seed_accounts(&conn, 1);
            seed_inbox_mail(&conn, 1, 6_000, 1);
            // Each list has a dozen of the oldest, from the id it is given
            // with below, and Spam has none.
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role) VALUES
                 (11, 1, 'Trash', 'trash'), (12, 1, 'Project', NULL), (13, 1, 'Junk', 'spam');
                 UPDATE messages SET folder_id = 11 WHERE id BETWEEN 1 AND 12;
                 UPDATE messages SET folder_id = 12 WHERE id BETWEEN 101 AND 112;
                 INSERT INTO labels (id, name, color, keyword, position, is_auto, scope, origin)
                 VALUES (20, 'Work', '#fff', 'Work', 0, 0, 'global', 'user');
                 INSERT INTO message_labels (message_id, label_id)
                 SELECT id, 20 FROM messages WHERE id BETWEEN 201 AND 212;
                 UPDATE threads SET routed_tab = 'label:1' WHERE id BETWEEN 301 AND 312;
                 UPDATE messages SET is_starred = 1 WHERE id BETWEEN 401 AND 412;
                 UPDATE threads SET starred_count = 1 WHERE id BETWEEN 401 AND 412;
                 INSERT INTO snoozes (thread_id, account_id, wake_at)
                 SELECT id, 1, 1 FROM threads WHERE id BETWEEN 501 AND 512;
                 UPDATE messages SET is_draft = 1 WHERE id BETWEEN 601 AND 612;
                 INSERT INTO pending_actions (account_id, kind, message_id, payload, created_at)
                 SELECT 1, 'send', id, json_object('scheduled', 1), 1
                 FROM messages WHERE id BETWEEN 601 AND 612;",
            )
            .unwrap();
            if analyzed {
                conn.execute_batch("ANALYZE").unwrap();
            }
            let tab = |view, tab| ListArgs {
                tab: Some(tab),
                ..scope(view)
            };
            let folder = ListArgs {
                folder_id: Some(12),
                ..scope(View::All)
            };
            let lists = [
                (scope(View::Trash), 1),
                (folder, 101),
                (tab(View::All, TabFilter::ManualLabel(20)), 201),
                (tab(View::Inbox, TabFilter::AutoLabel(1)), 301),
                (scope(View::Starred), 401),
                (scope(View::Snoozed), 501),
                (scope(View::Scheduled), 601),
                (scope(View::Spam), 0),
            ];
            for (list, first) in lists {
                let expected = if first == 0 {
                    Vec::new()
                } else {
                    (first..first + HELD).rev().collect::<Vec<_>>()
                };
                for account_id in [None, Some(1)] {
                    let args = ListArgs {
                        account_id,
                        tab: list.tab.clone(),
                        folder_id: list.folder_id,
                        ..scope(list.view)
                    };
                    for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
                        let (from, listed) = find_page(&conn, &args, None, grouping).unwrap();
                        assert_eq!(listed, expected, "{:?}", args.view);
                        assert!(matches!(from, PageFrom::HeldBy(_)), "{from:?}");
                        let (_, steps) = listed_in_steps(
                            &conn,
                            page_ids_sql(&args, None, grouping, from, args.limit + 1),
                        );
                        assert!(steps < 2_000, "{steps} steps for {:?}", args.view);
                    }
                }
            }
            // A list of no accounts shows none of it.
            let nobody = ListArgs {
                account_ids: Some(Vec::new()),
                ..scope(View::Starred)
            };
            assert!(list(&conn, &nobody).unwrap().threads.is_empty());
            assert!(
                list_messages(&conn, &nobody, None)
                    .unwrap()
                    .messages
                    .is_empty()
            );
        }
    }

    /// A page goes along the timeline while that is no slower than looking up
    /// all that its list holds.
    #[test]
    fn a_page_is_read_from_what_holds_its_mail_when_that_is_faster() {
        const LIMIT: i64 = 10;
        const MAIL: i64 = 4_000;
        const MOST: i64 = MAIL / ALL_FOR_ONE_HELD;
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        seed_inbox_mail(&conn, 1, MAIL, 1);
        conn.execute_batch("INSERT INTO folders (id, account_id, path) VALUES (12, 1, 'Project')")
            .unwrap();
        let folder = |order| ListArgs {
            folder_id: Some(12),
            limit: LIMIT,
            order,
            ..scope(View::All)
        };
        let found = |order, grouping| find_page(&conn, &folder(order), None, grouping).unwrap();
        // With the mail `ids` in the folder: where the first pages come from,
        // which show the newest and the oldest of it.
        let read_from = |ids: std::ops::Range<i64>, step: usize| {
            let ids = ids.step_by(step).collect::<Vec<_>>();
            conn.execute("UPDATE messages SET folder_id = 1", [])
                .unwrap();
            for id in &ids {
                conn.execute("UPDATE messages SET folder_id = 12 WHERE id = ?1", [id])
                    .unwrap();
            }
            let page = |ids: &mut dyn Iterator<Item = &i64>| {
                ids.take(LIMIT as usize + 1).copied().collect::<Vec<_>>()
            };
            let mut from = Vec::new();
            for (order, expected) in [
                (ListOrder::NewestFirst, page(&mut ids.iter().rev())),
                (ListOrder::OldestFirst, page(&mut ids.iter())),
            ] {
                for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
                    let (place, listed) = found(order, grouping);
                    assert_eq!(listed, expected, "{order:?}, {grouping:?}");
                    from.push(match place {
                        PageFrom::Timeline { until: None } => "timeline",
                        PageFrom::Timeline { until: Some(_) } => "timeline's start",
                        PageFrom::HeldBy(_) => "folder",
                    });
                }
            }
            assert_eq!((from[0], from[2]), (from[1], from[3]));
            (from[0], from[2])
        };
        let newest = MAIL + 1;
        // Mail that can't fill the page, wherever it is in the timeline.
        assert_eq!(read_from(newest - LIMIT..newest, 1), ("folder", "folder"));
        // Mail that fills it, at one end of the timeline.
        assert_eq!(
            read_from(newest - MOST..newest, 1),
            ("timeline's start", "folder")
        );
        // As much, all over the timeline.
        assert_eq!(
            read_from(1..newest, (MAIL / MOST) as usize),
            ("folder", "folder")
        );
        // More than that, all of it old.
        assert_eq!(read_from(1..MOST + 2, 1), ("timeline", "timeline's start"));
        // A later page goes on from the last row shown.
        let inbox = ListArgs {
            limit: LIMIT,
            ..scope(View::Inbox)
        };
        let next = (2_000 - LIMIT - 1..2_000).rev().collect::<Vec<_>>();
        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            let shown = Some((1_000 * 2_000, 2_000));
            let (from, listed) = find_page(&conn, &inbox, shown, grouping).unwrap();
            assert!(
                matches!(from, PageFrom::Timeline { until: Some(_) }),
                "{from:?}"
            );
            assert_eq!(listed, next);
        }
        // A timeline that ends before the lookups of all the folder holds
        // would, and one that ends before those of a page.
        for (left, held) in [
            (400, newest - 220..newest - 180),
            (150, newest - MOST..newest),
        ] {
            for gone in [
                "DELETE FROM messages WHERE id <= ?1",
                "DELETE FROM threads WHERE id <= ?1",
            ] {
                conn.execute(gone, [MAIL - left]).unwrap();
            }
            assert_eq!(read_from(held, 1), ("timeline", "timeline"));
        }
    }

    /// A list of accounts with little mail ends with their mail. It doesn't
    /// look up what an account it leaves out has.
    #[test]
    fn a_list_of_quiet_accounts_ends_with_their_mail() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 3);
        seed_inbox_mail(&conn, 1, 6_000, 1);
        // The inboxes hold less than a list looks up at most.
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path) VALUES (12, 1, 'Project');
             UPDATE messages SET folder_id = 12 WHERE id > 20;",
        )
        .unwrap();
        for (id, account) in [(6_001, 2), (6_002, 3), (6_003, 2)] {
            seed_inbox_conversation(&conn, id, account);
        }
        for order in [ListOrder::NewestFirst, ListOrder::OldestFirst] {
            for (accounts, mut expected) in [
                (vec![2, 3], vec![6_003, 6_002, 6_001]),
                (vec![2], vec![6_003, 6_001]),
            ] {
                if order == ListOrder::OldestFirst {
                    expected.reverse();
                }
                let args = ListArgs {
                    account_ids: Some(accounts),
                    order,
                    ..scope(View::Inbox)
                };
                for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
                    let (from, listed) = find_page(&conn, &args, None, grouping).unwrap();
                    assert_eq!(listed, expected, "{order:?}, {grouping:?}");
                    assert!(
                        matches!(from, PageFrom::Timeline { until: None }),
                        "{from:?}, {order:?}, {grouping:?}"
                    );
                }
            }
        }
    }

    /// Where a page takes its rows from more than one stretch of the
    /// timeline, each goes on where the last one ended.
    #[test]
    fn pages_go_on_where_they_got_to_in_the_timeline() {
        const MAIL: i64 = 4_000;
        const APART: i64 = 30;
        const LIMIT: i64 = 10;
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 1);
        seed_inbox_mail(&conn, 1, MAIL, 1);
        conn.execute_batch("INSERT INTO folders (id, account_id, path) VALUES (12, 1, 'Project')")
            .unwrap();
        conn.execute(
            "UPDATE messages SET folder_id = 12 WHERE id % ?1 = 0",
            [APART],
        )
        .unwrap();
        for order in [ListOrder::NewestFirst, ListOrder::OldestFirst] {
            let mut expected = (1..=MAIL / APART)
                .map(|nth| nth * APART)
                .collect::<Vec<_>>();
            if order == ListOrder::NewestFirst {
                expected.reverse();
            }
            let args = ListArgs {
                folder_id: Some(12),
                limit: LIMIT,
                order,
                ..scope(View::All)
            };
            for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
                let mut listed: Vec<i64> = Vec::new();
                loop {
                    let shown = listed.last().map(|id| (1_000 * id, *id));
                    let (_, mut page) = find_page(&conn, &args, shown, grouping).unwrap();
                    let more = page.len() as i64 > LIMIT;
                    page.truncate(LIMIT as usize);
                    listed.extend(page);
                    if !more {
                        break;
                    }
                }
                assert_eq!(listed, expected, "{order:?}, {grouping:?}");
            }
        }
    }

    /// In stores of the first versions, a conversation can hold a message of
    /// another account. A list of the conversation's account shows it by that
    /// message, however little the list holds.
    #[test]
    fn a_short_list_shows_conversations_with_mail_of_another_account() {
        let conn = crate::db::testutil::conn();
        seed_accounts(&conn, 2);
        seed_inbox_mail(&conn, 1, 2_000, 1);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES (12, 2, 'Sent', 'sent');
             UPDATE messages SET account_id = 2, folder_id = 12 WHERE id = 7;",
        )
        .unwrap();
        let sent = ListArgs {
            account_id: Some(1),
            ..scope(View::Sent)
        };
        let (from, listed) = find_page(&conn, &sent, None, MailGrouping::Conversations).unwrap();
        assert!(matches!(from, PageFrom::HeldBy(_)), "{from:?}");
        assert_eq!(listed, [7]);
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

        let args = ListArgs {
            account_id: Some(1),
            ..args
        };
        let plan = list_messages_query_plan(&conn, &args, first.next_cursor).unwrap();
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
            let args = ListArgs {
                account_id: Some(1),
                cursor: first.next_cursor,
                order,
                ..scope(View::Inbox)
            };
            query_plan(&conn, conversations_sql(&args, ALONG_THE_TIMELINE)).unwrap()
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
            let args = ListArgs {
                account_id: Some(1),
                order,
                ..scope(View::Inbox)
            };
            query_plan(&conn, messages_sql(&args, cursor, ALONG_THE_TIMELINE)).unwrap()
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
