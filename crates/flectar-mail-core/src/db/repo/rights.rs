//! What the user may do with mail, which the folders it is in decide (see
//! [`MailRights`](crate::models::MailRights)).

use crate::error::Result;
use rusqlite::{Connection, params};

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
}
