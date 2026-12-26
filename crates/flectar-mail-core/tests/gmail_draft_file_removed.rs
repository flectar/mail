//! The user attaches two files to a Gmail draft in the composer. Later the
//! user opens the draft again, removes one file and saves, then removes the
//! other file too. After each upload and the next sync, the list, the reader
//! and the search show only the files that stay, against a local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::models::{
    Address, AttachmentMeta, DraftAttachmentIn, ListOrder, SaveDraftArgs, View,
};
use flectar_mail_core::{Core, MessagePageRequest};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};

#[path = "support/gmail.rs"]
mod gmail_support;

/// A list row as the user sees it: the paperclip, the name and the type of
/// the file on the chip, and the count of files.
type Row = (bool, Option<String>, i64);

fn row(has_attachments: bool, first: Option<&AttachmentMeta>, total: i64) -> Row {
    let chip = first.map(|file| {
        let name = file.filename.as_deref().unwrap_or("?");
        format!("{name} {}", file.mime_type.as_deref().unwrap_or("?"))
    });
    (has_attachments, chip, total)
}

/// The draft in the list of messages and in the list of conversations of
/// Drafts.
async fn listed(core: &Core) -> [Row; 2] {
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
    let ([message], [thread]) = (&messages[..], &threads[..]) else {
        panic!("{} drafts, {} conversations", messages.len(), threads.len())
    };
    [
        row(
            message.has_attachments,
            message.first_attachment.as_ref(),
            message.attachment_total,
        ),
        row(
            thread.has_attachments,
            thread.first_attachment.as_ref(),
            thread.attachment_total,
        ),
    ]
}

/// The name and the text of each file that the reader shows for the draft,
/// as the user opens it. The open message and the conversation agree.
async fn shown(core: &Core, draft_id: i64) -> Vec<(String, String)> {
    let message = core.get_body(draft_id).await.unwrap();
    let thread = core.get_thread(message.thread_id).await.unwrap();
    let [in_thread] = &thread.messages[..] else {
        panic!("{} messages", thread.messages.len())
    };
    let ids = |files: &[AttachmentMeta]| files.iter().map(|file| file.id).collect::<Vec<_>>();
    assert_eq!(ids(&message.attachments), ids(&in_thread.attachments));
    let mut files = Vec::new();
    for file in &message.attachments {
        let path = core.get_attachment(file.id).await.unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        files.push((file.filename.clone().unwrap(), text));
    }
    files
}

async fn found(core: &Core, query: &str) -> usize {
    core.search(query.into(), Some(1), 10).await.unwrap().len()
}

#[test]
fn a_file_removed_from_a_gmail_draft_goes_from_the_list_after_sync() {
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
            to: vec![Address {
                name: None,
                email: "dana@partner.example".into(),
            }],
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
        sync(&core).await;
        sync(&core).await;
        let offer = Some("offer.pdf application/pdf".to_owned());
        assert_eq!(
            listed(&core).await,
            [(true, offer.clone(), 2), (true, offer, 2)]
        );

        // The composer opens the draft. The user removes the offer and saves.
        let mut opened = core.get_draft(draft_id).await.unwrap();
        let names = |draft: &SaveDraftArgs| {
            let files = draft.attachments.iter();
            files.map(|file| file.filename.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names(&opened), ["offer.pdf", "plan.txt"]);
        opened
            .attachments
            .retain(|file| file.filename == "plan.txt");
        let saved = core.save_draft(opened).await.unwrap();
        assert_eq!(saved, draft_id);
        // Upload the draft, and get it back from Gmail.
        sync(&core).await;
        sync(&core).await;
        assert_eq!(subjects(&core, View::Drafts).await, ["offer"]);
        let mime = gmail.lock().unwrap().drafts["offer"].mime.clone();
        assert!(mime.contains("plan.txt"), "{mime}");
        assert!(!mime.contains("offer.pdf"), "{mime}");

        let plan = Some("plan.txt text/plain".to_owned());
        assert_eq!(
            listed(&core).await,
            [(true, plan.clone(), 1), (true, plan, 1)]
        );
        assert_eq!(
            shown(&core, draft_id).await,
            [("plan.txt".to_owned(), "The plan.txt file".to_owned())]
        );
        assert_eq!(found(&core, "has:attachment").await, 1);
        assert_eq!(found(&core, "filename:plan").await, 1);
        assert_eq!(found(&core, "filename:offer").await, 0);
        // The composer opens the same draft again: only the plan is left.
        let mut opened = core.get_draft(draft_id).await.unwrap();
        assert_eq!(names(&opened), ["plan.txt"]);

        // The user removes the plan too. No file comes back with the sync.
        opened.attachments.clear();
        assert_eq!(core.save_draft(opened).await.unwrap(), draft_id);
        sync(&core).await;
        sync(&core).await;
        let mime = gmail.lock().unwrap().drafts["offer"].mime.clone();
        assert!(!mime.contains("plan.txt"), "{mime}");
        assert_eq!(listed(&core).await, [(false, None, 0), (false, None, 0)]);
        assert!(shown(&core, draft_id).await.is_empty());
        assert_eq!(found(&core, "has:attachment").await, 0);
        let opened = core.get_draft(draft_id).await.unwrap();
        assert!(opened.attachments.is_empty());
    });
}
