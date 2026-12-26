//! What is done to mail whose folders don't allow all of it, as those of
//! someone else's account may not (RFC 8621 section 2, `myRights`).

use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::db::testutil;
use crate::repo::folders::FolderPermissions;

/// The folders of account 1. All but the last allow everything, and that
/// one only lets its mail be read.
const INBOX: i64 = 1;
const TRASH: i64 = 2;
const SPAM: i64 = 3;
const PROJECT: i64 = 4;
const SHARED: i64 = 5;

const NOTHING: MailRights = MailRights {
    add: false,
    remove: false,
    mark_read: false,
    set_keywords: false,
};

async fn core() -> (tempfile::TempDir, Core) {
    let directory = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE accounts SET mail_protocol = 'jmap';
                 UPDATE folders SET jmap_id = 'inbox';
                 INSERT INTO folders (id, account_id, path, role, jmap_id) VALUES
                   (2, 1, 'Trash', 'trash', 'trash'), (3, 1, 'Spam', 'spam', 'spam'),
                   (4, 1, 'Project', NULL, 'project'), (5, 1, 'Shared', NULL, 'shared');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    allow(&core, SHARED, NOTHING).await;
    (directory, core)
}

/// Let `folder`'s mail be changed as `mail` says.
async fn allow(core: &Core, folder: i64, mail: MailRights) {
    let permissions = FolderPermissions {
        mail,
        ..FolderPermissions::FULL
    };
    core.db
        .write(move |conn| repo::folders::set_permissions(conn, folder, permissions))
        .await
        .unwrap();
}

/// A message from `sender` in `folders`, at home in the first: its
/// conversation and itself.
async fn message(core: &Core, sender: &'static str, folders: &'static [i64]) -> (i64, i64) {
    core.db
        .write(move |conn| {
            let (thread, message) = testutil::seed_message(conn, sender, "Plans", false);
            conn.execute(
                "UPDATE messages SET folder_id = ?2, uid = NULL WHERE id = ?1",
                rusqlite::params![message, folders[0]],
            )?;
            repo::gmail::set_message_folders(conn, message, folders)?;
            Ok((thread, message))
        })
        .await
        .unwrap()
}

