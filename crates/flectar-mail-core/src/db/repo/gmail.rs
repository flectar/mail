use crate::error::Result;
use crate::models::now_ms;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, Default)]
pub struct SyncState {
    pub sync_cursor: Option<String>,
    pub history_id: Option<String>,
    pub history_page_token: Option<String>,
    pub generation: i64,
    pub full_started_at: Option<i64>,
    pub backfill_done: bool,
}

pub fn state(conn: &Connection, account_id: i64) -> Result<SyncState> {
    Ok(conn
        .query_row(
            "SELECT sync_cursor, history_id, history_page_token, generation,
                    full_started_at, backfill_done
             FROM gmail_sync_state WHERE account_id = ?1",
            params![account_id],
            |row| {
                Ok(SyncState {
                    sync_cursor: row.get(0)?,
                    history_id: row.get(1)?,
                    history_page_token: row.get(2)?,
                    generation: row.get(3)?,
                    full_started_at: row.get(4)?,
                    backfill_done: row.get::<_, i64>(5)? != 0,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

/// Whether the account's labels were read before.
pub fn has_labels(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM gmail_labels WHERE account_id = ?1)",
        [account_id],
        |row| row.get(0),
    )?)
}

/// The number of the last full sync that found any of the messages here.
const NEWEST_GENERATION: &str = "SELECT MAX(gmail_sync_generation) FROM messages
     WHERE account_id = ?1 AND gm_msgid IS NOT NULL";

/// Start a new authoritative scan. The profile watermark is captured before
/// message listing so history reconciliation closes the race with live mail.
/// Its number is one that no message here has yet, also after
/// [`expire_history`], as those that keep another one are gone from Gmail.
pub fn begin_full_sync(conn: &Connection, account_id: i64, history_id: &str) -> Result<i64> {
    let previous = state(conn, account_id)?;
    let newest: Option<i64> = conn.query_row(NEWEST_GENERATION, [account_id], |row| row.get(0))?;
    let newest = newest.unwrap_or_default().max(previous.generation);
    let generation = newest.saturating_add(1).max(1);
    conn.execute(
        "INSERT INTO gmail_sync_state (
             account_id, sync_cursor, history_id, history_page_token,
             generation, full_started_at, backfill_done, updated_at
         ) VALUES (?1, NULL, ?2, NULL, ?3, ?4, 0, ?4)
         ON CONFLICT(account_id) DO UPDATE SET
             sync_cursor = NULL,
             history_id = excluded.history_id,
             history_page_token = NULL,
             generation = excluded.generation,
             full_started_at = excluded.full_started_at,
             backfill_done = 0,
             updated_at = excluded.updated_at",
        params![account_id, history_id, generation, now_ms()],
    )?;
    Ok(generation)
}

/// No change to a message is on its way to Gmail.
const NOTHING_WAITS: &str = "NOT EXISTS (
    SELECT 1 FROM pending_actions pa
    WHERE pa.message_id = messages.id AND pa.state IN ('pending','inflight'))";

/// The ids on Gmail of the mail here that the full sync with the number
/// `generation` didn't find, each once, of what it looks at: mail from before
/// it began and since `cutoff`. Mail with a change on its way to Gmail stays
/// out.
pub fn unlisted(
    conn: &Connection,
    account_id: i64,
    generation: i64,
    started_at: i64,
    cutoff: Option<i64>,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT gm_msgid FROM messages
         WHERE account_id = ?1 AND gm_msgid IS NOT NULL
           AND COALESCE(gmail_sync_generation, 0) <> ?2
           AND COALESCE(internal_date, date) < ?3
           AND (?4 IS NULL OR COALESCE(internal_date, date) >= ?4)
           AND {NOTHING_WAITS}
         GROUP BY gm_msgid ORDER BY MIN(id)"
    ))?;
    let rows = stmt.query_map(params![account_id, generation, started_at, cutoff], |row| {
        row.get(0)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Takes away the messages with the `ids` on Gmail, which no longer has them,
/// but for those that the user changed meanwhile. A draft that was saved
/// meanwhile has another id by now. Returns their conversations.
pub fn remove_gone(conn: &Connection, account_id: i64, ids: &[String]) -> Result<Vec<i64>> {
    let gone = conn
        .prepare(&format!(
            "SELECT id, thread_id FROM messages
             WHERE account_id = ?1 AND gm_msgid IN (SELECT value FROM json_each(?2))
               AND {NOTHING_WAITS}"
        ))?
        .query_map(params![account_id, serde_json::to_string(ids)?], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, Option<i64>)>>>()?;
    let mut threads = std::collections::BTreeSet::new();
    let mut kept = Vec::new();
    for (id, thread_id) in gone {
        if super::messages::keep_unsaved(conn, id)? {
            kept.extend(thread_id);
        } else {
            super::messages::delete(conn, id)?;
        }
        threads.extend(thread_id);
    }
    for thread_id in kept {
        let there: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages
                            WHERE thread_id = ?1 AND gm_msgid IS NOT NULL)",
            params![thread_id],
            |row| row.get(0),
        )?;
        if !there {
            forget_conversation(conn, thread_id)?;
        }
    }
    for thread_id in &threads {
        super::threads::recompute(conn, *thread_id)?;
    }
    Ok(threads.into_iter().collect())
}

