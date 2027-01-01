use super::sent_tests::smtp_server;
use super::stand_in::{Mailboxes, Server, stored};
use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::models::{
    ActionKind, ActionParams, ActionTarget, ArchiveFrom, PerformActionArgs, SentCopyPolicy,
};
use crate::sync::engine::{AccountHandle, PriorityFetchCmd};
use crate::{Core, config::Paths, db::testutil};
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::Ordering};

#[tokio::test]
async fn undo_and_star_find_a_moved_message_before_its_mailbox_syncs() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id, message_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, message_id) =
                testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                [message_id],
            )?;
            Ok((
                repo::accounts::get_config(conn, 1)?.unwrap(),
                thread_id,
                message_id,
            ))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        (
            "Archive".into(),
            (
                10,
                vec![
                    stored(3, "notes@test.dev", &[]),
                    stored(4, "plans@test.dev", &["\\Deleted"]),
                ],
            ),
        ),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };
    let states = || {
        core.db.read(|conn| {
            let mut statement =
                conn.prepare("SELECT kind, state FROM pending_actions ORDER BY id")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        })
    };

    perform(ActionKind::Archive).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("Archive").last(),
        Some(&stored(10, "plans@test.dev", &[]))
    );

    // The archive already ran, so the server's copy has a UID this device
    // has not seen yet.
    assert!(core.undo_last().await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(server.mailbox("INBOX"), [stored(6, "plans@test.dev", &[])]);
    assert_eq!(
        server.mailbox("Archive"),
        [
            stored(3, "notes@test.dev", &[]),
            stored(4, "plans@test.dev", &["\\Deleted"]),
        ]
    );

    perform(ActionKind::Star).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("INBOX"),
        [stored(6, "plans@test.dev", &["\\Flagged"])]
    );
    assert_eq!(
        states().await.unwrap(),
        [
            ("archive".into(), "done".into()),
            ("move".into(), "done".into()),
            ("star".into(), "done".into()),
        ]
    );
    let row = core
        .db
        .read(move |conn| repo::messages::get_row(conn, message_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.folder_id, Some(1));
}

/// A conversation with mail in two folders is archived in one of them. Undo
/// brings that mail back to its folder, before the server has moved it and
/// after, and the other message is never touched.
#[tokio::test]
async fn undoing_an_archive_in_a_folder_brings_the_mail_back_there() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id, filed) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7), (3, 1, 'Projects', NULL, 7);",
            )?;
            let (thread_id, first) = testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            let (own_thread, filed) =
                testutil::seed_message(conn, "alice@test.dev", "Re: Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                [first],
            )?;
            conn.execute(
                "UPDATE messages SET uid = 8, message_id = 'reply@test.dev', folder_id = 3,
                                     thread_id = ?1 WHERE id = ?2",
                [thread_id, filed],
            )?;
            conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])?;
            repo::threads::recompute(conn, thread_id)?;
            Ok((
                repo::accounts::get_config(conn, 1)?.unwrap(),
                thread_id,
                filed,
            ))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        (
            "Projects".into(),
            (9, vec![stored(8, "reply@test.dev", &[])]),
        ),
        ("Archive".into(), (10, Vec::new())),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let archive = || {
        core.perform_action(PerformActionArgs {
            kind: ActionKind::Archive,
            target: ActionTarget::Threads(vec![thread_id]),
            params: Some(ActionParams {
                archive_from: ArchiveFrom::Folder(3),
                ..Default::default()
            }),
        })
    };
    let folder = || {
        core.db
            .read(move |conn| repo::messages::get_row(conn, filed))
    };
    let inbox = [stored(5, "plans@test.dev", &[])];

    let archived = archive().await.unwrap().action_ids;
    assert_eq!(folder().await.unwrap().unwrap().folder_id, Some(2));
    assert!(core.undo_actions(archived).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap().unwrap().folder_id, Some(3));
    assert_eq!(
        server.mailbox("Projects"),
        [stored(8, "reply@test.dev", &[])]
    );

    let archived = archive().await.unwrap().action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert!(server.mailbox("Projects").is_empty());
    assert_eq!(
        server.mailbox("Archive"),
        [stored(10, "reply@test.dev", &[])]
    );
    assert_eq!(server.mailbox("INBOX"), inbox);
    assert!(core.undo_actions(archived).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap().unwrap().folder_id, Some(3));
    assert_eq!(
        server.mailbox("Projects"),
        [stored(9, "reply@test.dev", &[])]
    );
    assert_eq!(server.mailbox("INBOX"), inbox);
}

/// A notice's Undo takes back just its gesture: an archive still waiting
/// never reaches the server, one the server has goes back, and the star
/// given before it stays.
#[tokio::test]
async fn undoing_a_gesture_takes_back_only_its_own_actions() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id, message_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, message_id) =
                testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                [message_id],
            )?;
            Ok((
                repo::accounts::get_config(conn, 1)?.unwrap(),
                thread_id,
                message_id,
            ))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        ("Archive".into(), (10, Vec::new())),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };
    let folder = || {
        core.db
            .read(move |conn| repo::messages::get_row(conn, message_id))
    };

    // Taken back before it ran: nothing reaches the server.
    let archived = perform(ActionKind::Archive).await.unwrap().action_ids;
    assert!(core.undo_actions(archived.clone()).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(server.mailbox("INBOX"), [stored(5, "plans@test.dev", &[])]);
    assert_eq!(folder().await.unwrap().unwrap().folder_id, Some(1));
    // Taken back once, there is nothing left to take back.
    assert!(!core.undo_actions(archived).await.unwrap());

    // Starred, then archived on the server: undoing the archive brings the
    // message back, still starred.
    perform(ActionKind::Star).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    let archived = perform(ActionKind::Archive).await.unwrap().action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert!(server.mailbox("INBOX").is_empty());
    assert!(core.undo_actions(archived).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("INBOX"),
        [stored(6, "plans@test.dev", &["\\Flagged"])]
    );
    assert!(
        server
            .mailbox("Archive")
            .iter()
            .all(|message| message.flags.contains(&"\\Deleted".to_string()))
    );
    assert_eq!(folder().await.unwrap().unwrap().folder_id, Some(1));
}

/// A star given just before an archive, with both still waiting, reaches the
/// message where the server still has it: the archive's local move must not
/// send the star to the Archive mailbox, where the message isn't yet.
#[tokio::test]
async fn a_star_waiting_before_an_archive_reaches_the_message() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, message_id) =
                testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                [message_id],
            )?;
            Ok((repo::accounts::get_config(conn, 1)?.unwrap(), thread_id))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        ("Archive".into(), (10, Vec::new())),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };

    perform(ActionKind::Star).await.unwrap();
    perform(ActionKind::Archive).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert!(server.mailbox("INBOX").is_empty());
    assert_eq!(
        server.mailbox("Archive"),
        [stored(10, "plans@test.dev", &["\\Flagged"])]
    );
}

#[tokio::test]
async fn blocking_a_sender_moves_their_inbox_mail_to_spam_until_undone() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, sale, friend) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Junk', 'spam', 7);",
            )?;
            let seed = |from: &str, uid: i64, message_id: &str| {
                let (_, id) = testutil::seed_message(conn, from, "Hello", false);
                conn.execute(
                    "UPDATE messages SET uid = ?2, message_id = ?3 WHERE id = ?1",
                    rusqlite::params![id, uid, message_id],
                )
                .map(|_| id)
            };
            let sale = seed("Deals@Shop.test", 5, "sale@shop.test")?;
            let friend = seed("friend@test.dev", 6, "hi@test.dev")?;
            Ok((repo::accounts::get_config(conn, 1)?.unwrap(), sale, friend))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        (
            "INBOX".into(),
            (
                8,
                vec![
                    stored(5, "sale@shop.test", &[]),
                    stored(6, "hi@test.dev", &[]),
                    stored(7, "again@shop.test", &[]),
                ],
            ),
        ),
        ("Junk".into(), (1, Vec::new())),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let folder = |id| {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, id)?.unwrap().folder_id))
    };

    let offer = core.block_offer(" Deals@Shop.test").await.unwrap().unwrap();
    assert_eq!(offer.address, "deals@shop.test");
    assert_eq!(offer.inbox_count, 1);
    assert!(core.block_offer("Deals").await.unwrap().is_none());
    let blocked = core.block_sender("Deals@Shop.test").await.unwrap();
    assert_eq!(blocked.address, "deals@shop.test");
    assert_eq!(blocked.moved, 1);
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder(sale).await.unwrap(), Some(2));
    assert_eq!(folder(friend).await.unwrap(), Some(1));
    assert_eq!(
        server
            .mailbox("INBOX")
            .into_iter()
            .map(|stored| stored.message_id)
            .collect::<Vec<_>>(),
        ["hi@test.dev", "again@shop.test"]
    );
    assert_eq!(server.mailbox("Junk").len(), 1);

    // Their next message, as sync stores it, follows the first.
    let again = core
        .db
        .write(|conn| {
            let (_, again) = testutil::seed_message(conn, "deals@shop.test", "Again", false);
            conn.execute(
                "UPDATE messages SET uid = 7, message_id = 'again@shop.test' WHERE id = ?1",
                [again],
            )?;
            let tx = conn.transaction()?;
            assert!(crate::turn_away(&tx, again)?);
            tx.commit()?;
            // The user asked for the first move, and the app made this one.
            let moves = testutil::queued(conn).into_iter().map(|(_, own)| own);
            assert_eq!(moves.collect::<Vec<_>>(), [false, true]);
            Ok(again)
        })
        .await
        .unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder(again).await.unwrap(), Some(2));
    assert_eq!(server.mailbox("INBOX"), [stored(6, "hi@test.dev", &[])]);
    assert_eq!(server.mailbox("Junk").len(), 2);

    // Undo takes back the block's own move, and the block.
    assert!(core.undo_actions(blocked.action_ids).await.unwrap());
    core.unblock_sender("Deals@Shop.test").await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder(sale).await.unwrap(), Some(1));
    assert_eq!(folder(again).await.unwrap(), Some(2));
    assert!(core.blocked_senders().await.unwrap().is_empty());
    assert_eq!(
        server
            .mailbox("INBOX")
            .into_iter()
            .map(|stored| stored.message_id)
            .collect::<Vec<_>>(),
        ["hi@test.dev", "sale@shop.test"]
    );
}

/// A draft written on an IMAP account is only on this device. Move to trash
/// and its Undo change it here, also if the server has no such mailbox.
#[tokio::test]
async fn a_draft_the_server_does_not_have_moves_to_trash_and_back() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id, draft_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Drafts', 'drafts', 7), (3, 1, 'Trash', 'trash', 7),
                          (4, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, draft_id) =
                testutil::seed_message(conn, "me@mail.example", "Plans", false);
            // As the composer saves it: no UID and no Message-ID.
            conn.execute(
                "UPDATE messages SET is_draft = 1, is_outgoing = 1, folder_id = 2,
                        uid = NULL, message_id = NULL
                 WHERE id = ?1",
                [draft_id],
            )?;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [draft_id],
            )?;
            Ok((
                repo::accounts::get_config(conn, 1)?.unwrap(),
                thread_id,
                draft_id,
            ))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::new()).await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };
    let folder = || {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().folder_id))
    };

    let trashed = perform(ActionKind::Trash).await.unwrap().action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(3));

    assert!(core.undo_actions(trashed).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(2));

    // There is no archive for it.
    let archived = perform(ActionKind::Archive).await;
    assert!(matches!(archived, Err(crate::CoreError::NotAllowed(_))));
    assert_eq!(folder().await.unwrap(), Some(2));

    let states = core
        .db
        .read(|conn| {
            let mut statement =
                conn.prepare("SELECT kind, state FROM pending_actions ORDER BY id")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(
        states,
        [
            ("trash".into(), "done".into()),
            ("move".into(), "done".into()),
        ]
    );
}

/// An IMAP account with the Drafts, Trash and Projects mailboxes, and a stub
/// server that has `mailboxes`.
async fn draft_account(mailboxes: Mailboxes) -> (tempfile::TempDir, Core, AccountConfig, Server) {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let config = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Drafts', 'drafts', 7), (3, 1, 'Trash', 'trash', 7),
                          (5, 1, 'Projects', NULL, 7);",
            )?;
            Ok(repo::accounts::get_config(conn, 1)?.unwrap())
        })
        .await
        .unwrap();
    let server = Server::start(mailboxes).await;
    (temp, core, config, server)
}

