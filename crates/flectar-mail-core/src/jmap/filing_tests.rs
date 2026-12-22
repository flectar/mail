//! Mail in several mailboxes at once, which only JMAP keeps (RFC 8621
//! section 2): what moves, Undo and permanent deletion do to it, here and on
//! the server.

use super::*;

const INBOX: &str = "inbox-remote";
const ARCHIVE: &str = "archive-remote";
const SPAM: &str = "spam-remote";
const TRASH: &str = "trash-remote";
const PROJECT: &str = "project-remote";
const RECEIPTS: &str = "receipts-remote";

/// A synced account whose `server` has each Email in the mailboxes given.
async fn filed(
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
    let mock = MockJmap {
        mailboxes: vec![
            mailbox(INBOX, "Inbox", Some("inbox")),
            mailbox(ARCHIVE, "Archive", Some("archive")),
            mailbox(SPAM, "Spam", Some("junk")),
            mailbox(TRASH, "Trash", Some("trash")),
            mailbox(PROJECT, "Project", None),
            mailbox(RECEIPTS, "Receipts", None),
        ],
        emails,
        places: Arc::new(std::sync::Mutex::new(places)),
        mail_log: Some(Arc::default()),
        max_objects_in_get: 10,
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
fn there(mock: &Mock, id: &str) -> Vec<String> {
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
                crate::apply_thread_action_in(&tx, thread, Some(&only), kind, Some(&params))?;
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
async fn run_due(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock) {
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