/// Forgets which of Gmail's conversations this one was, as it isn't there any
/// more. A draft that stays here and is saved again would name it.
pub fn forget_conversation(conn: &Connection, thread_id: i64) -> Result<()> {
    for sql in [
        "UPDATE threads SET gm_thrid = NULL WHERE id = ?1",
        "UPDATE messages SET gm_thrid = NULL WHERE thread_id = ?1 AND gm_msgid IS NULL",
    ] {
        conn.execute(sql, params![thread_id])?;
    }
    Ok(())
}

/// A page of the full sync with the number `generation` is stored, the last
/// one without `next_cursor`. Returns whether that full sync still counts: a
/// change of how much mail to keep starts another.
pub fn checkpoint_full_page(
    conn: &Connection,
    account_id: i64,
    generation: i64,
    next_cursor: Option<&str>,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE gmail_sync_state
         SET sync_cursor = ?3, backfill_done = (?3 IS NULL), updated_at = ?4
         WHERE account_id = ?1 AND generation = ?2",
        params![account_id, generation, next_cursor, now_ms()],
    )?;
    Ok(changed > 0)
}

pub fn checkpoint_history_page(
    conn: &Connection,
    account_id: i64,
    next_page_token: Option<&str>,
    completed_history_id: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE gmail_sync_state SET
             history_page_token = ?2,
             history_id = COALESCE(?3, history_id),
             updated_at = ?4
         WHERE account_id = ?1",
        params![account_id, next_page_token, completed_history_id, now_ms()],
    )?;
    Ok(())
}

/// Lists the conversations a page of the history names, with the messages it
/// added to each, and moves the history's cursor past the page: the
/// conversations are read from here on, and a sync that stops partway goes
/// on with those still listed (#897).
pub fn queue_history_page<'a>(
    conn: &mut Connection,
    account_id: i64,
    threads: impl IntoIterator<Item = (&'a String, &'a Vec<String>)>,
    next_page_token: Option<&str>,
    completed_history_id: Option<&str>,
) -> Result<()> {
    let tx = conn.transaction()?;
    {
        // A conversation still listed keeps the messages added before.
        let mut insert = tx.prepare(
            "INSERT INTO gmail_history_threads (account_id, thread_id, added)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id, thread_id) DO UPDATE SET added = (
                 SELECT json_group_array(value) FROM (
                     SELECT value FROM json_each(gmail_history_threads.added)
                     UNION SELECT value FROM json_each(excluded.added)
                     ORDER BY 1))",
        )?;
        for (thread_id, added) in threads {
            insert.execute(params![
                account_id,
                thread_id,
                serde_json::to_string(added)?
            ])?;
        }
    }
    checkpoint_history_page(&tx, account_id, next_page_token, completed_history_id)?;
    tx.commit()?;
    Ok(())
}

/// The conversations still to read of the history's pages, by conversation
/// id, and the messages the history added to them.
pub fn history_threads(conn: &Connection, account_id: i64) -> Result<Vec<(String, Vec<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT thread_id, added FROM gmail_history_threads
         WHERE account_id = ?1 ORDER BY thread_id",
    )?;
    let rows = stmt.query_map(params![account_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut threads = Vec::new();
    for row in rows {
        let (thread_id, added) = row?;
        threads.push((thread_id, serde_json::from_str(&added)?));
    }
    Ok(threads)
}

/// Whether any conversation of the history's pages is still to read.
pub fn any_history_thread(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM gmail_history_threads WHERE account_id = ?1)",
        params![account_id],
        |row| row.get(0),
    )?)
}

