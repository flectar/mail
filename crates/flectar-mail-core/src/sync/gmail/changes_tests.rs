//! What waiting changes of labels ask of Gmail, and where the mail ends up.

use super::*;
use crate::models::{ActionKind, ActionParams};
use crate::sync::gmail::stand_in::Account;

const INBOX: &[&str] = &["INBOX"];

/// An account with `count` conversations of one unread message in the Inbox,
/// and their ids, `m0001` and so on.
async fn account_with(count: usize) -> (Account, Vec<&'static str>) {
    let ids = (1..=count).map(|n| &*format!("m{n:04}").leak());
    let ids = ids.collect::<Vec<&str>>();
    let labels: &[&str] = &["INBOX", "UNREAD"];
    let mail = ids.iter().map(|id| (*id, *id, labels)).collect::<Vec<_>>();
    (Account::with(&mail).await, ids)
}

fn move_to(folder: i64) -> Option<ActionParams> {
    Some(ActionParams {
        target_folder_id: Some(folder),
        ..Default::default()
    })
}

/// The next try of what failed is at `time`.
async fn try_again_at(account: &Account, time: i64) {
    account
        .write(move |conn| {
            let sql = "UPDATE pending_actions SET not_before = ?1 WHERE not_before IS NOT NULL";
            conn.execute(sql, [time])?;
            Ok(())
        })
        .await;
}

/// The requests for everything that waits.
async fn planned(account: &Account) -> Vec<Request> {
    account
        .read(|conn| {
            let due = repo::actions::due(conn, 1, now_ms(), 1000)?;
            plan(conn, 1, &mut VecDeque::from(due))
        })
        .await
}

/// Archiving a long list takes a request for every thousand messages.
#[tokio::test]
async fn a_bulk_archive_goes_out_in_batches() {
    let (account, ids) = account_with(1_200).await;
    let waiting = account.act(ActionKind::Archive, &ids, None).await;
    assert_eq!(waiting.len(), 1_200);
    assert!(account.go_out_once().await.unwrap());
    assert_eq!(account.calls(), ["modify 1000 messages -INBOX"]);
    assert_eq!(account.go_out().await, ["modify 200 messages -INBOX"]);
    assert!(ids.iter().all(|id| account.labels(id) == ["UNREAD"]));
    let states = account.states(waiting).await;
    assert!(states.iter().all(|state| state == "done"));
}

#[tokio::test]
async fn changes_of_a_message_go_out_together_and_the_last_one_counts() {
    let (account, ids) = account_with(1).await;
    for kind in [
        ActionKind::MarkRead,
        ActionKind::Star,
        ActionKind::Archive,
        ActionKind::Unarchive,
    ] {
        account.act(kind, &ids, None).await;
    }
    assert_eq!(
        account.go_out().await,
        ["modify m0001 +INBOX +STARRED -UNREAD"]
    );
    assert_eq!(account.labels("m0001"), ["INBOX", "STARRED"]);
}

/// Fewer than ten messages cost less one by one.
#[tokio::test]
async fn a_few_messages_go_out_one_by_one() {
    let (account, ids) = account_with(19).await;
    account.act(ActionKind::Archive, &ids[..9], None).await;
    let one_by_one = ids[..9].iter().map(|id| format!("modify {id} -INBOX"));
    assert_eq!(account.go_out().await, one_by_one.collect::<Vec<_>>());
    account.act(ActionKind::Archive, &ids[9..], None).await;
    assert_eq!(account.go_out().await, ["modify 10 messages -INBOX"]);
}

/// Gmail refuses a whole batch over a message that is gone and over one that
/// takes no change. The others change all the same, and only the second one
/// failed: mail that is gone is out of the Inbox, as the user wanted.
#[tokio::test]
async fn a_refused_message_does_not_hold_up_the_rest_of_its_batch() {
    let (account, ids) = account_with(100).await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.delete("m0030");
        gmail.refusing.insert("m0077".into());
    }
    let waiting = account.act(ActionKind::Archive, &ids, None).await;
    let calls = account.go_out().await;
    assert!(calls.len() < 40, "{calls:?}");
    for id in ids.iter().filter(|id| **id != "m0030") {
        let labels: &[&str] = match *id {
            "m0077" => &["INBOX", "UNREAD"],
            _ => &["UNREAD"],
        };
        assert_eq!(account.labels(id), labels, "{id}");
    }
    let states = account.states(waiting).await;
    for (id, state) in ids.iter().zip(states) {
        let expected = if *id == "m0077" { "failed" } else { "done" };
        assert_eq!(state, expected, "{id}");
    }
}

