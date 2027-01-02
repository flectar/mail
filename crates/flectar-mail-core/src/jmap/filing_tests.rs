//! Mail in several mailboxes at once, which only JMAP keeps (RFC 8621
//! section 2): what moves, Undo and permanent deletion do to it, here and on
//! the server.

use super::*;

pub(super) const INBOX: &str = "inbox-remote";
pub(super) const ARCHIVE: &str = "archive-remote";
const SPAM: &str = "spam-remote";
pub(super) const TRASH: &str = "trash-remote";
pub(super) const PROJECT: &str = "project-remote";
const RECEIPTS: &str = "receipts-remote";

/// A synced account whose `server` has each Email in the mailboxes given,
/// which are its own or the ones below.
pub(super) async fn filed(
    server: MockJmap,
    mail: &[(&str, &[&str])],
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock) {
    let (dir, ctx, config) = fixture().await;
    let emails: Vec<_> = mail
        .iter()
        .map(|(id, mailboxes)| in_mailboxes(email(id, &format!("thread-{id}")), mailboxes))
        .collect();
    let place = |email: &Value| json!({"mailboxIds": email["mailboxIds"], "keywords": {}});
    let places = emails
        .iter()
        .map(|email| (email["id"].as_str().unwrap().to_owned(), place(email)))
        .collect();
    let mut mailboxes = vec![
        mailbox(INBOX, "Inbox", Some("inbox")),
        mailbox(ARCHIVE, "Archive", Some("archive")),
        mailbox(SPAM, "Spam", Some("junk")),
        mailbox(TRASH, "Trash", Some("trash")),
        mailbox(PROJECT, "Project", None),
        mailbox(RECEIPTS, "Receipts", None),
    ];
    mailboxes.extend(server.mailboxes.iter().cloned());
    let mock = MockJmap {
        mailboxes,
        emails,
        places: Arc::new(std::sync::Mutex::new(places)),
        mail_log: Some(Arc::default()),
        max_objects_in_get: server.max_objects_in_get.max(10),
        ..server
    }
    .start()
    .await;
    persist_session(&ctx, config.id, &mock.connected)
        .await
        .unwrap();
    sync_mailboxes(&ctx, config.id, &mock.connected)
        .await
        .unwrap();
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    (dir, ctx, config, mock)
}

/// The mailboxes Email `id` is in here. None once it's gone.
pub(super) async fn here(ctx: &SyncCtx, id: &str) -> Vec<String> {
    let id = id.to_owned();
    ctx.db
        .read(move |conn| {
            let Some(row) = repo::messages::by_jmap_id(conn, 1, &id)? else {
                return Ok(Vec::new());
            };
            let mailboxes = "SELECT f.id, f.jmap_id FROM message_folders mf
                             JOIN folders f ON f.id = mf.folder_id
                             WHERE mf.message_id = ?1 ORDER BY f.jmap_id";
            let mailboxes = conn
                .prepare(mailboxes)?
                .query_map([row.id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
            assert!(
                mailboxes.iter().any(|(id, _)| Some(*id) == row.folder_id),
                "{id} is at home in one of {mailboxes:?}"
            );
            Ok(mailboxes.into_iter().map(|(_, id)| id).collect())
        })
        .await
        .unwrap()
}

/// The mailboxes the server has Email `id` in. None once it's destroyed.
pub(super) fn there(mock: &Mock, id: &str) -> Vec<String> {
    let mut mailboxes: Vec<_> = mock.places.lock().unwrap()[id]["mailboxIds"]
        .as_object()
        .into_iter()
        .flat_map(|mailboxes| mailboxes.keys().cloned())
        .collect();
    mailboxes.sort();
    mailboxes
}

/// The mailbox a move goes to, and the one whose list it is made from.
type Folders<'a> = (Option<&'a str>, Option<&'a str>);

/// Queue `kind` for Email `id`, as a list of single messages does.
pub(super) async fn act(ctx: &SyncCtx, id: &str, kind: ActionKind, folders: Folders<'_>) -> i64 {
    let queued = try_act(ctx, id, kind, folders).await;
    queued.unwrap_or_else(|| panic!("{kind:?} of {id} changes nothing"))
}

/// [`act`], or None where there is nothing to do.
async fn try_act(
    ctx: &SyncCtx,
    id: &str,
    kind: ActionKind,
    (target, source): Folders<'_>,
) -> Option<i64> {
    let id = id.to_owned();
    let mailboxes = [target, source].map(|id| id.map(str::to_owned));
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let Some(message) = repo::messages::by_jmap_id(&tx, 1, &id)? else {
                return Ok(None);
            };
            let [target_folder_id, source_folder_id] = mailboxes
                .map(|id| id.map(|id| repo::folders::by_jmap_id(&tx, 1, &id).unwrap().unwrap().id));
            let params = ActionParams {
                target_folder_id,
                source_folder_id,
                ..Default::default()
            };
            let only = [message.id];
            let thread = message.thread_id.unwrap();
            let queued =
                crate::apply_thread_action_in(&tx, thread, Some(&only), kind, Some(&params))?
                    .actions;
            tx.commit()?;
            Ok(queued.first().map(|(action, _)| *action))
        })
        .await
        .unwrap()
}

/// Take back action `id`, and return the last action queued: the one that
/// takes it back on the server, if it went there.
async fn undo(ctx: &SyncCtx, id: i64) -> i64 {
    let last = try_undo(ctx, id).await;
    last.expect("the action can be taken back")
}

/// [`undo`], or None for an action the server refused for good.
async fn try_undo(ctx: &SyncCtx, id: i64) -> Option<i64> {
    ctx.db
        .write(move |conn| {
            if !crate::revert_actions(conn, &[id])?.any {
                return Ok(None);
            }
            Ok(conn.query_row("SELECT MAX(id) FROM pending_actions", [], |row| row.get(0))?)
        })
        .await
        .unwrap()
}

/// Do all that is due, in as many passes as it takes.
pub(super) async fn run_due(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock) {
    while execute_actions(ctx, config, &mock.connected).await.unwrap() {}
}

/// Have action `id` wait for its next try until `at`.
async fn retry_at(ctx: &SyncCtx, id: i64, at: i64) {
    ctx.db
        .write(move |conn| repo::actions::bump_attempt(conn, id, at, "offline"))
        .await
        .unwrap();
}

/// Have every action that waits try again now, for the last time if `last`.
async fn retry_now(ctx: &SyncCtx, last: bool) {
    let sql = "UPDATE pending_actions SET not_before = 0, attempts = IIF(?1, 7, attempts)
               WHERE state = 'pending'";
    ctx.db
        .write(move |conn| Ok(conn.execute(sql, [last])?))
        .await
        .unwrap();
}

