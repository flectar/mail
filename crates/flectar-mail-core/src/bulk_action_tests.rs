//! Actions on many conversations at once, and taking them back.

use super::*;
use crate::db::testutil;

/// Account 1 with an Archive (folder 2) and account 2 without one, whose
/// Inbox is folder 3.
async fn start() -> (tempfile::TempDir, Core) {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    testutil::sorted_after_start(&core).await;
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                   SELECT 2, 'other@test.dev', provider, auth_kind, 'other', incoming_host,
                          incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                          settings_json
                   FROM accounts WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, role)
                   VALUES (2, 1, 'Archive', 'archive'), (3, 2, 'INBOX', 'inbox');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (temp, core)
}

/// `count` conversations of one message each in the Inbox of account 1.
async fn seed(core: &Core, count: usize) -> Vec<(i64, i64)> {
    core.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mail = (0..count)
                .map(|n| testutil::seed_message(&tx, "a@test.dev", &format!("Plan {n}"), false))
                .collect();
            tx.commit()?;
            Ok(mail)
        })
        .await
        .unwrap()
}

/// The messages in `folder`, by id.
async fn messages_in(core: &Core, folder: i64) -> Vec<i64> {
    core.db
        .read(move |conn| {
            let mut stmt =
                conn.prepare("SELECT id FROM messages WHERE folder_id = ?1 ORDER BY id")?;
            Ok(stmt
                .query_map([folder], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap()
}

async fn waiting_actions(core: &Core) -> i64 {
    core.db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE state = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// How many conversations each event so far says changed.
fn told(events: &mut tokio::sync::broadcast::Receiver<CoreEvent>) -> Vec<usize> {
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::MailUpdated { thread_ids } = event {
            told.push(thread_ids.len());
        }
    }
    told
}

#[tokio::test]
async fn what_one_conversation_refuses_leaves_the_others_done() {
    let (_temp, core) = start().await;
    let mail = seed(&core, CHANGES_AT_ONCE + 20).await;
    let (foreign, broken) = (mail[10], mail[30]);
    let second = core
        .db
        .write(move |conn| {
            // One conversation is in the account without an Archive, and
            // the second message of another can't be queued.
            conn.execute(
                "UPDATE threads SET account_id = 2 WHERE id = ?1",
                [foreign.0],
            )?;
            conn.execute(
                "UPDATE messages SET account_id = 2, folder_id = 3 WHERE id = ?1",
                [foreign.1],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
                                       from_addr, date, is_read, is_automated, is_draft, is_outgoing)
                 VALUES (?1, 1, 1, 90001, 'second', 'Re', 'b@test.dev', 1001, 0, 0, 0, 0)",
                [broken.0],
            )?;
            let second = conn.last_insert_rowid();
            conn.execute_batch(&format!(
                "CREATE TRIGGER refuse BEFORE INSERT ON pending_actions
                 WHEN NEW.message_id = {second}
                 BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;"
            ))?;
            Ok(second)
        })
        .await
        .unwrap();
    let mut events = core.bus.subscribe();

    let results = core
        .perform_action_on_each(
            ActionKind::Archive,
            mail.iter()
                .map(|(thread_id, _)| ActionTarget::Threads(vec![*thread_id]))
                .collect(),
            None,
        )
        .await
        .unwrap();

    assert_eq!(results.len(), mail.len());
    for (at, result) in results.iter().enumerate() {
        match (at, result) {
            (10, Err(error)) => assert!(error.to_string().contains("no archive folder")),
            (30, Err(error)) => assert!(error.to_string().contains("refused for the test")),
            (_, Ok(result)) => assert_eq!(result.action_ids.len(), 1, "row {at}"),
            (_, Err(error)) => panic!("row {at}: {error}"),
        }
    }
    // The first message of the broken conversation went back with it.
    assert_eq!(messages_in(&core, 1).await, [broken.1, second]);
    assert_eq!(messages_in(&core, 3).await, [foreign.1]);
    let done = mail.len() - 2;
    assert_eq!(messages_in(&core, 2).await.len(), done);
    assert_eq!(waiting_actions(&core).await, done as i64);
    assert_eq!(told(&mut events), [CHANGES_AT_ONCE, 20]);
}

#[tokio::test]
async fn an_action_on_several_conversations_does_the_rest_of_them_before_it_fails() {
    let (_temp, core) = start().await;
    let mail = seed(&core, 3).await;
    let gone = 9_999;
    let archive = |target| PerformActionArgs {
        kind: ActionKind::Archive,
        target,
        params: None,
    };
    let result = core
        .perform_action(archive(ActionTarget::Threads(vec![
            mail[0].0, gone, mail[1].0,
        ])))
        .await;
    assert!(result.is_err());
    assert_eq!(messages_in(&core, 1).await, [mail[2].1]);

    // A message that is gone has nothing to do, and the lists that still
    // show it are read again.
    let mut events = core.bus.subscribe();
    let result = core
        .perform_action(archive(ActionTarget::Messages(vec![gone])))
        .await;
    assert!(result.unwrap().action_ids.is_empty());
    assert_eq!(told(&mut events), [0]);
}

#[tokio::test]
async fn undo_takes_back_a_long_batch_and_leaves_out_only_what_it_cannot() {
    let (_temp, core) = start().await;
    let mail = seed(&core, CHANGES_AT_ONCE + 20).await;
    let archive = || {
        core.perform_action(PerformActionArgs {
            kind: ActionKind::Archive,
            target: ActionTarget::Threads(mail.iter().map(|(id, _)| *id).collect()),
            params: None,
        })
    };
    let archived = archive().await.unwrap().action_ids;
    assert_eq!(archived.len(), mail.len());
    assert!(messages_in(&core, 1).await.is_empty());

    let mut events = core.bus.subscribe();
    assert!(core.undo_actions(archived.clone()).await.unwrap());
    assert_eq!(messages_in(&core, 1).await.len(), mail.len());
    // Nothing is left for the server.
    assert_eq!(waiting_actions(&core).await, 0);
    assert_eq!(told(&mut events), [CHANGES_AT_ONCE, 20]);
    assert!(!core.undo_actions(archived).await.unwrap());

    // Another message has the place of one of them by now.
    let archived = archive().await.unwrap().action_ids;
    let (_, taken) = mail[5];
    core.db
        .write(move |conn| {
            let uid: i64 = conn.query_row(
                "SELECT json_extract(payload, '$.srcUid') FROM pending_actions
                 WHERE message_id = ?1 AND state = 'pending'",
                [taken],
                |row| row.get(0),
            )?;
            let (_, other) = testutil::seed_message(conn, "c@test.dev", "New", false);
            conn.execute("UPDATE messages SET uid = ?2 WHERE id = ?1", [other, uid])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(core.undo_actions(archived).await.is_err());
    // It stays archived, there and on the server.
    assert_eq!(messages_in(&core, 2).await, [taken]);
    assert_eq!(messages_in(&core, 1).await.len(), mail.len());
    assert_eq!(waiting_actions(&core).await, 1);
}
