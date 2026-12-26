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

/// A conversation with an answer begun twice: the mail it answers in the
/// Inbox (1), its two drafts in Drafts (4), and one thrown away before (5).
async fn seed_answers(core: &Core) -> (i64, [i64; 4]) {
    core.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role)
                   VALUES (4, 1, 'Drafts', 'drafts'), (5, 1, 'Trash', 'trash'),
                          (6, 1, 'Spam', 'spam'), (7, 1, 'Projects', NULL);",
            )?;
            let (thread, received) = testutil::seed_message(conn, "a@test.dev", "Plan", false);
            let mut mail = [received; 4];
            for (draft, folder) in mail[1..].iter_mut().zip([4, 4, 5]) {
                let (other, id) = testutil::seed_message(conn, "me@test.dev", "Re: Plan", false);
                // The next conversation gets the number of the one deleted here,
                // and `seed_message` makes the UID and the Message-ID of it.
                conn.execute(
                    "UPDATE messages SET thread_id = ?1, folder_id = ?2, is_draft = 1,
                            uid = 100 + id, message_id = 'draft-' || id
                     WHERE id = ?3",
                    [thread, folder, id],
                )?;
                conn.execute("DELETE FROM threads WHERE id = ?1", [other])?;
                *draft = id;
            }
            repo::threads::recompute(conn, thread)?;
            Ok((thread, mail))
        })
        .await
        .unwrap()
}