/// Another device files Email `id` in these mailboxes, and no other.
fn refile(mock: &Mock, id: &str, mailboxes: &[&str]) {
    let filed = in_mailboxes(json!({}), mailboxes);
    mock.places.lock().unwrap().get_mut(id).unwrap()["mailboxIds"] = filed["mailboxIds"].clone();
    let log = mock.mail_log.as_ref().unwrap();
    log.lock().unwrap().push((id.to_owned(), Change::Updated));
}

#[tokio::test]
async fn moves_leave_the_mailboxes_they_should_and_undo_goes_back_to_all() {
    let not_a_move = (None, None);
    // Where mail is, what is done to it, and where it is then.
    let moves: [(&[&str], ActionKind, _, &[&str]); 11] = [
        // Thrown away, it is nowhere else.
        (&[INBOX, PROJECT], ActionKind::Trash, not_a_move, &[TRASH]),
        (&[INBOX, PROJECT], ActionKind::Spam, not_a_move, &[SPAM]),
        // These concern one mailbox, whichever the mail is at home in.
        (
            &[INBOX, PROJECT],
            ActionKind::Archive,
            not_a_move,
            &[ARCHIVE, PROJECT],
        ),
        (
            &[ARCHIVE, PROJECT],
            ActionKind::Unarchive,
            not_a_move,
            &[INBOX, PROJECT],
        ),
        (
            &[PROJECT, SPAM],
            ActionKind::NotSpam,
            not_a_move,
            &[INBOX, PROJECT],
        ),
        // A move takes it out of the mailbox it was made from.
        (
            &[INBOX, PROJECT],
            ActionKind::Move,
            (Some(RECEIPTS), Some(PROJECT)),
            &[INBOX, RECEIPTS],
        ),
        (
            &[INBOX, PROJECT],
            ActionKind::Move,
            (Some(INBOX), Some(PROJECT)),
            &[INBOX],
        ),
        // Made elsewhere, such as from a search, it takes it from its home.
        (
            &[INBOX, PROJECT],
            ActionKind::Move,
            (Some(RECEIPTS), None),
            &[PROJECT, RECEIPTS],
        ),
        (
            &[INBOX, PROJECT],
            ActionKind::Move,
            (Some(RECEIPTS), Some(ARCHIVE)),
            &[PROJECT, RECEIPTS],
        ),
        // Filed again, it is out of Trash, and archived, out of the Inbox.
        (
            &[PROJECT, TRASH],
            ActionKind::Move,
            (Some(RECEIPTS), Some(PROJECT)),
            &[RECEIPTS],
        ),
        (
            &[INBOX, PROJECT],
            ActionKind::Move,
            (Some(ARCHIVE), Some(PROJECT)),
            &[ARCHIVE],
        ),
    ];
    let ids: Vec<_> = (0..moves.len()).map(|index| format!("E{index}")).collect();
    let mail: Vec<_> = ids
        .iter()
        .zip(&moves)
        .map(|(id, (before, ..))| (id.as_str(), *before))
        .collect();
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;

    for (id, (before, kind, folders, after)) in ids.iter().zip(moves) {
        let what = format!("{kind:?} {folders:?} of mail in {before:?}");
        // Taken back while it waits, it never reaches the server.
        let waiting = act(&ctx, id, kind, folders).await;
        assert_eq!(here(&ctx, id).await, after, "{what}");
        undo(&ctx, waiting).await;
        assert_eq!(here(&ctx, id).await, before, "{what}, taken back");

        // Done there, taken back there, and done again by taking that back.
        let mut last = act(&ctx, id, kind, folders).await;
        for place in [after, before, after] {
            assert_eq!(here(&ctx, id).await, place, "{what}");
            execute_actions(&ctx, &config, &mock.connected)
                .await
                .unwrap();
            assert_eq!(action(&ctx, last).await.0, "done", "{what}");
            assert_eq!(there(&mock, id), place, "{what}, on the server");
            assert_eq!(here(&ctx, id).await, place, "{what}, once it is there");
            last = undo(&ctx, last).await;
        }
    }
    mock.task.abort();
}

/// Taking a move back leaves alone what was done to the mail since. A move
/// the server refuses goes back to every mailbox too.
#[tokio::test]
async fn taking_a_move_back_keeps_what_was_done_since() {
    let mail: [(&str, &[&str]); 2] = [("E1", &[INBOX, PROJECT]), ("E2", &[INBOX, PROJECT])];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    let archived = act(&ctx, "E1", ActionKind::Archive, (None, None)).await;
    act(&ctx, "E1", ActionKind::Copy, (Some(RECEIPTS), None)).await;
    assert_eq!(here(&ctx, "E1").await, [ARCHIVE, PROJECT, RECEIPTS]);
    undo(&ctx, archived).await;
    assert_eq!(here(&ctx, "E1").await, [INBOX, PROJECT, RECEIPTS]);

    // Archived since, this one is no longer at home in the Inbox.
    let moved = act(
        &ctx,
        "E2",
        ActionKind::Move,
        (Some(RECEIPTS), Some(PROJECT)),
    )
    .await;
    act(&ctx, "E2", ActionKind::Archive, (None, None)).await;
    assert_eq!(here(&ctx, "E2").await, [ARCHIVE, RECEIPTS]);
    undo(&ctx, moved).await;
    assert_eq!(here(&ctx, "E2").await, [ARCHIVE, PROJECT]);

    let trashed = act(&ctx, "E1", ActionKind::Trash, (None, None)).await;
    assert_eq!(here(&ctx, "E1").await, [TRASH]);
    ctx.db
        .write(move |conn| {
            let trashed = repo::actions::get(conn, trashed)?.unwrap();
            crate::queue::rollback_failed_for_tests(conn, &trashed, "refused");
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(here(&ctx, "E1").await, [INBOX, PROJECT, RECEIPTS]);

    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    for (id, _) in mail {
        assert_eq!(there(&mock, id), here(&ctx, id).await, "{id}");
    }
    mock.task.abort();
}

/// What the server keeps refusing is taken back here too, as for the other
/// kinds of accounts: the mail is where the server has it.
#[tokio::test]
async fn a_move_the_server_refuses_is_taken_back() {
    let silent = Arc::new(AtomicBool::new(false));
    let server = MockJmap {
        trouble: Arc::new(std::sync::Mutex::new(Some(Trouble::Refused))),
        fail_on: Some(("moved", silent.clone())),
        ..MockJmap::default()
    };
    let mail: [(&str, &[&str]); 5] = [
        ("moved", &[INBOX, PROJECT]),
        ("copied", &[INBOX]),
        ("moved-twice", &[INBOX]),
        ("undone", &[INBOX]),
        ("refiled", &[INBOX]),
    ];
    let (_dir, ctx, config, mock) = filed(server, &mail).await;
    let nowhere = (None, None);
    let moved = act(&ctx, "moved", ActionKind::Archive, nowhere).await;
    act(&ctx, "copied", ActionKind::Copy, (Some(RECEIPTS), None)).await;
    act(&ctx, "moved-twice", ActionKind::Archive, nowhere).await;
    let on = (Some(RECEIPTS), Some(ARCHIVE));
    act(&ctx, "moved-twice", ActionKind::Move, on).await;
    let undone = act(&ctx, "undone", ActionKind::Archive, nowhere).await;
    act(&ctx, "refiled", ActionKind::Trash, nowhere).await;
    refile(&mock, "refiled", &[PROJECT]);
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    run_due(&ctx, &config, &mock).await;
    let tried: [(&str, &[&str]); 4] = [
        ("moved", &[ARCHIVE, PROJECT]),
        ("copied", &[INBOX, RECEIPTS]),
        ("moved-twice", &[RECEIPTS]),
        ("refiled", &[TRASH]),
    ];
    for (id, mailboxes) in tried {
        assert_eq!(here(&ctx, id).await, mailboxes, "{id}, tried once");
    }
    undo(&ctx, undone).await;

    // One stays as it is until the server tells where the mail is.
    silent.store(true, Ordering::SeqCst);
    retry_now(&ctx, true).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, moved).await.0, "pending");
    assert_eq!(here(&ctx, "moved").await, [ARCHIVE, PROJECT]);
    silent.store(false, Ordering::SeqCst);
    retry_now(&ctx, false).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, moved).await.0, "failed");
    for (id, mailboxes) in mail {
        let mailboxes: &[&str] = if id == "refiled" {
            &[PROJECT]
        } else {
            mailboxes
        };
        assert_eq!(there(&mock, id), mailboxes, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, mailboxes, "{id}");
    }
    mock.task.abort();
}

