//! How each mail list shows its mail: the columns of its table, or nothing for
//! the list without columns. What the app writes there is kept as it is, by
//! the app's key for the list.
use crate::error::Result;
use crate::models::ListOwner;
use rusqlite::{Connection, params};

/// The key of the row for every list without one of its own.
const EVERY_LIST: &str = "";

/// What the lists show, each by its key. An empty key is for every list that
/// isn't here.
pub fn all(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT list_key, columns FROM list_columns ORDER BY list_key")?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Show the list with `key` with `columns`. `owner` is what the list belongs
/// to, which takes them with it when it goes.
pub fn set(conn: &Connection, key: &str, owner: ListOwner, columns: &str) -> Result<()> {
    let (account_id, folder_id, label_id) = match owner {
        ListOwner::Unified => (None, None, None),
        ListOwner::Account(id) => (Some(id), None, None),
        ListOwner::Folder(id) => (None, Some(id), None),
        ListOwner::Label(id) => (None, None, Some(id)),
    };
    conn.execute(
        "INSERT INTO list_columns (list_key, columns, account_id, folder_id, label_id)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(list_key) DO UPDATE SET
           columns = excluded.columns,
           account_id = excluded.account_id,
           folder_id = excluded.folder_id,
           label_id = excluded.label_id",
        params![key, columns, account_id, folder_id, label_id],
    )?;
    Ok(())
}

/// Show every list with `columns`, those that come later too.
pub fn set_every(conn: &mut Connection, columns: &str) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM list_columns", [])?;
    set(&tx, EVERY_LIST, ListOwner::Unified, columns)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    fn saved(conn: &Connection) -> Vec<(String, String)> {
        all(conn).unwrap()
    }

    fn pair(key: &str, columns: &str) -> (String, String) {
        (key.to_owned(), columns.to_owned())
    }

    #[test]
    fn each_list_keeps_its_own_columns_until_all_show_the_same() {
        let mut conn = testutil::conn();
        testutil::seed_account(&conn);
        set(&conn, "Folder:1", ListOwner::Folder(1), "sender,subject").unwrap();
        set(&conn, "Unified Inbox", ListOwner::Unified, "subject,date").unwrap();
        set(&conn, "Folder:1", ListOwner::Folder(1), "subject").unwrap();
        assert_eq!(
            saved(&conn),
            [
                pair("Folder:1", "subject"),
                pair("Unified Inbox", "subject,date")
            ]
        );

        set_every(&mut conn, "subject,size").unwrap();
        // A list can show its mail without columns while the others have them.
        set(&conn, "Folder:1", ListOwner::Folder(1), "").unwrap();
        assert_eq!(
            saved(&conn),
            [pair("", "subject,size"), pair("Folder:1", "")]
        );
    }

    #[test]
    fn columns_go_with_the_folder_label_or_account_they_belong_to() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Projects', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO labels (id, name, color, keyword, position, is_auto)
             VALUES (50, 'Travel', '#000000', 'travel', 50, 0)",
            [],
        )
        .unwrap();
        for (key, owner) in [
            ("Folder:2", ListOwner::Folder(2)),
            ("GlobalLabel:50", ListOwner::Label(50)),
            ("Account:1:Sent", ListOwner::Account(1)),
            ("Unified Sent", ListOwner::Unified),
        ] {
            set(&conn, key, owner, "subject").unwrap();
        }

        conn.execute("DELETE FROM folders WHERE id = 2", [])
            .unwrap();
        conn.execute("DELETE FROM labels WHERE id = 50", [])
            .unwrap();
        conn.execute("DELETE FROM accounts WHERE id = 1", [])
            .unwrap();
        assert_eq!(saved(&conn), [pair("Unified Sent", "subject")]);
        assert!(set(&conn, "Folder:2", ListOwner::Folder(2), "subject").is_err());
    }
}