/// Put `message` in the conversation `thread` too.
async fn join(core: &Core, thread: i64, message: i64) {
    core.db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET thread_id = ?1 WHERE id = ?2",
                [thread, message],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The folder `message` is at home in, and whether it is read and starred.
async fn state(core: &Core, message: i64) -> (i64, bool, bool) {
    core.db
        .read(move |conn| {
            let row = repo::messages::get_row(conn, message)?.unwrap();
            Ok((row.folder_id.unwrap(), row.is_read, row.is_starred))
        })
        .await
        .unwrap()
}

/// The kinds of the actions on their way to the server, oldest first.
async fn queued(core: &Core) -> Vec<String> {
    core.db
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT kind FROM pending_actions ORDER BY id")?;
            let kinds = stmt.query_map([], |row| row.get(0))?;
            Ok(kinds.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

async fn perform(core: &Core, kind: ActionKind, target: ActionTarget) -> Result<ActionResult> {
    let params = None;
    core.perform_action(PerformActionArgs {
        kind,
        target,
        params,
    })
    .await
}

/// That the folders didn't allow `kind`.
fn refused<T: std::fmt::Debug>(kind: ActionKind, result: Result<T>) {
    assert!(
        matches!(&result, Err(CoreError::NotAllowed(refused)) if *refused == kind),
        "{kind:?}: {result:?}"
    );
}

#[tokio::test]
async fn a_selection_changes_where_its_folders_allow_it() {
    let (_directory, core) = core().await;
    let (_, mine) = message(&core, "ana@example.org", &[INBOX]).await;
    let (_, shared) = message(&core, "ana@example.org", &[SHARED]).await;
    for kind in [ActionKind::MarkRead, ActionKind::Star, ActionKind::Trash] {
        let both = ActionTarget::Messages(vec![mine, shared]);
        let result = perform(&core, kind, both).await.unwrap();
        assert_eq!(result.action_ids.len(), 1, "{kind:?}");
        assert_eq!(result.refused, [shared], "{kind:?}");
        // Alone, there is nothing to do.
        let alone = ActionTarget::Messages(vec![shared]);
        refused(kind, perform(&core, kind, alone).await);
    }
    assert_eq!(state(&core, mine).await, (TRASH, true, true));
    assert_eq!(state(&core, shared).await, (SHARED, false, false));
    assert_eq!(queued(&core).await, ["mark_read", "star", "trash"]);
}

/// A selection from the unified inbox may hold mail of a mailbox whose owner
/// shares its Inbox alone.
#[tokio::test]
async fn mail_of_a_share_stays_where_its_owner_shares_no_other_folder() {
    let (_directory, core) = core().await;
    let (_, mail) = message(&core, "ana@example.org", &[INBOX]).await;
    let archive = || {
        let mail = ActionTarget::Messages(vec![mail]);
        perform(&core, ActionKind::Archive, mail)
    };
    // An account of the user's own could have an Archive.
    let own = archive().await;
    assert!(matches!(own, Err(CoreError::NoArchive(_))), "{own:?}");

    let shared = "UPDATE accounts SET settings_json = json_set(settings_json,
                      '$.connection.oauthLoginEmail', 'me@example.org')";
    core.db
        .write(move |conn| Ok(conn.execute(shared, [])?))
        .await
        .unwrap();
    refused(ActionKind::Archive, archive().await);
    assert_eq!(state(&core, mail).await.0, INBOX);
}

#[tokio::test]
async fn a_conversation_is_starred_on_the_newest_message_that_can_be() {
    let (_directory, core) = core().await;
    let (thread, older) = message(&core, "ana@example.org", &[PROJECT]).await;
    let (_, newer) = message(&core, "ben@example.org", &[SHARED]).await;
    join(&core, thread, newer).await;

    let whole = ActionTarget::Threads(vec![thread]);
    let result = perform(&core, ActionKind::Star, whole.clone())
        .await
        .unwrap();
    assert!(result.refused.is_empty());
    assert!(state(&core, older).await.2);
    assert!(!state(&core, newer).await.2);

    allow(&core, PROJECT, NOTHING).await;
    refused(
        ActionKind::Star,
        perform(&core, ActionKind::Star, whole).await,
    );
}

#[tokio::test]
async fn a_conversation_stays_snoozed_while_its_inbox_keeps_some_of_it() {
    let (_directory, core) = core().await;
    let (thread, filed) = message(&core, "ana@example.org", &[PROJECT]).await;
    let (_, kept) = message(&core, "ben@example.org", &[INBOX]).await;
    join(&core, thread, kept).await;
    let snoozed = async || {
        let snoozed = "SELECT EXISTS (SELECT 1 FROM snoozes WHERE thread_id = ?1)";
        core.db
            .read(move |conn| Ok(conn.query_row(snoozed, [thread], |row| row.get::<_, bool>(0))?))
            .await
            .unwrap()
    };
    core.db
        .write(move |conn| repo::snoozes::set(conn, thread, 1, now_ms() + 60_000, None))
        .await
        .unwrap();

    allow(&core, INBOX, NOTHING).await;
    let whole = ActionTarget::Threads(vec![thread]);
    let result = perform(&core, ActionKind::Trash, whole.clone())
        .await
        .unwrap();
    assert_eq!(result.refused, [kept]);
    assert_eq!(state(&core, filed).await.0, TRASH);
    assert_eq!(state(&core, kept).await.0, INBOX);
    assert!(snoozed().await);

    allow(&core, INBOX, MailRights::ALL).await;
    perform(&core, ActionKind::Trash, whole).await.unwrap();
    assert_eq!(state(&core, kept).await.0, TRASH);
    assert!(!snoozed().await);
}

#[tokio::test]
async fn a_label_the_server_never_hears_of_goes_on_any_mail() {
    let (_directory, core) = core().await;
    let (_, shared) = message(&core, "ana@example.org", &[SHARED]).await;
    let (on_device, on_server) = core
        .db
        .write(|conn| {
            let save = |name, owner| repo::labels::save(conn, None, name, "#ffffff", 0, owner);
            Ok((save("Mine", None)?.id, save("Work", Some(1))?.id))
        })
        .await
        .unwrap();
    let label = |label: i64| {
        core.perform_action(PerformActionArgs {
            kind: ActionKind::AddLabel,
            target: ActionTarget::Messages(vec![shared]),
            params: Some(ActionParams {
                label_id: Some(label),
                ..Default::default()
            }),
        })
    };
    assert!(label(on_device).await.unwrap().refused.is_empty());
    refused(ActionKind::AddLabel, label(on_server).await);
    for (label, labeled) in [(on_device, vec![shared]), (on_server, Vec::new())] {
        let found = core.messages_with_label(vec![shared], label).await.unwrap();
        assert_eq!(found, labeled);
    }
    // It is kept for Undo.
    assert_eq!(queued(&core).await, ["add_label"]);
}

/// Labeling and copying ask nothing of mail that is so already.
#[tokio::test]
async fn mail_labeled_or_copied_already_is_not_refused() {
    let (_directory, core) = core().await;
    let (_, shared) = message(&core, "ana@example.org", &[SHARED]).await;
    let (_, both) = message(&core, "ana@example.org", &[INBOX, SHARED]).await;
    let (_, mine) = message(&core, "ana@example.org", &[INBOX]).await;
    let work = core
        .db
        .write(move |conn| {
            let work = repo::labels::save(conn, None, "Work", "#ffffff", 0, Some(1))?.id;
            repo::labels::add_to_message(conn, both, work)?;
            Ok(work)
        })
        .await
        .unwrap();
    let act = |kind, message| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Messages(vec![message]),
            params: Some(ActionParams {
                label_id: Some(work),
                target_folder_id: Some(SHARED),
                ..Default::default()
            }),
        })
    };
    for (kind, so_already, refuses) in [
        (ActionKind::AddLabel, both, shared),
        (ActionKind::RemoveLabel, shared, both),
        (ActionKind::Copy, both, mine),
    ] {
        let result = act(kind, so_already).await.unwrap();
        assert!(result.refused.is_empty(), "{kind:?}");
        refused(kind, act(kind, refuses).await);
    }
    assert!(queued(&core).await.is_empty());
}

