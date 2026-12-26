//! An agent writes a new draft, not a reply, while a pass of the sync runs,
//! against a local Gmail server. The calls are those that the agent tools
//! `create_draft`, `read_message` and `send_draft` make.
//!
//! This test does not race the thread lock of the Gmail reader. The sync
//! actor runs the pass and the upload of the draft one after the other. Thus
//! the draft row has no Gmail message while the pass is held, and the pass
//! must keep that row. The test also passes without the thread lock; it is a
//! guard against a regression, and `gmail_reply_draft_read` tests the lock.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{Address, SaveDraftArgs, View};
use gmail_support::{Gmail, Held, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "support/gmail.rs"]
mod gmail_support;

/// The Gmail message of local message `id`, if it has one yet.
async fn gmail_message(core: &Core, id: i64) -> Option<String> {
    let found = core.db.read(move |conn| {
        let row = conn.query_row("SELECT gm_msgid FROM messages WHERE id = ?1", [id], |row| {
            row.get::<_, Option<String>>(0)
        });
        Ok(row.ok().flatten())
    });
    found.await.unwrap()
}

/// Wait for `done`, but no longer than `limit`. Tells if it came.
async fn wait_for(limit: Duration, mut done: impl AsyncFnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if done().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done().await
}

#[test]
fn a_new_draft_stays_while_a_sync_pass_runs() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        sync(&core).await;

        // New mail comes, and the next pass of the sync reads its
        // conversation. Gmail is slow to answer, and the test holds the answer.
        let news = "Subject: news\r\nFrom: ann@mail.example\r\n\
                    Message-ID: <news@mail.example>\r\n\r\nThe plan changed.";
        let release = Arc::new(tokio::sync::Notify::new());
        {
            let mut gmail = gmail.lock().unwrap();
            gmail.start("news", news);
            gmail.held_metadata = Some(Held {
                thread: "news".into(),
                release: release.clone(),
            });
        }

        let pass = sync(&core);
        let agent = async {
            let asked = wait_for(Duration::from_secs(10), async || {
                gmail.lock().unwrap().held_metadata.is_none()
            });
            assert!(asked.await, "the sync did not read the new conversation");

            // Meanwhile the agent writes a new draft (create_draft).
            let plan = SaveDraftArgs {
                draft_id: None,
                account_id: 1,
                from: None,
                to: vec![Address {
                    name: None,
                    email: "bob@mail.example".into(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "plan".into(),
                body_text: "Here is the new plan.".into(),
                body_html: None,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: Vec::new(),
                request_read_receipt: false,
                importance: Default::default(),
            };
            let draft = core
                .save_agent_draft(plan, "Test agent".into())
                .await
                .unwrap();

            // The actor uploads the draft only after the pass. Thus the draft
            // has no Gmail message while Gmail holds the answer of the pass.
            assert!(gmail_message(&core, draft).await.is_none());
            release.notify_one();
            draft
        };
        let ((), draft) = tokio::join!(pass, agent);
        sync(&core).await;

        // The draft is still there, under the id that the agent got, and
        // once: send_draft and read_message find it.
        let found = core.get_draft(draft).await;
        assert!(found.is_ok(), "draft {draft} is gone: {found:?}");
        assert_eq!(found.unwrap().subject, "plan");
        assert!(core.stored_message(draft).await.is_ok());
        assert!(core.agent_draft_unchanged(draft).await.unwrap());
        assert!(gmail_message(&core, draft).await.is_some());
        assert_eq!(subjects(&core, View::Drafts).await, ["plan"]);
        assert_eq!(subjects(&core, View::Inbox).await, ["news"]);

        // Gmail has the draft once, and no other draft.
        let gmail = gmail.lock().unwrap();
        assert_eq!(gmail.calls, ["create plan"]);
        let drafts = gmail
            .drafts
            .iter()
            .filter(|(_, d)| d.labels.contains("DRAFT"));
        let drafts = drafts.map(|(id, _)| id.as_str()).collect::<Vec<_>>();
        assert_eq!(drafts, ["plan"]);
    });
}
