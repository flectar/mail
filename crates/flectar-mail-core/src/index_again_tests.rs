use super::*;
use crate::db::testutil;
use crate::search::parse;

/// A message as it was indexed before text was cut up, with a file whose
/// text is indexed too.
fn seed(conn: &Connection, subject: &str, body: &str, file: &str, content: &str) -> (i64, i64) {
    let (thread, message) = testutil::seed_message(conn, "sender@test.dev", subject, false);
    conn.execute(
        "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, ?2)",
        params![message, body],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO attachments (message_id, filename, mime_type) VALUES (?1, ?2, 'text/plain')",
        params![message, file],
    )
    .unwrap();
    let attachment = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
         VALUES (?1, ?2, 'sender@test.dev', '[]', ?3)",
        params![message, subject, body],
    )
    .unwrap();
    conn.execute(
        "UPDATE attachment_files_fts SET filename = ?2, subject = ?3 WHERE rowid = ?1",
        params![attachment, file, subject],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO attachment_text_fts (rowid, content) VALUES (?1, ?2)",
        params![attachment, content],
    )
    .unwrap();
    (thread, message)
}

fn start(conn: &Connection) {
    conn.execute(
        "INSERT INTO messages_to_index_again (below) SELECT MAX(id) + 1 FROM messages",
        [],
    )
    .unwrap();
}

fn threads(conn: &Connection, query: &str) -> Vec<i64> {
    let mut threads: Vec<i64> = repo::search::chronological(conn, &parse(query), 1000)
        .unwrap()
        .iter()
        .map(|thread| thread.id)
        .collect();
    threads.sort_unstable();
    threads
}

fn files(conn: &Connection, table: &str, words: &str) -> i64 {
    conn.query_row(
        &format!("SELECT count(*) FROM {table} WHERE {table} MATCH ?1"),
        [crate::search::starting(words)],
        |row| row.get(0),
    )
    .unwrap()
}