/// What an agent did is taken back once the folders let any of it.
#[tokio::test]
async fn an_agents_label_comes_off_where_the_folder_allows_it() {
    let (_directory, core) = core().await;
    let (_, mail) = message(&core, "ana@example.org", &[SHARED]).await;
    let work = core
        .db
        .write(move |conn| {
            let work = repo::labels::save(conn, None, "Work", "#ffffff", 0, Some(1))?.id;
            repo::labels::add_to_message(conn, mail, work)?;
            Ok(work)
        })
        .await
        .unwrap();
    core.record_agent_activity(repo::agent_activity::NewAgentActivity {
        occurred_at: now_ms(),
        agent: "Test agent".into(),
        tool: "label_messages".into(),
        account_id: Some(1),
        folder_id: None,
        items: 1,
        outcome: crate::models::AgentOutcome::Done,
        action_ids: Vec::new(),
        label_changes: vec![repo::agent_activity::LabelChange {
            message_id: mail,
            label_id: work,
            added: true,
        }],
    })
    .await
    .unwrap();
    let entry = core.agent_activity(1).await.unwrap().remove(0).id;
    assert!(!core.undo_agent_activity(entry).await.unwrap());
    allow(&core, SHARED, MailRights::ALL).await;
    assert!(core.undo_agent_activity(entry).await.unwrap());
    let labeled = core.messages_with_label(vec![mail], work).await.unwrap();
    assert!(labeled.is_empty());
}