/// The server refuses a move for good, but takes the one after it. The mail
/// leaves where the first took it from all the same.
#[tokio::test]
async fn a_move_after_one_the_server_refused_goes_all_the_way() {
    let trouble = Arc::new(std::sync::Mutex::new(Some(Trouble::Refused)));
    let server = MockJmap {
        trouble: trouble.clone(),
        ..MockJmap::default()
    };
    let (_dir, ctx, config, mock) = filed(server, &[("E1", &[INBOX, PROJECT])]).await;
    let first = act(&ctx, "E1", ActionKind::Archive, (None, None)).await;
    retry_now(&ctx, true).await;
    let on = (Some(RECEIPTS), Some(ARCHIVE));
    let second = act(&ctx, "E1", ActionKind::Move, on).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, first).await.0, "failed");
    assert_eq!(action(&ctx, second).await.0, "pending");
    assert_eq!(there(&mock, "E1"), [INBOX, PROJECT]);
    assert_eq!(here(&ctx, "E1").await, [PROJECT, RECEIPTS]);

    *trouble.lock().unwrap() = None;
    retry_now(&ctx, false).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock, "E1"), [PROJECT, RECEIPTS]);
    assert_eq!(here(&ctx, "E1").await, [PROJECT, RECEIPTS]);
    mock.task.abort();
}

/// The mailbox that mail is on its way to is deleted. The mail is back in its
/// first ones, and a copy to another mailbox still goes out. If the server had
/// made the move, the next sync tells where the mail is.
#[tokio::test]
async fn mail_on_its_way_to_a_deleted_mailbox_keeps_its_copies() {
    let mail: [(&str, &[&str]); 2] = [("waits", &[INBOX]), ("made", &[INBOX, RECEIPTS])];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    let copied = act(&ctx, "waits", ActionKind::Copy, (Some(RECEIPTS), None)).await;
    let to_project = (Some(PROJECT), Some(INBOX));
    let waits = act(&ctx, "waits", ActionKind::Move, to_project).await;
    let made = act(&ctx, "made", ActionKind::Move, to_project).await;
    refile(&mock, "made", &[RECEIPTS]);
    ctx.db
        .write(move |conn| {
            repo::actions::note_may_have_run(conn, made)?;
            let project = repo::folders::by_jmap_id(conn, 1, PROJECT)?.unwrap();
            crate::queue::take_back_moves_into(conn, project.id)
        })
        .await
        .unwrap();
    for (id, moved) in [("waits", waits), ("made", made)] {
        assert_eq!(here(&ctx, id).await, [INBOX, RECEIPTS], "{id}");
        assert_eq!(action(&ctx, moved).await.0, "cancelled", "{id}");
    }

    run_due(&ctx, &config, &mock).await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(action(&ctx, copied).await.0, "done");
    for (id, mailboxes) in [("waits", &[INBOX, RECEIPTS][..]), ("made", &[RECEIPTS])] {
        assert_eq!(there(&mock, id), mailboxes, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, mailboxes, "{id}");
    }
    mock.task.abort();
}

/// While a move or copy waits here, another device files the mail elsewhere.
/// Both count, whether this one hears of it before that goes out or after.
#[tokio::test]
async fn a_move_that_waits_leaves_what_another_device_did() {
    let archived = (ActionKind::Archive, (None, None));
    let copied = (ActionKind::Copy, (Some(RECEIPTS), None));
    let trashed = (ActionKind::Trash, (None, None));
    // Where mail is, what is done to it here, where another device files it
    // meanwhile, and where it is then.
    let cases: [(&[&str], _, &[&str], &[&str]); 7] = [
        (&[INBOX], archived, &[INBOX, PROJECT], &[ARCHIVE, PROJECT]),
        (&[INBOX], archived, &[PROJECT], &[ARCHIVE, PROJECT]),
        (&[INBOX, RECEIPTS], archived, &[INBOX], &[ARCHIVE]),
        (
            &[INBOX],
            copied,
            &[INBOX, PROJECT],
            &[INBOX, PROJECT, RECEIPTS],
        ),
        // Thrown away here, it is nowhere else. Thrown away there, it is
        // filed again.
        (&[INBOX], trashed, &[INBOX, PROJECT], &[TRASH]),
        (&[INBOX], archived, &[TRASH], &[ARCHIVE]),
        (&[INBOX], copied, &[SPAM], &[RECEIPTS]),
    ];
    let ids: Vec<_> = (0..cases.len()).map(|index| format!("E{index}")).collect();
    let mail: Vec<_> = ids
        .iter()
        .zip(&cases)
        .map(|(id, (before, ..))| (id.as_str(), *before))
        .collect();
    for hears_first in [true, false] {
        let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
        for (id, (_, (kind, folders), meanwhile, _)) in ids.iter().zip(&cases) {
            act(&ctx, id, *kind, *folders).await;
            refile(&mock, id, meanwhile);
        }
        if hears_first {
            run_sync(&ctx, &config, &mock.connected).await.unwrap();
            for (id, (_, what, meanwhile, after)) in ids.iter().zip(&cases) {
                assert_eq!(here(&ctx, id).await, *after, "{what:?}, {meanwhile:?}");
            }
        }
        // The move's own answer tells where the mail is then.
        run_due(&ctx, &config, &mock).await;
        for (id, (_, what, meanwhile, after)) in ids.iter().zip(&cases) {
            assert_eq!(there(&mock, id), *after, "{what:?}, {meanwhile:?}");
            assert_eq!(here(&ctx, id).await, *after, "{what:?}, {meanwhile:?}");
        }
        mock.task.abort();
    }
}