/// Mail that the user deletes for good goes out together too, also when some
/// of it is gone on Gmail. The history tells of it, and nothing is read.
#[tokio::test]
async fn mail_deleted_for_good_goes_out_in_batches() {
    let (account, ids) = account_with(12).await;
    account.act(ActionKind::Trash, &ids, None).await;
    account.go_out().await;
    account.gmail.lock().unwrap().delete("m0009");
    let few = account
        .act(ActionKind::DeletePermanently, &ids[..4], None)
        .await;
    let one_by_one = ids[..4].iter().map(|id| format!("delete {id}"));
    assert_eq!(account.go_out().await, one_by_one.collect::<Vec<_>>());
    let many = account
        .act(ActionKind::DeletePermanently, &ids[4..], None)
        .await;
    assert_eq!(account.go_out().await, ["delete 8 messages"]);
    assert_eq!(account.states([few, many].concat()).await, ["done"; 12]);
    assert!(account.gmail.lock().unwrap().mail.is_empty());
    assert_eq!(account.filed().await, [""; 0]);
    assert_eq!(account.check().await, [""; 0]);
}

/// Mail that somebody takes out of Trash or Spam before Gmail hears of its
/// deletion stays, and what is still there goes.
#[tokio::test]
async fn mail_taken_out_before_its_deletion_went_out_stays() {
    let (account, ids) = account_with(4).await;
    account.act(ActionKind::Trash, &ids[..2], None).await;
    account.act(ActionKind::Spam, &ids[2..], None).await;
    account.go_out().await;
    let mut deleted = Vec::new();
    for id in &ids {
        let delete = ActionKind::DeletePermanently;
        deleted.extend(account.act_on_message(delete, id, None).await);
    }
    assert_eq!(deleted.len(), 4);
    let inbox = account.folder("INBOX").await;
    account
        .act(ActionKind::Move, &ids[1..2], move_to(inbox))
        .await;
    account.act(ActionKind::NotSpam, &ids[3..], None).await;
    let calls = account.go_out().await;
    let deletions = calls.iter().filter(|call| call.starts_with("delete"));
    assert_eq!(
        deletions.collect::<Vec<_>>(),
        ["delete m0001", "delete m0003"]
    );
    assert_eq!(account.states(deleted).await, ["done"; 4]);
    for id in ["m0002", "m0004"] {
        assert_eq!(account.labels(id), ["INBOX", "UNREAD"], "{id}");
    }
    let left = Vec::from_iter(account.gmail.lock().unwrap().mail.keys().cloned());
    assert_eq!(left, ["m0002", "m0004"]);
    account.assert_filed_as_on_gmail().await;
}

/// Undo takes a change back until it is claimed, also from a batch that is
/// ready to go. The message's other change still goes out.
#[tokio::test]
async fn undo_takes_a_change_out_of_a_batch_that_is_ready() {
    let (account, ids) = account_with(12).await;
    let archived = account.act(ActionKind::Archive, &ids, None).await;
    account.act(ActionKind::MarkRead, &ids[1..2], None).await;
    let requests = planned(&account).await;
    account.undo(archived[..2].to_vec()).await;
    let mut left = 20;
    for request in requests {
        send(&account.api, &account.base, request, &mut left)
            .await
            .unwrap();
    }
    assert_eq!(account.calls(), ["modify 10 messages -INBOX"]);
    assert_eq!(account.go_out().await, ["modify m0002 -UNREAD"]);
    assert_eq!(account.labels("m0001"), ["INBOX", "UNREAD"]);
    assert_eq!(account.labels("m0002"), ["INBOX"]);
    assert_eq!(account.labels("m0003"), ["UNREAD"]);
}

/// Gmail's quota runs out between two batches. The second keeps its attempts
/// and goes out as one again once the wait is over.
#[tokio::test]
async fn a_limit_partway_keeps_the_rest_waiting() {
    let (account, ids) = account_with(30).await;
    let archived = account.act(ActionKind::Archive, &ids[..15], None).await;
    let starred = account.act(ActionKind::Star, &ids[15..], None).await;
    account.gmail.lock().unwrap().quota = Some(1);
    let error = account.go_out_once().await.expect_err("the quota ran out");
    assert!(matches!(error, CoreError::RateLimited { .. }), "{error}");
    assert_eq!(account.states(archived).await, ["done"; 15]);
    assert_eq!(account.states(starred.clone()).await, ["pending"; 15]);
    account.calls();
    account.gmail.lock().unwrap().quota = None;
    assert!(
        account.go_out().await.is_empty(),
        "they wait as Gmail asked"
    );
    let attempts = account
        .write(move |conn| {
            conn.execute("UPDATE pending_actions SET not_before = 0", [])?;
            let action = repo::actions::get(conn, starred[0])?.unwrap();
            Ok(action.attempts)
        })
        .await;
    assert_eq!(attempts, 0);
    assert_eq!(account.go_out().await, ["modify 15 messages +STARRED"]);
}

