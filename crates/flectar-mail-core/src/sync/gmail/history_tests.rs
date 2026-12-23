//! What Gmail's history changes here, and what it takes to read.

use super::*;
use crate::models::{ActionKind, ActionParams};
use crate::sync::gmail::stand_in::{Account, Listed};

const INBOX: &[&str] = &["INBOX"];
const NEW: &[&str] = &["INBOX", "UNREAD"];

/// Which conversations' changes the lists were told of since the last time.
fn told(events: &mut tokio::sync::broadcast::Receiver<CoreEvent>) -> usize {
    let events = std::iter::from_fn(|| events.try_recv().ok());
    let told = events.filter_map(|event| match event {
        CoreEvent::MailUpdated { thread_ids } => Some(thread_ids.len()),
        _ => None,
    });
    told.sum()
}

/// Gmail's history tells of what the user does here too. That is no news,
/// however much it is.
#[tokio::test]
async fn what_the_user_does_here_takes_no_reading() {
    let ids = (1..=600).map(|n| &*format!("m{n:04}").leak());
    let ids = ids.collect::<Vec<&str>>();
    let labels: &[&str] = &["INBOX", "UNREAD", "CATEGORY_UPDATES"];
    let mail = ids.iter().map(|id| (*id, *id, labels)).collect::<Vec<_>>();
    let account = Account::with(&mail).await;
    let [some, more, rest] = [&ids[..200], &ids[200..400], &ids[400..]];
    account.act(ActionKind::Archive, some, None).await;
    account.act(ActionKind::Trash, more, None).await;
    account.act(ActionKind::MarkRead, rest, None).await;
    account.act(ActionKind::Star, rest, None).await;
    assert_eq!(account.go_out().await.len(), 3);
    let mut events = account.ctx.bus.subscribe();
    let filed = account.filed().await;
    assert!(account.check().await.is_empty());
    assert_eq!(account.filed().await, filed);
    assert_eq!(told(&mut events), 0);
    account.assert_filed_as_on_gmail().await;
}

/// Google doesn't say whether the labels it gives with a change are those
/// before or after it.
#[tokio::test]
async fn what_changed_elsewhere_is_filed_without_reading() {
    for listed in [Listed::After, Listed::Before] {
        let account = Account::with(&[
            ("read", "read", NEW),
            ("read-2", "read", NEW),
            ("starred", "starred", INBOX),
            ("archived", "archived", INBOX),
            ("labeled", "labeled", &["INBOX", "Label_1"]),
            ("moved", "moved", INBOX),
            ("deleted", "deleted", &["INBOX", "Label_1"]),
            ("junk", "junk", INBOX),
            ("restored", "restored", &["TRASH"]),
        ])
        .await;
        {
            let mut gmail = account.gmail.lock().unwrap();
            gmail.listed = listed;
            gmail.change("read", &[], &["UNREAD"]);
            gmail.change("starred", &["STARRED"], &[]);
            gmail.change("archived", &[], INBOX);
            gmail.change("labeled", &["Label_2"], &["Label_1"]);
            gmail.change("moved", &["Label_1"], INBOX);
            gmail.change("deleted", &["TRASH"], INBOX);
            gmail.change("junk", &["SPAM"], INBOX);
            gmail.change("restored", NEW, &["TRASH"]);
        }
        let mut events = account.ctx.bus.subscribe();
        assert_eq!(account.check().await, Vec::<String>::new(), "{listed:?}");
        assert_eq!(told(&mut events), 8);
        assert_eq!(account.labels_here("moved").await, ["Label_1"]);
        account.assert_filed_as_on_gmail().await;
    }
}

/// Without the labels a message has, only the change that takes off its last
/// one tells enough.
#[tokio::test]
async fn changes_without_the_labels_take_reading() {
    let mail: &[(&str, &str, &[&str])] = &[
        ("archived", "archived", INBOX),
        ("moved", "moved", &["INBOX", "Label_1"]),
    ];
    let account = Account::with(mail).await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.listed = Listed::Never;
        gmail.change("archived", &[], INBOX);
        gmail.change("moved", &[], INBOX);
    }
    assert_eq!(account.check().await, ["read conversation moved"]);
    account.assert_filed_as_on_gmail().await;
}

/// Gmail tells of a message as it was before what waits here goes out.
#[tokio::test]
async fn what_waits_here_counts_over_what_gmail_tells() {
    let account = Account::with(&[("trip", "trip", NEW), ("plan", "plan", INBOX)]).await;
    account
        .act(ActionKind::Archive, &["trip", "plan"], None)
        .await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.change("trip", &["STARRED"], &[]);
        gmail.receive("plan-2", "plan", NEW);
    }
    assert_eq!(account.check().await, ["read conversation plan"]);
    assert_eq!(account.labels_here("trip").await, ["STARRED", "UNREAD"]);
    assert_eq!(account.labels_here("plan").await, Vec::<String>::new());
    assert_eq!(account.labels_here("plan-2").await, NEW);
    account.go_out().await;
    assert!(account.check().await.is_empty());
    account.assert_filed_as_on_gmail().await;
    assert_eq!(account.labels("plan-2"), NEW);
}

/// A page tells of mail as it was before the user took the change back, and
/// a later one of that. The mail stays where it is.
#[tokio::test]
async fn undo_holds_while_the_history_tells_of_both() {
    let account = Account::with(&[("trip", "trip", NEW), ("plan", "plan", NEW)]).await;
    account.gmail.lock().unwrap().history_page = Some(1);
    let archived = account
        .act(ActionKind::Archive, &["trip", "plan"], None)
        .await;
    account.go_out().await;
    account.undo(archived).await;
    account.go_out().await;
    let mut events = account.ctx.bus.subscribe();
    assert!(account.check().await.is_empty());
    assert_eq!(told(&mut events), 0);
    assert_eq!(account.labels_here("trip").await, NEW);
}