/// The server can know of a move that still waits, as the one before it told
/// where the mail is by then. Or another device filed the mail elsewhere.
/// Taking the move back then tells the server.
#[tokio::test]
async fn taking_back_a_move_that_waits_reaches_the_server_too() {
    let mail: [(&str, &[&str]); 3] = [
        ("archived", &[INBOX, RECEIPTS]),
        ("trashed", &[INBOX]),
        ("moved", &[INBOX]),
    ];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    let archived = act(&ctx, "archived", ActionKind::Archive, (None, None)).await;
    let trashed = act(&ctx, "trashed", ActionKind::Trash, (None, None)).await;
    refile(&mock, "archived", &[INBOX, PROJECT]);
    refile(&mock, "trashed", &[PROJECT]);
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    undo(&ctx, archived).await;
    undo(&ctx, trashed).await;
    assert_eq!(here(&ctx, "archived").await, [INBOX, PROJECT]);
    assert_eq!(here(&ctx, "trashed").await, [INBOX]);

    let moved = act(&ctx, "moved", ActionKind::Move, (Some(PROJECT), None)).await;
    let thrown_away = act(&ctx, "moved", ActionKind::Trash, (None, None)).await;
    retry_at(&ctx, thrown_away, now_ms() + 60_000).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, thrown_away).await.0, "pending");
    assert_eq!(there(&mock, "moved"), [TRASH]);
    undo(&ctx, thrown_away).await;
    assert_eq!(here(&ctx, "moved").await, [PROJECT]);
    undo(&ctx, moved).await;
    run_due(&ctx, &config, &mock).await;
    let after: [(&str, &[&str]); 3] = [
        ("archived", &[INBOX, PROJECT]),
        ("trashed", &[INBOX, PROJECT]),
        ("moved", &[INBOX]),
    ];
    for (id, mailboxes) in after {
        assert_eq!(there(&mock, id), mailboxes, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, mailboxes, "{id}");
    }
    mock.task.abort();
}

/// A later move can overtake one that waits for its next try. The mail stays
/// where the later one put it, or another device since.
#[tokio::test]
async fn a_move_that_was_overtaken_changes_nothing() {
    let mail: [(&str, &[&str]); 2] = [("E1", &[INBOX, PROJECT]), ("E2", &[INBOX])];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    let mut overtaken = Vec::new();
    for (id, _) in mail {
        let first = act(&ctx, id, ActionKind::Move, (Some(RECEIPTS), Some(INBOX))).await;
        retry_at(&ctx, first, now_ms() + 60_000).await;
        let on = (Some(ARCHIVE), Some(RECEIPTS));
        let second = act(&ctx, id, ActionKind::Move, on).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, first).await.0, "pending");
        assert_eq!(action(&ctx, second).await.0, "done");
        overtaken.push(first);
    }
    assert_eq!(there(&mock, "E1"), [ARCHIVE, PROJECT]);
    assert_eq!(there(&mock, "E2"), [ARCHIVE]);
    refile(&mock, "E2", &[INBOX]);
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(here(&ctx, "E2").await, [INBOX]);

    for &first in &overtaken {
        retry_at(&ctx, first, 0).await;
    }
    run_due(&ctx, &config, &mock).await;
    for first in overtaken {
        assert_eq!(action(&ctx, first).await.0, "done");
    }
    let after: [(&str, &[&str]); 2] = [("E1", &[ARCHIVE, PROJECT]), ("E2", &[INBOX])];
    for (id, mailboxes) in after {
        assert_eq!(there(&mock, id), mailboxes, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, mailboxes, "{id}");
    }
    mock.task.abort();
}

