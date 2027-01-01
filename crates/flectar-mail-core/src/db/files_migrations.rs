//! Independent, versioned metadata store for remote files. Mail attachments
//! remain owned by the mail database and are never copied into this schema.
use crate::error::{CoreError, Result};
use rusqlite::Connection;
const MIGRATIONS: &[&str] = &[
    include_str!("migrations/files_001.sql"),
    include_str!("migrations/files_002.sql"),
    include_str!("migrations/files_003.sql"),
    include_str!("migrations/files_004.sql"),
    include_str!("migrations/files_005.sql"),
];
pub const LATEST_VERSION: i64 = MIGRATIONS.len() as i64;
pub fn run(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > LATEST_VERSION {
        return Err(CoreError::Other(
            "Files database was created by a newer application.".into(),
        ));
    }
    // As the mail store's schema has it.
    super::add_search_text(conn)?;
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let target = (index + 1) as i64;
        if target == 4 {
            super::migrations::rebuild_tables(conn, "Files", target, |tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })?;
        } else {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", target)?;
            tx.commit()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_kept_before_are_found_by_the_words_inside_them() {
        let mut conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch(
            "INSERT INTO connections (account_id, settings_json, updated_at) VALUES (1, '{}', 0);
             INSERT INTO spaces (id, account_id, remote_id, name, protocol)
             VALUES (1, 1, 'space', 'Files', 'dav');
             INSERT INTO nodes (space_id, remote_id, name, node_json)
             VALUES (1, 'a', '十二月会议.pdf', '{}'), (1, 'b', 'Report.pdf', '{}');",
        )
        .unwrap();
        let found = |conn: &Connection, words: &str| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM nodes_fts WHERE nodes_fts MATCH ?1",
                [crate::search::starting(words)],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(found(&conn, "会议"), 0);
        run(&mut conn).unwrap();
        assert_eq!((found(&conn, "会议"), found(&conn, "report")), (1, 1));
        conn.execute("UPDATE nodes SET name = '会議の資料.pdf'", [])
            .unwrap();
        assert_eq!((found(&conn, "資料"), found(&conn, "report")), (2, 0));
    }

    /// From before the search could look inside names, and from after.
    #[test]
    fn allowing_onedrive_keeps_every_storage_and_the_search() {
        for from in [2, 3] {
            allowing_onedrive_keeps_all(from);
        }
    }

    fn allowing_onedrive_keeps_all(from: usize) {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        crate::db::add_search_text(&conn).unwrap();
        for sql in &MIGRATIONS[..from] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", from as i64)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO connections VALUES(1,'{}','b',0);
             INSERT INTO spaces VALUES(4,1,'a','A','jmap','s1',7),(9,1,'b','B','dav',NULL,NULL);
             INSERT INTO nodes(space_id,remote_id,name,node_json) VALUES(4,'n','Budget','{}'),(4,'m','十二月会议.pdf','{}');
             INSERT INTO collections(space_id,parent_id,synced_at) VALUES(9,'',1);
             INSERT INTO operations(account_id,space_id,action,payload_json,state,created_at,updated_at) VALUES(1,9,'upload','{}','queued',0,0);
             INSERT INTO content_cache(space_id,remote_id,validator,relative_path,byte_size,accessed_at,pinned) VALUES(4,'n','v','p',3,0,1);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        for (table, rows) in [
            ("spaces WHERE id=4 AND state='s1' AND last_synced_at=7", 1),
            ("spaces", 2),
            ("nodes WHERE space_id=4", 2),
            ("nodes_fts WHERE nodes_fts MATCH 'budget'", 1),
            ("collections WHERE space_id=9", 1),
            ("operations WHERE space_id=9 AND state='queued'", 1),
            ("content_cache WHERE space_id=4 AND pinned=1", 1),
            ("pragma_foreign_key_check", 0),
        ] {
            assert_eq!(
                count(&format!("SELECT count(*) FROM {table}")),
                rows,
                "{table}, from step {from}"
            );
        }
        // A word inside a name is found, also after the file is renamed.
        let found = |words: &str| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM nodes_fts WHERE nodes_fts MATCH ?1",
                [crate::search::starting(words)],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!((found("会议"), found("資料")), (1, 0), "from step {from}");
        conn.execute(
            "UPDATE nodes SET name='会議の資料.pdf' WHERE remote_id='m'",
            [],
        )
        .unwrap();
        assert_eq!((found("会议"), found("資料")), (0, 1), "from step {from}");
        assert_eq!(count("PRAGMA user_version"), LATEST_VERSION);
        // Ids aren't used again, and a removed connection still takes all.
        conn.execute(
            "INSERT INTO spaces(account_id,remote_id,name,protocol) VALUES(1,'c','C','onedrive')",
            [],
        )
        .unwrap();
        assert!(conn.last_insert_rowid() > 9);
        conn.execute("DELETE FROM connections", []).unwrap();
        assert_eq!(count("SELECT count(*) FROM spaces"), 0);
        assert_eq!(count("SELECT count(*) FROM nodes"), 0);
    }
}
