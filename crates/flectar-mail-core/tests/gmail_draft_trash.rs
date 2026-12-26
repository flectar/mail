//! A Gmail draft moved to Trash and brought back, with Undo and by an edit,
//! against a local Gmail server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{
    ActionKind, ActionTarget, MailGrouping, PerformActionArgs, SaveDraftArgs, View, now_ms,
};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "support/gmail.rs"]
mod gmail_support;

/// The id of the conversation `subject` in `view`.
async fn thread(core: &Core, view: View, subject: &str) -> i64 {
    let page = core.list_threads(view, None, None, None, None, (None, 10));
    let threads = page.await.unwrap().threads;
    threads.iter().find(|t| t.subject == subject).unwrap().id
}

/// Move the draft `subject` to Trash from Drafts, and give the actions that
/// Undo takes back.
async fn trash(core: &Core, subject: &str) -> Vec<i64> {
    let args = PerformActionArgs {
        kind: ActionKind::Trash,
        target: ActionTarget::Threads(vec![thread(core, View::Drafts, subject).await]),
        params: None,
    };
    core.perform_action(args).await.unwrap().action_ids
}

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
fn a_trashed_gmail_draft_stays_in_trash_until_undo_or_an_edit() {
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

        let trashed = trash(&core, "invoice").await;
        sync(&core).await;
        let labels = |id: &str| Vec::from_iter(gmail.lock().unwrap().drafts[id].labels.clone());
        assert_eq!(labels("invoice"), ["DRAFT", "TRASH"]);
        assert_shows(&core, &["holiday", "report"], &["invoice"], [1, 1]).await;

        assert!(core.undo_actions(trashed).await.unwrap());
        sync(&core).await;
        assert_eq!(labels("invoice"), ["DRAFT"]);
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        // Another app changes the draft, so a later sync reads it again.
        gmail.lock().unwrap().change("invoice", &["STARRED"], &[]);
        sync(&core).await;
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        // "Continue editing" takes it out of Trash before anything changes.
        trash(&core, "invoice").await;
        sync(&core).await;
        let invoice = thread(&core, View::Trash, "invoice").await;
        let outline = core.get_thread_outline(invoice).await.unwrap();
        core.take_draft_back(outline.messages[0].id).await.unwrap();
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;
        sync(&core).await;
        assert_eq!(labels("invoice"), ["DRAFT", "STARRED"]);
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        // Trashed while it is open and then saved, the draft goes back to
        // Drafts, too. It stays one draft on Gmail.
        trash(&core, "invoice").await;
        sync(&core).await;
        assert_shows(&core, &["holiday", "report"], &["invoice"], [1, 1]).await;
        let invoice = thread(&core, View::Trash, "invoice").await;
        let outline = core.get_thread_outline(invoice).await.unwrap();
        let mut draft = core.get_draft(outline.messages[0].id).await.unwrap();
        draft.body_text = "Updated".into();
        core.save_draft(draft).await.unwrap();
        sync(&core).await;
        let drafts = Vec::from_iter(gmail.lock().unwrap().drafts.keys().cloned());
        assert_eq!(drafts, ["holiday", "invoice"]);
        assert_eq!(labels("invoice"), ["DRAFT"]);
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        // Each time, messages.untrash took the draft out of Trash.
        let calls = gmail.lock().unwrap().calls.clone();
        let expected = [
            "trash invoice",
            "untrash invoice",
            "trash invoice",
            "untrash invoice",
            "trash invoice",
            "update invoice",
            "untrash invoice",
        ];
        assert_eq!(calls, expected);

        empty_trash_waits_for_undo(&core, &gmail).await;
    });
}

/// Undo takes a draft out of Trash, and Gmail fails at first. Emptying Trash
/// waits for its next try, and then deletes only what is still there (#1336).
async fn empty_trash_waits_for_undo(core: &Core, gmail: &Mutex<Gmail>) {
    trash(core, "holiday").await;
    let trashed = trash(core, "invoice").await;
    sync(core).await;
    gmail.lock().unwrap().calls.clear();
    gmail.lock().unwrap().failing = Some("/untrash");
    assert!(core.undo_actions(trashed).await.unwrap());
    core.empty_trash(Some(1)).await.unwrap();
    let deadline = now_ms() + 30_000;
    while gmail.lock().unwrap().drafts.contains_key("holiday") && now_ms() < deadline {
        // The pass that meets the error fails.
        let _ = core.sync_accounts(Some(&[1])).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let calls = gmail.lock().unwrap().calls.clone();
    assert_eq!(calls, ["untrash invoice", "delete holiday"]);
    let drafts = Vec::from_iter(gmail.lock().unwrap().drafts.keys().cloned());
    assert_eq!(drafts, ["invoice"]);
}