/// Lists the conversation of `message_id` with those the history names, so
/// the next pass through the history reads it as Gmail has it.
pub fn read_again(conn: &Connection, message_id: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO gmail_history_threads (account_id, thread_id)
         SELECT account_id, gm_thrid FROM messages WHERE id = ?1 AND gm_thrid IS NOT NULL",
        params![message_id],
    )?;
    Ok(())
}

/// The conversations are read and stored.
pub fn history_threads_read(
    conn: &Connection,
    account_id: i64,
    thread_ids: &[String],
) -> Result<()> {
    conn.execute(
        "DELETE FROM gmail_history_threads
         WHERE account_id = ?1 AND thread_id IN (SELECT value FROM json_each(?2))",
        params![account_id, serde_json::to_string(thread_ids)?],
    )?;
    Ok(())
}

/// The History API returns 404 when its start id has aged out. Keep local data
/// available, but restart an authoritative generation so stale rows can be
/// removed only after every replacement page has committed.
pub fn expire_history(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO gmail_sync_state (account_id, updated_at)
         VALUES (?1, ?2)
         ON CONFLICT(account_id) DO UPDATE SET
             sync_cursor = NULL, history_id = NULL, history_page_token = NULL,
             generation = 0, backfill_done = 0, full_started_at = NULL,
             count_history_id = NULL, updated_at = excluded.updated_at",
        params![account_id, now_ms()],
    )?;
    // The rescan reads every conversation anyway.
    conn.execute(
        "DELETE FROM gmail_history_threads WHERE account_id = ?1",
        params![account_id],
    )?;
    Ok(())
}

/// The Inbox folder and the history id to read its unread count at, when
/// the sync has caught up with the whole mail history, no conversation is
/// left to read, the mailbox changed since the count was last read, and no
/// action that changes counts is on its way to Gmail.
pub fn inbox_count_due(conn: &Connection, account_id: i64) -> Result<Option<(i64, String)>> {
    let due = conn
        .query_row(
            &format!(
                "SELECT f.id, s.history_id FROM gmail_sync_state s
                 JOIN folders f ON f.account_id = s.account_id AND f.role = 'inbox'
                 WHERE s.account_id = ?1 AND s.backfill_done AND s.history_page_token IS NULL
                   AND s.history_id IS NOT NULL
                   AND s.history_id IS NOT s.count_history_id
                   AND NOT EXISTS (SELECT 1 FROM gmail_history_threads t
                                   WHERE t.account_id = s.account_id)
                   AND NOT {}",
                super::actions::counts_settling_sql("?1")
            ),
            params![account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(due)
}

/// Records the Inbox's unread count on Gmail, read at `history_id`; returns
/// whether what is only on Gmail changed.
pub fn set_inbox_count(
    conn: &Connection,
    account_id: i64,
    inbox: i64,
    history_id: &str,
    unread: i64,
) -> Result<bool> {
    let changed = super::folders::set_server_unseen(conn, inbox, unread)?;
    conn.execute(
        "UPDATE gmail_sync_state SET count_history_id = ?2 WHERE account_id = ?1",
        params![account_id, history_id],
    )?;
    Ok(changed)
}

/// Whether all of a conversation on Gmail is here, but for mail that came in
/// since the last sync. Its first message then is, as a sync brings the newest
/// mail first. Gmail gives a conversation the id of its first message.
/// It doesn't promise to, so one that has another id counts as partly here.
pub fn conversation_is_here(conn: &Connection, thread_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM threads t
                        JOIN messages m ON m.account_id = t.account_id
                                       AND m.gm_msgid = t.gm_thrid
                        WHERE t.id = ?1 AND m.thread_id = t.id)",
        params![thread_id],
        |row| row.get(0),
    )?)
}

/// Puts `message_id` in `folder_ids` and in no other folder. Only what
/// changed is written, so a folder the message stays in keeps the time it
/// went there. Returns whether anything did.
pub fn set_message_folders(conn: &Connection, message_id: i64, folder_ids: &[i64]) -> Result<bool> {
    let mut changed = conn
        .prepare_cached(
            "DELETE FROM message_folders
             WHERE message_id = ?1 AND folder_id NOT IN (SELECT value FROM json_each(?2))",
        )?
        .execute(params![message_id, serde_json::to_string(folder_ids)?])?;
    for folder_id in folder_ids {
        changed += conn
            .prepare_cached(
                "INSERT OR IGNORE INTO message_folders (message_id, folder_id) VALUES (?1, ?2)",
            )?
            .execute(params![message_id, folder_id])?;
    }
    Ok(changed > 0)
}