/// The conversations in a view of the mail list.
async fn listed(core: &Core, view: crate::models::View) -> usize {
    core.list_threads(view, None, None, None, None, (None, 10))
        .await
        .unwrap()
        .threads
        .len()
}

/// (kind, state, last error) of each queued move, oldest first.
async fn queued_moves(core: &Core) -> Vec<(String, String, Option<String>)> {
    core.db
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT kind, state, last_error FROM pending_actions
                 WHERE kind IN ('archive','unarchive','trash','spam','not_spam','move')
                 ORDER BY id",
            )?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

/// The user writes a new draft on an IMAP account, which keeps it on this
/// device. Move to trash of its conversation, a move of the message to a
/// folder, and the Undo of each stay done after the queue runs. The draft is
/// where the user put it.
#[tokio::test]
async fn a_new_draft_from_the_composer_moves_to_trash_and_to_a_folder() {
    use crate::models::{ActionParams, Address, SaveDraftArgs, View};
    let (_temp, core, config, server) = draft_account(BTreeMap::new()).await;
    let draft_id = core
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: 1,
            from: None,
            to: vec![Address {
                name: Some("Alice".into()),
                email: "alice@mail.example".into(),
            }],
            cc: vec![],
            bcc: vec![],
            subject: "Plans for Monday".into(),
            body_text: "Not finished".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![],
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    let thread_id = core
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().thread_id))
        .await
        .unwrap()
        .expect("a draft is in a conversation");
    assert_eq!(listed(&core, View::Drafts).await, 1);
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    // A row of a conversation, and a row of one message, as the list groups
    // its mail.
    let conversation = || ActionTarget::Threads(vec![thread_id]);
    let message = || ActionTarget::Messages(vec![draft_id]);
    let perform = |kind, target, target_folder_id: Option<i64>| {
        core.perform_action(PerformActionArgs {
            kind,
            target,
            params: target_folder_id.map(|id| ActionParams {
                target_folder_id: Some(id),
                ..Default::default()
            }),
        })
    };
    let folder = || {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().folder_id))
    };

    let trashed = perform(ActionKind::Trash, conversation(), None)
        .await
        .unwrap()
        .action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(3));
    assert_eq!(listed(&core, View::Drafts).await, 0);
    assert_eq!(listed(&core, View::Trash).await, 1);

    assert!(core.undo_actions(trashed).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(2));
    assert_eq!(listed(&core, View::Drafts).await, 1);
    assert_eq!(listed(&core, View::Trash).await, 0);

    let moved = perform(ActionKind::Move, message(), Some(5))
        .await
        .unwrap()
        .action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(5));
    assert_eq!(listed(&core, View::Drafts).await, 0);

    assert!(core.undo_actions(moved).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(2));
    assert_eq!(listed(&core, View::Drafts).await, 1);

    let done = |kind: &str| (kind.to_string(), "done".to_string(), None);
    assert_eq!(
        queued_moves(&core).await,
        [done("trash"), done("move"), done("move"), done("move")]
    );
}

/// A draft that the server has, also one the user opened here, goes to the
/// server's Trash, and its Undo puts it back in the server's Drafts.
#[tokio::test]
async fn a_draft_the_server_has_moves_to_trash_on_the_server() {
    let (_temp, core, config, server) = draft_account(BTreeMap::from([
        (
            "Drafts".into(),
            (6, vec![stored(5, "monday@mail.example", &["\\Draft"])]),
        ),
        ("Trash".into(), (20, vec![])),
    ]))
    .await;
    let (thread_id, draft_id) = core
        .db
        .write(|conn| {
            let (thread_id, draft_id) =
                testutil::seed_message(conn, "me@mail.example", "Plans", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1, is_outgoing = 1, folder_id = 2,
                        uid = 5, message_id = 'monday@mail.example'
                 WHERE id = ?1",
                [draft_id],
            )?;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [draft_id],
            )?;
            Ok((thread_id, draft_id))
        })
        .await
        .unwrap();
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();

    let trashed = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
        .await
        .unwrap()
        .action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert!(server.mailbox("Drafts").is_empty());
    assert_eq!(
        server.mailbox("Trash"),
        [stored(20, "monday@mail.example", &["\\Draft"])]
    );
    let folder = || {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().folder_id))
    };
    assert_eq!(folder().await.unwrap(), Some(3));

    assert!(core.undo_actions(trashed).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("Drafts"),
        [stored(6, "monday@mail.example", &["\\Draft"])]
    );
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(folder().await.unwrap(), Some(2));

    let done = |kind: &str| (kind.to_string(), "done".to_string(), None);
    assert_eq!(queued_moves(&core).await, [done("trash"), done("move")]);
}

/// A draft made here with a Message-ID, in `folder_id`, and no UID: one
/// another device's cancelled send left here, or one a JMAP account uploaded
/// before it changed to IMAP. Returns its conversation and its id.
async fn draft_with_message_id(
    core: &Core,
    message_id: &'static str,
    folder_id: i64,
) -> (i64, i64) {
    core.db
        .write(move |conn| {
            let (thread_id, draft_id) =
                testutil::seed_message(conn, "me@mail.example", "Plans", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1, is_outgoing = 1, folder_id = ?2,
                        uid = NULL, message_id = ?3
                 WHERE id = ?1",
                rusqlite::params![draft_id, folder_id, message_id],
            )?;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [draft_id],
            )?;
            Ok((thread_id, draft_id))
        })
        .await
        .unwrap()
}

/// Trash the conversation, run the queue, and return the state of the move
/// and the draft's folder.
async fn trash_and_run(
    core: &Core,
    config: &AccountConfig,
    session: &mut Session,
    (thread_id, draft_id): (i64, i64),
) -> (String, Option<i64>) {
    let trashed = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
        .await
        .unwrap()
        .action_ids;
    execute_due(&core.sync_ctx(), config, session)
        .await
        .unwrap();
    core.db
        .read(move |conn| {
            let state = repo::actions::get(conn, trashed[0])?.unwrap().state;
            let folder = repo::messages::get_row(conn, draft_id)?.unwrap().folder_id;
            Ok((state, folder))
        })
        .await
        .unwrap()
}

/// A draft with a Message-ID may have a copy on the server, which a sync has
/// not linked yet: the copy moves to the server's Trash. Without a copy, the
/// draft moves on this device only.
#[tokio::test]
async fn a_draft_with_a_message_id_moves_its_server_copy_if_there_is_one() {
    let (_temp, core, config, server) = draft_account(BTreeMap::from([
        (
            "Drafts".into(),
            (
                7,
                vec![
                    stored(5, "other@mail.example", &[]),
                    stored(6, "plans@mail.example", &["\\Draft"]),
                ],
            ),
        ),
        ("Trash".into(), (1, vec![])),
    ]))
    .await;
    let uploaded = draft_with_message_id(&core, "plans@mail.example", 2).await;
    let kept = draft_with_message_id(&core, "kept@mail.example", 2).await;
    let mut session = server.connect().await;

    assert_eq!(
        trash_and_run(&core, &config, &mut session, uploaded).await,
        ("done".into(), Some(3))
    );
    assert_eq!(
        server.mailbox("Drafts"),
        [stored(5, "other@mail.example", &[])]
    );
    assert_eq!(
        server.mailbox("Trash"),
        [stored(1, "plans@mail.example", &["\\Draft"])]
    );

    assert_eq!(
        trash_and_run(&core, &config, &mut session, kept).await,
        ("done".into(), Some(3))
    );
    assert_eq!(
        server.mailbox("Drafts"),
        [stored(5, "other@mail.example", &[])]
    );
    assert_eq!(server.mailbox("Trash").len(), 1);
}

/// The server's word on a draft's mailbox decides: one it doesn't have holds
/// no copy, so the draft moves on this device only. One it refuses may hold
/// one, so the move waits for the next try if that is only for now. Otherwise
/// it fails, and the draft is back where it was.
#[tokio::test]
async fn a_draft_moves_on_this_device_only_if_the_server_has_no_mailbox_for_it() {
    let (_temp, core, config, server) = draft_account(BTreeMap::from([
        ("Drafts".into(), (0, vec![])),
        ("Trash".into(), (1, vec![])),
    ]))
    .await;
    let before = server.mailboxes();
    // Projects is a folder here that the server doesn't list.
    let unlisted = draft_with_message_id(&core, "projects@mail.example", 5).await;
    let refused = draft_with_message_id(&core, "plans@mail.example", 2).await;
    let mut session = server.connect().await;

    assert_eq!(
        trash_and_run(&core, &config, &mut session, unlisted).await,
        ("done".into(), Some(3))
    );
    assert_eq!(
        trash_and_run(&core, &config, &mut session, refused).await,
        ("pending".into(), Some(3))
    );

    let denied = ("SELECT \"Drafts\"", "NO [NOPERM] Access denied");
    server.now(|ways| ways.answers.push(denied));
    let (_, draft_id) = refused;
    let moved = core.db.write(move |conn| {
        let moved = repo::actions::waiting_on(conn, draft_id)?[0].id;
        repo::actions::expedite(conn, moved)?;
        Ok(moved)
    });
    let moved = moved.await.unwrap();
    run_queue(&core, &config, &mut session).await;
    assert_eq!(outcome(&core, moved).await.0, "failed");
    assert_eq!(folder_of(&core, draft_id).await, Some(2));
    assert_eq!(server.mailboxes(), before);
}