#[tokio::test]
async fn mail_deleted_for_good_goes_without_reading() {
    let account = Account::with(&[
        ("trip", "trip", NEW),
        ("trip-2", "trip", NEW),
        ("lunch", "lunch", INBOX),
    ])
    .await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.delete("trip-2");
        gmail.change("lunch", &["TRASH"], INBOX);
        gmail.delete("lunch");
        // This device never saw it.
        gmail.receive("junk", "junk", &["SPAM"]);
        gmail.delete("junk");
    }
    assert!(account.check().await.is_empty());
    let filed = account.filed().await;
    let conversations = filed.iter().filter(|line| line.contains(" has "));
    assert_eq!(
        conversations.collect::<Vec<_>>(),
        ["trip has 1, unread 1, starred 0"]
    );
    account.assert_filed_as_on_gmail().await;
}

#[tokio::test]
async fn what_the_history_does_not_tell_is_read() {
    let mail: &[(&str, &str, &[&str])] = &[
        ("trip", "trip", INBOX),
        ("plan", "plan", INBOX),
        ("draft", "plan", &["DRAFT"]),
        ("later", "older", INBOX),
        ("odd", "odd", INBOX),
    ];
    let account = Account::with(mail).await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.keep("older", "older", INBOX);
        gmail.receive("trip-2", "trip", NEW);
        gmail.change("draft", &["TRASH"], &[]);
        gmail.change("older", &["STARRED"], &[]);
        gmail.mention("odd");
    }
    let mut calls = account.check().await;
    calls.sort_unstable();
    let read = ["odd", "older", "plan", "trip"];
    assert_eq!(calls, read.map(|id| format!("read conversation {id}")));
    account.assert_filed_as_on_gmail().await;
}

/// An account downloads mail from some months back. What is older stays out
/// when its labels change, as when the user marks a whole folder read.
#[tokio::test]
async fn older_mail_stays_out() {
    let mut account = Account::with(&[]).await;
    account.gmail.lock().unwrap().keep("old", "old", NEW);
    for (history, asked) in [
        (MailHistory::SixMonths, &[][..]),
        (MailHistory::All, &["read conversation old"][..]),
    ] {
        account.config.settings.mail_history = history;
        account
            .gmail
            .lock()
            .unwrap()
            .change("old", &[], &["UNREAD"]);
        assert_eq!(account.check().await, asked);
        account
            .gmail
            .lock()
            .unwrap()
            .change("old", &["UNREAD"], &[]);
        account.check().await;
    }
}

/// A pass reads twenty pages, and the next one goes on from there.
#[tokio::test]
async fn more_pages_than_a_pass_reads_are_read_by_the_next() {
    let ids = (1..=25).map(|n| &*format!("m{n:02}").leak());
    let ids = ids.collect::<Vec<&str>>();
    let mail = ids.iter().map(|id| (*id, *id, NEW)).collect::<Vec<_>>();
    let account = Account::with(&mail).await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.history_page = Some(1);
        for id in &ids {
            gmail.change(id, &[], &["UNREAD"]);
        }
    }
    assert_eq!(account.check_once().await, Reached::MoreChanges);
    assert_eq!(account.labels_here("m20").await, INBOX);
    assert_eq!(account.labels_here("m21").await, NEW);
    assert_eq!(account.check_once().await, Reached::End);
    assert_eq!(account.labels_here("m25").await, INBOX);
    assert!(account.calls().is_empty());
}

/// The label the user put on mail here shows as its folder too once Gmail
/// has it.
#[tokio::test]
async fn a_label_put_on_mail_here_is_its_folder_too() {
    let account = Account::with(&[("trip", "trip", INBOX)]).await;
    let work = account
        .read(|conn| {
            let sql = "SELECT id FROM labels WHERE name = 'Work'";
            Ok(conn.query_row(sql, [], |row| row.get(0))?)
        })
        .await;
    let work = Some(ActionParams {
        label_id: Some(work),
        ..Default::default()
    });
    account.act(ActionKind::AddLabel, &["trip"], work).await;
    assert_eq!(account.go_out().await, ["modify trip +Label_1"]);
    assert!(account.check().await.is_empty());
    account.assert_filed_as_on_gmail().await;
}

#[test]
fn the_cursor_moves_on_only_after_the_last_page() {
    let mut history = History::default();
    let first = json!({
        "historyId": "200",
        "nextPageToken": "next",
        "history": [
            { "messagesAdded": [{ "message": { "id": "m1", "threadId": "a" } }] },
            { "labelsRemoved": [
                { "message": { "id": "m0", "threadId": "a" }, "labelIds": ["UNREAD"] },
                { "message": { "id": "m2", "threadId": "b" }, "labelIds": ["UNREAD"] }
            ] }
        ]
    });
    history.add(first, "100").unwrap();
    // Only an added message is new mail.
    let added = |id: &str| &history.conversations[id].added;
    assert_eq!(added("a"), &["m1"]);
    assert!(added("b").is_empty());
    assert_eq!(history.next_page_token.as_deref(), Some("next"));
    assert!(history.completed_history_id.is_none());

    history.add(json!({ "historyId": "200" }), "100").unwrap();
    assert_eq!(history.next_page_token, None);
    assert_eq!(history.completed_history_id.as_deref(), Some("200"));
}
