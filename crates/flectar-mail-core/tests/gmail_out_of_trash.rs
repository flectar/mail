//! Gmail mail that leaves Trash or Spam leaves it on Gmail too, against a
//! local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{
    ActionKind, ActionParams, ActionTarget, PerformActionArgs, now_ms,
};
use gmail_support::{Gmail, start_core, start_gmail, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "support/gmail.rs"]
mod gmail_support;

/// The mail on Gmail, as conversation, message and labels.
const MAIL: &[(&str, &str, &[&str])] = &[
    // Deleted or marked as spam, and brought back with Undo.
    ("bin-archived", "bin-archived", &[]),
    ("bin-sent", "bin-sent", &["SENT"]),
    ("bin-trip", "bin-trip", &["INBOX"]),
    ("bin-trip", "bin-trip-old", &[]),
    ("bin-trip", "bin-trip-sent", &["SENT"]),
    ("bin-one", "bin-one", &["INBOX"]),
    ("bin-one", "bin-one-other", &["TRASH"]),
    ("junk-archived", "junk-archived", &[]),
    ("junk-sent", "junk-sent", &["SENT"]),
    ("junk-trip", "junk-trip", &["INBOX"]),
    ("junk-trip", "junk-trip-binned", &["TRASH"]),
    ("junk-trip", "junk-trip-old", &[]),
    ("junk-trip", "junk-trip-sent", &["SENT"]),
    // Moved out of Trash and Spam.
    ("from-bin-inbox", "from-bin-inbox", &["TRASH"]),
    ("from-bin-archive", "from-bin-archive", &["TRASH"]),
    ("from-bin-label", "from-bin-label", &["TRASH"]),
    ("from-bin-spam", "from-bin-spam", &["TRASH"]),
    ("from-bin-one", "from-bin-one", &["TRASH"]),
    ("from-bin-one", "from-bin-one-other", &["TRASH"]),
    ("from-junk-inbox", "from-junk-inbox", &["SPAM"]),
    ("from-junk-archive", "from-junk-archive", &["SPAM"]),
    ("from-junk-label", "from-junk-label", &["SPAM"]),
    ("from-junk-one", "from-junk-one", &["SPAM"]),
    ("from-junk-one", "from-junk-one-other", &["SPAM"]),
    ("not-junk", "not-junk", &["SPAM"]),
];

/// The labels each message ends with, where they differ from those in [`MAIL`].
const MOVED: &[(&str, &[&str])] = &[
    ("from-bin-inbox", &["INBOX"]),
    ("from-bin-archive", &[]),
    ("from-bin-label", &["Work"]),
    ("from-bin-spam", &["SPAM"]),
    ("from-bin-one", &["INBOX"]),
    ("from-junk-inbox", &["INBOX"]),
    ("from-junk-archive", &[]),
    ("from-junk-label", &["Work"]),
    ("from-junk-one", &["INBOX"]),
    ("not-junk", &["INBOX"]),
];