/// An account with Plans and Notes in its Trash, and Plans moved from there
/// to Projects, whose next UID is `projects`. Returns Plans and its move.
async fn taken_out_of_trash(
    projects: u32,
) -> (tempfile::TempDir, Core, AccountConfig, Server, (i64, i64)) {
    let (temp, core, config, server) = draft_account(BTreeMap::from([
        (
            "Trash".into(),
            (
                7,
                vec![
                    stored(5, "plans@test.dev", &[]),
                    stored(6, "notes@test.dev", &[]),
                ],
            ),
        ),
        ("Projects".into(), (projects, vec![])),
    ]))
    .await;
    let plans = core
        .db
        .write(|conn| {
            let mut ids = Vec::new();
            for (uid, name) in [(5, "plans"), (6, "notes")] {
                let (_, id) = testutil::seed_message(conn, "alice@test.dev", name, false);
                conn.execute(
                    "UPDATE messages SET folder_id = 3, uid = ?2, message_id = ?3 WHERE id = ?1",
                    rusqlite::params![id, uid, format!("{name}@test.dev")],
                )?;
                ids.push(id);
            }
            Ok(ids[0])
        })
        .await
        .unwrap();
    let moved = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Move,
            target: ActionTarget::Messages(vec![plans]),
            params: Some(crate::models::ActionParams {
                target_folder_id: Some(5),
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .action_ids;
    (temp, core, config, server, (plans, moved[0]))
}

/// Run the queue until nothing in it is due.
async fn run_queue(core: &Core, config: &AccountConfig, session: &mut Session) {
    while execute_due(&core.sync_ctx(), config, session)
        .await
        .unwrap()
        .due_remaining
    {}
}

/// The state and last error of an action.
async fn outcome(core: &Core, action: i64) -> (String, Option<String>) {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT state, last_error FROM pending_actions WHERE id = ?1",
                [action],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

/// A message taken out of Trash is still there on the server while its move
/// waits for the next try, so Empty Trash waits too, and goes right after it
/// (#1336).
#[tokio::test]
async fn empty_trash_waits_for_a_move_out_of_trash() {
    let (_temp, core, config, server, (plans, moved)) = taken_out_of_trash(10).await;
    let mut session = server.connect().await;
    core.db
        .write(move |conn| {
            repo::actions::bump_attempt(conn, moved, now_ms() + 60_000, "server busy")
        })
        .await
        .unwrap();
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids;
    run_queue(&core, &config, &mut session).await;
    assert_eq!(server.mailbox("Trash").len(), 2);
    // Asked for again, the new one waits in its place.
    let first = emptied[0];
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids;
    assert_eq!(outcome(&core, first).await.0, "cancelled");
    run_queue(&core, &config, &mut session).await;
    assert_eq!(server.mailbox("Trash").len(), 2);

    core.db
        .write(move |conn| repo::actions::expedite(conn, moved))
        .await
        .unwrap();
    run_queue(&core, &config, &mut session).await;
    assert_eq!(
        server.mailbox("Projects"),
        [stored(10, "plans@test.dev", &[])]
    );
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(outcome(&core, moved).await.0, "done");
    assert_eq!(outcome(&core, emptied[0]).await.0, "done");
    let left: Vec<i64> = core
        .db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT id FROM messages")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(left, [plans]);
}

/// A move out of Trash that the server refuses puts the message back in
/// Trash. The Empty Trash due with it fails too, for the same reason, and
/// deletes nothing until the user asks again.
#[tokio::test]
async fn empty_trash_fails_with_a_move_out_of_trash() {
    let (_temp, core, config, server, (plans, moved)) = taken_out_of_trash(0).await;
    let mut session = server.connect().await;
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids;
    run_queue(&core, &config, &mut session).await;

    assert_eq!(server.mailbox("Trash").len(), 2);
    let refused = outcome(&core, moved).await;
    assert_eq!(refused.0, "failed");
    assert!(refused.1.as_ref().unwrap().contains("Read-only"));
    assert_eq!(outcome(&core, emptied[0]).await, refused);
    let row = core
        .db
        .read(move |conn| repo::messages::get_row(conn, plans))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.folder_id, Some(3));

    let again = core.empty_trash(Some(1)).await.unwrap().action_ids;
    run_queue(&core, &config, &mut session).await;
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(outcome(&core, again[0]).await.0, "done");
}

/// Trips in the Inbox, moved to Trash.
async fn delete_trips(core: &Core, server: &Server) -> (i64, i64) {
    let inbox = (5, vec![stored(4, "trips@test.dev", &[])]);
    server.change(|mailboxes| {
        mailboxes.insert("INBOX".into(), inbox);
    });
    let trips = core
        .db
        .write(|conn| {
            let (_, id) = testutil::seed_message(conn, "alice@test.dev", "trips", false);
            conn.execute(
                "UPDATE messages SET folder_id = 1, uid = 4, message_id = 'trips@test.dev'
                 WHERE id = ?1",
                [id],
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    let deleted = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Messages(vec![trips]),
            params: None,
        })
        .await
        .unwrap()
        .action_ids;
    (trips, deleted[0])
}

fn message_ids(server: &Server, mailbox: &str) -> Vec<String> {
    let mail = server.mailbox(mailbox).into_iter();
    mail.map(|message| message.message_id).collect()
}

async fn folder_of(core: &Core, message: i64) -> Option<i64> {
    core.db
        .read(move |conn| Ok(repo::messages::get_row(conn, message)?.and_then(|row| row.folder_id)))
        .await
        .unwrap()
}

/// Offline, the user takes a message out of Trash, empties Trash and deletes
/// another message. Back online, these run in that order, so the message
/// deleted last stays in Trash, on the server and here.
#[tokio::test]
async fn empty_trash_spares_mail_deleted_after_it_offline() {
    let (_temp, core, config, server, (_, moved)) = taken_out_of_trash(10).await;
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    let (trips, deleted) = delete_trips(&core, &server).await;
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;

    assert_eq!(message_ids(&server, "Trash"), ["trips@test.dev"]);
    assert_eq!(message_ids(&server, "Projects"), ["plans@test.dev"]);
    assert_eq!(folder_of(&core, trips).await, Some(3));
    for action in [moved, emptied, deleted] {
        assert_eq!(outcome(&core, action).await.0, "done");
    }
}

/// While Empty Trash waits for a move that is tried again later, the user
/// deletes another message. Empty Trash would delete that too, so it ends and
/// says why, and the user can ask again. Undo of the delete is safe from it.
#[tokio::test]
async fn empty_trash_ends_when_mail_is_deleted_while_it_waits() {
    let (_temp, core, config, server, (_, moved)) = taken_out_of_trash(10).await;
    let mut session = server.connect().await;
    core.db
        .write(move |conn| {
            repo::actions::bump_attempt(conn, moved, now_ms() + 60_000, "server busy")
        })
        .await
        .unwrap();
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    run_queue(&core, &config, &mut session).await;
    let mut events = core.bus.subscribe();
    let (trips, deleted) = delete_trips(&core, &server).await;
    run_queue(&core, &config, &mut session).await;

    let (state, why) = outcome(&core, emptied).await;
    assert_eq!(state, "failed");
    assert!(why.as_ref().unwrap().contains("Empty Trash again"));
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::ActionState {
            action_id, error, ..
        } = event
            && action_id == emptied
        {
            assert_eq!(error, why);
            told = true;
        }
    }
    assert!(told, "the UI hears of it");
    core.db
        .write(move |conn| repo::actions::expedite(conn, moved))
        .await
        .unwrap();
    run_queue(&core, &config, &mut session).await;
    let trash = ["notes@test.dev", "trips@test.dev"];
    assert_eq!(message_ids(&server, "Trash"), trash);

    // Undo of the delete, and then Empty Trash again.
    assert!(core.undo_actions(vec![deleted]).await.unwrap());
    let again = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    run_queue(&core, &config, &mut session).await;
    assert_eq!(outcome(&core, again).await.0, "done");
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(message_ids(&server, "INBOX"), ["trips@test.dev"]);
    assert_eq!(folder_of(&core, trips).await, Some(1));
}

/// Undo takes back a move out of Trash that hasn't run yet, so the message is
/// in Trash again. The Empty Trash that waited for the move would delete it, so
/// it ends, and the user can ask again.
#[tokio::test]
async fn empty_trash_ends_when_undo_puts_a_message_back() {
    let (_temp, core, config, server, (plans, moved)) = taken_out_of_trash(10).await;
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    assert!(core.undo_actions(vec![moved]).await.unwrap());
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;

    assert_eq!(
        message_ids(&server, "Trash"),
        ["plans@test.dev", "notes@test.dev"]
    );
    assert_eq!(folder_of(&core, plans).await, Some(3));
    assert_eq!(outcome(&core, moved).await.0, "cancelled");
    assert_eq!(outcome(&core, emptied).await.0, "failed");

    let again = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    run_queue(&core, &config, &mut session).await;
    assert_eq!(outcome(&core, again).await.0, "done");
    assert!(server.mailbox("Trash").is_empty());
}

/// The server renumbers the Inbox after the user starred and deleted a
/// message, so its UID names another message there now. Both changes reach the
/// right one, also once a sync has taken note of the new numbers.
#[tokio::test]
async fn changes_find_their_message_in_a_renumbered_folder() {
    for noticed in [false, true] {
        let inbox = vec![
            stored(5, "notes@test.dev", &[]),
            stored(6, "plans@test.dev", &[]),
        ];
        let (_temp, core, config, server) = draft_account(BTreeMap::from([
            ("INBOX".into(), (7, inbox)),
            ("Trash".into(), (1, vec![])),
        ]))
        .await;
        server.now(|ways| ways.uid_validity = 8);
        let (thread_id, plans) = core
            .db
            .write(|conn| {
                let (thread_id, id) =
                    testutil::seed_message(conn, "alice@test.dev", "Plans", false);
                conn.execute(
                    "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                    [id],
                )?;
                Ok((thread_id, id))
            })
            .await
            .unwrap();
        for kind in [ActionKind::Star, ActionKind::Trash] {
            core.perform_action(PerformActionArgs {
                kind,
                target: ActionTarget::Threads(vec![thread_id]),
                params: None,
            })
            .await
            .unwrap();
        }
        if noticed {
            let source = core.db.write(move |conn| {
                repo::folders::reset_uid_mappings(conn, 1)?;
                repo::folders::set_uid_state(conn, 1, Some(8), Some(7), None)?;
                repo::actions::next_move_source(conn, plans, 0)
            });
            assert_eq!(source.await.unwrap(), Some((1, None)));
        }
        let mut session = server.connect().await;
        run_queue(&core, &config, &mut session).await;

        let trash = [stored(1, "plans@test.dev", &["\\Flagged"])];
        assert_eq!(server.mailbox("Trash"), trash, "noticed: {noticed}");
        assert_eq!(server.mailbox("INBOX"), [stored(5, "notes@test.dev", &[])]);
    }
}

/// A draft that the server has as UID 5 of the folder `folder_id`, with its
/// text here. Returns its id.
async fn synced_draft(core: &Core, folder_id: i64) -> i64 {
    core.db
        .write(move |conn| {
            let (_, draft_id) = testutil::seed_message(conn, "me@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1, is_outgoing = 1, folder_id = ?2, uid = 5,
                        message_id = 'monday@mail.example', body_state = 'cached'
                 WHERE id = ?1",
                [draft_id, folder_id],
            )?;
            conn.execute(
                "INSERT OR REPLACE INTO message_bodies (message_id, text_body) VALUES (?1, 'Old')",
                [draft_id],
            )?;
            Ok(draft_id)
        })
        .await
        .unwrap()
}

/// The mailboxes of a server with that draft in `holder`.
fn with_draft_in(holder: &str) -> Mailboxes {
    ["Drafts", "Trash", "Trash/Old", "Projects", "Junk"]
        .map(|name| {
            let mail = vec![stored(5, "monday@mail.example", &["\\Draft"])];
            let mail = if name == holder { mail } else { Vec::new() };
            (name.to_owned(), (20, mail))
        })
        .into()
}

/// How many messages this device has.
async fn messages_here(core: &Core) -> i64 {
    core.db
        .read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))?))
        .await
        .unwrap()
}

/// Continue editing takes a draft out of Trash and Spam, here and on the
/// server, and leaves one in any other folder where the user keeps it (#1370).
#[tokio::test]
async fn a_draft_to_go_on_with_leaves_trash_and_spam_only() {
    for (holder, folder_id, moves) in [
        ("Trash", 3, true),
        ("Junk", 6, true),
        ("Trash/Old", 7, true),
        ("Projects", 5, false),
        ("Drafts", 2, false),
    ] {
        let (_temp, core, config, server) = draft_account(with_draft_in(holder)).await;
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role, uidvalidity, parent_id)
                     VALUES (6, 1, 'Junk', 'spam', 7, NULL), (7, 1, 'Trash/Old', NULL, 7, 3)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let draft_id = synced_draft(&core, folder_id).await;
        core.take_draft_back(draft_id).await.unwrap();
        let home = if moves { 2 } else { folder_id };
        assert_eq!(folder_of(&core, draft_id).await, Some(home), "{holder}");
        let mut session = server.connect().await;
        run_queue(&core, &config, &mut session).await;

        assert_eq!(folder_of(&core, draft_id).await, Some(home), "{holder}");
        assert_eq!(messages_here(&core).await, 1, "{holder}");
        let there = if moves { "Drafts" } else { holder };
        for (name, (_, mail)) in server.mailboxes() {
            assert_eq!(mail.len(), usize::from(name == there), "{holder}: {name}");
        }
        let queued = queued_moves(&core).await;
        assert_eq!(queued.len(), usize::from(moves), "{holder}");
        assert!(queued.iter().all(|(_, state, _)| state == "done"));
    }
}