async fn homes(core: &Core, mail: [i64; 4]) -> [i64; 4] {
    core.db
        .read(move |conn| {
            Ok(mail.map(|id| {
                let row = repo::messages::get_row(conn, id).unwrap().unwrap();
                row.folder_id.unwrap()
            }))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn what_drafts_has_of_a_conversation_moves_alone() {
    let (_temp, core) = start().await;
    let (thread, mail) = seed_answers(&core).await;
    let before = [1, 4, 4, 5];
    let into_projects = ActionParams {
        target_folder_id: Some(7),
        source_folder_id: Some(4),
        ..ActionParams::default()
    };
    for (kind, params, folder) in [
        (ActionKind::Trash, None, 5),
        (ActionKind::Move, Some(into_projects), 7),
    ] {
        let done = core
            .perform_action(PerformActionArgs {
                kind,
                target: ActionTarget::Drafts(vec![thread]),
                params,
            })
            .await
            .unwrap();
        assert_eq!(done.action_ids.len(), 2, "{kind:?}");
        assert_eq!(homes(&core, mail).await, [1, folder, folder, 5], "{kind:?}");
        assert!(core.undo_actions(done.action_ids).await.unwrap());
        assert_eq!(homes(&core, mail).await, before, "{kind:?}");
    }

    // Nothing there is in Trash, so nothing is deleted for good.
    let done = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::DeletePermanently,
            target: ActionTarget::Drafts(vec![thread]),
            params: None,
        })
        .await
        .unwrap();
    assert!(done.action_ids.is_empty());
}

/// Where Drafts or Trash lets no mail out, a scheduled draft is refused
/// before anyone is asked whether to cancel its send.
#[tokio::test]
async fn a_scheduled_draft_that_may_not_be_deleted_keeps_its_send() {
    let (_temp, core) = start().await;
    let (thread, mail) = seed_answers(&core).await;
    core.db
        .write(move |conn| {
            let scheduled = serde_json::json!({"scheduled": true});
            for draft in [mail[1], mail[3]] {
                let (draft, thread) = (Some(draft), Some(thread));
                repo::actions::enqueue(conn, 1, "send", draft, thread, &scheduled, Some(i64::MAX))?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let kept = async |kind, draft| {
        let target = ActionTarget::Messages(vec![draft]);
        let kept = core.kept_for_sending(vec![(kind, target, None)]).await;
        kept.unwrap().remove(0).map(|kept| kept.scheduled)
    };
    let cases = [
        (ActionKind::Trash, mail[1]),
        (ActionKind::DeletePermanently, mail[3]),
    ];
    for (kind, draft) in cases {
        assert_eq!(kept(kind, draft).await, Some(vec![draft]), "{kind:?}");
    }
    core.db
        .write(|conn| {
            conn.execute_batch(
                "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1;
                 UPDATE folders SET jmap_id = 'folder-' || id WHERE account_id = 1;
                 UPDATE messages SET jmap_id = 'mail-' || id WHERE account_id = 1;
                 INSERT INTO message_folders (message_id, folder_id)
                   SELECT id, folder_id FROM messages WHERE account_id = 1;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for (kind, draft) in cases {
        assert_eq!(kept(kind, draft).await, Some(vec![draft]), "{kind:?}");
    }
    core.db
        .write(|conn| {
            conn.execute(
                "UPDATE folders SET can_remove_mail = 0 WHERE id IN (4, 5)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for (kind, draft) in cases {
        assert_eq!(kept(kind, draft).await, None, "{kind:?}");
    }
}

/// Nobody sent what is in Drafts, so it goes neither to Archive nor to Spam,
/// however it is chosen. Other mail of its conversation does, and so does a
/// draft that somebody moved to a folder of their own.
#[tokio::test]
async fn a_draft_in_drafts_is_not_archived_or_spam() {
    let (_temp, core) = start().await;
    let (thread, mail) = seed_answers(&core).await;
    let act = |kind, target, folder| {
        core.perform_action(PerformActionArgs {
            kind,
            target,
            params: Some(ActionParams {
                target_folder_id: folder,
                ..ActionParams::default()
            }),
        })
    };
    let ways = [
        (ActionKind::Archive, None),
        (ActionKind::Spam, None),
        (ActionKind::Move, Some(2)),
        (ActionKind::Move, Some(6)),
    ];
    for (kind, folder) in ways {
        for target in [
            ActionTarget::Drafts(vec![thread]),
            ActionTarget::Messages(vec![mail[1]]),
        ] {
            let done = act(kind, target, folder).await;
            assert!(matches!(done, Err(CoreError::NotAllowed(_))), "{kind:?}");
        }
        let both = ActionTarget::Messages(vec![mail[0], mail[1]]);
        let done = act(kind, both, folder).await.unwrap();
        assert_eq!(done.refused, [mail[1]], "{kind:?}");
        assert!(core.undo_actions(done.action_ids).await.unwrap());
        assert_eq!(homes(&core, mail).await, [1, 4, 4, 5], "{kind:?}");
    }

    // With its conversation it stays without a word.
    let done = act(
        ActionKind::Archive,
        ActionTarget::Threads(vec![thread]),
        None,
    )
    .await
    .unwrap();
    assert!(done.refused.is_empty());
    assert_eq!(homes(&core, mail).await, [2, 4, 4, 5]);

    let own = || ActionTarget::Messages(vec![mail[2]]);
    act(ActionKind::Move, own(), Some(7)).await.unwrap();
    act(ActionKind::Spam, own(), None).await.unwrap();
    assert_eq!(homes(&core, mail).await, [2, 4, 6, 5]);

    // A conversation that is only a draft has nothing else to archive.
    let (alone, draft) = core
        .db
        .write(|conn| {
            let (thread, draft) = testutil::seed_message(conn, "me@test.dev", "Notes", false);
            conn.execute(
                "UPDATE messages SET folder_id = 4, is_draft = 1 WHERE id = ?1",
                [draft],
            )?;
            Ok((thread, draft))
        })
        .await
        .unwrap();
    let done = act(
        ActionKind::Archive,
        ActionTarget::Threads(vec![alone]),
        None,
    )
    .await;
    assert!(matches!(done, Err(CoreError::NotAllowed(_))));
    assert_eq!(homes(&core, [draft; 4]).await, [4; 4]);
}

#[tokio::test]
async fn drafts_stay_in_their_account() {
    let (_temp, core) = start().await;
    let (thread, mail) = seed_answers(&core).await;
    let moved = core
        .transfer_mail(ActionTarget::Drafts(vec![thread]), 3, true)
        .await;
    assert!(matches!(
        moved,
        Err(CoreError::NotAllowed(ActionKind::Move))
    ));
    assert_eq!(homes(&core, mail).await, [1, 4, 4, 5]);
}

/// How many reminders for want of an answer and how many snoozes
/// conversation `thread` has.
async fn waits(core: &Core, thread: i64) -> (i64, i64) {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT (SELECT COUNT(*) FROM reply_reminders WHERE thread_id = ?1),
                        (SELECT COUNT(*) FROM snoozes WHERE thread_id = ?1)",
                [thread],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

/// Mail the user sent waits for an answer. A draft that goes from its
/// conversation doesn't end that, nor the conversation's snooze, but the sent
/// mail going does, and so does the last of a conversation of drafts alone.
#[tokio::test]
async fn drafts_that_go_leave_what_their_conversation_waits_for() {
    let (_temp, core) = start().await;
    let (thread, mail) = seed_answers(&core).await;
    core.db
        .write(move |conn| {
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role) VALUES (8, 1, 'Sent', 'sent')",
            )?;
            conn.execute(
                "UPDATE messages SET folder_id = 8, is_outgoing = 1, message_id = 'sent@test.dev'
                 WHERE id = ?1",
                [mail[0]],
            )?;
            repo::reply_reminders::set(conn, 1, "sent@test.dev", 1)?;
            // Its time has come, which Archive and Move to end too.
            conn.execute("UPDATE reply_reminders SET due_at = 1", [])?;
            repo::snoozes::set(conn, thread, 1, i64::MAX, None)
        })
        .await
        .unwrap();
    assert_eq!(waits(&core, thread).await, (1, 1));
    let act = |kind, target, folder| {
        core.perform_action(PerformActionArgs {
            kind,
            target,
            params: Some(ActionParams {
                target_folder_id: folder,
                ..ActionParams::default()
            }),
        })
    };
    for (kind, folder) in [(ActionKind::Trash, None), (ActionKind::Move, Some(7))] {
        let done = act(kind, ActionTarget::Drafts(vec![thread]), folder)
            .await
            .unwrap();
        assert_eq!(done.action_ids.len(), 2, "{kind:?}");
        assert_eq!(waits(&core, thread).await, (1, 1), "{kind:?}");
        assert!(core.undo_actions(done.action_ids).await.unwrap());
    }
    act(
        ActionKind::Move,
        ActionTarget::Messages(vec![mail[0]]),
        Some(7),
    )
    .await
    .unwrap();
    assert_eq!(waits(&core, thread).await, (0, 1));
    act(
        ActionKind::Trash,
        ActionTarget::Messages(vec![mail[0]]),
        None,
    )
    .await
    .unwrap();
    assert_eq!(waits(&core, thread).await, (0, 0));

    let alone = core
        .db
        .write(|conn| {
            let (alone, draft) = testutil::seed_message(conn, "me@test.dev", "Notes", false);
            conn.execute(
                "UPDATE messages SET folder_id = 4, is_draft = 1 WHERE id = ?1",
                [draft],
            )?;
            repo::snoozes::set(conn, alone, 1, i64::MAX, None)?;
            Ok(alone)
        })
        .await
        .unwrap();
    assert_eq!(waits(&core, alone).await, (0, 1));
    act(ActionKind::Trash, ActionTarget::Drafts(vec![alone]), None)
        .await
        .unwrap();
    assert_eq!(waits(&core, alone).await, (0, 0));
}

/// A folder is a label in Gmail, and a draft there can have none.
#[tokio::test]
async fn a_draft_in_gmail_moves_to_no_label() {
    let (_temp, core) = start().await;
    let (thread, mail) = seed_answers(&core).await;
    core.db
        .write(|conn| {
            Ok(conn.execute(
                "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail' WHERE id = 1",
                [],
            )?)
        })
        .await
        .unwrap();
    let moved = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Move,
            target: ActionTarget::Drafts(vec![thread]),
            params: Some(ActionParams {
                target_folder_id: Some(7),
                ..ActionParams::default()
            }),
        })
        .await;
    assert!(matches!(
        moved,
        Err(CoreError::NotAllowed(ActionKind::Move))
    ));
    assert_eq!(homes(&core, mail).await, [1, 4, 4, 5]);
}