/// Puts `message_id` under the labels `label_ids` and under no other that the
/// account has on Gmail. Returns whether that changed anything.
pub fn set_message_labels(
    conn: &Connection,
    account_id: i64,
    message_id: i64,
    label_ids: &[i64],
) -> Result<bool> {
    let mut changed = conn
        .prepare_cached(
            "DELETE FROM message_labels
             WHERE message_id = ?1
               AND label_id IN (SELECT local_label_id FROM gmail_labels WHERE account_id = ?2)
               AND label_id NOT IN (SELECT value FROM json_each(?3))",
        )?
        .execute(params![
            message_id,
            account_id,
            serde_json::to_string(label_ids)?
        ])?;
    for label_id in label_ids {
        changed += conn
            .prepare_cached(
                "INSERT OR IGNORE INTO message_labels (message_id, label_id) VALUES (?1, ?2)",
            )?
            .execute(params![message_id, label_id])?;
    }
    Ok(changed > 0)
}

/// The ids on Gmail of the labels that `message_id` has here, by the folders
/// it is in and the labels it is under.
pub fn labels_of_message(
    conn: &Connection,
    account_id: i64,
    message_id: i64,
) -> Result<std::collections::BTreeSet<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT provider_id FROM gmail_labels
             WHERE account_id = ?1
               AND (folder_id IN (SELECT folder_id FROM message_folders WHERE message_id = ?2)
                    OR local_label_id IN (SELECT label_id FROM message_labels
                                          WHERE message_id = ?2))",
        )?
        .query_map(params![account_id, message_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn provider_label_for_local(
    conn: &Connection,
    account_id: i64,
    local_label_id: i64,
) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT provider_id FROM gmail_labels
             WHERE account_id = ?1 AND local_label_id = ?2 LIMIT 1",
            params![account_id, local_label_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Whether the label `local_label_id`, which is new here, is still to be made
/// on Gmail.
pub fn label_is_to_come(conn: &Connection, account_id: i64, local_label_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM pending_actions
                            WHERE account_id = ?1 AND kind = 'gmail_label_create'
                              AND state IN ('pending', 'inflight')
                              AND json_extract(payload, '$.labelId') = ?2)",
        )?
        .query_row(params![account_id, local_label_id], |row| row.get(0))?)
}

/// The account's labels as they are here, to tell whether any is different
/// later.
pub fn stored_labels(conn: &Connection, account_id: i64) -> Result<String> {
    Ok(conn.query_row(
        "SELECT json_group_array(json_array(
             g.provider_id, g.name, g.kind, g.folder_id, g.local_label_id,
             g.background_color, g.text_color, g.list_visibility,
             f.path, f.role, l.name, l.color))
         FROM (SELECT * FROM gmail_labels WHERE account_id = ?1 ORDER BY provider_id) g
         LEFT JOIN folders f ON f.id = g.folder_id
         LEFT JOIN labels l ON l.id = g.local_label_id",
        [account_id],
        |row| row.get(0),
    )?)
}

/// The labels of a Gmail account with an edit made on this device that
/// hasn't reached Gmail yet, by their Gmail ids (#253).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PendingLabelEdits {
    /// Renamed or recolored.
    pub renamed: std::collections::HashSet<String>,
    /// Shown or hidden in the label list.
    pub list_visibility: std::collections::HashSet<String>,
}