/// A draft in Trash with a file still on the server. The file has no place to
/// be asked for while the draft moves, so it comes first, and the draft stays
/// in Trash if it doesn't.
#[tokio::test]
async fn a_draft_to_go_on_with_is_all_here_before_it_moves() {
    let (_temp, core, _config, _server) = draft_account(with_draft_in("Trash")).await;
    let draft_id = synced_draft(&core, 3).await;
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO attachments (message_id, part_id, imap_section, filename, mime_type)
                 VALUES (?1, '2', '2', 'plan.txt', 'text/plain')",
                [draft_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(core.draft_to_go_on_with(draft_id).await.is_err());
    assert_eq!(folder_of(&core, draft_id).await, Some(3));
    assert!(queued_moves(&core).await.is_empty());

    let db = core.db.clone();
    let (body_tx, mut body_rx) = tokio::sync::mpsc::channel(4);
    let worker = tokio::spawn(async move {
        while let Some(asked) = body_rx.recv().await {
            let PriorityFetchCmd::Attachment { complete, .. } = asked else {
                continue;
            };
            let row = db.read(move |conn| repo::messages::get_row(conn, draft_id));
            let has_place = row.await.unwrap().unwrap().uid.is_some();
            let file = has_place.then(|| b"The plan".to_vec());
            let _ = complete.send(file.ok_or_else(|| "no place on the server".to_owned()));
        }
    });
    core.handles
        .write()
        .await
        .insert(1, AccountHandle::for_test_bodies(1, body_tx, worker));
    let draft = core.draft_to_go_on_with(draft_id).await.unwrap();
    assert_eq!(draft.body_text, "Old");
    let [file] = draft.attachments.as_slice() else {
        panic!("{:?}", draft.attachments);
    };
    assert_eq!(file.filename, "plan.txt");
    assert_eq!(std::fs::read(&file.file_path).unwrap(), b"The plan");
    assert_eq!(folder_of(&core, draft_id).await, Some(2));
    assert_eq!(queued_moves(&core).await.len(), 1);
}

/// A server that keeps the draft in Trash: it is there again, one of it.
#[tokio::test]
async fn a_draft_the_server_does_not_let_out_of_trash_is_there_again() {
    let (_temp, core, config, server) = draft_account(with_draft_in("Trash")).await;
    server.now(|ways| ways.refusing = ["monday@mail.example".to_owned()].into());
    let draft_id = synced_draft(&core, 3).await;
    core.take_draft_back(draft_id).await.unwrap();
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;

    assert_eq!(folder_of(&core, draft_id).await, Some(3));
    assert_eq!(messages_here(&core).await, 1);
    assert_eq!(server.mailbox("Trash").len(), 1);
    assert!(server.mailbox("Drafts").is_empty());
    let queued = queued_moves(&core).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].1, "failed");
}

/// Without a folder to go to, the draft stays where it is and the user reads
/// why.
#[tokio::test]
async fn a_draft_stays_in_trash_without_a_drafts_folder() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let draft_id = synced_draft(&core, 3).await;
    core.db
        .write(|conn| {
            conn.execute("DELETE FROM folders WHERE id = 2", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let error = core.take_draft_back(draft_id).await.unwrap_err();
    assert_eq!(error.to_string(), "not found: no drafts folder");
    assert_eq!(folder_of(&core, draft_id).await, Some(3));
    assert!(queued_moves(&core).await.is_empty());
}

/// A draft kept in another folder goes to Drafts with its first save, with
/// the text written here, and the server has one of it, too.
#[tokio::test]
async fn a_draft_saved_in_another_folder_ends_as_one_in_drafts() {
    for holder in ["Projects", "Trash"] {
        let folder_id = if holder == "Trash" { 3 } else { 5 };
        let (_temp, core, config, server) = draft_account(with_draft_in(holder)).await;
        let draft_id = synced_draft(&core, folder_id).await;
        for text in ["New", "Newer"] {
            let mut draft = core.get_draft(draft_id).await.unwrap();
            draft.draft_id = Some(draft_id);
            draft.body_text = text.into();
            assert_eq!(core.save_draft(draft).await.unwrap(), draft_id);
        }
        assert_eq!(folder_of(&core, draft_id).await, Some(2), "{holder}");
        let written = core.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM drafts_meta WHERE message_id = ?1)",
                [draft_id],
                |row| row.get::<_, bool>(0),
            )?)
        });
        assert!(written.await.unwrap(), "{holder}");
        let mut session = server.connect().await;
        run_queue(&core, &config, &mut session).await;

        assert_eq!(folder_of(&core, draft_id).await, Some(2), "{holder}");
        assert_eq!(messages_here(&core).await, 1, "{holder}");
        assert_eq!(server.mailbox("Drafts").len(), 1, "{holder}");
        assert!(server.mailbox(holder).is_empty(), "{holder}");
        assert_eq!(core.get_draft(draft_id).await.unwrap().body_text, "Newer");
        let moved = ("move".to_string(), "done".to_string(), None);
        assert_eq!(queued_moves(&core).await, [moved], "{holder}");
    }
}

/// Only drafts move into Drafts. A conversation counts as far as the folder
/// it is listed in has it, and no other mail of it moves along.
#[tokio::test]
async fn only_drafts_move_into_drafts() {
    use crate::models::ActionParams;
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    // A reply in Trash, whose original is in the Inbox, and another message.
    let (thread_id, original, reply, other_thread, other) = core
        .db
        .write(|conn| {
            let (thread_id, original) =
                testutil::seed_message(conn, "alice@mail.example", "Plans", false);
            let (stray, reply) = testutil::seed_message(conn, "me@mail.example", "Plans", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1, thread_id = ?2, folder_id = 3, uid = 90 WHERE id = ?1",
                [reply, thread_id],
            )?;
            conn.execute("DELETE FROM threads WHERE id = ?1", [stray])?;
            let (other_thread, other) =
                testutil::seed_message(conn, "bob@mail.example", "Lunch", false);
            conn.execute("UPDATE messages SET folder_id = 3 WHERE id = ?1", [other])?;
            Ok((thread_id, original, reply, other_thread, other))
        })
        .await
        .unwrap();
    let inbox = folder_of(&core, original).await;
    let conversation = |id| ActionTarget::Threads(vec![id]);
    let message = |id| ActionTarget::Messages(vec![id]);
    for (mail, drafts) in [
        (vec![(conversation(thread_id), Some(3))], true),
        (vec![(message(reply), None)], true),
        (vec![(conversation(thread_id), None)], false),
        (vec![(conversation(thread_id), inbox)], false),
        (vec![(message(original), None)], false),
        (vec![(message(reply), None), (message(other), None)], false),
        (
            vec![
                (conversation(thread_id), Some(3)),
                (conversation(other_thread), Some(3)),
            ],
            false,
        ),
        (Vec::new(), false),
    ] {
        assert_eq!(
            core.all_drafts(mail.clone()).await.unwrap(),
            drafts,
            "{mail:?}"
        );
    }

    let into_drafts = |target, from| {
        core.perform_action(PerformActionArgs {
            kind: ActionKind::Move,
            target,
            params: Some(ActionParams {
                target_folder_id: Some(2),
                source_folder_id: from,
                ..Default::default()
            }),
        })
    };
    for (target, from) in [
        (message(original), None),
        (ActionTarget::Messages(vec![original, reply]), None),
        (conversation(thread_id), None),
        (conversation(other_thread), Some(3)),
    ] {
        let error = into_drafts(target, from).await.unwrap_err();
        assert_eq!(error.to_string(), "only drafts can move to Drafts");
    }
    assert!(queued_moves(&core).await.is_empty());
    assert_eq!(folder_of(&core, reply).await, Some(3));

    into_drafts(conversation(thread_id), Some(3)).await.unwrap();
    assert_eq!(folder_of(&core, reply).await, Some(2));
    assert_eq!(folder_of(&core, original).await, inbox);
    assert_eq!(folder_of(&core, other).await, Some(3));
    assert_eq!(queued_moves(&core).await.len(), 1);
}

/// Where all of a conversation is, or of the messages chosen of it.
#[tokio::test]
async fn mail_is_in_the_folders_that_all_of_it_is_in() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    // Of each conversation, the folders its messages are in, their home first.
    const INBOX: i64 = 1;
    const DRAFTS: i64 = 2;
    const TRASH: i64 = 3;
    const PROJECTS: i64 = 5;
    const SENT: i64 = 6;
    const ARCHIVE: i64 = 7;
    const ALL: i64 = 8;
    const IN_TRASH: i64 = 9;
    let conversations: [&[&[i64]]; 9] = [
        &[&[INBOX]],
        &[&[INBOX], &[SENT], &[DRAFTS]],
        &[&[INBOX], &[PROJECTS]],
        &[&[ARCHIVE, PROJECTS], &[PROJECTS]],
        // In the Inbox it isn't archived yet.
        &[&[INBOX, ARCHIVE, PROJECTS, ALL]],
        &[&[ARCHIVE, ALL]],
        &[&[SENT]],
        // What was thrown away says nothing of the rest.
        &[&[INBOX], &[TRASH], &[IN_TRASH]],
        &[&[TRASH]],
    ];
    let seeded = core
        .db
        .write(move |conn| {
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role)
                   VALUES (6, 1, 'Sent', 'sent'), (7, 1, 'Archive', 'archive'),
                          (8, 1, 'All Mail', 'all');
                 INSERT INTO folders (id, account_id, path, parent_id)
                   VALUES (9, 1, 'Trash/Old', 3);",
            )?;
            let mut seeded = Vec::new();
            for messages in conversations {
                let (thread, first) =
                    testutil::seed_message(conn, "alice@mail.example", "Plans", false);
                let mut ids = vec![first];
                for _ in 1..messages.len() {
                    let (_, next) =
                        testutil::seed_message(conn, "alice@mail.example", "Plans", false);
                    conn.execute(
                        "UPDATE messages SET thread_id = ?2 WHERE id = ?1",
                        [next, thread],
                    )?;
                    ids.push(next);
                }
                for (id, folders) in ids.iter().zip(messages) {
                    conn.execute(
                        "UPDATE messages SET folder_id = ?2, is_draft = (?2 = 2) WHERE id = ?1",
                        [*id, folders[0]],
                    )?;
                    for folder in &folders[1..] {
                        conn.execute(
                            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, ?2)",
                            [id, folder],
                        )?;
                    }
                }
                seeded.push((thread, ids));
            }
            Ok(seeded)
        })
        .await
        .unwrap();
    let whole = seeded
        .iter()
        .map(|(thread, _)| ActionTarget::Threads(vec![*thread]))
        .collect();
    assert_eq!(
        core.folders_of_all(whole).await.unwrap(),
        [
            vec![INBOX],
            vec![INBOX],
            vec![],
            vec![PROJECTS],
            vec![INBOX, PROJECTS],
            vec![ARCHIVE, ALL],
            vec![SENT],
            vec![INBOX],
            vec![TRASH],
        ]
    );
    // A message chosen on its own is where it is, a reply too. One that is
    // gone is nowhere.
    let messages = [seeded[1].1[1], seeded[2].1[1], 9_999]
        .map(|id| ActionTarget::Messages(vec![id]))
        .to_vec();
    assert_eq!(
        core.folders_of_all(messages).await.unwrap(),
        [vec![SENT], vec![PROJECTS], vec![]]
    );
}