/// A server error over one message fails its whole batch each time. What
/// failed goes out in ever smaller ones, until the others are through and
/// that message fails by itself.
#[tokio::test]
async fn a_server_error_over_one_message_ends_up_with_that_one() {
    let (account, ids) = account_with(300).await;
    account
        .gmail
        .lock()
        .unwrap()
        .breaking
        .insert("m0100".into());
    let waiting = account.act(ActionKind::Archive, &ids, None).await;
    for _ in 0..40 {
        try_again_at(&account, 0).await;
        let _ = account.go_out_once().await;
    }
    let states = account.states(waiting).await;
    for (id, state) in ids.iter().zip(states) {
        let expected = if *id == "m0100" { "failed" } else { "done" };
        assert_eq!(state, expected, "{id}");
    }
}

/// What the user does while a failed change waits for its next try goes out
/// after that one.
#[tokio::test]
async fn a_newer_change_waits_for_the_one_that_failed() {
    let (account, ids) = account_with(12).await;
    let gmail = account.gmail.clone();
    gmail.lock().unwrap().breaking.insert("m0001".into());
    account.act(ActionKind::Archive, &ids, None).await;
    let _ = account.go_out_once().await;
    assert_eq!(account.calls(), ["modify 12 messages -INBOX"]);
    try_again_at(&account, i64::MAX - 1).await;
    gmail.lock().unwrap().breaking.clear();
    account.act(ActionKind::Unarchive, &ids, None).await;
    assert_eq!(account.go_out().await, [""; 0]);
    try_again_at(&account, 0).await;
    assert_eq!(account.go_out().await, ["modify 12 messages +INBOX"]);
    assert_eq!(account.labels("m0012"), ["INBOX", "UNREAD"]);
}

/// The first messages of an old conversation may not be here. Gmail still
/// changes all of it, with one request for all its messages.
#[tokio::test]
async fn a_conversation_partly_here_changes_as_a_whole() {
    let account = Account::with(&[("new", "old", INBOX), ("newer", "old", INBOX)]).await;
    let gmail = account.gmail.clone();
    gmail.lock().unwrap().receive("old", "old", INBOX);
    account.act(ActionKind::Archive, &["old"], None).await;
    assert_eq!(account.go_out().await, ["modify conversation old -INBOX"]);
    assert!(account.labels("old").is_empty());
    account.act(ActionKind::Trash, &["old"], None).await;
    assert_eq!(account.go_out().await, ["trash conversation old"]);
    assert_eq!(account.labels("old"), ["TRASH"]);
}

/// A reply that came in since the last check is no part of what the user
/// archives or deletes.
#[tokio::test]
async fn a_reply_not_seen_yet_stays_in_the_inbox() {
    let trip: &[(&str, &str, &[&str])] = &[
        ("trip", "trip", &["INBOX", "UNREAD"]),
        ("trip-2", "trip", &["INBOX", "UNREAD"]),
    ];
    let account = Account::with(trip).await;
    let gmail = account.gmail.clone();
    gmail
        .lock()
        .unwrap()
        .receive("trip-3", "trip", &["INBOX", "UNREAD"]);
    account.act(ActionKind::MarkRead, &["trip"], None).await;
    account.act(ActionKind::Archive, &["trip"], None).await;
    account.go_out().await;
    account.act(ActionKind::Trash, &["trip"], None).await;
    account.go_out().await;
    assert_eq!(account.labels("trip"), ["TRASH"]);
    assert_eq!(account.labels("trip-2"), ["TRASH"]);
    assert_eq!(account.labels("trip-3"), ["INBOX", "UNREAD"]);
}