pub fn pending_label_edits(conn: &Connection, account_id: i64) -> Result<PendingLabelEdits> {
    let mut stmt = conn.prepare(
        "SELECT kind, json_extract(payload, '$.providerId') FROM pending_actions
          WHERE account_id = ?1 AND state IN ('pending', 'inflight')
            AND kind IN ('gmail_label_update', 'gmail_label_list_visibility')",
    )?;
    let mut edits = PendingLabelEdits::default();
    let rows = stmt.query_map(params![account_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    for row in rows {
        let (kind, provider_id) = row?;
        let Some(provider_id) = provider_id else {
            continue;
        };
        if kind == "gmail_label_update" {
            edits.renamed.insert(provider_id);
        } else {
            edits.list_visibility.insert(provider_id);
        }
    }
    Ok(edits)
}

pub fn provider_label_for_folder(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT provider_id FROM gmail_labels
             WHERE account_id = ?1 AND folder_id = ?2 AND kind = 'user' LIMIT 1",
            params![account_id, folder_id],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn set_draft_ids(
    conn: &Connection,
    account_id: i64,
    gmail_message_id: &str,
    gmail_draft_id: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE messages SET gmail_draft_id = ?3
         WHERE account_id = ?1 AND gm_msgid = ?2",
        params![account_id, gmail_message_id, gmail_draft_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    #[test]
    fn full_and_history_checkpoints_are_durable() {
        let conn = testutil::conn();
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (1, 'me@gmail.com', 'gmail', 'oauth2', 'me@gmail.com',
                     'unused', 993, 'unused', 465, 0, 'gmail', '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        let generation = begin_full_sync(&conn, 1, "100").unwrap();
        assert_eq!(generation, 1);
        assert!(checkpoint_full_page(&conn, 1, generation, Some("page-2")).unwrap());
        let current = state(&conn, 1).unwrap();
        assert_eq!(current.sync_cursor.as_deref(), Some("page-2"));
        assert!(!current.backfill_done);

        checkpoint_full_page(&conn, 1, generation, None).unwrap();
        checkpoint_history_page(&conn, 1, Some("history-2"), None).unwrap();
        let current = state(&conn, 1).unwrap();
        assert!(current.backfill_done);
        assert_eq!(current.history_id.as_deref(), Some("100"));
        assert_eq!(current.history_page_token.as_deref(), Some("history-2"));

        checkpoint_history_page(&conn, 1, None, Some("200")).unwrap();
        let current = state(&conn, 1).unwrap();
        assert_eq!(current.history_id.as_deref(), Some("200"));
        assert!(current.history_page_token.is_none());

        expire_history(&conn, 1).unwrap();
        // A History API request that was already in flight can still finish
        // after the reset. Its stale checkpoint must not prevent the next
        // cycle from recognizing that a new full generation is required.
        checkpoint_history_page(&conn, 1, None, Some("stale-history")).unwrap();
        // Nor must that of the full sync before.
        assert!(!checkpoint_full_page(&conn, 1, generation, None).unwrap());
        let expired = state(&conn, 1).unwrap();
        assert_eq!(expired.generation, 0);
        assert!(!expired.backfill_done);
    }

    /// What the user did while Gmail was asked for a message counts: one with
    /// a change on its way stays, and so does a draft that was saved, which
    /// has another id by then (#1648).
    #[test]
    fn only_mail_as_gmail_was_asked_for_it_goes() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let ids = ["gone", "changed", "saved"].map(|id| {
            let (_, message) = testutil::seed_message(&conn, "ana@example.com", id, false);
            let sql = "UPDATE messages SET gm_msgid = ?2, internal_date = 1 WHERE id = ?1";
            conn.execute(sql, params![message, id]).unwrap();
            message
        });
        let asked = unlisted(&conn, 1, 7, 2, None).unwrap();
        assert_eq!(asked, ["gone", "changed", "saved"]);
        conn.execute(
            "INSERT INTO pending_actions (account_id, kind, message_id, created_at)
             VALUES (1, 'star', ?1, 0)",
            [ids[1]],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET gm_msgid = 'saved again' WHERE id = ?1",
            [ids[2]],
        )
        .unwrap();
        assert_eq!(remove_gone(&conn, 1, &asked).unwrap().len(), 1);
        let left = conn
            .prepare("SELECT id FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(left, ids[1..]);
    }

    /// A new full sync gets its number at once, however much mail is here.
    #[test]
    fn the_newest_generation_comes_from_its_index() {
        let conn = testutil::conn();
        let plan: String = conn
            .query_row(
                &format!("EXPLAIN QUERY PLAN {NEWEST_GENERATION}"),
                [1],
                |row| row.get(3),
            )
            .unwrap();
        assert!(plan.contains("idx_messages_gmail_generation"), "{plan}");
    }

    /// A page's conversations are listed as the cursor moves past the page,
    /// leave as they are read, and a rescan drops them (#897).
    #[test]
    fn the_historys_conversations_stay_listed_until_read() {
        let mut conn = testutil::conn();
        testutil::seed_account(&conn);
        let generation = begin_full_sync(&conn, 1, "100").unwrap();
        checkpoint_full_page(&conn, 1, generation, None).unwrap();
        let (a, b, c) = ("a".to_owned(), "b".to_owned(), "c".to_owned());
        let page = [(&b, vec!["m2".to_owned()]), (&a, vec![]), (&c, vec![])];
        queue_history_page(
            &mut conn,
            1,
            page.iter().map(|(thread, added)| (*thread, added)),
            None,
            Some("200"),
        )
        .unwrap();
        assert_eq!(state(&conn, 1).unwrap().history_id.as_deref(), Some("200"));
        history_threads_read(&conn, 1, std::slice::from_ref(&a)).unwrap();
        // Listed again, a conversation keeps what the history added before.
        let again = vec!["m3".to_owned()];
        queue_history_page(&mut conn, 1, [(&b, &again)], Some("next"), None).unwrap();
        assert_eq!(
            history_threads(&conn, 1).unwrap(),
            vec![
                (b.clone(), vec!["m2".to_owned(), "m3".to_owned()]),
                (c.clone(), vec![])
            ]
        );

        expire_history(&conn, 1).unwrap();
        assert!(history_threads(&conn, 1).unwrap().is_empty());
    }

    #[test]
    fn message_folder_memberships_replace_atomically() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, message_id) = testutil::seed_message(&conn, "a@test.dev", "one", false);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 1, 'Archive', 'archive')",
            [],
        )
        .unwrap();
        assert!(set_message_folders(&conn, message_id, &[1, 2]).unwrap());
        assert!(set_message_folders(&conn, message_id, &[2]).unwrap());
        assert!(!set_message_folders(&conn, message_id, &[2]).unwrap());
        let memberships: Vec<i64> = conn
            .prepare("SELECT folder_id FROM message_folders WHERE message_id = ?1")
            .unwrap()
            .query_map(params![message_id], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(memberships, vec![2]);
    }

    #[test]
    fn the_inbox_count_is_read_once_the_history_is_here_and_changed() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        // One of the Inbox's unread messages is kept here.
        let (_, kept) = testutil::seed_message(&conn, "a@test.dev", "Kept", false);
        let due = |conn: &Connection| inbox_count_due(conn, 1).unwrap();

        let generation = begin_full_sync(&conn, 1, "100").unwrap();
        assert_eq!(due(&conn), None, "history still downloading");
        checkpoint_full_page(&conn, 1, generation, None).unwrap();
        checkpoint_history_page(&conn, 1, Some("history-2"), None).unwrap();
        assert_eq!(due(&conn), None, "history pages left");
        checkpoint_history_page(&conn, 1, None, Some("200")).unwrap();
        assert_eq!(due(&conn), Some((1, "200".to_owned())));

        set_inbox_count(&conn, 1, 1, "200", 5).unwrap();
        assert_eq!(
            super::super::folders::server_only_unseen(&conn, &[1]).unwrap(),
            Some(4)
        );
        assert_eq!(due(&conn), None, "nothing changed since");
        checkpoint_history_page(&conn, 1, None, Some("300")).unwrap();
        assert_eq!(due(&conn), Some((1, "300".to_owned())));

        // Not while a conversation is to be read again, as after Gmail
        // refused to mark it read.
        conn.execute("UPDATE messages SET gm_thrid = 'thread'", [])
            .unwrap();
        read_again(&conn, kept).unwrap();
        assert_eq!(due(&conn), None);
        history_threads_read(&conn, 1, &["thread".to_owned()]).unwrap();
        assert_eq!(due(&conn), Some((1, "300".to_owned())));

        // Not while an action that changes counts is on its way.
        conn.execute(
            "INSERT INTO pending_actions (account_id, kind, created_at) VALUES (1, 'archive', 0)",
            [],
        )
        .unwrap();
        assert_eq!(due(&conn), None);
        conn.execute("DELETE FROM pending_actions", []).unwrap();

        // A full scan reads it again once done, even unchanged.
        set_inbox_count(&conn, 1, 1, "300", 5).unwrap();
        expire_history(&conn, 1).unwrap();
        let generation = begin_full_sync(&conn, 1, "300").unwrap();
        checkpoint_full_page(&conn, 1, generation, None).unwrap();
        assert_eq!(due(&conn), Some((1, "300".to_owned())));
    }
}
