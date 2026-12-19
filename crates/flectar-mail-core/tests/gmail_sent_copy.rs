//! The user sends Gmail drafts from the composer, against a local Gmail
//! server: one with a file, and one with text only. In Sent, each message
//! shows its text, and the first one also shows its file. This file keeps to
//! one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{
    Address, DraftAttachmentIn, MessageDetail, QueueSendArgs, SaveDraftArgs, ThreadSummary, View,
};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "support/gmail.rs"]
mod gmail_support;

/// A new draft to `buyer@shop.example`, as the composer saves it.
fn draft(subject: &str, text: &str, files: &[&std::path::Path]) -> SaveDraftArgs {
    let attachments = files.iter().map(|path| DraftAttachmentIn {
        file_path: path.to_str().unwrap().into(),
        filename: path.file_name().unwrap().to_str().unwrap().into(),
        mime_type: None,
    });
    SaveDraftArgs {
        draft_id: None,
        account_id: 1,
        from: None,
        to: vec![Address {
            name: None,
            email: "buyer@shop.example".into(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.into(),
        body_text: text.into(),
        body_html: None,
        mode: "new".into(),
        in_reply_to_message_id: None,
        in_reply_to_header: None,
        attachments: attachments.collect(),
        request_read_receipt: false,
        importance: Default::default(),
    }
}

/// The user clicks Send in the composer of `draft`.
async fn send(core: &Core, draft: i64) {
    let args = QueueSendArgs {
        draft_id: draft,
        send_at: None,
        remind_at: None,
    };
    let queued = core.queue_send(args).await.unwrap();
    assert!(core.send_now(queued.action_id).await.unwrap());
    core.wait_for_send(queued.action_id).await.unwrap();
}

/// The thread of `subject` in Sent.
async fn sent_thread(core: &Core, subject: &str) -> ThreadSummary {
    let page = core.list_threads(View::Sent, None, None, None, None, (None, 10));
    let threads = page.await.unwrap().threads;
    let found = threads.into_iter().find(|thread| thread.subject == subject);
    found.unwrap_or_else(|| panic!("{subject} is not in Sent"))
}

/// The user opens `subject` in Sent until `ready` is true for its message,
/// for 20 seconds at most.
async fn open_until(
    core: &Core,
    subject: &str,
    ready: impl Fn(&MessageDetail) -> bool,
) -> MessageDetail {
    let thread = sent_thread(core, subject).await.id;
    let started = Instant::now();
    loop {
        let mut opened = core.get_thread(thread).await.unwrap();
        let message = opened.messages.remove(0);
        if ready(&message) {
            return message;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{subject}: {:?}, {:?}",
            message.body_state,
            message.attachments
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The names of the files that the message shows.
fn names(message: &MessageDetail) -> Vec<&str> {
    let files = message.attachments.iter().filter(|file| !file.is_inline);
    files.filter_map(|file| file.filename.as_deref()).collect()
}

#[test]
fn sent_composer_drafts_show_their_text_and_files() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        sync(&core).await;

        // The user writes a draft with one file, and one with text only.
        let receipt = dir.path().join("receipt.pdf");
        let mut bytes = b"%PDF-1.7\r\n".to_vec();
        bytes.extend(0..=u8::MAX);
        std::fs::write(&receipt, &bytes).unwrap();
        let invoice = core
            .save_draft(draft("invoice", "The receipt is attached.", &[&receipt]))
            .await
            .unwrap();
        let thanks = core
            .save_draft(draft("thanks", "Thank you for the order.", &[]))
            .await
            .unwrap();
        sync(&core).await;

        // The user sends both.
        send(&core, invoice).await;
        send(&core, thanks).await;
        // Both went out, and only the first one holds the file.
        {
            let gmail = gmail.lock().unwrap();
            for (id, file) in [("invoice", true), ("thanks", false)] {
                let draft = &gmail.drafts[id];
                assert_eq!(Vec::from_iter(&draft.labels), ["SENT"], "{id}");
                assert_eq!(draft.mime.contains("receipt.pdf"), file, "{id}");
            }
        }
        assert_eq!(subjects(&core, View::Sent).await, ["invoice", "thanks"]);

        // At once, the message with the file shows its text while its copy
        // comes from Gmail.
        let thread = sent_thread(&core, "invoice").await.id;
        let opened = core.get_thread(thread).await.unwrap();
        let text = opened.messages[0].text_body.as_deref().unwrap_or_default();
        assert!(text.contains("The receipt is attached."), "{text}");

        // Then it shows its text and its file, which opens with its bytes.
        let message = open_until(&core, "invoice", |message| !names(message).is_empty()).await;
        assert_eq!(names(&message), ["receipt.pdf"]);
        let text = message.text_body.as_deref().unwrap_or_default();
        assert!(text.contains("The receipt is attached."), "{text}");
        let file = message.attachments.iter().find(|file| !file.is_inline);
        let opened = core.get_attachment(file.unwrap().id).await.unwrap();
        assert_eq!(std::fs::read(opened).unwrap(), bytes);
        assert!(sent_thread(&core, "invoice").await.has_attachments);

        // The text-only message shows its text at once, and has no files.
        sync(&core).await;
        let message = open_until(&core, "thanks", |_| true).await;
        assert_eq!(message.body_state, "cached");
        let text = message.text_body.as_deref().unwrap_or_default();
        assert!(text.contains("Thank you for the order."), "{text}");
        assert!(names(&message).is_empty());
        assert!(!sent_thread(&core, "thanks").await.has_attachments);

        // has:attachment finds only the message with the file.
        let found = core
            .search("has:attachment".into(), None, 10)
            .await
            .unwrap();
        let found = found.iter().map(|thread| thread.subject.as_str());
        assert_eq!(Vec::from_iter(found), ["invoice"]);

        // The app did not download the text-only message again from Gmail.
        // Gmail names its messages by the id of the draft and a number.
        let gmail = gmail.lock().unwrap();
        let downloads = gmail.requests.iter().filter(|request| {
            request.contains("format=full")
                && (request.contains("/messages/thanks-") || request.contains("/threads/thanks?"))
        });
        assert_eq!(downloads.collect::<Vec<_>>(), Vec::<&String>::new());
    });
}