/// A draft is the folder's to keep once the server has it.
#[tokio::test]
async fn a_draft_only_this_device_has_can_be_thrown_away() {
    let (_directory, core) = core().await;
    let (_, draft) = message(&core, "me@example.org", &[SHARED]).await;
    let link = |jmap_id: Option<&'static str>| {
        core.db.write(move |conn| {
            conn.execute(
                "UPDATE messages SET is_draft = 1, jmap_id = ?2 WHERE id = ?1",
                rusqlite::params![draft, jmap_id],
            )?;
            Ok(())
        })
    };
    let throw_away = || {
        perform(
            &core,
            ActionKind::Trash,
            ActionTarget::Messages(vec![draft]),
        )
    };
    link(Some("draft")).await.unwrap();
    refused(ActionKind::Trash, throw_away().await);
    refused(ActionKind::Trash, core.delete_draft(draft).await);
    link(None).await.unwrap();
    throw_away().await.unwrap();
    assert_eq!(state(&core, draft).await.0, TRASH);
}

#[tokio::test]
async fn mail_goes_to_a_trash_that_takes_it_unseen() {
    let (_directory, core) = core().await;
    let (_, mail) = message(&core, "ana@example.org", &[INBOX]).await;
    let throw_away = || perform(&core, ActionKind::Trash, ActionTarget::Messages(vec![mail]));
    for add in [false, true] {
        allow(&core, TRASH, MailRights { add, ..NOTHING }).await;
        core.db
            .write(|conn| repo::folders::keep_as_container(conn, TRASH))
            .await
            .unwrap();
        assert_eq!(throw_away().await.is_ok(), add);
    }
    assert_eq!(state(&core, mail).await.0, TRASH);
}

#[tokio::test]
async fn a_trash_that_keeps_its_mail_is_never_emptied() {
    let (_directory, core) = core().await;
    let keeps = MailRights {
        remove: false,
        ..MailRights::ALL
    };
    allow(&core, TRASH, keeps).await;
    let (_, old) = message(&core, "ana@example.org", &[TRASH]).await;
    core.db
        .write(move |conn| {
            for since in [
                "UPDATE messages SET folder_since = 1 WHERE id = ?1",
                "UPDATE message_folders SET since = 1 WHERE message_id = ?1",
            ] {
                conn.execute(since, [old])?;
            }
            Ok(())
        })
        .await
        .unwrap();

    let delete = ActionKind::DeletePermanently;
    let alone = ActionTarget::Messages(vec![old]);
    refused(delete, perform(&core, delete, alone).await);
    refused(delete, core.empty_trash(None).await);
    core.set_folder_cleanup(30, 30).await.unwrap();
    assert!(queued(&core).await.is_empty());

    // Its owner lets the user delete there since.
    allow(&core, TRASH, MailRights::ALL).await;
    assert_eq!(core.empty_old_mail().await.unwrap(), 1);
    assert_eq!(core.empty_trash(None).await.unwrap().action_ids.len(), 1);
}

#[tokio::test]
async fn marking_an_inbox_read_leaves_what_a_folder_keeps_unread() {
    let (_directory, core) = core().await;
    let (_, mine) = message(&core, "ana@example.org", &[INBOX]).await;
    let (_, shared) = message(&core, "ana@example.org", &[INBOX, SHARED]).await;
    let mark = || core.mark_all_read(View::Inbox, None, None, None, None, None);

    let result = mark().await.unwrap();
    assert_eq!(result.refused, [shared]);
    assert!(state(&core, mine).await.1);
    assert!(!state(&core, shared).await.1);
    assert_eq!(queued(&core).await, ["mark_folder_read"]);

    allow(&core, INBOX, NOTHING).await;
    refused(ActionKind::MarkRead, mark().await);
    assert_eq!(queued(&core).await, ["mark_folder_read"]);
}

