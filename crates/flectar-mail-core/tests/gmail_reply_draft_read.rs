//! An agent or a person reads a conversation and at once writes a reply,
//! against a local Gmail server. This file keeps to one test, as
//! `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{Address, DownloadPolicy, SaveDraftArgs, View};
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

/// More than a busy machine takes for anything here.
const LONG: Duration = Duration::from_secs(60);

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
fn a_reply_draft_stays_while_its_conversation_downloads() {
    trust_server();
    for agent in [true, false] {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(reply_while_reading(agent));
    }
}

async fn reply_while_reading(agent: bool) {
    let gmail = Arc::new(Mutex::new(Gmail::default()));
    let offer = "Subject: offer\r\nFrom: ann@mail.example\r\n\
                 Message-ID: <offer@mail.example>\r\n\r\nWill you take it?";
    gmail.lock().unwrap().start("offer", offer);
    let dir = tempfile::tempdir().unwrap();
    let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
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

    // Reading the message starts the download of its conversation. Gmail
    // is slow to answer.
    let release = Arc::new(tokio::sync::Notify::new());
    gmail.lock().unwrap().held = Some(Held {
        thread: "offer".into(),
        release: release.clone(),
    });
    core.stored_message(parent).await.unwrap();
    let asked = wait_for(LONG, async || gmail.lock().unwrap().held.is_none());
    assert!(asked.await, "the conversation did not download");

    // Meanwhile the reply is written.
    let reply = SaveDraftArgs {
        draft_id: None,
        account_id: 1,
        from: None,
        to: vec![Address {
            name: None,
            email: "ann@mail.example".into(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "offer".into(),
        body_text: "Yes, I take it.".into(),
        body_html: None,
        mode: "reply".into(),
        in_reply_to_message_id: Some(parent),
        in_reply_to_header: None,
        attachments: Vec::new(),
        request_read_receipt: false,
        importance: Default::default(),
    };
    let draft = if agent {
        core.save_agent_draft(reply, "Test agent".into()).await
    } else {
        core.save_draft(reply).await
    };
    let draft = draft.unwrap();

    // The draft goes to Gmail and doesn't wait for the conversation. Then
    // Gmail answers with the conversation as it was before the reply.
    let uploaded = wait_for(LONG, async || gmail_message(&core, draft).await.is_some());
    assert!(uploaded.await, "the upload waits for the conversation");
    release.notify_one();
    let read = wait_for(LONG, async || {
        core.get_body(parent).await.unwrap().body_state == "cached"
    });
    assert!(read.await, "the message has no body");
    assert!(core.get_draft(draft).await.is_ok(), "draft {draft} is gone");
    sync(&core).await;

    // The reply is still there, under the same id, and once.
    assert!(core.get_draft(draft).await.is_ok(), "draft {draft} is gone");
    assert_eq!(core.agent_draft_unchanged(draft).await.unwrap(), agent);
    assert!(gmail_message(&core, draft).await.is_some());
    assert_eq!(subjects(&core, View::Drafts).await, ["offer"]);
    let gmail = gmail.lock().unwrap();
    assert_eq!(gmail.calls, ["create offer2"]);
    assert!(gmail.drafts["offer2"].labels.contains("DRAFT"));
}