/// A move into the Inbox out of a list of no folder, such as a search, takes
/// neither the user's reply nor what was thrown away, unless the conversation
/// has nothing else.
#[tokio::test]
async fn a_conversation_comes_to_the_inbox_without_replies_and_deleted_mail() {
    use crate::models::ActionParams;
    const INBOX: i64 = 1;
    const TRASH: i64 = 3;
    const PROJECTS: i64 = 5;
    const SENT: i64 = 6;
    const SPAM: i64 = 7;
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let conversations: [&[i64]; 2] = [&[PROJECTS, SENT, TRASH, SPAM], &[SENT, TRASH]];
    let seeded = core
        .db
        .write(move |conn| {
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role)
                   VALUES (6, 1, 'Sent', 'sent'), (7, 1, 'Junk', 'spam');",
            )?;
            let mut seeded = Vec::new();
            for folders in conversations {
                let mut thread = None;
                let mut ids = Vec::new();
                for folder in folders {
                    let (own, id) =
                        testutil::seed_message(conn, "alice@mail.example", "Plans", false);
                    let thread = *thread.get_or_insert(own);
                    conn.execute(
                        "UPDATE messages SET thread_id = ?2, folder_id = ?3 WHERE id = ?1",
                        [id, thread, *folder],
                    )?;
                    ids.push(id);
                }
                seeded.push((thread.unwrap(), ids));
            }
            Ok(seeded)
        })
        .await
        .unwrap();
    let to_inbox = |target| {
        core.perform_action(PerformActionArgs {
            kind: ActionKind::Move,
            target,
            params: Some(ActionParams {
                target_folder_id: Some(INBOX),
                ..Default::default()
            }),
        })
    };
    let places = async |ids: &[i64]| {
        let mut places = Vec::new();
        for id in ids {
            places.push(folder_of(&core, *id).await.unwrap());
        }
        places
    };

    let (thread, ids) = &seeded[0];
    let moved = to_inbox(ActionTarget::Threads(vec![*thread]))
        .await
        .unwrap();
    assert_eq!(places(ids).await, [INBOX, SENT, TRASH, SPAM]);
    assert_eq!(moved.action_ids.len(), 1);
    assert!(core.undo_actions(moved.action_ids).await.unwrap());
    assert_eq!(places(ids).await, [PROJECTS, SENT, TRASH, SPAM]);
    // A message chosen on its own goes, a reply too.
    to_inbox(ActionTarget::Messages(vec![ids[1]]))
        .await
        .unwrap();
    assert_eq!(places(ids).await, [PROJECTS, INBOX, TRASH, SPAM]);

    let (thread, ids) = &seeded[1];
    to_inbox(ActionTarget::Threads(vec![*thread]))
        .await
        .unwrap();
    assert_eq!(places(ids).await, [INBOX, INBOX]);
}

/// Conversations with their messages in `places`, the folders of each, its
/// home first. Beside the folders of [`draft_account`] there are Sent (6),
/// Archive (7) with one for a year (8) and the user's own division of it (9),
/// Receipts (10), a folder inside Trash (11), and Spam (12) with one inside
/// (13). Returns each conversation with its messages.
async fn seed_places(
    core: &Core,
    places: &'static [&'static [&'static [i64]]],
) -> Vec<(i64, Vec<i64>)> {
    core.db
        .write(move |conn| {
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role, parent_id)
                   VALUES (6, 1, 'Sent', 'sent', NULL), (7, 1, 'Archive', 'archive', NULL),
                          (8, 1, 'Archive/2026', NULL, 7), (9, 1, 'Archive/Old', NULL, 7),
                          (10, 1, 'Receipts', NULL, NULL), (11, 1, 'Trash/Old', NULL, 3),
                          (12, 1, 'Spam', 'spam', NULL), (13, 1, 'Spam/Old', NULL, 12);",
            )?;
            let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
            settings.archived_by_date = true;
            repo::accounts::set_settings(conn, 1, &settings)?;
            let mut seeded = Vec::new();
            for messages in places {
                let mut thread = None;
                let mut ids = Vec::new();
                for folders in *messages {
                    let (own, id) =
                        testutil::seed_message(conn, "alice@mail.example", "Plans", false);
                    let thread = *thread.get_or_insert(own);
                    conn.execute(
                        "UPDATE messages SET thread_id = ?2, folder_id = ?3 WHERE id = ?1",
                        [id, thread, folders[0]],
                    )?;
                    if folders.len() > 1 {
                        repo::gmail::set_message_folders(conn, id, folders)?;
                    }
                    ids.push(id);
                }
                seeded.push((thread.unwrap(), ids));
            }
            Ok(seeded)
        })
        .await
        .unwrap()
}

/// Moves the conversation `thread` out of the list of folder `from` into
/// `to`.
async fn move_out(
    core: &Core,
    thread: i64,
    from: Option<i64>,
    to: i64,
) -> crate::models::ActionResult {
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Move,
        target: ActionTarget::Threads(vec![thread]),
        params: Some(crate::models::ActionParams {
            target_folder_id: Some(to),
            source_folder_id: from,
            ..Default::default()
        }),
    })
    .await
    .unwrap()
}

async fn homes_of(core: &Core, ids: &[i64]) -> Vec<i64> {
    let mut homes = Vec::new();
    for id in ids {
        homes.push(folder_of(core, *id).await.unwrap());
    }
    homes
}

/// Makes the account of [`seed_places`] a JMAP one, whose messages can be in
/// several mailboxes.
async fn use_mailboxes(core: &Core) {
    core.db
        .write(|conn| {
            conn.execute_batch(
                "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1;
                 UPDATE folders SET jmap_id = 'folder-' || id WHERE account_id = 1;
                 UPDATE messages SET jmap_id = 'mail-' || id WHERE account_id = 1;
                 INSERT OR IGNORE INTO message_folders (message_id, folder_id)
                   SELECT id, folder_id FROM messages WHERE account_id = 1;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The mailboxes that each of these messages is in.
async fn mailboxes_of(core: &Core, ids: &[i64]) -> Vec<Vec<i64>> {
    let ids = ids.to_vec();
    core.db
        .read(move |conn| {
            let mut mailboxes = Vec::new();
            for id in ids {
                let mut folders = crate::folder_ids(conn, id)?;
                folders.sort_unstable();
                mailboxes.push(folders);
            }
            Ok(mailboxes)
        })
        .await
        .unwrap()
}

/// A conversation leaves the folder whose list is open with what that folder
/// has of it. Its other mail stays, and Undo brings back what went.
#[tokio::test]
async fn a_conversation_leaves_a_folder_with_the_mail_that_is_there() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[1], &[5], &[6], &[3]]]).await;
    let (thread, ids) = &seeded[0];
    for (from, after) in [
        (1, [10, 5, 6, 3]),
        (5, [1, 10, 6, 3]),
        (6, [1, 5, 10, 3]),
        (3, [1, 5, 6, 10]),
    ] {
        let moved = move_out(&core, *thread, Some(from), 10).await;
        assert!(!moved.gone, "out of {from}");
        assert_eq!(homes_of(&core, ids).await, after, "out of {from}");
        assert!(core.undo_actions(moved.action_ids).await.unwrap());
        assert_eq!(homes_of(&core, ids).await, [1, 5, 6, 3], "out of {from}");
    }
}

/// A search in Trash or Spam also finds the mail in the folders inside, so
/// that goes with the rest. A folder inside opened by itself has only its own.
#[tokio::test]
async fn a_conversation_leaves_trash_and_spam_with_the_folders_inside() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let places: &[&[&[i64]]] = &[
        &[&[1], &[3], &[11], &[13]],
        &[&[6], &[11]],
        &[&[1], &[12], &[13], &[11]],
        &[&[3], &[11]],
        &[&[1], &[11]],
        &[&[10], &[12], &[13], &[11]],
        &[&[3], &[11]],
    ];
    let seeded = seed_places(&core, places).await;
    for (at, from, to, after) in [
        (0, 3, 10, vec![1, 10, 10, 13]),
        (1, 3, 10, vec![6, 10]),
        (2, 12, 10, vec![1, 10, 10, 11]),
        (3, 11, 10, vec![3, 10]),
    ] {
        let (thread, ids) = &seeded[at];
        let whole = ActionTarget::Threads(vec![*thread]);
        assert!(
            core.folder_lists(whole, from).await.unwrap(),
            "out of {from}"
        );
        let moved = move_out(&core, *thread, Some(from), to).await;
        assert!(!moved.gone, "out of {from}");
        assert_eq!(homes_of(&core, ids).await, after, "out of {from}");
    }

    // To the Inbox, mail in Spam goes as what is no spam.
    let (thread, ids) = &seeded[5];
    core.perform_action(PerformActionArgs {
        kind: ActionKind::NotSpam,
        target: ActionTarget::Threads(vec![*thread]),
        params: None,
    })
    .await
    .unwrap();
    assert_eq!(homes_of(&core, ids).await, [10, 1, 1, 11]);

    // A deleted reply that nobody sent goes back into Drafts, also beside
    // other deleted mail that only a search in Trash has.
    for (at, after) in [(4, vec![1, 2]), (6, vec![2, 11])] {
        let (thread, ids) = &seeded[at];
        let reply = if at == 4 { ids[1] } else { ids[0] };
        core.db
            .write(move |conn| {
                conn.execute("UPDATE messages SET is_draft = 1 WHERE id = ?1", [reply])?;
                Ok(())
            })
            .await
            .unwrap();
        let whole = ActionTarget::Threads(vec![*thread]);
        let drafts = core.all_drafts(vec![(whole, Some(3))]).await.unwrap();
        assert!(drafts, "only the draft of {after:?}");
        move_out(&core, *thread, Some(3), 2).await;
        assert_eq!(homes_of(&core, ids).await, after);
    }
}

/// Out of a search or another list of no folder, sent replies and deleted
/// mail stay, whatever folder the rest goes to.
#[tokio::test]
async fn a_conversation_found_by_a_search_moves_without_replies_and_deleted_mail() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[1], &[5], &[6], &[3]], &[&[1], &[6]]]).await;
    let (thread, ids) = &seeded[0];
    move_out(&core, *thread, None, 10).await;
    assert_eq!(homes_of(&core, ids).await, [10, 10, 6, 3]);
    let (thread, ids) = &seeded[1];
    move_out(&core, *thread, None, 7).await;
    assert_eq!(homes_of(&core, ids).await, [7, 6]);
}

/// The Archive also lists the mail in its folders for years. One of those
/// opened by itself lists only its own.
#[tokio::test]
async fn a_conversation_leaves_the_archive_with_the_mail_of_its_years() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let places: &[&[&[i64]]] = &[&[&[7], &[8], &[9], &[6]], &[&[7], &[8], &[9], &[6]]];
    let seeded = seed_places(&core, places).await;
    let (thread, ids) = &seeded[0];
    move_out(&core, *thread, Some(7), 10).await;
    assert_eq!(homes_of(&core, ids).await, [10, 10, 9, 6]);
    let (thread, ids) = &seeded[1];
    move_out(&core, *thread, Some(8), 10).await;
    assert_eq!(homes_of(&core, ids).await, [7, 10, 9, 6]);
}

