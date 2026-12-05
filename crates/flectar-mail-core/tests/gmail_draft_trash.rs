//! A Gmail draft moved to Trash, synced, and brought back with Undo, against
//! a local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{
    ActionKind, ActionTarget, MailGrouping, PerformActionArgs, SaveDraftArgs, View,
};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};

#[path = "support/gmail.rs"]
mod gmail_support;

/// Check what Drafts and Trash show, and the Drafts badges of both accounts.
async fn assert_shows(core: &Core, drafts: &[&str], trash: &[&str], badges: [i64; 2]) {
    assert_eq!(subjects(core, View::Drafts).await, drafts);
    assert_eq!(subjects(core, View::Trash).await, trash);
    for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
        let counts = core.mailbox_badge_counts(grouping).await.unwrap();
        let shown = [1, 2].map(|id| {
            let account = counts.iter().find(|count| count.account_id == id);
            account.map_or(0, |count| count.drafts)
        });
        assert_eq!(shown, badges, "{grouping:?}");
    }
}

#[test]
fn a_trashed_gmail_draft_stays_in_trash_until_undo() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        for id in ["holiday", "invoice"] {
            let mime = format!("Subject: {id}\r\nFrom: me@gmail.example\r\n\r\nHello");
            gmail.lock().unwrap().write(id, &mime);
        }
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        core.save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: 2,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "report".into(),
            body_text: "Numbers".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
        sync(&core).await;
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        let drafts = core.list_threads(View::Drafts, None, None, None, None, (None, 10));
        let drafts = drafts.await.unwrap().threads;
        let invoice = drafts.iter().find(|t| t.subject == "invoice").unwrap().id;
        let trashed = core
            .perform_action(PerformActionArgs {
                kind: ActionKind::Trash,
                target: ActionTarget::Threads(vec![invoice]),
                params: None,
            })
            .await
            .unwrap();
        sync(&core).await;
        let labels = |id: &str| Vec::from_iter(gmail.lock().unwrap().drafts[id].labels.clone());
        assert_eq!(labels("invoice"), ["DRAFT", "TRASH"]);
        assert_shows(&core, &["holiday", "report"], &["invoice"], [1, 1]).await;

        assert!(core.undo_actions(trashed.action_ids).await.unwrap());
        sync(&core).await;
        assert_eq!(labels("invoice"), ["DRAFT"]);
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        // Another app changes the draft, so a later sync reads it again.
        gmail.lock().unwrap().change("invoice", &["STARRED"], &[]);
        sync(&core).await;
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;
    });
}
