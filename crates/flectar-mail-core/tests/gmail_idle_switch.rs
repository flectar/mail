//! The "Instant updates" switch of a Gmail account (#677), as the user uses
//! it in Settings, against a local Gmail server and a local IMAP server.
//! Off, the account opens no IMAP connection and gets new mail at its check
//! interval. On, it waits in IDLE at once, with no restart, and a push brings
//! new mail in seconds. Off again, the connection closes.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{CheckInterval, View};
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

/// Wait up to `within` until the drafts are `expected`.
async fn shows(core: &Core, expected: &[&str], within: Duration) {
    let shown = tokio::time::timeout(within, async {
        while subjects(core, View::Drafts).await != expected {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    shown
        .await
        .unwrap_or_else(|_| panic!("never showed {expected:?} in {within:?}"));
}

fn write(gmail: &Mutex<Gmail>, subject: &str) {
    let mime = format!("Subject: {subject}\r\nFrom: me@gmail.example\r\n\r\nHello");
    gmail.lock().unwrap().write(subject, &mime);
}

#[test]
fn the_instant_updates_switch_of_a_gmail_account() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        write(&gmail, "holiday");
        let mut imap = start_imap().await;
        let imap_tunnels = Arc::new(AtomicUsize::new(0));
        let gmail_port = start_gmail(gmail.clone()).await;
        let proxy = start_proxy(gmail_port, imap.port, imap_tunnels.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        // "Instant updates" is off, and the account checks every minute.
        let settings = json!({
            "connection": {"incomingSecurity": "tls", "smtpSecurity": "tls"},
            "checkInterval": {"minutes": 1},
            "push": false,
        });
        let core = start_core(dir.path(), proxy, settings).await;
        sync(&core).await;
        assert_eq!(subjects(&core, View::Drafts).await, ["holiday"]);

        // New mail comes with the check at the interval (60 s, ±5 %, so
        // 57–63 s), with no Refresh. No IMAP connection opens meanwhile.
        write(&gmail, "lunch");
        shows(&core, &["holiday", "lunch"], Duration::from_secs(80)).await;
        assert_eq!(imap_tunnels.load(Ordering::SeqCst), 0);
        assert!(imap.commands().is_empty(), "{:?}", imap.commands());

        // The user sets the check to every hour and turns "Instant updates"
        // on. The account waits in IDLE at once, with no restart.
        core.set_account_check_interval(1, CheckInterval::Minutes(60))
            .await
            .unwrap();
        core.set_account_push(1, true).await.unwrap();
        let waited = tokio::time::timeout(Duration::from_secs(30), imap.idles.recv());
        waited
            .await
            .expect("no IDLE after the switch went on")
            .unwrap();
        assert_eq!(imap_tunnels.load(Ordering::SeqCst), 1);
        // The settings changes queued passes. This sync goes into the queue
        // after them, and it ends only after a pass that starts after them.
        // Thus no pass that the settings started reads "dinner".
        sync(&core).await;
        write(&gmail, "dinner");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(subjects(&core, View::Drafts).await, ["holiday", "lunch"]);
        // A push from Gmail brings the mail in seconds.
        imap.push.send("* 1 EXISTS".into()).unwrap();
        shows(
            &core,
            &["dinner", "holiday", "lunch"],
            Duration::from_secs(15),
        )
        .await;

        // The user turns "Instant updates" off: the connection closes, and
        // no other opens.
        core.set_account_push(1, false).await.unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(15), async {
            while imap.count("LOGOUT") == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        closed
            .await
            .unwrap_or_else(|_| panic!("no LOGOUT: {:?}", imap.commands()));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(imap_tunnels.load(Ordering::SeqCst), 1);
        assert_eq!(imap.count("AUTHENTICATE"), 1, "{:?}", imap.commands());

        // With the switch off, Refresh still brings new mail.
        write(&gmail, "supper");
        sync(&core).await;
        assert_eq!(
            subjects(&core, View::Drafts).await,
            ["dinner", "holiday", "lunch", "supper"]
        );
        assert_eq!(imap_tunnels.load(Ordering::SeqCst), 1);
    });
}
