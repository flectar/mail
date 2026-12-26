//! An agent changes the Gmail drafts it wrote, against a local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::error::{CoreError, Result};
use flectar_mail_core::models::{SaveDraftArgs, View};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

#[path = "support/gmail.rs"]
mod gmail_support;

/// Save a draft as an agent does.
async fn save(core: &Core, draft_id: Option<i64>, subject: &str, text: &str) -> Result<i64> {
    let args = SaveDraftArgs {
        draft_id,
        account_id: 1,
        from: None,
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.into(),
        body_text: text.into(),
        body_html: None,
        mode: "new".into(),
        in_reply_to_message_id: None,
        in_reply_to_header: None,
        attachments: Vec::new(),
        request_read_receipt: false,
        importance: Default::default(),
    };
    core.save_agent_draft(args, "Test agent".into()).await
}

/// The text of message `id`, once it is fetched from Gmail.
async fn text(core: &Core, id: i64) -> String {
    for _ in 0..200 {
        let body = core.get_body(id).await.unwrap();
        if body.body_state == "cached" {
            return body.text_body.unwrap_or_default().trim().to_owned();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("message {id} has no text");
}

#[test]
fn an_agent_changes_its_gmail_draft_until_the_user_does() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        let mime = |id: &str| gmail.lock().unwrap().drafts[id].mime.clone();
        sync(&core).await;
        let quote = save(&core, None, "quote", "First").await.unwrap();
        let holiday = save(&core, None, "holiday", "First").await.unwrap();
        let invoice = save(&core, None, "invoice", "First").await.unwrap();
        // Upload the drafts, and get them back with the dates of Gmail.
        sync(&core).await;
        sync(&core).await;
        for (id, draft) in [("quote", quote), ("holiday", holiday), ("invoice", invoice)] {
            assert!(mime(id).contains("First"), "{id}");
            assert!(core.agent_draft_unchanged(draft).await.unwrap(), "{id}");
        }

        // The agent changes the text of its draft.
        let saved = save(&core, Some(quote), "quote", "Second").await;
        assert_eq!(saved.unwrap(), quote);
        sync(&core).await;
        assert!(mime("quote").contains("Second"));
        assert!(core.agent_draft_unchanged(quote).await.unwrap());

        // The user edits one draft in another app and moves one to Trash
        // there. The agent saves both before the next sync. The first save
        // starts a sync to upload it, and the second comes while that sync
        // reads what changed on Gmail (#1024).
        let edited = "Subject: beach\r\nFrom: me@gmail.example\r\n\r\nMine";
        gmail.lock().unwrap().write("holiday", edited);
        gmail.lock().unwrap().change("invoice", &["TRASH"], &[]);
        let trashed = mime("invoice");
        let calls = gmail.lock().unwrap().calls.len();
        let (started, reading) = oneshot::channel();
        let (resume, paused) = oneshot::channel();
        gmail.lock().unwrap().hold_history = Some((started, paused));
        let saved = save(&core, Some(holiday), "holiday", "Second").await;
        assert_eq!(saved.unwrap(), holiday);
        timeout(Duration::from_secs(10), reading)
            .await
            .unwrap()
            .unwrap();
        let saved = save(&core, Some(invoice), "invoice", "Second").await;
        assert_eq!(saved.unwrap(), invoice);
        resume.send(()).unwrap();
        sync(&core).await;
        assert!(gmail.lock().unwrap().calls[calls..].is_empty());
        assert_eq!(mime("holiday"), edited);
        assert_eq!(mime("invoice"), trashed);
        let labels = gmail.lock().unwrap().drafts["invoice"].labels.clone();
        assert_eq!(Vec::from_iter(labels), ["DRAFT", "TRASH"]);
        assert_eq!(subjects(&core, View::Drafts).await, ["beach", "quote"]);
        assert_eq!(subjects(&core, View::Trash).await, ["invoice"]);

        // From now on, the agent cannot change them, and the draft in Trash
        // has the text it has on Gmail here too.
        for (subject, draft) in [("holiday", holiday), ("invoice", invoice)] {
            assert!(!core.agent_draft_unchanged(draft).await.unwrap());
            let refused = save(&core, Some(draft), subject, "Third").await;
            assert!(
                matches!(refused, Err(CoreError::NotFound(_))),
                "{refused:?}"
            );
        }
        assert_eq!(text(&core, invoice).await, "First");

        // The user discards a draft in another app just as the change of the
        // agent goes out. It stays discarded.
        gmail.lock().unwrap().discarding = Some("quote".into());
        let calls = gmail.lock().unwrap().calls.len();
        let saved = save(&core, Some(quote), "quote", "Third").await;
        assert_eq!(saved.unwrap(), quote);
        sync(&core).await;
        assert!(gmail.lock().unwrap().calls[calls..].is_empty());
        assert!(!gmail.lock().unwrap().drafts.contains_key("quote"));
        assert_eq!(subjects(&core, View::Drafts).await, ["beach"]);
        let refused = save(&core, Some(quote), "quote", "Fourth").await;
        assert!(
            matches!(refused, Err(CoreError::NotFound(_))),
            "{refused:?}"
        );
    });
}
