//! Sending mail during a draft upload against a local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::models::{Address, QueueSendArgs, SaveDraftArgs, View, now_ms};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use tokio::time::{Duration, timeout};

#[path = "support/gmail.rs"]
mod gmail_support;

fn draft(subject: &str) -> SaveDraftArgs {
    SaveDraftArgs {
        draft_id: None,
        account_id: 1,
        from: None,
        to: vec![Address {
            name: None,
            email: "you@gmail.example".into(),
        }],
        cc: vec![],
        bcc: vec![],
        subject: subject.into(),
        body_text: "Hello".into(),
        body_html: None,
        mode: "new".into(),
        in_reply_to_message_id: None,
        in_reply_to_header: None,
        attachments: vec![],
        request_read_receipt: false,
        importance: Default::default(),
    }
}

#[test]
fn a_gmail_draft_upload_only_blocks_sending_that_draft() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        sync(&core).await;

        let (started, uploading) = oneshot::channel();
        let (resume, paused) = oneshot::channel();
        gmail.lock().unwrap().hold_upload = Some((started, paused));
        let first = core.save_draft(draft("report")).await.unwrap();
        let limit = Duration::from_secs(10);
        timeout(limit, uploading).await.unwrap().unwrap();

        // Sending the report must wait for its Gmail draft id. A second
        // message can go out even with the report ahead of it in the queue.
        let send = |draft_id, send_at| QueueSendArgs {
            draft_id,
            send_at,
            remind_at: None,
        };
        let report = core.queue_send(send(first, Some(now_ms()))).await.unwrap();
        let second = core.save_draft(draft("note")).await.unwrap();
        let note = core.queue_send(send(second, None)).await.unwrap();
        assert!(core.send_now(note.action_id).await.unwrap());
        timeout(limit, core.wait_for_send(note.action_id))
            .await
            .expect("the note waited for the report upload")
            .unwrap();
        assert!(core.cancel_send(report.action_id).await.unwrap());
        resume.send(()).unwrap();
        sync(&core).await;

        assert_eq!(
            gmail.lock().unwrap().calls,
            ["create note", "send note", "create report"]
        );
        assert_eq!(subjects(&core, View::Sent).await, ["note"]);
        assert_eq!(subjects(&core, View::Drafts).await, ["report"]);
    });
}