/// The local ids of the message `id` on Gmail and its conversation.
async fn local(core: &Core, id: &str) -> (i64, i64) {
    let remote = format!("{id}-received");
    let read = core.db.read(move |conn| {
        Ok(conn.query_row(
            "SELECT id, thread_id FROM messages WHERE gm_msgid = ?1",
            [remote],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    });
    read.await.unwrap()
}

/// The folder of the Gmail account that `sql` picks.
async fn folder(core: &Core, sql: &'static str) -> i64 {
    let read = core
        .db
        .read(move |conn| Ok(conn.query_row(sql, [], |row| row.get(0))?));
    read.await.unwrap()
}

async fn act(core: &Core, kind: ActionKind, target: ActionTarget, to: Option<i64>) -> Vec<i64> {
    let params = to.map(|folder| ActionParams {
        target_folder_id: Some(folder),
        ..Default::default()
    });
    let args = PerformActionArgs {
        kind,
        target,
        params,
    };
    core.perform_action(args).await.unwrap().action_ids
}

/// Sync until Gmail has answered every change.
async fn settle(core: &Core) {
    let deadline = now_ms() + 30_000;
    loop {
        // The pass that meets a server error fails.
        let _ = core.sync_accounts(Some(&[1])).await;
        let read = core.db.read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE state IN ('pending', 'inflight')",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        });
        if read.await.unwrap() == 0 {
            break;
        }
        assert!(now_ms() < deadline, "changes still wait");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    sync(core).await;
}

fn labels(gmail: &Mutex<Gmail>, id: &str) -> Vec<String> {
    Vec::from_iter(gmail.lock().unwrap().drafts[id].labels.clone())
}

fn mail(id: &str) -> String {
    format!(
        "Subject: {id}\r\nFrom: you@gmail.example\r\nTo: me@gmail.example\r\n\
         Message-ID: <{id}@gmail.example>\r\n\r\nHello"
    )
}

#[test]
fn mail_that_leaves_trash_or_spam_leaves_it_on_gmail() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        {
            let mut gmail = gmail.lock().unwrap();
            gmail.user_labels.push("Work");
            for (thread, id, labels) in MAIL {
                gmail.receive(id, thread, &mail(id));
                gmail.change(id, &[], &["INBOX", "UNREAD"]);
                gmail.change(id, labels, &[]);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        settle(&core).await;

        let mut done = Vec::new();
        for (id, kind) in [
            ("bin-archived", ActionKind::Trash),
            ("bin-sent", ActionKind::Trash),
            ("bin-trip", ActionKind::Trash),
            ("junk-archived", ActionKind::Spam),
            ("junk-sent", ActionKind::Spam),
            ("junk-trip", ActionKind::Spam),
        ] {
            let thread = ActionTarget::Threads(vec![local(&core, id).await.1]);
            done.extend(act(&core, kind, thread, None).await);
        }
        let one = ActionTarget::Messages(vec![local(&core, "bin-one").await.0]);
        done.extend(act(&core, ActionKind::Trash, one, None).await);
        settle(&core).await;
        for id in ["bin-archived", "bin-sent", "bin-trip-old", "bin-one"] {
            assert!(labels(&gmail, id).contains(&"TRASH".into()), "{id}");
        }
        for id in ["junk-archived", "junk-sent", "junk-trip-old"] {
            assert!(labels(&gmail, id).contains(&"SPAM".into()), "{id}");
        }
        assert!(core.undo_actions(done).await.unwrap());

        let inbox = "SELECT id FROM folders WHERE account_id = 1 AND role = 'inbox'";
        let archive = "SELECT id FROM folders WHERE account_id = 1 AND role = 'archive'";
        let spam = "SELECT id FROM folders WHERE account_id = 1 AND role = 'spam'";
        let work = "SELECT folder_id FROM gmail_labels WHERE provider_id = 'Work'";
        for (id, to) in [
            ("from-bin-inbox", inbox),
            ("from-bin-archive", archive),
            ("from-bin-label", work),
            ("from-bin-spam", spam),
            ("from-junk-inbox", inbox),
            ("from-junk-archive", archive),
            ("from-junk-label", work),
        ] {
            let thread = ActionTarget::Threads(vec![local(&core, id).await.1]);
            let to = folder(&core, to).await;
            act(&core, ActionKind::Move, thread, Some(to)).await;
        }
        for id in ["from-bin-one", "from-junk-one"] {
            let one = ActionTarget::Messages(vec![local(&core, id).await.0]);
            let to = folder(&core, inbox).await;
            act(&core, ActionKind::Move, one, Some(to)).await;
        }
        let thread = ActionTarget::Threads(vec![local(&core, "not-junk").await.1]);
        act(&core, ActionKind::NotSpam, thread, None).await;
        settle(&core).await;

        let mut wrong = Vec::new();
        for (_, id, before) in MAIL {
            let moved = MOVED.iter().find(|(moved, _)| moved == id);
            let expected = moved.map_or(*before, |(_, labels)| *labels);
            let found = labels(&gmail, id);
            if found != expected {
                wrong.push(format!("{id} has {found:?}, not {expected:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));

        undo_reaches_all_that_a_delete_took(&core, &gmail).await;
    });
}

/// Deleting a conversation moves all of it to Trash on Gmail, with a reply
/// this device has not seen. Undo brings that back too, and when Gmail fails
/// halfway, the message the user sees is already out and the rest follows.
async fn undo_reaches_all_that_a_delete_took(core: &Core, gmail: &Mutex<Gmail>) {
    gmail.lock().unwrap().receive("plan", "plan", &mail("plan"));
    settle(core).await;
    let thread = ActionTarget::Threads(vec![local(core, "plan").await.1]);
    let reply = mail("plan-reply");
    gmail.lock().unwrap().receive("plan-reply", "plan", &reply);
    let deleted = act(core, ActionKind::Trash, thread, None).await;
    settle(core).await;
    assert_eq!(labels(gmail, "plan-reply"), ["INBOX", "TRASH", "UNREAD"]);

    gmail.lock().unwrap().calls.clear();
    gmail.lock().unwrap().failing = Some("/threads/plan/modify");
    assert!(core.undo_actions(deleted).await.unwrap());
    let _ = core.sync_accounts(Some(&[1])).await;
    assert_eq!(labels(gmail, "plan"), ["INBOX", "UNREAD"]);
    settle(core).await;
    assert_eq!(labels(gmail, "plan"), ["INBOX", "UNREAD"]);
    assert_eq!(labels(gmail, "plan-reply"), ["INBOX", "UNREAD"]);
    let calls = gmail.lock().unwrap().calls.clone();
    assert_eq!(calls, ["modify plan", "modify plan", "modify thread plan"]);
}
