//! A Gmail account reads everything that changed since its last check at
//! once, however many pages of history that takes, against a local Gmail
//! server.
//! This file keeps to one test, as `support/gmail.rs` explains.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::models::View;
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::sync::{Arc, Mutex};

#[path = "support/gmail.rs"]
mod gmail_support;

#[test]
fn a_gmail_check_reads_every_page_of_what_changed() {
    trust_server();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        sync(&core).await;
        assert!(subjects(&core, View::Drafts).await.is_empty());

        // Four drafts written in another app, which saved the first one many
        // times. Gmail's history tells of two changes on a page, so that the
        // others come after more pages than a pass reads, and its last page
        // is empty.
        let written = ["bills", "garden", "letter", "recipe"];
        {
            let mut gmail = gmail.lock().unwrap();
            gmail.history_page = Some(2);
            for id in std::iter::repeat_n(written[0], 40).chain(written) {
                let mime = format!("Subject: {id}\r\nFrom: me@gmail.example\r\n\r\nHello");
                gmail.write(id, &mime);
            }
        }
        // The check is answered with the first pass. The rest follows at
        // once, where the account's next check is minutes away.
        sync(&core).await;
        for _ in 0..200 {
            if subjects(&core, View::Drafts).await.len() == written.len() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(subjects(&core, View::Drafts).await, written);
    });
}
