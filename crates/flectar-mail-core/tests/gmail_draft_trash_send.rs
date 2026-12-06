//! A Gmail draft in Trash, sent from there, against a local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::models::{QueueSendArgs, View, now_ms};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};

#[path = "support/gmail.rs"]
mod gmail_support;

#[test]
fn a_gmail_draft_sent_from_trash_goes_to_sent() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let mime = "Subject: invoice\r\nFrom: me@gmail.example\r\nTo: you@gmail.example\r\n\
                    Message-ID: <invoice@gmail.example>\r\n\r\nHello";
        gmail.lock().unwrap().write("invoice", mime);
        gmail.lock().unwrap().change("invoice", &["TRASH"], &[]);
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        sync(&core).await;
        assert_eq!(subjects(&core, View::Trash).await, ["invoice"]);

        // Opened from Trash and sent, as "Continue editing" and Send do.
        let page = core.list_threads(View::Trash, None, None, None, None, (None, 10));
        let invoice = page.await.unwrap().threads[0].id;
        let outline = core.get_thread_outline(invoice).await.unwrap();
        let draft_id = outline.messages[0].id;
        core.get_draft(draft_id).await.unwrap();
        let send = QueueSendArgs {
            draft_id,
            send_at: Some(now_ms()),
            remind_at: None,
        };
        let queued = core.queue_send(send).await.unwrap();
        sync(&core).await;
        core.wait_for_send(queued.action_id).await.unwrap();
        sync(&core).await;

        // It left Trash before it went out, so its sent copy is in Sent.
        let calls = gmail.lock().unwrap().calls.clone();
        assert_eq!(calls, ["update invoice", "untrash invoice", "send invoice"]);
        let labels = Vec::from_iter(gmail.lock().unwrap().drafts["invoice"].labels.clone());
        assert_eq!(labels, ["SENT"]);
        assert_eq!(subjects(&core, View::Sent).await, ["invoice"]);
        assert!(subjects(&core, View::Trash).await.is_empty());
    });
}
