//! What the user may do with mail, which the folders it is in decide (see
//! [`MailRights`](crate::models::MailRights)).

use super::accounts::IS_SHARED;
use crate::error::Result;
use crate::models::{MessageSummary, RowRights, ThreadSummary};
use rusqlite::{Connection, params};
use std::collections::HashMap;

/// Whether the message may be marked read and unread, which every folder it
/// is in has to allow (RFC 8621 section 2, `maySetSeen`).
pub fn can_mark_read(conn: &Connection, message_id: i64) -> Result<bool> {
    allowed_everywhere(conn, message_id, "can_mark_read")
}

/// Whether the message may be starred and labeled, which every folder it is
/// in has to allow (RFC 8621 section 2, `maySetKeywords`).
pub fn can_set_keywords(conn: &Connection, message_id: i64) -> Result<bool> {
    allowed_everywhere(conn, message_id, "can_set_keywords")
}

fn allowed_everywhere(conn: &Connection, message_id: i64, right: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT NOT EXISTS (SELECT 1 FROM messages m JOIN folders f ON f.id = m.folder_id
                                WHERE m.id = ?1 AND f.{right} = 0)
                AND NOT EXISTS (SELECT 1 FROM message_folders mf
                                JOIN folders f ON f.id = mf.folder_id
                                WHERE mf.message_id = ?1 AND f.{right} = 0)"
        ))?
        .query_row(params![message_id], |row| row.get(0))?)
}

/// Whether the message may go from the folders `before` to `after`: each one
/// it leaves has to let mail out, and each one it enters has to take it (RFC
/// 8621 section 2, `mayRemoveItems` and `mayAddItems`). A draft the server
/// doesn't have goes anywhere.
pub fn can_refile(
    conn: &Connection,
    message_id: i64,
    before: &[i64],
    after: &[i64],
) -> Result<bool> {
    let refuses = |folder: i64, right: &str| -> Result<bool> {
        Ok(conn
            .prepare_cached(&format!(
                "SELECT EXISTS (SELECT 1 FROM folders WHERE id = ?1 AND {right} = 0)"
            ))?
            .query_row(params![folder], |row| row.get(0))?)
    };
    for &left in before {
        if !after.contains(&left) && refuses(left, "can_remove_mail")? {
            return is_only_here(conn, message_id);
        }
    }
    for &entered in after {
        if !before.contains(&entered) && refuses(entered, "can_add_mail")? {
            return is_only_here(conn, message_id);
        }
    }
    Ok(true)
}

/// Whether the message is a draft its JMAP server doesn't have.
fn is_only_here(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages
                        WHERE id = ?1 AND is_draft = 1 AND jmap_id IS NULL)",
        params![message_id],
        |row| row.get(0),
    )?)
}

/// Set what conversations allow, whose rows come with everything allowed.
pub(super) fn limit_threads(conn: &Connection, rows: &mut [ThreadSummary]) -> Result<()> {
    limit_rows(conn, "thread_id", rows, |row| {
        (row.account_id, row.id, &mut row.rights)
    })
}

/// Set what messages allow, whose rows come with everything allowed.
pub(super) fn limit_messages(conn: &Connection, rows: &mut [MessageSummary]) -> Result<()> {
    limit_rows(conn, "id", rows, |row| {
        (row.account_id, row.id, &mut row.rights)
    })
}

/// What the user may do with one message.
pub fn of_message(conn: &Connection, account_id: i64, message_id: i64) -> Result<RowRights> {
    let mut row = [(account_id, message_id, RowRights::ALL)];
    limit_rows(conn, "id", &mut row, |row| (row.0, row.1, &mut row.2))?;
    Ok(row[0].2)
}

/// What the user may do with mail of an account whose folders let it out and
/// allow it to be marked.
pub fn of_account(conn: &Connection, account_id: i64) -> Result<RowRights> {
    Ok(limited_accounts(conn)?
        .remove(&account_id)
        .unwrap_or(RowRights::ALL))
}