/// Deleting a conversation that is partly here takes all of it to Trash on
/// Gmail. Undo brings all of it back, also when sync brought the rest here
/// in between.
#[tokio::test]
async fn undo_brings_back_all_of_a_conversation_that_was_partly_here() {
    let account = Account::with(&[("new", "old", INBOX)]).await;
    let gmail = account.gmail.clone();
    gmail.lock().unwrap().receive("old", "old", &["SENT"]);
    let deleted = account.act(ActionKind::Trash, &["old"], None).await;
    assert_eq!(account.go_out().await, ["trash conversation old"]);
    account.download(&["new", "old"]).await;
    account.undo(deleted).await;
    assert_eq!(
        account.go_out().await,
        ["modify new +INBOX -SPAM -TRASH", "untrash conversation old"]
    );
    assert_eq!(account.labels("new"), INBOX);
    assert_eq!(account.labels("old"), ["SENT"]);
}

/// The label Work, which Gmail knows as `Label_1`.
async fn work(account: &Account) -> Option<ActionParams> {
    let work = account
        .read(|conn| {
            let sql = "SELECT id FROM labels WHERE name = 'Work'";
            Ok(conn.query_row(sql, [], |row| row.get(0))?)
        })
        .await;
    Some(ActionParams {
        label_id: Some(work),
        ..Default::default()
    })
}

/// Gmail labels all of a conversation that is partly here. Undo leaves the
/// label on the message that had it.
#[tokio::test]
async fn undo_of_a_label_leaves_it_on_mail_that_had_it() {
    let account = Account::with(&[
        ("new", "old", INBOX),
        ("newer", "old", &["INBOX", "Label_1"]),
    ])
    .await;
    let work = work(&account).await;
    let labeled = account.act(ActionKind::AddLabel, &["old"], work).await;
    assert_eq!(labeled.len(), 1);
    assert_eq!(account.go_out().await, ["modify conversation old +Label_1"]);
    account.undo(labeled).await;
    assert_eq!(account.go_out().await, ["modify new -Label_1"]);
    assert_eq!(account.labels("newer"), ["INBOX", "Label_1"]);
}

/// Nobody knows here which labels the older mail of a conversation had that
/// isn't here. Undo takes none away from it.
#[tokio::test]
async fn undo_of_a_label_leaves_it_on_mail_that_is_not_here() {
    let account = Account::with(&[("new", "old", INBOX), ("newer", "old", INBOX)]).await;
    let gmail = account.gmail.clone();
    gmail.lock().unwrap().receive("old", "old", &["Label_1"]);
    let work = work(&account).await;
    let labeled = account.act(ActionKind::AddLabel, &["old"], work).await;
    assert_eq!(labeled.len(), 2);
    assert_eq!(account.go_out().await, ["modify conversation old +Label_1"]);
    account.undo(labeled).await;
    account.go_out().await;
    assert_eq!(account.labels("new"), INBOX);
    assert_eq!(account.labels("newer"), INBOX);
    assert_eq!(account.labels("old"), ["Label_1"]);
}

/// A label taken off a conversation that is partly here goes from all of it
/// on Gmail. Undo gives it back to the mail that isn't here too, but not to
/// the message here that lacked it.
#[tokio::test]
async fn undo_gives_a_label_back_to_mail_that_is_not_here() {
    let account = Account::with(&[
        ("new", "old", INBOX),
        ("newer", "old", &["INBOX", "Label_1"]),
    ])
    .await;
    let gmail = account.gmail.clone();
    gmail.lock().unwrap().receive("old", "old", &["Label_1"]);
    let work = work(&account).await;
    let taken_off = account.act(ActionKind::RemoveLabel, &["old"], work).await;
    assert_eq!(taken_off.len(), 1);
    assert_eq!(account.go_out().await, ["modify conversation old -Label_1"]);
    account.undo(taken_off).await;
    assert_eq!(
        account.go_out().await,
        ["modify conversation old +Label_1", "modify new -Label_1"]
    );
    assert_eq!(account.labels("old"), ["Label_1"]);
    assert_eq!(account.labels("new"), INBOX);
    assert_eq!(account.labels("newer"), ["INBOX", "Label_1"]);
}

/// Undo gives a label back to a conversation once, however many of its
/// messages lost it, and then takes it off the one that lacked it once.
#[tokio::test]
async fn undo_gives_a_label_back_to_a_conversation_once() {
    let labeled = &["INBOX", "Label_1"];
    let account = Account::with(&[
        ("new", "old", INBOX),
        ("newer", "old", labeled),
        ("newest", "old", labeled),
    ])
    .await;
    let work = work(&account).await;
    let taken_off = account.act(ActionKind::RemoveLabel, &["old"], work).await;
    assert_eq!(taken_off.len(), 2);
    assert_eq!(account.go_out().await, ["modify conversation old -Label_1"]);
    account.undo(taken_off).await;
    assert_eq!(
        account.go_out().await,
        ["modify conversation old +Label_1", "modify new -Label_1"]
    );
    assert_eq!(account.labels("new"), INBOX);
    assert_eq!(account.labels("newer"), labeled);
    assert_eq!(account.labels("newest"), labeled);
}

