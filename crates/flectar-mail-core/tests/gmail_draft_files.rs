//! The user attaches files to a Gmail draft in the composer and closes it.
//! After sync, the list, the reader and the search show the files, against a
//! local Gmail server. This file keeps to one test,
//! as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::models::{DraftAttachmentIn, ListOrder, SaveDraftArgs, View};
use flectar_mail_core::{Core, MessagePageRequest};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};

#[path = "support/gmail.rs"]
mod gmail_support;

/// The paperclip and the count of files of each draft in the list of
/// messages, and the paperclip of each conversation of Drafts.
async fn listed(core: &Core) -> (Vec<(bool, i64)>, Vec<bool>) {
    let page = MessagePageRequest {
        cursor: None,
        limit: 10,
        order: ListOrder::NewestFirst,
    };
    let messages = core
        .list_messages(View::Drafts, None, Some(1), None, None, page)
        .await
        .unwrap()
        .messages;
    let threads = core
        .list_threads(View::Drafts, None, Some(1), None, None, (None, 10))
        .await
        .unwrap()
        .threads;
    (
        messages
            .iter()
            .map(|message| (message.has_attachments, message.attachment_total))
            .collect(),
        threads
            .iter()
            .map(|thread| thread.has_attachments)
            .collect(),
    )
}

#[test]
fn the_files_of_a_gmail_draft_show_after_sync() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        sync(&core).await;

        let files = ["offer.pdf", "plan.txt"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("The {name} file")).unwrap();
            DraftAttachmentIn {
                file_path: path.to_str().unwrap().into(),
                filename: name.into(),
                mime_type: None,
            }
        });
        let args = SaveDraftArgs {
            draft_id: None,
            account_id: 1,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "offer".into(),
            body_text: "The offer and the plan.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: files.to_vec(),
            request_read_receipt: false,
            importance: Default::default(),
        };
        let draft_id = core.save_draft(args).await.unwrap();
        // Upload the draft, and get it back from Gmail.
        sync(&core).await;
        sync(&core).await;
        let mime = gmail.lock().unwrap().drafts["offer"].mime.clone();
        assert!(mime.contains("offer.pdf") && mime.contains("plan.txt"));

        assert_eq!(subjects(&core, View::Drafts).await, ["offer"]);
        assert_eq!(listed(&core).await, (vec![(true, 2)], vec![true]));
        let message = core.get_body(draft_id).await.unwrap();
        let mut shown = Vec::new();
        for file in &message.attachments {
            let path = core.get_attachment(file.id).await.unwrap();
            let text = std::fs::read_to_string(path).unwrap();
            shown.push((file.filename.clone().unwrap(), text));
        }
        assert_eq!(
            shown,
            [
                ("offer.pdf".to_owned(), "The offer.pdf file".to_owned()),
                ("plan.txt".to_owned(), "The plan.txt file".to_owned()),
            ]
        );
        let found = core.search("has:attachment".into(), Some(1), 10).await;
        assert_eq!(found.unwrap().len(), 1);
    });
}