/// The Inbox also lists a conversation for an overdue reply, wherever its
/// mail is. That moves as out of a search. Another folder that has nothing of
/// a conversation any more moves nothing, and says so.
#[tokio::test]
async fn a_conversation_with_nothing_in_the_folder_moves_only_out_of_the_inbox() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[7], &[6], &[3]]]).await;
    let (thread, ids) = &seeded[0];
    let stayed = move_out(&core, *thread, Some(5), 10).await;
    assert!(stayed.gone && stayed.action_ids.is_empty() && stayed.refused.is_empty());
    assert_eq!(homes_of(&core, ids).await, [7, 6, 3]);

    let moved = move_out(&core, *thread, Some(1), 10).await;
    assert!(!moved.gone);
    assert_eq!(homes_of(&core, ids).await, [10, 6, 3]);

    // It is there already, which isn't the same as gone.
    let there = move_out(&core, *thread, Some(1), 10).await;
    assert!(!there.gone && there.action_ids.is_empty());
}

/// Which folders' lists still have some of a conversation, or a message.
#[tokio::test]
async fn a_folder_lists_what_it_has_of_a_conversation() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[8], &[6]]]).await;
    let (thread, ids) = &seeded[0];
    let whole = ActionTarget::Threads(vec![*thread]);
    let reply = ActionTarget::Messages(vec![ids[1]]);
    for (mail, folder, lists) in [
        (&whole, 6, true),
        (&whole, 7, true),
        (&whole, 8, true),
        (&whole, 1, false),
        (&reply, 6, true),
        (&reply, 7, false),
    ] {
        let found = core.folder_lists(mail.clone(), folder).await.unwrap();
        assert_eq!(found, lists, "{mail:?} in {folder}");
    }
}

/// A JMAP message in several mailboxes leaves the one whose list is open, and
/// a message that isn't in that one stays.
#[tokio::test]
async fn a_conversation_in_several_mailboxes_leaves_the_open_one() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[1, 5], &[1], &[5, 8]]]).await;
    let (thread, ids) = &seeded[0];
    use_mailboxes(&core).await;
    let filed = async || mailboxes_of(&core, ids).await;
    let before = filed().await;
    let moved = move_out(&core, *thread, Some(5), 10).await;
    assert_eq!(filed().await, [vec![1, 10], vec![1], vec![8, 10]]);
    assert!(core.undo_actions(moved.action_ids).await.unwrap());
    assert_eq!(filed().await, before);
    // Out of the Archive it leaves the folder for the year, not its home.
    move_out(&core, *thread, Some(7), 10).await;
    assert_eq!(filed().await, [vec![1, 5], vec![1], vec![5, 10]]);
}

/// Deleted mail and spam can be in the folder itself and in one inside. It
/// leaves both.
#[tokio::test]
async fn a_message_leaves_trash_and_the_folder_inside_together() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[3, 11, 5], &[11, 3]], &[&[12, 13]]]).await;
    use_mailboxes(&core).await;
    let (thread, ids) = &seeded[0];
    move_out(&core, *thread, Some(3), 10).await;
    assert_eq!(mailboxes_of(&core, ids).await, [vec![5, 10], vec![10]]);
    let (thread, ids) = &seeded[1];
    move_out(&core, *thread, Some(12), 10).await;
    assert_eq!(mailboxes_of(&core, ids).await, [[10]]);
}

/// Each account has an Archive with folders for years of its own.
#[tokio::test]
async fn a_conversation_leaves_the_archive_of_a_second_account() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[7], &[8], &[9], &[6]]]).await;
    let (thread, ids) = &seeded[0];
    // The folders from Sent to Receipts as the second account has them, whose
    // ids are 20 more, with the conversation in them.
    core.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                   SELECT 2, 'other@test.dev', provider, auth_kind, username, incoming_host,
                          incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                          settings_json
                   FROM accounts WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, role, parent_id)
                   SELECT id + 20, 2, path, role, parent_id + 20
                   FROM folders WHERE account_id = 1 AND id BETWEEN 6 AND 10 ORDER BY id;
                 UPDATE threads SET account_id = 2;
                 UPDATE messages SET account_id = 2, folder_id = folder_id + 20;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let whole = ActionTarget::Threads(vec![*thread]);
    assert!(core.folder_lists(whole.clone(), 27).await.unwrap());
    assert!(!core.folder_lists(whole, 7).await.unwrap());
    move_out(&core, *thread, Some(27), 30).await;
    assert_eq!(homes_of(&core, ids).await, [30, 30, 29, 26]);
}

/// The Archive can list a message for several folders. Out of its list the
/// message leaves them all, and out of the folder for a year only that one.
#[tokio::test]
async fn a_message_leaves_every_archived_folder_that_the_archive_lists() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[7, 8], &[8, 7, 9], &[8, 5]], &[&[5]]]).await;
    use_mailboxes(&core).await;
    let (thread, ids) = &seeded[0];
    let before = mailboxes_of(&core, ids).await;
    let moved = move_out(&core, *thread, Some(7), 10).await;
    assert_eq!(
        mailboxes_of(&core, ids).await,
        [vec![10], vec![9, 10], vec![5, 10]]
    );
    assert!(core.undo_actions(moved.action_ids).await.unwrap());
    assert_eq!(mailboxes_of(&core, ids).await, before);
    move_out(&core, *thread, Some(8), 10).await;
    assert_eq!(
        mailboxes_of(&core, ids).await,
        [vec![7, 10], vec![7, 9, 10], vec![5, 10]]
    );

    // A message chosen itself goes from where it is, also when the Archive
    // doesn't have it any more.
    let (_, ids) = &seeded[1];
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Move,
        target: ActionTarget::Messages(ids.clone()),
        params: Some(crate::models::ActionParams {
            target_folder_id: Some(10),
            source_folder_id: Some(7),
            ..Default::default()
        }),
    })
    .await
    .unwrap();
    assert_eq!(mailboxes_of(&core, ids).await, [[10]]);
}

/// Mail thrown away can keep its place in Sent, which doesn't list it there,
/// so it stays where it is. A folder of the user's own lists such mail.
#[tokio::test]
async fn a_conversation_leaves_sent_without_its_deleted_replies() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let places: &[&[&[i64]]] = &[
        &[&[1], &[6], &[3, 6], &[11, 6], &[12, 6]],
        &[&[1], &[3, 6]],
        &[&[1], &[3, 5]],
    ];
    let seeded = seed_places(&core, places).await;
    use_mailboxes(&core).await;
    let (thread, ids) = &seeded[0];
    move_out(&core, *thread, Some(6), 10).await;
    assert_eq!(
        mailboxes_of(&core, ids).await,
        [vec![1], vec![10], vec![3, 6], vec![6, 11], vec![6, 12]]
    );
    let (thread, ids) = &seeded[1];
    assert!(move_out(&core, *thread, Some(6), 10).await.gone);
    let whole = ActionTarget::Threads(vec![*thread]);
    assert!(!core.folder_lists(whole.clone(), 6).await.unwrap());
    assert!(core.folder_lists(whole, 3).await.unwrap());
    move_out(&core, *thread, Some(3), 10).await;
    assert_eq!(mailboxes_of(&core, ids).await, [vec![1], vec![6, 10]]);
    let (thread, ids) = &seeded[2];
    move_out(&core, *thread, Some(5), 10).await;
    assert_eq!(mailboxes_of(&core, ids).await, [vec![1], vec![10]]);
}

/// Drafts lists only drafts, and none that was thrown away and kept its place
/// there.
#[tokio::test]
async fn a_conversation_leaves_drafts_with_its_drafts() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[1], &[2], &[2], &[3, 2]]]).await;
    use_mailboxes(&core).await;
    let (thread, ids) = &seeded[0];
    let drafts = [ids[1], ids[3]];
    core.db
        .write(move |conn| {
            let sql = "UPDATE messages SET is_draft = 1 WHERE id IN (?1, ?2)";
            conn.execute(sql, drafts)?;
            Ok(())
        })
        .await
        .unwrap();
    for (id, lists) in [(ids[1], true), (ids[2], false), (ids[3], false)] {
        let message = ActionTarget::Messages(vec![id]);
        assert_eq!(core.folder_lists(message, 2).await.unwrap(), lists, "{id}");
    }
    move_out(&core, *thread, Some(2), 10).await;
    assert_eq!(
        mailboxes_of(&core, ids).await,
        [vec![1], vec![10], vec![2], vec![2, 3]]
    );
}

/// A copy takes the same mail of a conversation as a move: neither a sent
/// reply nor a deleted message gets the folder, but out of their own folders.
/// Mail that is there already is not gone.
#[tokio::test]
async fn a_copy_takes_the_mail_that_a_move_would() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let places: &[&[&[i64]]] = &[&[&[1], &[6], &[3]], &[&[1], &[6], &[3]]];
    let seeded = seed_places(&core, places).await;
    use_mailboxes(&core).await;
    // Copies conversation `at` to Receipts. Returns which of its messages are
    // there now, how many were copied, and whether none was in the list.
    let copy = async |at: usize, from| {
        let (thread, ids) = &seeded[at];
        let params = ActionParams {
            target_folder_id: Some(10),
            source_folder_id: from,
            ..Default::default()
        };
        let copied = core
            .perform_action(PerformActionArgs {
                kind: ActionKind::Copy,
                target: ActionTarget::Threads(vec![*thread]),
                params: Some(params),
            })
            .await
            .unwrap();
        let ids = ids.clone();
        let there = core
            .db
            .read(move |conn| {
                let mut there = Vec::new();
                for id in ids {
                    there.push(crate::folder_ids(conn, id)?.contains(&10));
                }
                Ok(there)
            })
            .await
            .unwrap();
        (there, copied.action_ids.len(), copied.gone)
    };
    assert_eq!(copy(0, Some(5)).await, (vec![false; 3], 0, true));
    assert_eq!(copy(0, Some(1)).await, (vec![true, false, false], 1, false));
    assert_eq!(copy(0, Some(1)).await, (vec![true, false, false], 0, false));
    assert_eq!(copy(0, Some(6)).await, (vec![true, true, false], 1, false));
    // Out of a search.
    assert_eq!(copy(1, None).await, (vec![true, false, false], 1, false));
    assert_eq!(copy(1, None).await, (vec![true, false, false], 0, false));
}

/// An overdue reply is done with once its conversation leaves the Inbox. A
/// move out of another folder leaves the Inbox as it is.
#[tokio::test]
async fn a_move_out_of_another_folder_keeps_an_overdue_reply() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let seeded = seed_places(&core, &[&[&[1], &[5], &[6]]]).await;
    let (thread, ids) = &seeded[0];
    let sent = ids[2];
    core.db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET is_outgoing = 1, message_id = 'sent@test.dev' WHERE id = ?1",
                [sent],
            )?;
            repo::reply_reminders::set(conn, 1, "sent@test.dev", 1)?;
            conn.execute("UPDATE reply_reminders SET due_at = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let reminders = async || {
        let count = "SELECT COUNT(*) FROM reply_reminders";
        core.db
            .read(move |conn| Ok(conn.query_row(count, [], |row| row.get::<_, i64>(0))?))
            .await
            .unwrap()
    };
    // Nothing is in Trash, and nothing in Projects goes for the Inbox's.
    move_out(&core, *thread, Some(3), 10).await;
    assert_eq!(reminders().await, 1);
    move_out(&core, *thread, Some(5), 10).await;
    assert_eq!(reminders().await, 1);
    move_out(&core, *thread, Some(1), 10).await;
    assert_eq!(homes_of(&core, ids).await, [10, 10, 6]);
    assert_eq!(reminders().await, 0);
}

