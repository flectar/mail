//! Mail that Gmail refuses to change shows here as Gmail has it, against a
//! local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{ActionKind, ActionParams, ActionTarget, PerformActionArgs};
use gmail_support::{Gmail, start_core, start_gmail, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

#[allow(dead_code)]
#[path = "support/gmail.rs"]
mod gmail_support;

/// The mail on Gmail, as conversation, message and labels.
const MAIL: &[(&str, &str, &[&str])] = &[
    ("archived", "archived", &["INBOX"]),
    ("archived", "archived-answer", &["SENT"]),
    ("deleted", "deleted", &["INBOX", "UNREAD"]),
    ("deleted", "deleted-answer", &["SENT"]),
    ("junk", "junk", &["INBOX"]),
    ("not-junk", "not-junk", &["SPAM"]),
    // Deleted from the Inbox, whose label it kept.
    ("restored", "restored", &["INBOX", "TRASH"]),
    ("read", "read", &["INBOX", "UNREAD"]),
    ("unread", "unread", &["INBOX"]),
    ("starred", "starred", &["INBOX"]),
    ("unstarred", "unstarred", &["INBOX", "STARRED"]),
    ("lost", "lost", &["INBOX"]),
    ("lost", "lost-answer", &["SENT"]),
];

/// Each message here: its subject, its home, all its folders and its marks.
async fn shown(core: &Core) -> Vec<String> {
    let read = core.db.read(|conn| {
        let mut query = conn.prepare(
            "SELECT m.subject || ' in ' || home.role || ' (' || (
                 SELECT group_concat(role, ' ') FROM (
                     SELECT f.role FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                     WHERE mf.message_id = m.id ORDER BY f.role
                 )
             ) || ')' || iif(m.is_read, '', ' unread') || iif(m.is_starred, ' starred', '')
             FROM messages m JOIN folders home ON home.id = m.folder_id
             WHERE m.account_id = 1 ORDER BY m.subject",
        )?;
        let messages = query.query_map([], |row| row.get::<_, String>(0))?;
        Ok(messages.collect::<Result<Vec<_>, _>>()?)
    });
    read.await.unwrap()
}

/// Change the conversation of message `subject`, moving it to the Inbox if
/// `kind` is a move. Gives the changes that wait for Gmail.
async fn change(core: &Core, subject: &'static str, kind: ActionKind) -> Vec<i64> {
    let read = core.db.read(move |conn| {
        let thread = conn.query_row(
            "SELECT thread_id FROM messages WHERE account_id = 1 AND subject = ?1",
            [subject],
            |row| row.get::<_, i64>(0),
        )?;
        let inbox = conn.query_row(
            "SELECT id FROM folders WHERE account_id = 1 AND role = 'inbox'",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        Ok((thread, inbox))
    });
    let (thread, inbox) = read.await.unwrap();
    let args = PerformActionArgs {
        kind,
        target: ActionTarget::Threads(vec![thread]),
        params: (kind == ActionKind::Move).then(|| ActionParams {
            target_folder_id: Some(inbox),
            ..Default::default()
        }),
    };
    core.perform_action(args).await.unwrap().action_ids
}

/// Sync until no change waits for Gmail, with the next try of each its last.
/// Gives all the changes given up so far.
async fn give_up(core: &Core) -> Vec<i64> {
    for _ in 0..50 {
        let write = core.db.write(|conn| {
            conn.execute(
                "UPDATE pending_actions SET attempts = 7, not_before = NULL
                 WHERE state = 'pending'",
                [],
            )?;
            Ok(())
        });
        write.await.unwrap();
        // The pass that meets a server error fails.
        let _ = core.sync_accounts(Some(&[1])).await;
        let read = core.db.read(|conn| {
            let waiting = conn.query_row(
                "SELECT count(*) FROM pending_actions WHERE state IN ('pending', 'inflight')",
                [],
                |row| row.get::<_, i64>(0),
            )?;
            let mut query =
                conn.prepare("SELECT id FROM pending_actions WHERE state = 'failed' ORDER BY id")?;
            let failed = query.query_map([], |row| row.get::<_, i64>(0))?;
            Ok((waiting, failed.collect::<Result<Vec<_>, _>>()?))
        });
        let (waiting, failed) = read.await.unwrap();
        if waiting == 0 {
            sync(core).await;
            return failed;
        }
    }
    panic!("changes still wait");
}

#[test]
fn mail_shows_as_gmail_has_it_once_a_change_is_refused() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        for (thread, id, labels) in MAIL {
            let mime = format!("Subject: {id}\r\nFrom: you@gmail.example\r\n\r\nHello");
            let mut gmail = gmail.lock().unwrap();
            gmail.receive(id, thread, &mime);
            gmail.change(id, &[], &["INBOX", "UNREAD"]);
            gmail.change(id, labels, &[]);
        }
        let dir = tempfile::tempdir().unwrap();
        let port = start_gmail(gmail.clone()).await;
        let core = start_core(dir.path(), port).await;
        sync(&core).await;
        let before = shown(&core).await;
        assert_eq!(before.len(), MAIL.len());

        // Gmail refuses to archive a conversation. It is back in the Inbox
        // before Gmail is asked for anything more.
        let (started, reading) = oneshot::channel();
        let (resume, paused) = oneshot::channel();
        {
            let mut gmail = gmail.lock().unwrap();
            gmail.refusing = Some(400);
            gmail.hold_history = Some((started, paused));
        }
        let mut changes = change(&core, "archived", ActionKind::Archive).await;
        let reading = timeout(Duration::from_secs(10), reading).await;
        reading.unwrap().unwrap();
        assert_eq!(shown(&core).await, before);
        resume.send(()).unwrap();

        // Whatever else it refuses is as it was too.
        for (subject, kind) in [
            ("deleted", ActionKind::Trash),
            ("junk", ActionKind::Spam),
            ("not-junk", ActionKind::NotSpam),
            ("restored", ActionKind::Move),
            ("read", ActionKind::MarkRead),
            ("unread", ActionKind::MarkUnread),
            ("starred", ActionKind::Star),
            ("unstarred", ActionKind::Unstar),
        ] {
            changes.extend(change(&core, subject, kind).await);
        }
        assert_eq!(give_up(&core).await, changes);
        assert_eq!(shown(&core).await, before);

        // Gmail deletes a conversation, but its answer is lost, and the
        // history that tells of it is read already. No other try gets
        // through either.
        {
            let mut gmail = gmail.lock().unwrap();
            gmail.refusing = Some(503);
            for id in ["lost", "lost-answer"] {
                let labels = &mut gmail.drafts.get_mut(id).unwrap().labels;
                labels.insert("TRASH".into());
            }
        }
        changes.extend(change(&core, "lost", ActionKind::Trash).await);
        assert_eq!(give_up(&core).await, changes);

        // It all shows as on a device that signs in now.
        let dir = tempfile::tempdir().unwrap();
        let other = start_core(dir.path(), port).await;
        sync(&other).await;
        assert_eq!(shown(&core).await, shown(&other).await);
    });
}