/// Queue emptying Trash, as the app does.
pub(super) async fn empty_trash(ctx: &SyncCtx) -> i64 {
    ctx.db
        .write(|conn| {
            let trash = repo::folders::by_role(conn, 1, roles::TRASH)?.unwrap();
            repo::actions::enqueue_empty_trash(conn, 1, trash.id)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn emptying_trash_deletes_only_mail_that_is_nowhere_else() {
    let server = MockJmap {
        filed_meanwhile: Some(("filed", RECEIPTS)),
        max_objects_in_set: Some(2),
        ..MockJmap::default()
    };
    let (_dir, ctx, config, mock) = filed(
        server,
        &[
            ("gone", &[TRASH]),
            ("kept", &[PROJECT, TRASH]),
            ("filed", &[TRASH]),
            ("moving", &[PROJECT, TRASH]),
            ("unlisted", &[TRASH]),
            ("inbox", &[INBOX]),
        ],
    )
    .await;
    // In a mailbox another app made, which this device doesn't list yet.
    mock.places.lock().unwrap().get_mut("unlisted").unwrap()["mailboxIds"]["new-remote"] =
        json!(true);
    // This one's move out of Trash waits for its next try.
    let moving = act(
        &ctx,
        "moving",
        ActionKind::Move,
        (Some(RECEIPTS), Some(TRASH)),
    )
    .await;
    retry_at(&ctx, moving, now_ms() + 60_000).await;
    let emptied = empty_trash(&ctx).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, emptied).await.0, "done");

    let nowhere: [&str; 0] = [];
    assert_eq!(there(&mock, "gone"), nowhere);
    assert_eq!(here(&ctx, "gone").await, nowhere);
    // Mail that is elsewhere too only leaves Trash, even when another app
    // filed it there as this ran.
    for (id, mailbox) in [("kept", PROJECT), ("filed", RECEIPTS), ("inbox", INBOX)] {
        assert_eq!(there(&mock, id), [mailbox], "{id}");
        assert_eq!(here(&ctx, id).await, [mailbox], "{id}");
    }
    // The next sync brings this one back, with its mailbox.
    assert_eq!(there(&mock, "unlisted"), ["new-remote"]);
    assert_eq!(here(&ctx, "unlisted").await, nowhere);
    // That move takes this one out of Trash.
    assert_eq!(there(&mock, "moving"), [PROJECT, TRASH]);
    assert_eq!(here(&ctx, "moving").await, [PROJECT, RECEIPTS]);
    mock.task.abort();
}

/// Offline, mail is moved before and after a deletion is asked for, which goes
/// out ahead of those moves.
#[tokio::test]
async fn a_deletion_leaves_mail_that_was_moved_since() {
    let (_dir, ctx, config, mock) = filed(
        MockJmap::default(),
        &[
            ("gone", &[TRASH]),
            ("taken", &[TRASH]),
            ("rescued", &[TRASH]),
            ("spared", &[SPAM]),
            ("trashed", &[INBOX]),
            ("undone", &[SPAM]),
            ("refused", &[TRASH]),
        ],
    )
    .await;
    let nowhere = (None, None);
    let to_project = (Some(PROJECT), None);
    // Out of Trash here, it waits for its next try there.
    let taken = act(&ctx, "taken", ActionKind::Move, to_project).await;
    retry_at(&ctx, taken, now_ms() + 60_000).await;
    let undone = act(&ctx, "undone", ActionKind::Trash, nowhere).await;
    let deletions = [
        act(&ctx, "spared", ActionKind::DeletePermanently, nowhere).await,
        act(&ctx, "undone", ActionKind::DeletePermanently, nowhere).await,
        empty_trash(&ctx).await,
    ];
    act(&ctx, "rescued", ActionKind::Move, to_project).await;
    act(&ctx, "spared", ActionKind::Move, to_project).await;
    act(&ctx, "trashed", ActionKind::Trash, nowhere).await;
    undo(&ctx, undone).await;
    let refused = act(&ctx, "refused", ActionKind::Copy, to_project).await;
    ctx.db
        .write(move |conn| {
            let refused = repo::actions::get(conn, refused)?.unwrap();
            crate::queue::rollback_failed_for_tests(conn, &refused, "refused");
            Ok(())
        })
        .await
        .unwrap();
    run_due(&ctx, &config, &mock).await;
    retry_now(&ctx, false).await;
    run_due(&ctx, &config, &mock).await;
    for id in deletions {
        assert_eq!(action(&ctx, id).await.0, "done");
    }
    let after: [(&str, &[&str]); 7] = [
        ("gone", &[]),
        ("taken", &[PROJECT]),
        ("rescued", &[PROJECT]),
        ("spared", &[PROJECT]),
        ("trashed", &[TRASH]),
        ("undone", &[SPAM]),
        ("refused", &[TRASH]),
    ];
    for (id, mailboxes) in after {
        assert_eq!(there(&mock, id), mailboxes, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, mailboxes, "{id}");
    }
    mock.task.abort();
}

/// While emptying Trash asks the server where all of its mail is, one
/// message is taken out of there, and one starts to go to another account.
#[tokio::test]
async fn a_deletion_leaves_mail_that_is_moved_as_it_runs() {
    let server = MockJmap {
        // Long enough to move mail before the answer.
        delay: Some(|method, args| {
            let reads_places = args["properties"] == json!(["id", "mailboxIds"]);
            (method == "Email/get" && reads_places).then_some(Duration::from_secs(1))
        }),
        ..MockJmap::default()
    };
    let mail: [(&str, &[&str]); 3] = [
        ("gone", &[TRASH]),
        ("rescued", &[TRASH]),
        ("leaving", &[TRASH]),
    ];
    let (_dir, ctx, config, mock) = filed(server, &mail).await;
    let emptied = empty_trash(&ctx).await;
    let reads = mock.calls("Email/get").len();
    let rescue = async {
        while mock.calls("Email/get").len() == reads {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let leaving = "INSERT INTO mail_transfers (source_message_id, source_account_id,
                           target_folder_id, is_move, stage, seen, flagged, created_at)
                       SELECT id, account_id, folder_id, 1, 'fetch', 0, 0, 0 FROM messages
                       WHERE jmap_id = 'leaving'";
        ctx.db
            .write(move |conn| Ok(conn.execute(leaving, [])?))
            .await
            .unwrap();
        act(&ctx, "rescued", ActionKind::Move, (Some(INBOX), None)).await
    };
    let (ran, moved) = tokio::join!(execute_actions(&ctx, &config, &mock.connected), rescue);
    ran.unwrap();
    run_due(&ctx, &config, &mock).await;
    for id in [emptied, moved] {
        assert_eq!(action(&ctx, id).await.0, "done");
    }
    let after: [(&str, &[&str]); 3] = [("gone", &[]), ("rescued", &[INBOX]), ("leaving", &[TRASH])];
    for (id, after) in after {
        assert_eq!(there(&mock, id), after, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, after, "{id}");
    }
    mock.task.abort();
}

/// Moves failed once, so the server doesn't have the mail in Trash yet when
/// it is deleted here, or would put it elsewhere after.
#[tokio::test]
async fn a_deletion_waits_for_the_moves_before_it() {
    let mail: [(&str, &[&str]); 4] = [
        ("emptied", &[INBOX]),
        ("deleted", &[INBOX]),
        ("archived", &[INBOX]),
        ("later", &[INBOX]),
    ];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    let nowhere = (None, None);
    let next_try = now_ms() + 60_000;
    for id in ["emptied", "deleted"] {
        let trashed = act(&ctx, id, ActionKind::Trash, nowhere).await;
        retry_at(&ctx, trashed, next_try).await;
    }
    // Thrown away since, this one gets to Trash before its first move.
    let archived = act(&ctx, "archived", ActionKind::Archive, nowhere).await;
    retry_at(&ctx, archived, next_try).await;
    act(&ctx, "archived", ActionKind::Trash, nowhere).await;
    let deleted = act(&ctx, "deleted", ActionKind::DeletePermanently, nowhere).await;
    let emptied = empty_trash(&ctx).await;
    act(&ctx, "later", ActionKind::Trash, nowhere).await;
    run_due(&ctx, &config, &mock).await;
    for id in [deleted, emptied] {
        let (state, not_before, _) = action(&ctx, id).await;
        assert_eq!((state.as_str(), not_before), ("pending", Some(next_try)));
    }
    assert_eq!(there(&mock, "archived"), [TRASH]);

    retry_now(&ctx, false).await;
    retry_at(&ctx, archived, next_try).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, deleted).await.0, "done");
    assert_eq!(action(&ctx, emptied).await.0, "pending");
    retry_now(&ctx, false).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, emptied).await.0, "done");
    // Thrown away after Trash was emptied, the last one stays there.
    for (id, _) in mail {
        let after: &[&str] = if id == "later" { &[TRASH] } else { &[] };
        assert_eq!(there(&mock, id), after, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, after, "{id}");
    }
    mock.task.abort();
}