/// A move that ends after its draft was sent leaves the message in Sent.
#[tokio::test]
async fn a_move_that_ends_late_leaves_a_sent_draft_where_it_is() {
    let (_temp, core, _config, _server) = draft_account(BTreeMap::new()).await;
    let draft_id = synced_draft(&core, 3).await;
    core.take_draft_back(draft_id).await.unwrap();
    core.db
        .write(move |conn| {
            let id = conn.query_row("SELECT id FROM pending_actions", [], |row| row.get(0))?;
            let moved = repo::actions::get(conn, id)?.unwrap();
            let sent = serde_json::json!({ "draftId": draft_id });
            let send = repo::actions::enqueue(conn, 1, "send", Some(draft_id), None, &sent, None)?;
            repo::actions::set_state(conn, send, "done", None)?;
            conn.execute(
                "UPDATE messages SET is_draft = 0, folder_id = 5, uid = NULL WHERE id = ?1",
                [draft_id],
            )?;
            repo::actions::note_moved(conn, &moved, 2, Some(20))
        })
        .await
        .unwrap();
    assert_eq!(folder_of(&core, draft_id).await, Some(5));
}

/// Sends the draft `draft_id` from here, over SMTP.
async fn send_out(core: &Core, config: &AccountConfig, draft_id: i64) {
    let (port, taken) = smtp_server("220 localhost ESMTP\r\n").await;
    let config = AccountConfig {
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        ..config.clone()
    };
    let send = core
        .db
        .write(move |conn| {
            let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
            settings.connection.smtp_security = ConnectionSecurity::None;
            settings.connection.smtp_login = LoginMethod::None;
            settings.sent_copy_policy = SentCopyPolicy::Server;
            repo::accounts::set_settings(conn, 1, &settings)?;
            repo::sender_identities::ensure_primary(conn, &config)?;
            conn.execute(
                "UPDATE messages SET from_addr = ?2,
                        to_json = '[{\"email\":\"alice@test.dev\"}]' WHERE id = ?1",
                rusqlite::params![draft_id, config.email],
            )?;
            let left = repo::sent_drafts::leave_imap_version(conn, draft_id, false)?;
            let payload = serde_json::json!({ "draftId": draft_id, "imapVersion": left });
            let send =
                repo::actions::enqueue(conn, 1, "send", Some(draft_id), None, &payload, None)?;
            Ok((AccountConfig { settings, ..config }, send))
        })
        .await
        .unwrap();
    let (config, send) = send;
    execute_due_sends(&core.sync_ctx(), &config).await.unwrap();
    assert_eq!(outcome(core, send).await, ("done".into(), None));
    assert_eq!(taken.load(Ordering::SeqCst), 1);
}

/// The server's drafts with their flags.
fn drafts_there(server: &Server) -> Vec<(u32, bool)> {
    let deleted = |flags: &[String]| flags.iter().any(|flag| flag == "\\Deleted");
    let drafts = server.mailbox("Drafts").into_iter();
    drafts
        .map(|draft| (draft.uid, deleted(&draft.flags)))
        .collect()
}

/// A draft that another device wrote goes from the server once it was sent
/// here, and nothing else does (#1606).
#[tokio::test]
async fn a_sent_draft_goes_from_the_server_too() {
    enum Then {
        Nothing,
        /// Another device saved a new version of the draft meanwhile.
        Changed,
        /// The server gave its mail new UIDs.
        Renumbered,
        /// The same, and the draft is another version.
        RenumberedAndChanged,
        NoUidplus,
    }
    let gone = vec![(6, false)];
    for (then, left) in [
        (Then::Nothing, gone.clone()),
        (Then::Changed, vec![(6, false), (21, false)]),
        (Then::Renumbered, vec![(6, false)]),
        (Then::RenumberedAndChanged, vec![(6, false), (7, false)]),
        (Then::NoUidplus, vec![(5, true), (6, false)]),
    ] {
        let mut mailboxes = with_draft_in("Drafts");
        let other = stored(6, "other@mail.example", &["\\Draft"]);
        mailboxes.get_mut("Drafts").unwrap().1.push(other);
        let (_temp, core, config, server) = draft_account(mailboxes).await;
        let draft_id = synced_draft(&core, 2).await;
        core.db
            .write(move |conn| {
                conn.execute("UPDATE messages SET size = 100 WHERE id = ?1", [draft_id])?;
                Ok(())
            })
            .await
            .unwrap();
        send_out(&core, &config, draft_id).await;
        let draft = |uid, size| super::stand_in::Stored {
            size,
            ..stored(uid, "monday@mail.example", &["\\Draft"])
        };
        let replace = |with| {
            server.change(|mailboxes| {
                let drafts = &mut mailboxes.get_mut("Drafts").unwrap().1;
                drafts.retain(|draft| draft.uid != 5);
                drafts.push(with);
            });
        };
        match then {
            Then::Nothing => {}
            Then::Changed => replace(draft(21, 120)),
            Then::Renumbered => {
                replace(draft(7, 100));
                server.now(|ways| ways.uid_validity = 8);
            }
            Then::RenumberedAndChanged => {
                replace(draft(7, 120));
                server.now(|ways| ways.uid_validity = 8);
            }
            Then::NoUidplus => server.now(|ways| ways.capabilities = "IMAP4rev1"),
        }
        let mut session = server.connect().await;
        run_queue(&core, &config, &mut session).await;
        assert_eq!(drafts_there(&server), left);
    }
}

/// So does the server's older version of a draft that was changed here, which has
/// another Message-ID than what went out. The server gave its mail new UIDs since.
#[tokio::test]
async fn the_older_version_of_a_sent_draft_goes_from_the_server_too() {
    let (_temp, core, config, server) = draft_account(with_draft_in("Drafts")).await;
    let draft_id = synced_draft(&core, 2).await;
    core.db
        .write(move |conn| {
            conn.execute("UPDATE messages SET size = 100 WHERE id = ?1", [draft_id])?;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [draft_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    server.now(|ways| ways.uid_validity = 8);
    send_out(&core, &config, draft_id).await;
    let row = core
        .db
        .read(move |conn| repo::messages::get_row(conn, draft_id));
    let sent = row.await.unwrap().unwrap().message_id;
    assert!(sent.is_some_and(|id| id != "monday@mail.example"));
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;
    assert!(drafts_there(&server).is_empty());
}

/// So does one whose move into Drafts was not over when it was sent, wherever
/// the server has it by then.
#[tokio::test]
async fn a_sent_draft_goes_from_the_server_in_the_middle_of_a_move() {
    for moved_first in [false, true] {
        let (_temp, core, config, server) = draft_account(with_draft_in("Trash")).await;
        let draft_id = synced_draft(&core, 3).await;
        core.db
            .write(move |conn| {
                conn.execute("UPDATE messages SET size = 100 WHERE id = ?1", [draft_id])?;
                Ok(())
            })
            .await
            .unwrap();
        core.take_draft_back(draft_id).await.unwrap();
        let mut session = server.connect().await;
        if moved_first {
            // Its new UID isn't known here yet.
            run_queue(&core, &config, &mut session).await;
            assert_eq!(drafts_there(&server), [(20, false)]);
        }
        send_out(&core, &config, draft_id).await;
        run_queue(&core, &config, &mut session).await;
        assert!(drafts_there(&server).is_empty(), "{moved_first}");
        assert!(server.mailbox("Trash").is_empty(), "{moved_first}");
    }
}

/// A draft whose send may have gone out can stand for the copy in Sent by the
/// time it is sent again. That copy is no draft, and stays.
#[tokio::test]
async fn the_copy_in_sent_does_not_go_as_a_draft() {
    let mut mailboxes = with_draft_in("Drafts");
    let copy = stored(9, "monday@mail.example", &["\\Seen"]);
    mailboxes.insert("Sent".into(), (20, vec![copy.clone()]));
    let (_temp, core, config, server) = draft_account(mailboxes).await;
    let draft_id = synced_draft(&core, 2).await;
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role, uidvalidity)
                 VALUES (40, 1, 'Sent', 'sent', 7)",
                [],
            )?;
            conn.execute(
                "UPDATE messages SET folder_id = 40, uid = 9 WHERE id = ?1",
                [draft_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    send_out(&core, &config, draft_id).await;
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;
    assert_eq!(server.mailbox("Sent"), [copy]);
}

/// A draft that was only ever here leaves nothing to do on the server.
#[tokio::test]
async fn a_draft_written_here_is_not_looked_for_once_sent() {
    let (_temp, core, config, _server) = draft_account(BTreeMap::new()).await;
    let draft_id = synced_draft(&core, 2).await;
    core.db
        .write(move |conn| {
            conn.execute("UPDATE messages SET uid = NULL WHERE id = ?1", [draft_id])?;
            Ok(())
        })
        .await
        .unwrap();
    send_out(&core, &config, draft_id).await;
    let queued = core.db.read(|conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM pending_actions WHERE kind = 'delete_draft'",
            [],
            |row| row.get::<_, i64>(0),
        )?)
    });
    assert_eq!(queued.await.unwrap(), 0);
}

/// An account that signs in to the server by itself, with the folder 2026 in
/// Trips and Plans in the one of the two that `path` names. The next UID in
/// Projects is `projects`. Returns Trips and Plans.
async fn plans_in(
    path: &'static str,
    projects: u32,
) -> (tempfile::TempDir, Core, AccountConfig, Server, [i64; 2]) {
    use crate::accounts::credentials::{self, Slot};
    let mut mailboxes = Mailboxes::from([
        ("INBOX".into(), (1, vec![])),
        ("Trips".into(), (1, vec![])),
        ("Trips/2026".into(), (1, vec![])),
        ("Projects".into(), (projects, vec![])),
    ]);
    mailboxes.insert(path.into(), (7, vec![stored(5, "plans@test.dev", &[])]));
    let (temp, core, config, server) = draft_account(mailboxes).await;
    let password = "password".to_owned();
    credentials::store_async(core.credentials.clone(), 1, Slot::Password, password)
        .await
        .unwrap();
    let port = server.port();
    let plans = core
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET incoming_host = '127.0.0.1', incoming_port = ?1,
                        settings_json =
                            json_set(settings_json, '$.connection.incomingSecurity', 'none')",
                [port],
            )?;
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, delimiter, uidvalidity)
                   VALUES (6, 1, 'Trips', '/', 7), (7, 1, 'Trips/2026', '/', 7);",
            )?;
            let (_, id) = testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev',
                        folder_id = (SELECT id FROM folders WHERE path = ?2)
                 WHERE id = ?1",
                rusqlite::params![id, path],
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    (temp, core, config, server, [6, plans])
}

/// Moves a message to another folder here, and returns the move that waits to
/// tell the server.
async fn moved_to(core: &Core, message: i64, folder: i64) -> i64 {
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Move,
        target: ActionTarget::Messages(vec![message]),
        params: Some(ActionParams {
            target_folder_id: Some(folder),
            ..Default::default()
        }),
    })
    .await
    .unwrap()
    .action_ids[0]
}

/// [`plans_in`] the folder 2026, with Plans on its way from there to Projects.
/// The server has neither done nor refused the move yet. Returns Trips, Plans
/// and its move.
async fn leaving_a_folder(
    projects: u32,
) -> (tempfile::TempDir, Core, AccountConfig, Server, [i64; 3]) {
    let (temp, core, config, server, [trips, plans]) = plans_in("Trips/2026", projects).await;
    let moved = moved_to(&core, plans, 5).await;
    (temp, core, config, server, [trips, plans, moved])
}

