//! A Gmail draft that an agent attached files to goes out, against a local
//! Gmail server. The sent message has the files. This file keeps to one test,
//! as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{
    Address, DraftAttachmentIn, QueueSendArgs, SaveDraftArgs, ThreadSummary, View,
};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "support/gmail.rs"]
mod gmail_support;

/// The files of message `id`, by name, and its paperclip flag.
async fn files(core: &Core, id: i64) -> (Vec<(i64, String)>, bool) {
    core.db
        .read(move |conn| {
            let mut statement = conn.prepare(
                "SELECT id, filename FROM attachments
                 WHERE message_id = ?1 AND is_inline = 0 ORDER BY filename",
            )?;
            let mut rows = statement.query([id])?;
            let mut files = Vec::new();
            while let Some(row) = rows.next()? {
                files.push((row.get(0)?, row.get(1)?));
            }
            let flag = conn.query_row(
                "SELECT has_attachments FROM messages WHERE id = ?1",
                [id],
                |row| row.get::<_, bool>(0),
            )?;
            Ok((files, flag))
        })
        .await
        .unwrap()
}

/// The threads of `view`.
async fn threads(core: &Core, view: View) -> Vec<ThreadSummary> {
    let page = core.list_threads(view, None, None, None, None, (None, 10));
    page.await.unwrap().threads
}

#[test]
fn a_sent_agent_draft_has_its_files() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        sync(&core).await;

        // An agent writes a draft and attaches two files of the user to it.
        let prices = dir.path().join("prices.txt");
        std::fs::write(&prices, "Prices for 2027").unwrap();
        let plan = dir.path().join("plan.pdf");
        std::fs::write(&plan, b"%PDF-1.4 plan").unwrap();
        let attachments = [&prices, &plan].map(|path| DraftAttachmentIn {
            file_path: path.to_str().unwrap().into(),
            filename: path.file_name().unwrap().to_str().unwrap().into(),
            mime_type: None,
        });
        let draft = SaveDraftArgs {
            draft_id: None,
            account_id: 1,
            from: None,
            to: vec![Address {
                name: None,
                email: "buyer@shop.example".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "offer".into(),
            body_text: "The prices and the plan are attached.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: attachments.to_vec(),
            request_read_receipt: false,
            importance: Default::default(),
        };
        let draft = core
            .save_agent_draft(draft, "Test agent".into())
            .await
            .unwrap();
        sync(&core).await;

        // The user sends it as it is.
        let queued = core
            .queue_send(QueueSendArgs {
                draft_id: draft,
                send_at: None,
                remind_at: None,
            })
            .await
            .unwrap();
        assert!(core.send_now(queued.action_id).await.unwrap());
        core.wait_for_send(queued.action_id).await.unwrap();

        // The message that went out holds the files.
        let (sent, labels) = {
            let gmail = gmail.lock().unwrap();
            let offer = &gmail.drafts["offer"];
            (offer.mime.clone(), offer.labels.clone())
        };
        assert_eq!(Vec::from_iter(labels), ["SENT"]);
        assert!(sent.contains("prices.txt"), "{sent}");
        assert!(sent.contains("plan.pdf"), "{sent}");

        // The user opens it in Sent, and sees its files.
        assert_eq!(subjects(&core, View::Sent).await, ["offer"]);
        let thread = threads(&core, View::Sent).await.remove(0);
        let started = Instant::now();
        let (stored, flag) = loop {
            core.get_thread(thread.id).await.unwrap();
            let (stored, flag) = files(&core, draft).await;
            if !stored.is_empty() {
                break (stored, flag);
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the sent message has no files"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let names = stored.iter().map(|(_, name)| name.as_str());
        assert_eq!(Vec::from_iter(names), ["plan.pdf", "prices.txt"]);
        assert!(flag);
        let opened = core.get_attachment(stored[1].0).await.unwrap();
        assert_eq!(std::fs::read(opened).unwrap(), b"Prices for 2027");

        // The list shows its paperclip, and has:attachment finds it.
        assert!(threads(&core, View::Sent).await[0].has_attachments);
        let found = core
            .search("has:attachment".into(), None, 10)
            .await
            .unwrap();
        let found = found.iter().map(|thread| thread.subject.as_str());
        assert_eq!(Vec::from_iter(found), ["offer"]);
    });
}