/// Set the rights of list rows, each given by its account, its value in the
/// messages' column `key`, and where its rights go. Mail of accounts without
/// limits, as nearly all are, isn't looked at.
fn limit_rows<T>(
    conn: &Connection,
    key: &str,
    rows: &mut [T],
    parts: impl Fn(&mut T) -> (i64, i64, &mut RowRights),
) -> Result<()> {
    let accounts = limited_accounts(conn)?;
    if accounts.is_empty() {
        return Ok(());
    }
    let limited = rows
        .iter_mut()
        .map(parts)
        .filter_map(|(account, id, rights)| Some((accounts.get(&account)?, id, rights)))
        .collect::<Vec<_>>();
    if limited.is_empty() {
        return Ok(());
    }
    let ids = limited.iter().map(|(_, id, _)| *id).collect::<Vec<_>>();
    // Mail thrown away leaves every folder it is in, and archived mail the
    // Inbox or Drafts, or where it is in neither, the folder it is in. Which
    // folder a move takes it out of depends on the list it is shown in, so
    // there any that lets it go will do. Unread mail is what gets marked read.
    // Mail in no folder yet, such as a new draft, has nothing to limit it.
    let folders = conn
        .prepare_cached(&format!(
            "WITH filed(item, message, is_read, goes, role, mark_read, set_keywords) AS (
                 SELECT m.{key}, m.id, m.is_read,
                        f.can_remove_mail OR m.is_draft = 1 AND m.jmap_id IS NULL,
                        f.role, f.can_mark_read, f.can_set_keywords
                 FROM messages m JOIN folders f
                   ON f.id = m.folder_id
                      OR f.id IN (SELECT folder_id FROM message_folders WHERE message_id = m.id)
                 WHERE m.{key} IN (SELECT value FROM json_each(?1)))
             SELECT item, MAX(any_goes), MAX(all_go), COALESCE(MAX(inbox_goes), MAX(any_goes)),
                    COALESCE(MAX(CASE WHEN is_read = 0 THEN mark_read END), MAX(mark_read)),
                    MAX(set_keywords)
             FROM (
                 SELECT item, is_read, MAX(goes) AS any_goes, MIN(goes) AS all_go,
                        MIN(CASE WHEN role IN ('inbox', 'drafts') THEN goes END) AS inbox_goes,
                        MIN(mark_read) AS mark_read, MIN(set_keywords) AS set_keywords
                 FROM filed GROUP BY message)
             GROUP BY item"
        ))?
        .query_map(params![serde_json::to_string(&ids)?], |row| {
            let rights = RowRights {
                remove: row.get(1)?,
                trash: row.get(2)?,
                spam: row.get(2)?,
                archive: row.get(3)?,
                mark_read: row.get(4)?,
                set_keywords: row.get(5)?,
                ..RowRights::ALL
            };
            Ok((row.get(0)?, rights))
        })?
        .collect::<rusqlite::Result<HashMap<i64, RowRights>>>()?;
    for (account, id, rights) in limited {
        let folders = folders.get(&id).copied().unwrap_or(RowRights::ALL);
        *rights = RowRights {
            archive: account.archive && folders.archive,
            spam: account.spam && folders.spam,
            trash: account.trash && folders.trash,
            edit_drafts: account.edit_drafts,
            ..folders
        };
    }
    Ok(())
}