/// Deletions that wait, more than a pass takes up, keep no other action from
/// going out.
#[tokio::test]
async fn deletions_that_wait_hold_nothing_up() {
    let ids: Vec<_> = (0..25).map(|index| format!("E{index}")).collect();
    let inbox: &[&str] = &[INBOX];
    let mut mail: Vec<_> = ids.iter().map(|id| (id.as_str(), inbox)).collect();
    mail.push(("other", inbox));
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    let nowhere = (None, None);
    for id in &ids {
        let trashed = act(&ctx, id, ActionKind::Trash, nowhere).await;
        retry_at(&ctx, trashed, now_ms() + 60_000).await;
        act(&ctx, id, ActionKind::DeletePermanently, nowhere).await;
    }
    act(&ctx, "other", ActionKind::Archive, nowhere).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock, "other"), [ARCHIVE]);
    for id in &ids {
        assert_eq!(there(&mock, id), [INBOX], "{id}");
    }
    mock.task.abort();
}

#[tokio::test]
async fn deleting_permanently_keeps_mail_that_is_elsewhere_too() {
    let (_dir, ctx, config, mock) = filed(
        MockJmap::default(),
        &[("kept", &[PROJECT, TRASH]), ("gone", &[SPAM, TRASH])],
    )
    .await;
    for id in ["kept", "gone"] {
        act(&ctx, id, ActionKind::DeletePermanently, (None, None)).await;
    }
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    for (id, mailboxes) in [("kept", &[PROJECT][..]), ("gone", &[])] {
        assert_eq!(there(&mock, id), mailboxes, "{id}");
        assert_eq!(here(&ctx, id).await, mailboxes, "{id}");
    }
    mock.task.abort();
}

/// A conversation is deleted from Trash, so what it has in Spam alone stays
/// (#1793). A message that is named goes from there too, as when Spam empties
/// itself of old mail.
#[tokio::test]
async fn deleting_a_conversation_for_good_leaves_its_mail_in_spam() {
    let mail: [(&str, &[&str], &[&str]); 6] = [
        ("trash", &[TRASH], &[]),
        ("trash-and-spam", &[SPAM, TRASH], &[]),
        ("trash-and-project", &[PROJECT, TRASH], &[PROJECT]),
        ("spam", &[SPAM], &[SPAM]),
        ("spam-and-project", &[PROJECT, SPAM], &[PROJECT, SPAM]),
        ("inbox", &[INBOX], &[INBOX]),
    ];
    let before = mail.map(|(id, mailboxes, _)| (id, mailboxes));
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &before).await;
    let queued = ctx.db.write(|conn| {
        let thread: i64 =
            conn.query_row("SELECT MIN(thread_id) FROM messages", [], |row| row.get(0))?;
        conn.execute("UPDATE messages SET thread_id = ?1", [thread])?;
        let delete = ActionKind::DeletePermanently;
        crate::apply_thread_action(conn, thread, None, delete, None)
    });
    assert_eq!(queued.await.unwrap().actions.len(), 3);
    run_due(&ctx, &config, &mock).await;
    for (id, _, after) in mail {
        assert_eq!(there(&mock, id), after, "{id}, on the server");
        assert_eq!(here(&ctx, id).await, after, "{id}");
    }

    let nowhere = (None, None);
    act(&ctx, "spam", ActionKind::DeletePermanently, nowhere).await;
    run_due(&ctx, &config, &mock).await;
    assert!(there(&mock, "spam").is_empty());
    mock.task.abort();
}

/// Random numbers, the same in every run, from Knuth's linear congruential
/// generator.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % sides
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll(from.len())]
    }
}

