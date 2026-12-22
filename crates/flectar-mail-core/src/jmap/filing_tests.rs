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

/// Queue `kind` for Email `id`, as a list of single messages does: a move
/// goes to the first of the mailboxes, made from the list of the second.
async fn act(
    ctx: &SyncCtx,
    id: &str,
    kind: ActionKind,
    (target, source): (Option<&str>, Option<&str>),
) -> i64 {
    let id = id.to_owned();
    let mailboxes = [target, source].map(|id| id.map(str::to_owned));
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let message = repo::messages::by_jmap_id(&tx, 1, &id)?.unwrap();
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
            assert_eq!(queued.len(), 1, "{kind:?} of {id}");
            Ok(queued[0].0)
        })
        .await
        .unwrap()
}

/// Take back action `id`, and return the last action queued: the one that
/// takes it back on the server, if it went there.
async fn undo(ctx: &SyncCtx, id: i64) -> i64 {
    ctx.db
        .write(move |conn| {
            let action = repo::actions::get(conn, id)?.unwrap();
            crate::revert_action(conn, &action)?;
            Ok(conn.query_row("SELECT MAX(id) FROM pending_actions", [], |row| row.get(0))?)
        })
        .await
        .unwrap()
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