/// Gmail takes no change of labels on a draft, so Undo asks for none.
#[tokio::test]
async fn undo_of_a_label_leaves_a_draft_in_the_conversation_alone() {
    let account = Account::with(&[
        ("new", "old", &["INBOX", "Label_1"]),
        ("reply", "old", &["DRAFT"]),
    ])
    .await;
    let work = work(&account).await;
    let taken_off = account.act(ActionKind::RemoveLabel, &["old"], work).await;
    assert_eq!(account.go_out().await, ["modify conversation old -Label_1"]);
    account.undo(taken_off).await;
    assert_eq!(account.go_out().await, ["modify conversation old +Label_1"]);
    assert_eq!(account.labels("new"), ["INBOX", "Label_1"]);
    assert_eq!(account.labels("reply"), ["DRAFT"]);
}

/// Conversations deleted together come back with each message where it was.
#[tokio::test]
async fn undo_of_a_bulk_delete_puts_each_message_back_where_it_was() {
    let mut mail = Vec::<(&str, &str, &[&str])>::new();
    for n in 1..=12 {
        let id = |part: &str| &*format!("trip-{n}{part}").leak();
        mail.push((id(""), id(""), INBOX));
        mail.push((id("-sent"), id(""), &["SENT"]));
        mail.push((id("-filed"), id(""), &["Label_1"]));
    }
    let account = Account::with(&mail).await;
    let conversations = mail.iter().map(|(_, conversation, _)| *conversation);
    let conversations = conversations.step_by(3).collect::<Vec<_>>();
    let deleted = account.act(ActionKind::Trash, &conversations, None).await;
    assert_eq!(
        account.go_out().await,
        [
            "modify 12 messages +TRASH -INBOX",
            "modify 24 messages +TRASH"
        ]
    );
    account.undo(deleted).await;
    assert_eq!(account.go_out().await.len(), 3);
    for (id, _, labels) in &mail {
        assert_eq!(account.labels(id), *labels, "{id}");
    }
}

/// Only Gmail knows what becomes of the SPAM label of mail the user deletes.
/// When the user marked deleted mail as spam and takes that back, it is mail
/// in Trash again.
#[tokio::test]
async fn mail_between_spam_and_trash_loses_the_label_it_should() {
    let mail: &[(&str, &str, &[&str])] = &[
        ("junk", "junk", &["SPAM"]),
        ("binned", "binned", &["TRASH"]),
    ];
    let account = Account::with(mail).await;
    account.act(ActionKind::Trash, &["junk"], None).await;
    assert_eq!(account.go_out().await, ["trash junk"]);
    let marked = account.act(ActionKind::Spam, &["binned"], None).await;
    assert_eq!(
        account.go_out().await,
        ["modify binned +SPAM -INBOX -TRASH"]
    );
    account.undo(marked).await;
    assert_eq!(account.go_out().await, ["modify binned +TRASH -SPAM"]);
}

/// Google's labels guide says that a client can't apply SENT or DRAFT. Gmail
/// would refuse the move.
#[tokio::test]
async fn a_move_leaves_sent_and_draft_alone() {
    let account = Account::with(&[("mine", "mine", &["SENT"])]).await;
    let (work, home) = (account.folder("Work").await, account.folder("Home").await);
    let sent = account.folder("SENT").await;
    account
        .act(ActionKind::Move, &["mine"], move_to(work))
        .await;
    assert_eq!(account.go_out().await, ["modify mine +Label_1"]);
    account
        .act(ActionKind::Move, &["mine"], move_to(home))
        .await;
    assert_eq!(account.go_out().await, ["modify mine +Label_2 -Label_1"]);
    account
        .act(ActionKind::Move, &["mine"], move_to(sent))
        .await;
    assert_eq!(account.go_out().await, ["modify mine -Label_2"]);
    assert_eq!(account.labels("mine"), ["SENT"]);
}