/// The accounts that limit what the user may do with their mail, with the
/// limits all of an account's mail has: whether it can go to Archive, Spam
/// and Trash, and whether drafts can be edited. In an account of the user's
/// own that has no such folder it still seems to go there, and doing so tells
/// them. A shared mailbox shows only what its owner shares, so there it can't.
fn limited_accounts(conn: &Connection) -> Result<HashMap<i64, RowRights>> {
    let mut accounts = conn
        .prepare_cached(&format!(
            "SELECT account, everything,
                    COALESCE(archive, all_mail, NOT shared), COALESCE(spam, NOT shared),
                    COALESCE(trash, NOT shared), sends
             FROM (
                 SELECT f.account_id AS account, {IS_SHARED} AS shared,
                        NOT COALESCE(json_extract(a.settings_json, '$.receivesOnly'), 0) AS sends,
                        MIN(f.can_remove_mail AND f.can_mark_read AND f.can_set_keywords)
                          AS everything,
                        MAX(CASE f.role WHEN 'archive' THEN f.can_add_mail END) AS archive,
                        MAX(CASE f.role WHEN 'all' THEN f.can_add_mail END) AS all_mail,
                        MAX(CASE f.role WHEN 'spam' THEN f.can_add_mail END) AS spam,
                        MAX(CASE f.role WHEN 'trash' THEN f.can_add_mail END) AS trash
                 FROM accounts a JOIN folders f ON f.account_id = a.id
                 WHERE a.mail_protocol = 'jmap' AND f.jmap_id IS NOT NULL
                   AND (f.selectable = 1 OR f.can_add_mail = 1) AND f.missing_on_server = 0
                 GROUP BY f.account_id)"
        ))?
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                RowRights {
                    archive: row.get(2)?,
                    spam: row.get(3)?,
                    trash: row.get(4)?,
                    edit_drafts: row.get(5)?,
                    ..RowRights::ALL
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<(i64, bool, RowRights)>>>()?;
    accounts.retain(|(_, everything, rights)| !everything || *rights != RowRights::ALL);
    Ok(accounts
        .into_iter()
        .map(|(account, _, rights)| (account, rights))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    /// A message in folders 1, its home, and 2. It isn't in folder 3.
    fn filed_twice() -> (Connection, i64) {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path) VALUES (2, 1, 'Project'), (3, 1, 'Other')",
            [],
        )
        .unwrap();
        let (_, message) = testutil::seed_message(&conn, "ana@example.org", "Plans", false);
        crate::repo::gmail::set_message_folders(&conn, message, &[1, 2]).unwrap();
        (conn, message)
    }

    fn allow(conn: &Connection, folder: i64, right: &str, allowed: bool) {
        conn.execute(
            &format!("UPDATE folders SET {right} = ?2 WHERE id = ?1"),
            params![folder, allowed],
        )
        .unwrap();
    }

    #[test]
    fn mail_is_marked_as_every_folder_it_is_in_allows() {
        type May = fn(&Connection, i64) -> Result<bool>;
        let (conn, message) = filed_twice();
        let marks: [(&str, May); 2] = [
            ("can_mark_read", can_mark_read),
            ("can_set_keywords", can_set_keywords),
        ];
        for (right, may) in marks {
            for (folder, still_may) in [(1, false), (2, false), (3, true)] {
                assert!(may(&conn, message).unwrap(), "{right}");
                allow(&conn, folder, right, false);
                assert_eq!(may(&conn, message).unwrap(), still_may, "{right}, {folder}");
                allow(&conn, folder, right, true);
            }
        }
    }

    #[test]
    fn mail_is_filed_as_the_folders_it_leaves_and_enters_allow() {
        let (conn, message) = filed_twice();
        let may =
            |before: &[i64], after: &[i64]| can_refile(&conn, message, before, after).unwrap();
        assert!(may(&[1, 2], &[3]));
        allow(&conn, 1, "can_remove_mail", false);
        assert!(!may(&[1, 2], &[3]));
        assert!(!may(&[1, 2], &[]));
        assert!(may(&[1, 2], &[1, 3]), "it stays in folder 1");
        allow(&conn, 3, "can_add_mail", false);
        assert!(!may(&[2], &[3]));
        assert!(may(&[2, 3], &[3]), "it was in folder 3 before");

        // A draft is the server's to keep once it has it.
        for (jmap_id, only_here) in [(None, true), (Some("draft"), false)] {
            conn.execute(
                "UPDATE messages SET is_draft = 1, jmap_id = ?2 WHERE id = ?1",
                params![message, jmap_id],
            )
            .unwrap();
            assert_eq!(may(&[1, 2], &[3]), only_here);
        }
    }

    /// Account 1 as a JMAP one: with an Inbox and an Archive, a Spam and a
    /// Trash folder, 1 to 4, and folder 5 without a role. `shared` says
    /// whether someone else shares it.
    fn jmap_account(shared: bool) -> Connection {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES
                 (2, 1, 'Archive', 'archive'), (3, 1, 'Junk', 'spam'),
                 (4, 1, 'Trash', 'trash'), (5, 1, 'Project', NULL);
             UPDATE folders SET jmap_id = 'folder-' || id;",
        )
        .unwrap();
        if shared {
            conn.execute(
                "UPDATE accounts SET settings_json = json_set(settings_json,
                     '$.connection.oauthLoginEmail', 'me@example.org')",
                [],
            )
            .unwrap();
        }
        conn
    }

    /// What conversation `thread` allows, which every way to read its row
    /// agrees on.
    fn of_thread(conn: &Connection, thread: i64) -> RowRights {
        use crate::repo::threads;
        let rights = threads::get_summary(conn, thread).unwrap().unwrap().rights;
        assert_eq!(
            threads::get_summaries(conn, &[thread]).unwrap()[0].rights,
            rights
        );
        let args = threads::ListArgs {
            view: crate::models::View::All,
            tab: None,
            account_id: None,
            account_ids: None,
            folder_id: None,
            cursor: None,
            limit: 10,
            order: Default::default(),
        };
        let page = threads::list(conn, &args).unwrap();
        let listed = page.threads.iter().find(|row| row.id == thread);
        assert_eq!(listed.unwrap().rights, rights);
        rights
    }

    #[test]
    fn a_row_allows_what_any_of_its_messages_does() {
        let conn = jmap_account(false);
        let (thread, first) = testutil::seed_message(&conn, "ana@example.org", "Plans", false);
        crate::repo::gmail::set_message_folders(&conn, first, &[1, 5]).unwrap();
        assert_eq!(of_thread(&conn, thread), RowRights::ALL);

        // One of the folders keeps it. It can still leave the Inbox for the
        // Archive or another folder, but throwing it away and marking it take
        // both.
        for right in ["can_remove_mail", "can_mark_read", "can_set_keywords"] {
            allow(&conn, 5, right, false);
        }
        let leaves_inbox = RowRights {
            spam: false,
            trash: false,
            mark_read: false,
            set_keywords: false,
            ..RowRights::ALL
        };
        assert_eq!(of_thread(&conn, thread), leaves_inbox);
        assert_eq!(of_message(&conn, 1, first).unwrap(), leaves_inbox);

        // It can leave the other instead.
        allow(&conn, 1, "can_remove_mail", false);
        allow(&conn, 5, "can_remove_mail", true);
        let leaves_other = RowRights {
            archive: false,
            ..leaves_inbox
        };
        assert_eq!(of_thread(&conn, thread), leaves_other);

        // Neither lets it go.
        allow(&conn, 5, "can_remove_mail", false);
        let nothing = RowRights {
            archive: false,
            spam: false,
            trash: false,
            remove: false,
            mark_read: false,
            set_keywords: false,
            edit_drafts: true,
            unsent: false,
        };
        assert_eq!(of_thread(&conn, thread), nothing);

        // An answer in the Archive has no limits, so the conversation allows
        // what that does. Archiving is for the first message alone, which can't
        // leave the Inbox.
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read)
             VALUES (?1, 1, 2, 9, 'answer', 'Re: Plans', 'ben@example.org', 2000, 0)",
            [thread],
        )
        .unwrap();
        let answer = conn.last_insert_rowid();
        crate::repo::threads::recompute(&conn, thread).unwrap();
        let answered = RowRights {
            archive: false,
            ..RowRights::ALL
        };
        assert_eq!(of_thread(&conn, thread), answered);
        let rows = crate::repo::threads::get_message_summaries(&conn, &[first, answer]).unwrap();
        assert_eq!(rows[0].rights, nothing);
        assert_eq!(rows[1].rights, RowRights::ALL);
    }

    #[test]
    fn a_conversation_is_marked_read_where_its_unread_mail_can_be() {
        let conn = jmap_account(false);
        let (thread, read) = testutil::seed_message(&conn, "ana@example.org", "Plans", false);
        let (_, unread) = testutil::seed_message(&conn, "ben@example.org", "Re: Plans", false);
        conn.execute_batch(&format!(
            "UPDATE messages SET thread_id = {thread};
             UPDATE messages SET is_read = 1 WHERE id = {read};
             UPDATE messages SET folder_id = 5 WHERE id = {unread};"
        ))
        .unwrap();
        allow(&conn, 5, "can_mark_read", false);
        assert!(!of_thread(&conn, thread).mark_read);
        assert!(of_message(&conn, 1, read).unwrap().mark_read);
        // Once all of it is read, any of it can be marked unread.
        conn.execute("UPDATE messages SET is_read = 1", []).unwrap();
        assert!(of_thread(&conn, thread).mark_read);
    }

    #[test]
    fn mail_goes_only_to_folders_that_take_it() {
        for shared in [false, true] {
            let conn = jmap_account(shared);
            let (thread, message) =
                testutil::seed_message(&conn, "ana@example.org", "Plans", false);
            assert_eq!(of_thread(&conn, thread), RowRights::ALL);
            for (folder, taken) in [
                (
                    2,
                    RowRights {
                        archive: false,
                        ..RowRights::ALL
                    },
                ),
                (
                    3,
                    RowRights {
                        spam: false,
                        ..RowRights::ALL
                    },
                ),
                (
                    4,
                    RowRights {
                        trash: false,
                        ..RowRights::ALL
                    },
                ),
            ] {
                allow(&conn, folder, "can_add_mail", false);
                assert_eq!(of_thread(&conn, thread), taken);
                assert_eq!(of_message(&conn, 1, message).unwrap(), taken);
                assert_eq!(of_account(&conn, 1).unwrap(), taken);
                allow(&conn, folder, "can_add_mail", true);

                // What a shared mailbox doesn't show isn't there to take
                // mail. The user's own account tells them instead.
                let shown = |shown: bool| {
                    conn.execute(
                        "UPDATE folders SET jmap_id = CASE WHEN ?2 THEN 'folder-' || id END
                         WHERE id = ?1",
                        params![folder, shown],
                    )
                    .unwrap();
                };
                shown(false);
                let missing = if shared { taken } else { RowRights::ALL };
                assert_eq!(of_thread(&conn, thread), missing);
                shown(true);

                // One may take mail without showing it.
                crate::repo::folders::keep_as_container(&conn, folder).unwrap();
                assert_eq!(of_thread(&conn, thread), RowRights::ALL);
            }
            assert_eq!(of_account(&conn, 1).unwrap(), RowRights::ALL);
        }
    }

    #[test]
    fn archived_mail_goes_to_all_mail_only_without_an_archive() {
        let conn = jmap_account(false);
        let role = |folder: i64, role: Option<&str>| {
            conn.execute(
                "UPDATE folders SET role = ?2 WHERE id = ?1",
                params![folder, role],
            )
            .unwrap();
        };
        role(5, Some("all"));
        allow(&conn, 2, "can_add_mail", false);
        assert!(!of_account(&conn, 1).unwrap().archive);
        role(2, None);
        assert_eq!(of_account(&conn, 1).unwrap(), RowRights::ALL);
    }

    #[test]
    fn a_draft_the_server_does_not_have_can_leave_its_folder() {
        let conn = jmap_account(false);
        let (_, draft) = testutil::seed_message(&conn, "me@example.org", "Plans", false);
        allow(&conn, 1, "can_remove_mail", false);
        for (jmap_id, leaves) in [(Some("draft"), false), (None, true)] {
            conn.execute(
                "UPDATE messages SET is_draft = 1, jmap_id = ?2 WHERE id = ?1",
                params![draft, jmap_id],
            )
            .unwrap();
            assert_eq!(of_message(&conn, 1, draft).unwrap().remove, leaves);
        }
    }

    #[test]
    fn drafts_stay_as_they_are_where_the_user_cant_send() {
        let conn = jmap_account(true);
        let (thread, message) = testutil::seed_message(&conn, "ana@example.org", "Plans", false);
        for sends in [false, true] {
            conn.execute(
                "UPDATE accounts SET settings_json = json_set(settings_json, '$.receivesOnly',
                     json(CASE WHEN ?1 THEN 'false' ELSE 'true' END))",
                [sends],
            )
            .unwrap();
            let rights = RowRights {
                edit_drafts: sends,
                ..RowRights::ALL
            };
            assert_eq!(of_thread(&conn, thread), rights);
            assert_eq!(of_message(&conn, 1, message).unwrap(), rights);
        }
    }
}