/// Mail is filed, taken back and deleted here, another device files it too,
/// and the server refuses changes or its answers get lost for a while, all in
/// random order. In the end mail is in the same mailboxes here and there, and
/// none is gone that was to stay.
#[tokio::test]
async fn mail_ends_up_the_same_here_and_on_the_server() {
    const MAIL: usize = 4;
    let nowhere = (None, None);
    let filings = [
        (ActionKind::Archive, nowhere),
        (ActionKind::Unarchive, nowhere),
        (ActionKind::Trash, nowhere),
        (ActionKind::Trash, nowhere),
        (ActionKind::Spam, nowhere),
        (ActionKind::NotSpam, nowhere),
        (ActionKind::Move, (Some(PROJECT), None)),
        (ActionKind::Move, (Some(RECEIPTS), Some(INBOX))),
        (ActionKind::Move, (Some(ARCHIVE), Some(PROJECT))),
        (ActionKind::Move, (Some(INBOX), Some(TRASH))),
        (ActionKind::Copy, (Some(RECEIPTS), None)),
        (ActionKind::Copy, (Some(INBOX), None)),
    ];
    let places: [&[&str]; 8] = [
        &[INBOX],
        &[INBOX, PROJECT],
        &[PROJECT, RECEIPTS],
        &[ARCHIVE],
        &[ARCHIVE, RECEIPTS],
        &[PROJECT, TRASH],
        &[TRASH],
        &[SPAM],
    ];
    for round in 1..=15 {
        let mut dice = Dice(round);
        let ids: [_; MAIL] = std::array::from_fn(|index| format!("E{index}"));
        let mail = ids.each_ref().map(|id| (id.as_str(), dice.pick(&places)));
        let trouble = Arc::<std::sync::Mutex<Option<Trouble>>>::default();
        let server = MockJmap {
            trouble: trouble.clone(),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock) = filed(server, &mail).await;
        let gone = |id: &str| there(&mock, id).is_empty();
        let mut steps = format!("round {round}, {mail:?}");
        let mut moves = Vec::new();
        // What no deletion here may take: mail not asked to be deleted since
        // it was last filed. Another device can put mail in Trash there,
        // which goes when Trash is emptied.
        let (mut stays, mut refiled) = ([true; MAIL], [false; MAIL]);
        for _ in 0..30 {
            let index = dice.roll(MAIL);
            let (id, _) = mail[index];
            let mut filed_again = false;
            let step = match dice.roll(100) {
                0..42 => {
                    let (kind, folders) = dice.pick(&filings);
                    let Some(action) = try_act(&ctx, id, kind, folders).await else {
                        continue;
                    };
                    if kind != ActionKind::Copy {
                        moves.push((index, action));
                    }
                    filed_again = true;
                    format!("{kind:?} {folders:?} {id}")
                }
                42..54 => {
                    let Some(last) = moves.iter().rposition(|(of, _)| *of == index) else {
                        continue;
                    };
                    filed_again = try_undo(&ctx, moves.remove(last).1).await.is_some();
                    format!("undo {id}")
                }
                54..60 => {
                    let delete = ActionKind::DeletePermanently;
                    if try_act(&ctx, id, delete, nowhere).await.is_none() {
                        continue;
                    }
                    let filed = here(&ctx, id).await;
                    stays[index] &= filed
                        .iter()
                        .any(|mailbox| mailbox != TRASH && mailbox != SPAM);
                    format!("delete {id}")
                }
                60..64 => {
                    for (stays, (id, _)) in stays.iter_mut().zip(mail) {
                        *stays &= here(&ctx, id).await != [TRASH];
                    }
                    empty_trash(&ctx).await;
                    "empty Trash".to_owned()
                }
                64..74 => {
                    if gone(id) {
                        continue;
                    }
                    let place = dice.pick(&places);
                    refile(&mock, id, place);
                    refiled[index] = true;
                    stays[index] = false;
                    format!("another device files {id} in {place:?}")
                }
                74..84 => {
                    run_sync(&ctx, &config, &mock.connected).await.unwrap();
                    "sync".to_owned()
                }
                84..92 => {
                    execute_actions(&ctx, &config, &mock.connected)
                        .await
                        .unwrap();
                    "a pass".to_owned()
                }
                92..97 => {
                    let last = dice.roll(2) == 0;
                    retry_now(&ctx, last).await;
                    format!("retry now, last: {last}")
                }
                _ => {
                    let what = [None, Some(Trouble::Refused), Some(Trouble::AnswerLost)];
                    let what = dice.pick(&what);
                    *trouble.lock().unwrap() = what;
                    format!("trouble: {what:?}")
                }
            };
            steps = format!("{steps}\n{step}");
            for (stays, (id, _)) in stays.iter().zip(mail) {
                assert!(!stays || !gone(id), "{id} is gone after {steps}");
            }
            if filed_again {
                stays[index] = !refiled[index] && !gone(id);
            }
        }
        // The server works again, and all that waits goes out.
        *trouble.lock().unwrap() = None;
        for _ in 0..3 {
            run_sync(&ctx, &config, &mock.connected).await.unwrap();
            retry_now(&ctx, false).await;
            run_due(&ctx, &config, &mock).await;
        }
        run_sync(&ctx, &config, &mock.connected).await.unwrap();
        for (stays, (id, _)) in stays.iter().zip(mail) {
            assert!(!stays || !gone(id), "{id} is gone after {steps}");
            assert_eq!(here(&ctx, id).await, there(&mock, id), "{id} after {steps}");
        }
        let waiting = "SELECT COUNT(*) FROM pending_actions WHERE state = 'pending'";
        let waiting: i64 = ctx
            .db
            .read(move |conn| Ok(conn.query_row(waiting, [], |row| row.get(0))?))
            .await
            .unwrap();
        assert_eq!(waiting, 0, "after {steps}");
        mock.task.abort();
    }
}

/// Archives Email `mail`, of June 2026, by month in an account that isn't
/// connected, and then goes on with the server, which has another mailbox by
/// then.
async fn archive_by_month(
    server: MockJmap,
    other: Option<Value>,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock) {
    let made = server.made_mailboxes.clone();
    let (dir, ctx, config, mock) = filed(server, &[("mail", &[INBOX, PROJECT])]).await;
    made.lock().unwrap().extend(other);
    by_month(&ctx).await;
    let action = act(&ctx, "mail", ActionKind::Archive, (None, None)).await;
    assert_eq!(here(&ctx, "mail").await, [ARCHIVE, PROJECT]);
    run_due(&ctx, &config, &mock).await;
    let state = ctx.db.read(move |conn| {
        let sql = "SELECT state FROM pending_actions WHERE id = ?1";
        Ok(conn.query_row(sql, [action], |row| row.get::<_, String>(0))?)
    });
    assert_eq!(state.await.unwrap(), "done");
    (dir, ctx, config, mock)
}

/// Has the account archive by month, and its mail be of June 2026.
async fn by_month(ctx: &SyncCtx) {
    ctx.db
        .write(|conn| {
            conn.execute(
                "UPDATE messages SET date = 1781524800000, internal_date = 1781524800000",
                [],
            )?;
            let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
            settings.archive_by = crate::archive_by_date::ArchiveBy::Month;
            settings.archived_by_date = true;
            repo::accounts::set_settings(conn, 1, &settings)
        })
        .await
        .unwrap();
}

/// Has the Email `may` be of May 2026.
async fn of_may(ctx: &SyncCtx) {
    let may = "UPDATE messages SET date = 1778846400000, internal_date = 1778846400000
               WHERE jmap_id = 'may'";
    let dated = ctx.db.write(move |conn| Ok(conn.execute(may, [])?));
    assert_eq!(dated.await.unwrap(), 1);
}

/// The mailbox for the month is made when the mail goes there, in the one for
/// the year, which another device made already. Undo takes the mail back.
#[tokio::test]
async fn archiving_by_month_makes_the_mailbox_on_the_server() {
    let mut year = mailbox("year-remote", "2026", None);
    year["parentId"] = json!(ARCHIVE);
    let (_dir, ctx, config, mock) = archive_by_month(MockJmap::default(), Some(year)).await;
    let filed = ["made-2026-06".to_owned(), PROJECT.to_owned()];
    assert_eq!(there(&mock, "mail"), filed);
    assert_eq!(here(&ctx, "mail").await, filed);
    let action = ctx.db.read(|conn| {
        Ok(conn.query_row("SELECT MAX(id) FROM pending_actions", [], |row| row.get(0))?)
    });
    undo(&ctx, action.await.unwrap()).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock, "mail"), [INBOX, PROJECT]);
    assert_eq!(here(&ctx, "mail").await, [INBOX, PROJECT]);
}