/// Gmail has no label for the archive, so it hears nothing of sent mail that
/// goes there and back. Such changes are done, however many there are.
#[tokio::test]
async fn a_change_that_comes_to_nothing_asks_nothing() {
    let ids = (1..=30).map(|n| &*format!("m{n:04}").leak());
    let ids = ids.collect::<Vec<&str>>();
    let sent: &[&str] = &["SENT"];
    let mail = ids.iter().map(|id| (*id, *id, sent)).collect::<Vec<_>>();
    let account = Account::with(&mail).await;
    let archive = account.folder("Archive").await;
    let archived = account.act(ActionKind::Move, &ids, move_to(archive)).await;
    assert_eq!(account.go_out().await, ["modify 30 messages -INBOX"]);
    account.undo(archived).await;
    assert!(!account.go_out_once().await.unwrap());
    assert_eq!(account.calls(), [""; 0]);
    let states = account
        .read(|conn| {
            let sql = "SELECT DISTINCT state FROM pending_actions";
            let mut states = conn.prepare(sql)?;
            let states = states.query_map([], |row| row.get::<_, String>(0))?;
            Ok(states.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await;
    assert_eq!(states, ["done"]);
}

/// What the user does to all of a conversation and to one of its messages
/// goes out in that order.
#[tokio::test]
async fn a_change_to_one_message_waits_for_the_one_to_its_conversation() {
    let account = Account::with(&[("new", "old", INBOX), ("newer", "old", INBOX)]).await;
    account.act(ActionKind::Archive, &["old"], None).await;
    account
        .act_on_message(ActionKind::Unarchive, "new", None)
        .await;
    account.act(ActionKind::Spam, &["old"], None).await;
    assert_eq!(
        account.go_out().await,
        [
            "modify conversation old -INBOX",
            "modify new +INBOX",
            "modify conversation old +SPAM -INBOX -TRASH"
        ]
    );
    assert_eq!(account.labels("new"), ["SPAM"]);
}

#[tokio::test]
async fn a_draft_goes_to_trash_and_back_with_requests_of_its_own() {
    let mail: &[(&str, &str, &[&str])] =
        &[("plan", "plan", INBOX), ("plan-draft", "plan", &["DRAFT"])];
    let account = Account::with(mail).await;
    let deleted = account.act(ActionKind::Trash, &["plan"], None).await;
    assert_eq!(
        account.go_out().await,
        ["modify plan +TRASH -INBOX", "trash plan-draft"]
    );
    account.undo(deleted).await;
    assert_eq!(
        account.go_out().await,
        ["modify plan +INBOX -SPAM -TRASH", "untrash plan-draft"]
    );
    assert_eq!(account.labels("plan"), INBOX);
    assert_eq!(account.labels("plan-draft"), ["DRAFT"]);
}

/// A change to a label that Gmail is still to make waits for it, with what
/// the user does to that message later. Once Gmail makes none, only the
/// change to that label fails.
#[tokio::test]
async fn a_label_that_is_not_on_gmail_fails_alone() {
    let (account, ids) = account_with(11).await;
    let (work, new, to_make) = account
        .write(|conn| {
            let sql = "SELECT id FROM labels WHERE name = 'Work'";
            let work = conn.query_row(sql, [], |row| row.get::<_, i64>(0))?;
            conn.execute(
                "INSERT INTO labels (name, color, keyword, scope, owner_account_id, origin)
                 VALUES ('New', '#000000', 'new', 'account', 1, 'user')",
                [],
            )?;
            let new = conn.last_insert_rowid();
            let (kind, payload) = ("gmail_label_create", json!({ "labelId": new }));
            let later = Some(i64::MAX - 1);
            let to_make = repo::actions::enqueue(conn, 1, kind, None, None, &payload, later)?;
            Ok((work, new, to_make))
        })
        .await;
    let label = |id| {
        Some(ActionParams {
            label_id: Some(id),
            ..Default::default()
        })
    };
    let waiting = account
        .act(ActionKind::AddLabel, &ids[..1], label(new))
        .await;
    account.act(ActionKind::AddLabel, &ids, label(work)).await;
    assert_eq!(account.go_out().await, ["modify 10 messages +Label_1"]);
    assert_eq!(account.states(waiting.clone()).await, ["pending"]);
    account
        .write(move |conn| repo::actions::set_state(conn, to_make, "failed", None))
        .await;
    try_again_at(&account, 0).await;
    assert_eq!(account.go_out().await, ["modify m0001 +Label_1"]);
    let error = account
        .read(move |conn| {
            let sql = "SELECT last_error FROM pending_actions WHERE id = ?1";
            Ok(conn.query_row(sql, [waiting[0]], |row| row.get::<_, String>(0))?)
        })
        .await;
    assert_eq!(error, "not found: label 'New' on Gmail");
}

/// An action of another kind keeps its place among the changes of labels.
#[tokio::test]
async fn changes_of_labels_stop_at_an_action_of_another_kind() {
    let (account, ids) = account_with(3).await;
    account.act(ActionKind::Archive, &ids[..2], None).await;
    account
        .write(|conn| {
            let payload = json!({"folderId": 6});
            repo::actions::enqueue(conn, 1, "empty_trash", None, None, &payload, None)
        })
        .await;
    account.act(ActionKind::Trash, &ids[2..], None).await;
    let (first, kinds) = account
        .read(|conn| {
            let mut waiting = VecDeque::from(repo::actions::due(conn, 1, now_ms(), 1000)?);
            let first = plan(conn, 1, &mut waiting)?;
            let kinds = waiting.into_iter().map(|action| action.kind);
            Ok((first, kinds.collect::<Vec<_>>()))
        })
        .await;
    assert_eq!(first.len(), 1);
    assert_eq!(kinds, ["empty_trash", "trash"]);
}

/// Gmail makes a change, and its answer is lost. Undo takes it back there too,
/// though the change still waits here to go out again.
#[tokio::test]
async fn undo_reaches_gmail_after_a_lost_answer() {
    for (kind, changed) in [
        (ActionKind::Archive, &["UNREAD"][..]),
        (ActionKind::Trash, &["TRASH", "UNREAD"]),
        (ActionKind::MarkRead, &["INBOX"]),
        (ActionKind::Star, &["INBOX", "STARRED", "UNREAD"]),
    ] {
        let (account, ids) = account_with(1).await;
        let waiting = account.act(kind, &ids, None).await;
        account.gmail.lock().unwrap().loses_answer = true;
        let _ = account.go_out_once().await;
        assert_eq!(account.labels("m0001"), changed);
        assert_eq!(account.states(waiting.clone()).await, ["pending"]);
        account.undo(waiting).await;
        try_again_at(&account, 0).await;
        account.go_out().await;
        assert_eq!(account.labels("m0001"), ["INBOX", "UNREAD"], "{kind:?}");
        account.check().await;
        account.assert_filed_as_on_gmail().await;
    }
}

/// Gmail refuses a move, and the user takes the one after it back while that
/// waits. The mail is under the labels that Gmail has it under.
#[tokio::test]
async fn undo_after_a_refused_move_shows_the_mail_as_gmail_has_it() {
    let account = Account::with(&[("m0001", "m0001", INBOX)]).await;
    let (work, home) = (account.folder("Work").await, account.folder("Home").await);
    account
        .gmail
        .lock()
        .unwrap()
        .refusing
        .insert("m0001".into());
    let to_work = move_to(work);
    let first = account.act(ActionKind::Move, &["m0001"], to_work).await;
    let to_home = move_to(home);
    let second = account.act(ActionKind::Move, &["m0001"], to_home).await;
    let held = second[0];
    account
        .write(move |conn| repo::actions::bump_attempt(conn, held, now_ms() + 60_000, "busy"))
        .await;
    account.go_out().await;
    assert_eq!(account.states(first).await, ["failed"]);
    account.undo(second).await;
    assert_eq!(account.labels_here("m0001").await, INBOX);
    account.check().await;
    assert_eq!(account.labels("m0001"), INBOX);
    account.assert_filed_as_on_gmail().await;
}

/// Gmail refuses a move out of Trash and then the one after it. An Empty Trash
/// that was asked for between the two waits, and ends with the second.
#[tokio::test]
async fn empty_trash_ends_with_the_last_of_several_refused_moves() {
    let account = Account::with(&[("m0001", "m0001", &["TRASH"])]).await;
    let (work, home) = (account.folder("Work").await, account.folder("Home").await);
    let trash = account.folder("TRASH").await;
    account
        .gmail
        .lock()
        .unwrap()
        .refusing
        .insert("m0001".into());
    let to_work = move_to(work);
    let first = account.act(ActionKind::Move, &["m0001"], to_work).await;
    let to_home = move_to(home);
    let second = account.act(ActionKind::Move, &["m0001"], to_home).await;
    let held = second[0];
    account
        .write(move |conn| repo::actions::bump_attempt(conn, held, now_ms() + 60_000, "busy"))
        .await;
    account.go_out().await;
    assert_eq!(account.states(first).await, ["failed"]);
    let emptied = account
        .write(move |conn| repo::actions::enqueue_empty_trash(conn, 1, trash))
        .await;
    let claimed = account
        .write(move |conn| repo::actions::try_claim(conn, emptied))
        .await;
    assert!(!claimed);
    try_again_at(&account, 0).await;
    account.go_out().await;
    assert_eq!(account.states(second).await, ["failed"]);
    assert_eq!(account.states(vec![emptied]).await, ["failed"]);
    assert_eq!(account.labels("m0001"), ["TRASH"]);
}

/// A label is deleted before a move to it reached Gmail. The mail is back where
/// Gmail has it, and the user is told why.
#[tokio::test]
async fn a_move_to_a_deleted_label_leaves_the_mail_where_gmail_has_it() {
    for from in ["INBOX", "TRASH"] {
        let account = Account::with(&[("m0001", "m0001", &[from])]).await;
        let work = account.folder("Work").await;
        let waiting = account
            .act(ActionKind::Move, &["m0001"], move_to(work))
            .await;
        // It waits for its next try.
        let held = waiting[0];
        account
            .write(move |conn| repo::actions::bump_attempt(conn, held, now_ms() + 60_000, "busy"))
            .await;
        account.labels_deleted(&["Label_1"]).await;
        let mut events = account.ctx.bus.subscribe();
        assert_eq!(account.go_out().await, [""; 0]);
        assert_eq!(account.states(waiting).await, ["failed"]);
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let CoreEvent::ChangeFailed { why, .. } = event {
                told.push(why);
            }
        }
        assert_eq!(told, [crate::events::ChangeFailure::FolderGone]);
        assert_eq!(account.check().await, ["read conversation m0001"]);
        assert_eq!(account.labels("m0001"), [from]);
        assert_eq!(account.labels_here("m0001").await, [from]);
        account.assert_filed_as_on_gmail().await;
    }
}

/// A conversation of two messages is moved to a label that is deleted then,
/// all of it or only what the Inbox has of it. Both messages are where Gmail
/// has them, and the one that wasn't moved never left its folder.
#[tokio::test]
async fn a_conversation_moved_to_a_deleted_label_stays_as_gmail_has_it() {
    for (reply, moved) in [("INBOX", 2), ("SENT", 1)] {
        let trip: &[(&str, &str, &[&str])] =
            &[("trip", "trip", INBOX), ("reply", "trip", &[reply])];
        let account = Account::with(trip).await;
        let (work, inbox) = (account.folder("Work").await, account.folder("INBOX").await);
        let to_work = Some(ActionParams {
            target_folder_id: Some(work),
            source_folder_id: Some(inbox),
            ..Default::default()
        });
        let waiting = account.act(ActionKind::Move, &["trip"], to_work).await;
        assert_eq!(waiting.len(), moved);
        account.labels_deleted(&["Label_1"]).await;
        if moved == 1 {
            assert_eq!(account.labels_here("reply").await, [reply]);
        }
        assert_eq!(account.go_out().await, [""; 0]);
        assert_eq!(account.states(waiting).await, vec!["failed"; moved]);
        assert_eq!(account.check().await, ["read conversation trip"]);
        for (id, _, labels) in trip {
            assert_eq!(account.labels(id), *labels);
            assert_eq!(account.labels_here(id).await, *labels);
        }
        account.assert_filed_as_on_gmail().await;
    }
}

/// Mail on its way to a deleted label was moved on since. It goes to the folder
/// of the last move, or stays where Gmail has it when that one is gone too.
#[tokio::test]
async fn mail_moved_on_from_a_deleted_label_goes_where_it_was_moved_last() {
    for (from, deleted, states, labels) in [
        (
            "INBOX",
            &["Label_1"][..],
            ["done", "done"],
            &["Label_2"][..],
        ),
        ("TRASH", &["Label_1"], ["done", "done"], &["Label_2"]),
        (
            "INBOX",
            &["Label_1", "Label_2"],
            ["failed", "failed"],
            &["INBOX"],
        ),
    ] {
        let account = Account::with(&[("m0001", "m0001", &[from])]).await;
        let mut waiting = Vec::new();
        for path in ["Work", "Home"] {
            let folder = account.folder(path).await;
            let to_folder = move_to(folder);
            waiting.extend(account.act(ActionKind::Move, &["m0001"], to_folder).await);
        }
        account.labels_deleted(deleted).await;
        account.go_out().await;
        assert_eq!(account.states(waiting).await, states);
        assert_eq!(account.labels("m0001"), labels);
        account.check().await;
        account.assert_filed_as_on_gmail().await;
    }
}
