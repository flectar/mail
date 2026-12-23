//! What a change to many conversations asks of Gmail, against a local Gmail
//! server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{ActionKind, ActionTarget, PerformActionArgs, now_ms};
use gmail_support::{Gmail, start_core, start_gmail, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[allow(dead_code)]
#[path = "support/gmail.rs"]
mod gmail_support;

/// How many conversations of two messages there are. Their messages fit on one
/// page of Gmail's list, as the server has no other.
const CONVERSATIONS: usize = 50;

fn mail(id: &str) -> String {
    format!(
        "Subject: {id}\r\nFrom: you@gmail.example\r\nTo: me@gmail.example\r\n\
         Message-ID: <{id}@gmail.example>\r\n\r\nHello"
    )
}

/// The conversations here, by the ids of `first` messages on Gmail.
async fn conversations(core: &Core, first: &'static str) -> ActionTarget {
    let read = core.db.read(move |conn| {
        let mut threads = conn.prepare("SELECT id FROM threads WHERE gm_thrid GLOB ?1")?;
        let threads = threads.query_map([first], |row| row.get(0))?;
        Ok(threads.collect::<Result<Vec<i64>, _>>()?)
    });
    ActionTarget::Threads(read.await.unwrap())
}

async fn act(core: &Core, kind: ActionKind, target: ActionTarget) -> Vec<i64> {
    let args = PerformActionArgs {
        kind,
        target,
        params: None,
    };
    core.perform_action(args).await.unwrap().action_ids
}

/// Sync until Gmail has answered every change, and once more to hear of them.
async fn settle(core: &Core) {
    let deadline = now_ms() + 30_000;
    loop {
        sync(core).await;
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

/// The changes the account asked of Gmail since the last call, and the
/// conversations it read.
fn asked(gmail: &Mutex<Gmail>) -> Vec<String> {
    let requests = std::mem::take(&mut gmail.lock().unwrap().requests);
    let asked = requests.iter().filter_map(|request| {
        let (method, path) = request.split_once(" /gmail/v1/users/me/")?;
        let path = path.split('?').next().unwrap();
        (method == "POST" || path.starts_with("threads/")).then(|| format!("{method} {path}"))
    });
    asked.collect()
}

/// The messages whose labels aren't `labels`.
fn without(gmail: &Mutex<Gmail>, labels: &[&str]) -> Vec<String> {
    let gmail = gmail.lock().unwrap();
    let others = gmail
        .drafts
        .iter()
        .filter(|(_, message)| !message.labels.iter().eq(labels));
    others.map(|(id, _)| id.clone()).collect()
}

#[test]
fn a_change_to_many_conversations_is_one_request() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        for n in 1..=CONVERSATIONS {
            let (first, reply) = (format!("plan-{n}"), format!("plan-{n}-reply"));
            let mut gmail = gmail.lock().unwrap();
            gmail.start(&first, &mail(&first));
            gmail.receive(&reply, &first, &mail(&reply));
        }
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        settle(&core).await;
        asked(&gmail);

        // One request archives them all, and as many bring them back. The
        // history tells of both, so none of them is read again.
        let batch = ["POST messages/batchModify"];
        let all = conversations(&core, "plan-*").await;
        let archived = act(&core, ActionKind::Archive, all).await;
        assert_eq!(archived.len(), 2 * CONVERSATIONS);
        settle(&core).await;
        assert_eq!(without(&gmail, &["UNREAD"]), [""; 0]);
        assert_eq!(asked(&gmail), batch);
        assert!(core.undo_actions(archived).await.unwrap());
        settle(&core).await;
        assert_eq!(without(&gmail, &["INBOX", "UNREAD"]), [""; 0]);
        assert_eq!(asked(&gmail), batch);

        // A reply comes in while the user marks its conversation read. This
        // device hasn't seen it yet, so it stays unread.
        let one = conversations(&core, "plan-1").await;
        let late = mail("plan-1-late");
        gmail
            .lock()
            .unwrap()
            .receive("plan-1-late", "plan-1", &late);
        act(&core, ActionKind::MarkRead, one).await;
        settle(&core).await;
        assert_eq!(
            without(&gmail, &["INBOX", "UNREAD"]),
            ["plan-1", "plan-1-reply"]
        );
        assert_eq!(
            asked(&gmail),
            [
                "POST messages/plan-1/modify",
                "POST messages/plan-1-reply-received/modify",
                "GET threads/plan-1",
            ]
        );
    });
}
