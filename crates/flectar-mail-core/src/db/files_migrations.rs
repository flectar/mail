//! Independent, versioned metadata store for remote files. Mail attachments
//! remain owned by the mail database and are never copied into this schema.
use crate::error::{CoreError, Result};
use rusqlite::Connection;
const MIGRATIONS: &[&str] = &[
    include_str!("migrations/files_001.sql"),
    include_str!("migrations/files_002.sql"),
    include_str!("migrations/files_003.sql"),
];
pub const LATEST_VERSION: i64 = MIGRATIONS.len() as i64;
pub fn run(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > LATEST_VERSION {
        return Err(CoreError::Other(
            "Files database was created by a newer application.".into(),
        ));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let target = (index + 1) as i64;
        if target == 3 {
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
    fn allowing_onedrive_keeps_every_storage() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch(
            "INSERT INTO connections VALUES(1,'{}','b',0);
             INSERT INTO spaces VALUES(4,1,'a','A','jmap','s1',7),(9,1,'b','B','dav',NULL,NULL);
             INSERT INTO nodes(space_id,remote_id,name,node_json) VALUES(4,'n','Budget','{}');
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
            ("nodes WHERE space_id=4", 1),
            ("nodes_fts WHERE nodes_fts MATCH 'budget'", 1),
            ("collections WHERE space_id=9", 1),
            ("operations WHERE space_id=9 AND state='queued'", 1),
            ("content_cache WHERE space_id=4 AND pinned=1", 1),
            ("pragma_foreign_key_check", 0),
        ] {
            assert_eq!(
                count(&format!("SELECT count(*) FROM {table}")),
                rows,
                "{table}"
            );
        }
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
