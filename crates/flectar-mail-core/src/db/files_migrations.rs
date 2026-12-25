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
    // As the mail store's schema has it.
    super::add_search_text(conn)?;
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (index + 1) as i64)?;
        tx.commit()?;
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
}
