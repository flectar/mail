//! Gmail's IMAP server refuses the sign-in of a Gmail account (#677), as it
//! does when IMAP is off for the account: the account shows no error, its
//! state does not change, it does not sign in again soon, and its sync
//! through the Gmail API continues. Against a local Gmail server and a local
//! IMAP server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::events::CoreEvent;
use flectar_mail_core::models::View;
use gmail_imap::{start_core, start_imap, start_proxy};
use gmail_support::{Gmail, start_gmail, subjects, sync, trust_server};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[allow(dead_code)]
#[path = "support/gmail.rs"]
mod gmail_support;

#[allow(dead_code)]
#[path = "support/gmail_imap.rs"]
mod gmail_imap;

/// What the account shows of its sync: its state, its error, and when it
/// asks again.
async fn state(core: &Core) -> (String, Option<String>, Option<i64>) {
    let accounts = core.list_accounts().await.unwrap();
    let account = accounts
        .into_iter()
        .find(|account| account.id == 1)
        .unwrap();
    (
        account.sync_state,
        account.sync_error,
        account.sync_retry_at,
    )
}

fn write(gmail: &Mutex<Gmail>, subject: &str) {
    let mime = format!("Subject: {subject}\r\nFrom: me@gmail.example\r\n\r\nHello");
    gmail.lock().unwrap().write(subject, &mime);
}

#[test]
fn a_refused_imap_sign_in_leaves_the_gmail_sync_as_it_was() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        write(&gmail, "holiday");
        let imap = start_imap().await;
        imap.refuse.store(true, Ordering::SeqCst);
        let imap_tunnels = Arc::new(AtomicUsize::new(0));
        let gmail_port = start_gmail(gmail.clone()).await;
        let proxy = start_proxy(gmail_port, imap.port, imap_tunnels.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        // "Instant updates" is on, as it is by default.
        let settings = json!({
            "connection": {"incomingSecurity": "tls", "smtpSecurity": "tls"},
            "checkInterval": {"minutes": 60},
        });
        let core = start_core(dir.path(), proxy, settings).await;
        let mut events = core.bus.subscribe();
        sync(&core).await;
        assert_eq!(subjects(&core, View::Drafts).await, ["holiday"]);
        let before = state(&core).await;
        assert_eq!(before.1, None, "{before:?}");

        // Once a pass reached Gmail, the account signs in to Gmail's IMAP
        // server, which refuses it.
        let tried = tokio::time::timeout(Duration::from_secs(30), async {
            while imap.count("AUTHENTICATE") == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        tried
            .await
            .unwrap_or_else(|_| panic!("no sign-in: {:?}", imap.commands()));
        tokio::time::sleep(Duration::from_secs(5)).await;

        // It does not sign in again soon, and it opens no mailbox.
        assert_eq!(imap_tunnels.load(Ordering::SeqCst), 1);
        assert_eq!(imap.count("AUTHENTICATE"), 1, "{:?}", imap.commands());
        assert_eq!(imap.count("EXAMINE"), 0, "{:?}", imap.commands());
        // The account shows no error and needs no new sign-in.
        assert_eq!(state(&core).await, before);
        while let Ok(event) = events.try_recv() {
            match event {
                CoreEvent::AccountState {
                    sync_state,
                    sync_error,
                    ..
                } => {
                    assert_eq!(sync_error, None, "{sync_state}");
                    assert_ne!(sync_state, "needs_reauth");
                }
                CoreEvent::NetworkState { online } => assert!(online),
                _ => {}
            }
        }

        // Refresh brings new mail through the Gmail API as before.
        write(&gmail, "lunch");
        sync(&core).await;
        assert_eq!(subjects(&core, View::Drafts).await, ["holiday", "lunch"]);
        assert_eq!(state(&core).await, before);
        assert_eq!(imap_tunnels.load(Ordering::SeqCst), 1);
    });
}