#[tokio::test]
async fn blocking_a_sender_leaves_their_mail_where_a_folder_keeps_it() {
    let (_directory, core) = core().await;
    let ads = "ads@example.com";
    let (_, mine) = message(&core, ads, &[INBOX]).await;
    let (_, shared) = message(&core, ads, &[INBOX, SHARED]).await;
    let blocked = core.block_sender(ads).await.unwrap();
    assert_eq!((blocked.moved, blocked.action_ids.len()), (1, 1));
    assert_eq!(state(&core, mine).await.0, SPAM);
    assert_eq!(state(&core, shared).await.0, INBOX);

    // They are blocked even when none of it can move, and what sync brings
    // from them stays there too.
    core.unblock_sender(ads).await.unwrap();
    let blocked = core.block_sender(ads).await.unwrap();
    assert_eq!((blocked.moved, blocked.action_ids.len()), (0, 0));
    assert_eq!(core.blocked_senders().await.unwrap().len(), 1);
    let turned_away = core
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            turn_away(&tx, shared)
        })
        .await
        .unwrap();
    assert!(!turned_away);

    // An inbox that keeps all of its mail has nothing to offer.
    allow(&core, INBOX, NOTHING).await;
    let offer = core.block_offer(ads).await.unwrap().unwrap();
    assert_eq!(offer.inbox_count, 0);
}

#[tokio::test]
async fn a_move_is_not_taken_back_from_a_folder_that_keeps_its_mail() {
    let (_directory, core) = core().await;
    let only_takes = MailRights {
        add: true,
        ..NOTHING
    };
    allow(&core, SHARED, only_takes).await;
    let (_, mail) = message(&core, "ana@example.org", &[INBOX]).await;
    let (_, other) = message(&core, "ben@example.org", &[INBOX]).await;
    let file = |mail: i64, folder: i64| {
        core.perform_action(PerformActionArgs {
            kind: ActionKind::Move,
            target: ActionTarget::Messages(vec![mail]),
            params: Some(ActionParams {
                target_folder_id: Some(folder),
                ..Default::default()
            }),
        })
    };

    // It never got there while the move waits.
    let waiting = file(mail, SHARED).await.unwrap().action_ids;
    assert!(core.undo_actions(waiting).await.unwrap());
    assert_eq!(state(&core, mail).await.0, INBOX);

    // The server can have a move that waits, as the one before it told where
    // the mail is by then. That one still goes out.
    let mut moved = file(mail, SHARED).await.unwrap().action_ids;
    core.db
        .write(move |conn| repo::actions::note_server_moved(conn, mail))
        .await
        .unwrap();
    assert!(!core.undo_actions(moved.clone()).await.unwrap());
    let kept = moved[0];
    let kept = core.db.read(move |conn| repo::actions::get(conn, kept));
    assert_eq!(kept.await.unwrap().unwrap().state, "pending");
    assert_eq!(state(&core, mail).await.0, SHARED);

    // Neither does one that went out come back.
    moved.extend(file(other, PROJECT).await.unwrap().action_ids);
    for id in moved.clone() {
        core.db
            .write(move |conn| repo::actions::set_state(conn, id, "done", None))
            .await
            .unwrap();
    }
    assert!(!core.undo_actions(vec![moved[0]]).await.unwrap());
    assert_eq!(state(&core, mail).await.0, SHARED);

    // Other mail goes back, and the user learns that this doesn't.
    let undone = core.undo_actions(moved).await;
    assert!(
        matches!(undone, Err(CoreError::NotAllowed(ActionKind::Move))),
        "{undone:?}"
    );
    assert_eq!(state(&core, mail).await.0, SHARED);
    assert_eq!(state(&core, other).await.0, INBOX);
    assert_eq!(queued(&core).await, ["move"; 4]);
}
