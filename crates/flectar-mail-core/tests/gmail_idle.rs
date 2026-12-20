//! A Gmail account gets new mail within seconds of Gmail's IMAP IDLE push
//! (#677), against a local Gmail server and a local IMAP server, while its
//! check interval is an hour. The push starts the pass the timer starts, and
//! when that pass finds nothing new, one more a few seconds later. The
//! account reaches both servers through its own proxy, because it connects
//! only to Gmail's own IMAP server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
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

fn requests(gmail: &Mutex<Gmail>) -> Vec<String> {
    gmail.lock().unwrap().requests.clone()
}

fn is_history_read(request: &str) -> bool {
    request.starts_with("GET /gmail/v1/users/me/history?")
}

/// How many times the account read Gmail's history.
fn history_reads(gmail: &Mutex<Gmail>) -> usize {
    let requests = requests(gmail);
    requests
        .iter()
        .filter(|request| is_history_read(request))
        .count()
}

/// Wait until the account read Gmail's history `count` times.
async fn read_history(gmail: &Mutex<Gmail>, count: usize) {
    let read = tokio::time::timeout(Duration::from_secs(15), async {
        while history_reads(gmail) < count {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    read.await
        .unwrap_or_else(|_| panic!("history read {count} times: {:?}", requests(gmail)));
}

/// Wait until the drafts are `expected`.
async fn shows(core: &Core, expected: &[&str]) {
    let shown = tokio::time::timeout(Duration::from_secs(15), async {
        while subjects(core, View::Drafts).await != expected {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    shown
        .await
        .unwrap_or_else(|_| panic!("never showed {expected:?}"));
}

#[test]
fn an_idle_push_brings_new_gmail_mail_without_a_check() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let mime = "Subject: holiday\r\nFrom: me@gmail.example\r\n\r\nHello";
        gmail.lock().unwrap().write("holiday", mime);
        let imap = start_imap().await;
        let (commands, push, mut idles) = (imap.commands, imap.push, imap.idles);
        let imap_tunnels = Arc::new(AtomicUsize::new(0));
        let gmail_port = start_gmail(gmail.clone()).await;
        let proxy = start_proxy(gmail_port, imap.port, imap_tunnels.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let settings = json!({
            "connection": {"incomingSecurity": "tls", "smtpSecurity": "tls"},
            "checkInterval": {"minutes": 60},
        });
        let core = start_core(dir.path(), proxy, settings).await;
        sync(&core).await;
        assert_eq!(subjects(&core, View::Drafts).await, ["holiday"]);

        // Once a pass reached Gmail, the account waits in IDLE.
        let waited = tokio::time::timeout(Duration::from_secs(30), idles.recv());
        waited.await.unwrap().unwrap();
        let mime = "Subject: lunch\r\nFrom: me@gmail.example\r\n\r\nAt noon";
        gmail.lock().unwrap().write("lunch", mime);
        tokio::time::sleep(Duration::from_secs(1)).await;
        // Nothing checks Gmail for the next hour.
        assert_eq!(subjects(&core, View::Drafts).await, ["holiday"]);

        let before = requests(&gmail).len();
        push.send("* 1 EXISTS".into()).unwrap();
        shows(&core, &["holiday", "lunch"]).await;
        // The pass the timer starts: it does not read the sender addresses
        // and automatic replies again, as "Sync now" does.
        let since = requests(&gmail).split_off(before);
        assert!(
            since.iter().any(|request| is_history_read(request)),
            "{since:?}"
        );
        assert!(
            !since.iter().any(|request| request.contains("settings")),
            "{since:?}"
        );

        // Gmail's History API can be a moment behind its IMAP server: the
        // pass after the push finds nothing, and one more a few seconds
        // later finds the mail.
        let before = history_reads(&gmail);
        push.send("* 2 EXISTS".into()).unwrap();
        read_history(&gmail, before + 1).await;
        let mime = "Subject: dinner\r\nFrom: me@gmail.example\r\n\r\nAt eight";
        gmail.lock().unwrap().write("dinner", mime);
        shows(&core, &["dinner", "holiday", "lunch"]).await;

        // Only one more: a push with no new mail behind it reads Gmail's
        // history twice, then waits for the next check.
        let before = history_reads(&gmail);
        push.send("* 3 EXISTS".into()).unwrap();
        read_history(&gmail, before + 2).await;
        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(history_reads(&gmail), before + 2, "{:?}", requests(&gmail));

        // A push does not end a wait after Gmail said that the account sent
        // too many requests, also when Gmail named no time and the account
        // chose the wait.
        gmail.lock().unwrap().limited = true;
        let before = requests(&gmail).len();
        push.send("* 4 EXISTS".into()).unwrap();
        let asked = tokio::time::timeout(Duration::from_secs(15), async {
            while requests(&gmail).len() == before {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        asked.await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let before = requests(&gmail);
        push.send("* 5 EXISTS".into()).unwrap();
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(requests(&gmail), before);

        // When the account needs a new sign-in, the connection closes and
        // stays closed. "Sync now" ends the wait that the account chose.
        {
            let mut gmail = gmail.lock().unwrap();
            gmail.limited = false;
            gmail.unauthorized = true;
        }
        let refused = core.sync_accounts(Some(&[1])).await;
        assert!(refused.is_err(), "{:?}", requests(&gmail));
        let closed = tokio::time::timeout(Duration::from_secs(15), async {
            while commands.lock().unwrap().last().map(String::as_str) != Some("LOGOUT") {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        closed
            .await
            .unwrap_or_else(|_| panic!("no LOGOUT: {:?}", commands.lock().unwrap()));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(imap_tunnels.load(Ordering::SeqCst), 1);

        // The connection only waited: it never read or changed mail.
        let commands = commands.lock().unwrap().clone();
        for command in &commands {
            let verb = command.split(' ').next().unwrap();
            assert!(
                [
                    "AUTHENTICATE",
                    "CAPABILITY",
                    "ID",
                    "EXAMINE",
                    "IDLE",
                    "DONE",
                    "LOGOUT"
                ]
                .contains(&verb),
                "{command} in {commands:?}"
            );
        }
        assert!(
            commands
                .iter()
                .any(|command| command == "EXAMINE INBOX" || command == "EXAMINE \"INBOX\""),
            "{commands:?}"
        );
    });
}