/// A folder looks empty here once its mail was moved out, while the server
/// still has that mail in it and would delete it with the folder, or with one
/// around it. So nothing is deleted until the mail is out.
#[tokio::test]
async fn a_folder_is_not_deleted_while_mail_is_leaving_it() {
    let (_temp, core, config, server, [trips, plans, moved]) = leaving_a_folder(10).await;
    core.db
        .write(move |conn| {
            repo::actions::bump_attempt(conn, moved, now_ms() + 60_000, "server busy")
        })
        .await
        .unwrap();
    let before = server.mailboxes();
    let refused = core.delete_folder(trips).await;
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    assert_eq!(server.commands(), Vec::<String>::new());
    assert_eq!(server.mailboxes(), before);
    let kept = core.db.read(move |conn| repo::folders::get(conn, trips));
    assert!(kept.await.unwrap().is_some());

    core.db
        .write(move |conn| repo::actions::expedite(conn, moved))
        .await
        .unwrap();
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;
    drop(session);
    core.delete_folder(trips).await.unwrap();
    let left = server.mailboxes().into_keys().collect::<Vec<_>>();
    assert_eq!(left, ["INBOX", "Projects"]);
    assert_eq!(
        server.mailbox("Projects"),
        [stored(10, "plans@test.dev", &[])]
    );
    assert_eq!(folder_of(&core, plans).await, Some(5));
}

/// A move that the server refuses puts the mail back in its folder, where it
/// is seen again. It doesn't keep the folder from being deleted after that.
#[tokio::test]
async fn a_move_that_failed_does_not_keep_its_folder() {
    let (_temp, core, config, server, [trips, plans, moved]) = leaving_a_folder(0).await;
    let refused = core.delete_folder(trips).await;
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;
    drop(session);
    assert_eq!(outcome(&core, moved).await.0, "failed");
    assert_eq!(folder_of(&core, plans).await, Some(7));
    core.delete_folder(trips).await.unwrap();
    let left = server.mailboxes().into_keys().collect::<Vec<_>>();
    assert_eq!(left, ["INBOX", "Projects"]);
    assert_eq!(folder_of(&core, plans).await, None);
}

/// A move that failed while a later one of the message waited isn't taken
/// back, so the server has the mail where it was at first. That folder looks
/// empty here, and stays until the later move is settled.
#[tokio::test]
async fn a_folder_stays_while_mail_that_never_left_it_waits_to_move_on() {
    let (_temp, core, config, server, [trips, plans, first]) = leaving_a_folder(0).await;
    let second = moved_to(&core, plans, 1).await;
    core.db
        .write(move |conn| {
            repo::actions::bump_attempt(conn, second, now_ms() + 60_000, "server busy")
        })
        .await
        .unwrap();
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;
    drop(session);
    assert_eq!(outcome(&core, first).await.0, "failed");
    assert_eq!(outcome(&core, second).await.0, "pending");
    assert_eq!(folder_of(&core, plans).await, Some(1));
    let before = server.mailboxes();
    let refused = core.delete_folder(trips).await;
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    assert_eq!(server.mailboxes(), before);
}

/// Mail that is on its way into a folder when that is deleted here is still
/// where it was on the server, so it is shown there again, with its star. One
/// that the server may have moved can be gone with the folder, and waits for
/// the next sync to tell.
#[tokio::test]
async fn mail_on_its_way_into_a_deleted_folder_is_back_where_it_was() {
    for tried in [false, true] {
        let (_temp, core, config, server, [trips, plans]) = plans_in("Trips", 10).await;
        let moved = moved_to(&core, plans, 5).await;
        core.perform_action(PerformActionArgs {
            kind: ActionKind::Star,
            target: ActionTarget::Messages(vec![plans]),
            params: None,
        })
        .await
        .unwrap();
        if tried {
            core.db
                .write(move |conn| repo::actions::note_may_have_run(conn, moved))
                .await
                .unwrap();
        }
        core.delete_folder(5).await.unwrap();
        assert!(!server.mailboxes().contains_key("Projects"));
        assert_eq!(outcome(&core, moved).await.0, "cancelled");
        let shown = core.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT folder_id, uid, is_starred, relink_pending FROM messages WHERE id = ?1",
                [plans],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        });
        let shown: (i64, Option<i64>, bool, bool) = shown.await.unwrap();
        let uid = (!tried).then_some(5);
        assert_eq!(shown, (trips, uid, true, tried), "tried: {tried}");

        let mut session = server.connect().await;
        run_queue(&core, &config, &mut session).await;
        drop(session);
        assert_eq!(
            server.mailbox("Trips"),
            [stored(5, "plans@test.dev", &["\\Flagged"])]
        );
        // Who deletes that folder now sees what is in it.
        core.delete_folder(trips).await.unwrap();
        assert_eq!(folder_of(&core, plans).await, None);
    }
}

/// Signing in can take a while. Mail that starts to leave in that time keeps
/// its folder too.
#[tokio::test]
async fn mail_that_leaves_while_the_app_signs_in_keeps_its_folder() {
    let (_temp, core, _config, server, [trips, plans]) = plans_in("Trips/2026", 10).await;
    let before = server.mailboxes();
    let answer = Arc::new(tokio::sync::Semaphore::new(0));
    server.now(|ways| ways.answers_late = Some(("LOGIN ", answer.clone())));
    let leave = async {
        server.got("LOGIN ").await;
        moved_to(&core, plans, 5).await;
        answer.add_permits(1);
    };
    let (refused, ()) = tokio::join!(core.delete_folder(trips), leave);
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    assert_eq!(server.mailboxes(), before);
}

/// Mail that starts to leave while the folders go one after the other keeps
/// those that are still there. The ones that are gone go here too.
#[tokio::test]
async fn mail_that_leaves_between_two_folders_keeps_the_second() {
    let (_temp, core, _config, server, [trips, plans]) = plans_in("Trips", 10).await;
    let answer = Arc::new(tokio::sync::Semaphore::new(0));
    server.now(|ways| ways.answers_late = Some(("DELETE ", answer.clone())));
    let leave = async {
        server.got("DELETE ").await;
        moved_to(&core, plans, 5).await;
        answer.add_permits(2);
    };
    let (refused, ()) = tokio::join!(core.delete_folder(trips), leave);
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    let left = server.mailboxes().into_keys().collect::<Vec<_>>();
    assert_eq!(left, ["INBOX", "Projects", "Trips"]);
    assert_eq!(server.mailbox("Trips"), [stored(5, "plans@test.dev", &[])]);
    let folders = core.db.read(|conn| repo::folders::list(conn, Some(1)));
    let folders = folders.await.unwrap();
    let ours = folders
        .iter()
        .filter(|folder| folder.path.starts_with("Trips"));
    assert_eq!(ours.map(|folder| folder.id).collect::<Vec<_>>(), [trips]);
}

/// The server refuses to move a message out of its folder, and then doesn't
/// find it where a later move was to take it from. It is shown where the
/// server has it again, and not lost with a folder that looks empty.
#[tokio::test]
async fn mail_whose_moves_all_failed_is_back_where_the_server_has_it() {
    let (_temp, core, config, server, [trips, plans, first]) = leaving_a_folder(10).await;
    server.now(|ways| ways.answers = vec![("UID MOVE", "NO [NOPERM] Not here")]);
    let second = moved_to(&core, plans, 1).await;
    let before = server.mailboxes();
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;
    drop(session);
    assert_eq!(outcome(&core, first).await.0, "failed");
    assert_eq!(outcome(&core, second).await.0, "failed");
    assert_eq!(server.mailboxes(), before);
    let row = core
        .db
        .read(move |conn| repo::messages::get_row(conn, plans));
    let row = row.await.unwrap().unwrap();
    assert_eq!((row.folder_id, row.uid), (Some(7), Some(5)));

    // Who deletes the folder now sees what is in it.
    core.delete_folder(trips).await.unwrap();
    assert_eq!(folder_of(&core, plans).await, None);
}

/// A later move that fails puts the mail back where the one before it, which
/// went through, has brought it.
#[tokio::test]
async fn a_later_move_that_failed_goes_back_to_where_the_first_brought_it() {
    let (_temp, core, config, server, [_, plans, first]) = leaving_a_folder(10).await;
    server.now(|ways| ways.answers = vec![("UID MOVE 10 ", "NO [NOPERM] Not here")]);
    let second = moved_to(&core, plans, 1).await;
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;
    drop(session);
    assert_eq!(outcome(&core, first).await.0, "done");
    assert_eq!(outcome(&core, second).await.0, "failed");
    assert_eq!(
        server.mailbox("Projects"),
        [stored(10, "plans@test.dev", &[])]
    );
    assert_eq!(folder_of(&core, plans).await, Some(5));
}

/// Lets the server hear of a move only later, or try it again when its answer
/// was `lost`.
async fn held(core: &Core, moved: i64, lost: bool) {
    let write = core.db.write(move |conn| {
        if lost {
            repo::actions::note_may_have_run(conn, moved)?;
        }
        repo::actions::bump_attempt(conn, moved, now_ms() + 60_000, "server busy")
    });
    write.await.unwrap();
}

/// The server refuses to move a message out of its folder, and the user takes
/// the move after that back while it waits. The message is shown where the
/// server has it, and not lost with a folder that looks empty.
#[tokio::test]
async fn undo_after_a_refused_move_shows_the_mail_where_the_server_has_it() {
    for lost in [false, true] {
        let (_temp, core, config, server, [trips, plans, first]) = leaving_a_folder(10).await;
        let second = moved_to(&core, plans, 1).await;
        held(&core, second, lost).await;
        server.now(|ways| ways.answers = vec![("UID MOVE", "NO [NOPERM] Not here")]);
        let mut session = server.connect().await;
        run_queue(&core, &config, &mut session).await;
        assert_eq!(outcome(&core, first).await.0, "failed");
        assert_eq!(outcome(&core, second).await.0, "pending");
        server.now(|ways| ways.answers.clear());
        assert!(core.undo_actions(vec![second]).await.unwrap());
        run_queue(&core, &config, &mut session).await;
        drop(session);

        // Who deletes the folder now sees what is in it.
        let shown = folder_of(&core, plans).await;
        core.delete_folder(trips).await.unwrap();
        let kept = server.mailboxes().into_values().flat_map(|(_, mail)| mail);
        assert_eq!((shown, kept.count()), (Some(7), 0), "answer lost: {lost}");
        assert_eq!(folder_of(&core, plans).await, None);
    }
}

/// The server refuses a move out of Trash, and the user empties Trash while a
/// later move of that message waits. Its mail is still in Trash there, so
/// Empty Trash waits too, and ends when that move fails or is taken back.
#[tokio::test]
async fn empty_trash_ends_with_the_last_of_several_moves_out_of_trash() {
    for undone in [false, true] {
        let (_temp, core, config, server, (plans, first)) = taken_out_of_trash(10).await;
        let second = moved_to(&core, plans, 1).await;
        held(&core, second, false).await;
        server.now(|ways| ways.answers = vec![("UID MOVE", "NO [NOPERM] Not here")]);
        let mut session = server.connect().await;
        run_queue(&core, &config, &mut session).await;
        assert_eq!(outcome(&core, first).await.0, "failed");
        let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
        run_queue(&core, &config, &mut session).await;
        assert_eq!(server.mailbox("Trash").len(), 2, "undone: {undone}");
        assert_eq!(outcome(&core, emptied).await.0, "pending");

        if undone {
            assert!(core.undo_actions(vec![second]).await.unwrap());
        } else {
            let now = core
                .db
                .write(move |conn| repo::actions::expedite(conn, second));
            now.await.unwrap();
        }
        run_queue(&core, &config, &mut session).await;
        assert_eq!(server.mailbox("Trash").len(), 2, "undone: {undone}");
        assert_eq!(outcome(&core, emptied).await.0, "failed");
        assert_eq!(folder_of(&core, plans).await, Some(3));
    }
}