/// Everything found before is found all the way through, and in the end
/// every word is, wherever it stands.
#[test]
fn mail_kept_before_is_found_while_it_is_indexed_again() {
    let mut conn = testutil::conn();
    testutil::seed_account(&conn);
    let mut starting = Vec::new();
    let mut inside = Vec::new();
    for _ in 0..60 {
        starting.push(seed(&conn, "会议安排", "การประชุม", "会议.txt", "データ").0);
        inside.push(
            seed(
                &conn,
                "十二月会议安排",
                "การประชุมที่ก่อน",
                "十二月会议.txt",
                "新データ",
            )
            .0,
        );
        seed(&conn, "Quarterly report", "budget", "report.txt", "ledger");
    }
    start(&conn);
    assert_eq!(threads(&conn, "会议"), starting);
    assert_eq!(files(&conn, "attachment_files_fts", "会议"), 60);

    let mut turns = 0;
    while let Some(batch) = next_batch(&conn, stands_at(&conn).unwrap().unwrap()).unwrap() {
        assert!(batch.messages.len() < 50, "English mail is left alone");
        index_batch(&mut conn, &batch).unwrap();
        let found = threads(&conn, "会议");
        assert!(starting.iter().all(|thread| found.contains(thread)));
        assert!(threads(&conn, "report").len() == 60);
        turns += 1;
        if turns == 1 {
            // The latest first.
            assert!(found.contains(inside.last().unwrap()));
            assert!(!found.contains(&inside[0]));
        }
    }
    assert_eq!(turns, 4);
    assert_eq!(threads(&conn, "会议").len(), 120);
    assert_eq!(threads(&conn, "ก่อน"), inside);
    assert_eq!(files(&conn, "attachment_files_fts", "会议"), 120);
    assert_eq!(files(&conn, "attachment_text_fts", "データ"), 120);

    // Once more changes nothing, and finds nothing to change in the files.
    let text = |conn: &Connection| -> String {
        conn.query_row(
            "SELECT group_concat(content) FROM attachment_text_fts",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let before = text(&conn);
    conn.execute("UPDATE messages_to_index_again SET below = 1000", [])
        .unwrap();
    while let Some(batch) = next_batch(&conn, stands_at(&conn).unwrap().unwrap()).unwrap() {
        index_batch(&mut conn, &batch).unwrap();
    }
    assert_eq!(text(&conn), before);
    assert_eq!(threads(&conn, "会议").len(), 120);
}

#[test]
fn recipient_upgrade_restarts_and_resumes_the_background_pass() {
    use crate::db::migrations;

    let mut conn = Connection::open_in_memory().unwrap();
    migrations::run_to(&mut conn, 128).unwrap();
    testutil::seed_account(&conn);
    for _ in 0..=BATCH {
        testutil::seed_message(&conn, "a@team.example", "Lunch", false);
    }
    // A previous pass had checked all but the oldest message. Its remaining
    // work includes text that needs cutting up, even without any recipients.
    conn.execute_batch(
        r#"UPDATE messages SET subject = '十二月会议' WHERE id = 1;
           UPDATE messages SET cc_json = '[{"name":null,"email":"pat@team.example"}]' WHERE id = 2;
           UPDATE messages SET to_json = '[{"name":"Alex","email":"alex@team.example"}]' WHERE id > 2;
           INSERT INTO messages_fts(rowid, subject, to_text)
           SELECT id, subject, to_json || ' ' || cc_json FROM messages;
           INSERT INTO messages_to_index_again (below) VALUES (2);"#,
    )
    .unwrap();

    migrations::run(&mut conn).unwrap();
    assert_eq!(threads(&conn, "email").len(), BATCH as usize);
    let below = stands_at(&conn).unwrap().unwrap();
    assert_eq!(below, BATCH + 2);
    let batch = next_batch(&conn, below).unwrap().unwrap();
    assert_eq!(batch.messages.len(), BATCH as usize);
    assert!(batch.files.is_empty());
    index_batch(&mut conn, &batch).unwrap();
    assert!(threads(&conn, "email").is_empty());
    assert_eq!(threads(&conn, "pat").len(), 1);
    assert_eq!(threads(&conn, "alex").len(), BATCH as usize - 1);

    migrations::run(&mut conn).unwrap();
    let below = stands_at(&conn).unwrap().unwrap();
    assert_eq!(below, 2);
    let batch = next_batch(&conn, below).unwrap().unwrap();
    index_batch(&mut conn, &batch).unwrap();
    assert_eq!(threads(&conn, "会议").len(), 1);
    assert!(next_batch(&conn, batch.last).unwrap().is_none());
}

#[test]
fn a_batch_ends_with_the_message_that_makes_it_large() {
    let conn = testutil::conn();
    testutil::seed_account(&conn);
    let large = "会议 ".repeat(50_000);
    for _ in 0..4 {
        seed(&conn, "Hello", &large, "a.txt", "b");
    }
    let batch = next_batch(&conn, 5).unwrap().unwrap();
    assert_eq!((batch.last, batch.messages), (3, vec![4, 3]));
}

#[tokio::test]
async fn it_waits_for_the_foreground_and_ends() {
    let root = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(crate::config::Paths::for_tests(root.path()))
        .await
        .unwrap();
    // A new store has nothing to index again.
    assert_eq!(core.index_messages_again(true).await.unwrap(), Turn::Done);
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            seed(conn, "十二月会议安排", "", "会议.txt", "");
            start(conn);
            conn.execute("UPDATE accounts SET sync_state = 'syncing'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(core.index_messages_again(true).await.unwrap(), Turn::Busy);
    core.db
        .write(|conn| {
            conn.execute("UPDATE accounts SET sync_state = 'idle'", [])?;
            conn.execute("UPDATE messages SET body_state = 'cached'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        core.index_messages_again(true).await.unwrap(),
        Turn::Indexed
    );
    assert_eq!(core.index_messages_again(false).await.unwrap(), Turn::Done);
    let (left, found) = core
        .db
        .read(|conn| Ok((stands_at(conn)?, threads(conn, "会议"))))
        .await
        .unwrap();
    assert_eq!((left, found.len()), (None, 1));
}

/// A message scheduled for next week, an account that is offline and bodies no
/// one downloads all last for days, and hold nothing up.
#[tokio::test]
async fn mail_is_indexed_to_the_end_while_a_message_is_scheduled() {
    let root = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(crate::config::Paths::for_tests(root.path()))
        .await
        .unwrap();
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                   incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json,
                   sync_state)
                 SELECT 2, 'two@test.dev', provider, auth_kind, username, incoming_host,
                   incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json,
                   'offline'
                 FROM accounts WHERE id = 1;",
            )?;
            let mut last = 0;
            for _ in 0..120 {
                last = seed(conn, "十二月会议安排", "", "会议.txt", "").1;
            }
            start(conn);
            let payload = serde_json::json!({ "scheduled": true });
            let next_week = crate::models::now_ms() + 7 * 24 * 60 * 60 * 1000;
            repo::actions::enqueue(conn, 1, "send", Some(last), None, &payload, Some(next_week))?;
            let payload = serde_json::json!({});
            repo::actions::enqueue(conn, 2, "mark_read", None, None, &payload, None)?;
            let waiting: i64 = conn.query_row(
                "SELECT count(*) FROM messages WHERE body_state = 'none'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(waiting, 120);
            Ok(())
        })
        .await
        .unwrap();
    for _ in 0..3 {
        assert_eq!(
            core.index_messages_again(true).await.unwrap(),
            Turn::Indexed
        );
    }
    assert_eq!(core.index_messages_again(true).await.unwrap(), Turn::Done);
    let found = core
        .db
        .read(|conn| Ok(threads(conn, "会议").len()))
        .await
        .unwrap();
    assert_eq!(found, 120);
}

/// The search table's own copy of a file's text is all there is of it, so a
/// repair takes it as it is, cut up or not, with how far this is.
#[test]
fn the_text_of_files_is_found_after_a_repair_and_indexing_again() {
    use crate::db::repair::tests::{fixture, lose, plain, root};
    use crate::db::repair::{Progress, Rebuild, rebuild};
    use crate::db::{StoreKind, add_search_text};

    let fixture = fixture();
    let conn = plain(&fixture.store);
    let text = "新データ";
    let cut_up = crate::search::unspaced::indexed(text);
    assert_ne!(cut_up, text);
    for (attachment, content) in [(3, text), (4, &*cut_up)] {
        let changed = conn
            .execute(
                "UPDATE attachment_text_fts SET content = ?2 WHERE rowid = ?1",
                params![attachment, content],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }
    start(&conn);
    let below = stands_at(&conn).unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(conn);

    lose(
        &fixture.store,
        root(&fixture.store, "attachment_text_fts_data"),
    );
    let outcome = rebuild(&fixture.store, StoreKind::Mail, &Progress::default()).unwrap();
    assert!(matches!(outcome, Rebuild::Whole(_)), "{outcome:?}");

    let mut conn = plain(&fixture.store);
    add_search_text(&conn).unwrap();
    assert_eq!(stands_at(&conn).unwrap(), below);
    assert_eq!(files(&conn, "attachment_text_fts", "データ"), 1);
    assert_eq!(files(&conn, "attachment_text_fts", "新データ"), 2);
    while let Some(batch) = next_batch(&conn, stands_at(&conn).unwrap().unwrap()).unwrap() {
        index_batch(&mut conn, &batch).unwrap();
    }
    assert_eq!(files(&conn, "attachment_text_fts", "データ"), 2);
    assert_eq!(files(&conn, "attachment_text_fts", "ledger120"), 1);
}