/// Mail is archived into a mailbox that this device left out of its sync.
/// Another device filed mail there, which the worker heard of at the time.
/// That mail comes with the next pass.
#[tokio::test]
async fn archiving_into_a_mailbox_left_out_gets_the_mail_it_missed() {
    const MONTH: &str = "month-remote";
    let mail: [(&str, &[&str]); 2] = [("mail", &[INBOX]), ("missed", &[PROJECT])];
    let server = MockJmap::default();
    let made = server.made_mailboxes.clone();
    let (_dir, ctx, config, mock) = filed(server, &mail).await;
    let mut year = mailbox("year-remote", "2026", None);
    year["parentId"] = json!(ARCHIVE);
    let mut month = mailbox(MONTH, "2026-06", None);
    month["parentId"] = json!("year-remote");
    made.lock().unwrap().extend([year, month]);
    let there_only = in_mailboxes(json!({}), &[MONTH])["mailboxIds"].clone();
    mock.places.lock().unwrap().get_mut("missed").unwrap()["mailboxIds"] = there_only;
    by_month(&ctx).await;
    let left_out = async || {
        let config = ctx.db.read(|conn| repo::accounts::get_config(conn, 1));
        config.await.unwrap().unwrap().settings.unsynced_folders
    };
    let mut leaving = config.clone();
    leaving.settings = ctx
        .db
        .read(|conn| repo::accounts::get_config(conn, 1))
        .await
        .unwrap()
        .unwrap()
        .settings;
    let path = "Archive / 2026 / 2026-06".to_owned();
    leaving.settings.unsynced_folders.insert(path);
    crate::db::testutil::store_settings(&ctx.db, &leaving).await;

    act(&ctx, "mail", ActionKind::Archive, (None, None)).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(here(&ctx, "mail").await, [MONTH]);
    assert!(left_out().await.is_empty());
    check_folders(&ctx, &config, &mock.connected, &FolderChecks::default())
        .await
        .unwrap();
    assert_eq!(here(&ctx, "missed").await, [MONTH]);
    mock.task.abort();
}

#[tokio::test]
async fn a_mailbox_by_month_the_server_refuses_leaves_the_mail_in_the_archive() {
    let server = MockJmap {
        refuse_mailboxes: true,
        ..MockJmap::default()
    };
    let (_dir, ctx, _config, mock) = archive_by_month(server, None).await;
    assert_eq!(there(&mock, "mail"), [ARCHIVE, PROJECT]);
    assert_eq!(here(&ctx, "mail").await, [ARCHIVE, PROJECT]);
    let settings = ctx.db.read(|conn| repo::accounts::get_config(conn, 1));
    let refused = settings.await.unwrap().unwrap().settings.archive_refused;
    assert!(refused.unwrap().contains("No more"));
}

/// The server is asked three times before the mail stays in the Archive.
#[tokio::test]
async fn a_server_that_cannot_make_a_mailbox_right_now_is_asked_again() {
    for (busy, home) in [(2, "made-2026-06"), (3, ARCHIVE)] {
        let server = MockJmap {
            busy_mailboxes: Arc::new(AtomicUsize::new(busy)),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock) = filed(server, &[("mail", &[INBOX])]).await;
        by_month(&ctx).await;
        act(&ctx, "mail", ActionKind::Archive, (None, None)).await;
        for _ in 0..busy {
            let turn = execute_actions(&ctx, &config, &mock.connected).await;
            assert!(turn.is_err());
            assert_eq!(there(&mock, "mail"), [INBOX]);
        }
        run_due(&ctx, &config, &mock).await;
        assert_eq!(there(&mock, "mail"), [home]);
        assert_eq!(here(&ctx, "mail").await, [home]);
        let settings = ctx.db.read(|conn| repo::accounts::get_config(conn, 1));
        let refused = settings.await.unwrap().unwrap().settings.archive_refused;
        assert_eq!(refused.is_some(), home == ARCHIVE);
        mock.task.abort();
    }
}

/// A turn that is over as it starts makes one of the mailboxes, and says that
/// there is more.
#[tokio::test]
async fn mailboxes_by_month_are_made_over_several_turns() {
    let mail: [(&str, &[&str]); 2] = [("june", &[INBOX]), ("may", &[INBOX])];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    by_month(&ctx).await;
    of_may(&ctx).await;
    for (id, _) in mail {
        act(&ctx, id, ActionKind::Archive, (None, None)).await;
    }
    let over = Instant::now();
    for (more, home) in [(true, INBOX), (false, "made-2026-05")] {
        let turn = execute_changes(&ctx, &config, &mock.connected, over);
        assert_eq!(turn.await.unwrap(), more);
        assert_eq!(there(&mock, "june"), ["made-2026-06"]);
        assert_eq!(there(&mock, "may"), [home]);
    }
    mock.task.abort();
}

/// The mailbox for mail that can go out is made before the one for mail that
/// waits for its next try.
#[tokio::test]
async fn mail_put_off_does_not_hold_up_another_month() {
    let mail: [(&str, &[&str]); 2] = [("june", &[INBOX]), ("may", &[INBOX])];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    by_month(&ctx).await;
    of_may(&ctx).await;
    let june = act(&ctx, "june", ActionKind::Archive, (None, None)).await;
    retry_at(&ctx, june, now_ms() + 3_600_000).await;
    act(&ctx, "may", ActionKind::Archive, (None, None)).await;
    let turn = execute_changes(&ctx, &config, &mock.connected, Instant::now());
    assert!(!turn.await.unwrap());
    assert_eq!(there(&mock, "may"), ["made-2026-05"]);
    assert_eq!(there(&mock, "june"), [INBOX]);
    mock.task.abort();
}

/// The server refuses a move for good, and the user takes the one after it
/// back while that waits. The mail is where the first was to take it from.
#[tokio::test]
async fn undo_after_a_refused_move_goes_back_to_the_first_mailboxes() {
    let trouble = Arc::new(std::sync::Mutex::new(Some(Trouble::Refused)));
    let server = MockJmap {
        trouble: trouble.clone(),
        ..MockJmap::default()
    };
    let (_dir, ctx, config, mock) = filed(server, &[("E1", &[INBOX, PROJECT])]).await;
    let first = act(&ctx, "E1", ActionKind::Archive, (None, None)).await;
    retry_now(&ctx, true).await;
    let on = (Some(RECEIPTS), Some(ARCHIVE));
    let second = act(&ctx, "E1", ActionKind::Move, on).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, first).await.0, "failed");
    assert_eq!(action(&ctx, second).await.0, "pending");
    *trouble.lock().unwrap() = None;
    undo(&ctx, second).await;
    assert_eq!(here(&ctx, "E1").await, [INBOX, PROJECT]);
    // It was tried, so the server hears of it too.
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock, "E1"), [INBOX, PROJECT]);
    assert_eq!(here(&ctx, "E1").await, [INBOX, PROJECT]);
    mock.task.abort();
}
