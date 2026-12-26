//! The user deletes an agent's reply draft in Gmail, against a local Gmail
//! server. The draft goes from the app when the agent next reads its
//! conversation and after a sync, and another draft of the agent stays. The
//! calls are those that the agent tools `create_draft`, `read_message` and
//! `send_draft` make.
//!
//! Nothing runs at the same time in this test. It does not test the thread
//! lock of the Gmail reader, and it also passes without that lock. It is a
//! guard that the lock does not stop the delete of a draft that Gmail does
//! not have any more.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{Address, DownloadPolicy, SaveDraftArgs, View};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "support/gmail.rs"]
mod gmail_support;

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

/// A draft to Ann, as an agent writes it with create_draft.
fn draft(subject: &str, reply_to: Option<i64>) -> SaveDraftArgs {
    SaveDraftArgs {
        draft_id: None,
        account_id: 1,
        from: None,
        to: vec![Address {
            name: None,
            email: "ann@mail.example".into(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.into(),
        body_text: "Yes, I take it.".into(),
        body_html: None,
        mode: if reply_to.is_some() { "reply" } else { "new" }.into(),
        in_reply_to_message_id: reply_to,
        in_reply_to_header: None,
        attachments: Vec::new(),
        request_read_receipt: false,
        importance: Default::default(),
    }
}

#[test]
fn a_draft_deleted_in_gmail_goes_from_the_app() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let offer = "Subject: offer\r\nFrom: ann@mail.example\r\n\
                     Message-ID: <offer@mail.example>\r\n\r\nWill you take it?";
        gmail.lock().unwrap().start("offer", offer);
        let dir = tempfile::tempdir().unwrap();
        let core: Core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        // Messages download when they are read.
        let headers = core.set_account_download(1, DownloadPolicy::Headers);
        headers.await.unwrap();
        sync(&core).await;
        let parent = core.db.read(|conn| {
            let id = conn.query_row(
                "SELECT id FROM messages WHERE subject = 'offer'",
                [],
                |row| row.get::<_, i64>(0),
            )?;
            Ok(id)
        });
        let parent = parent.await.unwrap();

        // The agent writes a reply and a new draft, and both go to Gmail.
        let reply = core.save_agent_draft(draft("offer", Some(parent)), "Test agent".into());
        let reply = reply.await.unwrap();
        let other = core.save_agent_draft(draft("terms", None), "Test agent".into());
        let other = other.await.unwrap();
        sync(&core).await;
        assert_eq!(subjects(&core, View::Drafts).await, ["offer", "terms"]);
        assert_eq!(
            gmail.lock().unwrap().calls,
            ["create offer2", "create terms"]
        );

        // The user deletes the reply in Gmail.
        {
            let mut gmail = gmail.lock().unwrap();
            gmail.change("offer2", &[], &[]);
            gmail.drafts.remove("offer2");
        }

        // The agent reads the message, which downloads its conversation as
        // Gmail lists it now. The reply goes.
        core.stored_message(parent).await.unwrap();
        let read = wait_for(Duration::from_secs(10), async || {
            core.get_body(parent).await.unwrap().body_state == "cached"
        });
        assert!(read.await, "the message has no body");
        let gone = wait_for(Duration::from_secs(10), async || {
            core.get_draft(reply).await.is_err()
        });
        assert!(gone.await, "draft {reply} is still there");

        // A sync does not bring it back, and send_draft and read_message do
        // not find it. The other draft stays.
        sync(&core).await;
        assert!(core.get_draft(reply).await.is_err());
        assert!(core.stored_message(reply).await.is_err());
        assert!(core.get_draft(other).await.is_ok());
        assert!(core.stored_message(other).await.is_ok());
        assert_eq!(subjects(&core, View::Drafts).await, ["terms"]);
        assert_eq!(subjects(&core, View::Inbox).await, ["offer"]);
        let gmail = gmail.lock().unwrap();
        assert_eq!(gmail.calls, ["create offer2", "create terms"]);
        assert!(!gmail.drafts.contains_key("offer2"));
    });
}
