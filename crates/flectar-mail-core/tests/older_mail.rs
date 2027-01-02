//! Older mail still comes after the user changes the mail history of an
//! account, or the folders that sync, while a sync runs or just before the app
//! quits. Each test runs the whole core against a local server.

#[path = "support/older_mail.rs"]
mod support;

use flectar_mail_core::models::{MailHistory, MailProtocol};
use support::*;

fn sorted(subjects: &[&str]) -> Vec<String> {
    let mut subjects: Vec<_> = subjects.iter().map(|s| s.to_string()).collect();
    subjects.sort();
    subjects
}

/// The user selects all mail while the first sync downloads, or while a later
/// check gets new mail. The older mail comes in the same run.
#[tokio::test(flavor = "multi_thread")]
async fn a_longer_jmap_history_during_a_sync_gets_the_older_mail() {
    for first_sync in [true, false] {
        let server = jmap_server(&["Inbox"]).await;
        for (subject, days_old) in [("new-1", 1), ("new-2", 2), ("old-1", 400), ("old-2", 900)] {
            server.receive("Inbox", subject, days_old);
        }
        let profile = tempfile::tempdir().unwrap();
        app(profile.path(), async move |core| {
            let headers =
                |line: &str| line.contains(" Email/get ") && line.contains("\"receivedAt\"");
            let (account_id, held) = if first_sync {
                let held = server.hold(headers);
                let account_id = add_account(core, MailProtocol::Jmap, server.port).await;
                (account_id, held)
            } else {
                let account_id = add_account(core, MailProtocol::Jmap, server.port).await;
                complete(core, account_id, &["Inbox"], &sorted(&["new-1", "new-2"])).await;
                server.receive("Inbox", "new-3", 0);
                (account_id, server.hold(headers))
            };
            let change = async {
                held.reached().await;
                core.set_account_mail_history(account_id, MailHistory::All)
                    .await
                    .unwrap();
                held.release();
            };
            let accounts = [account_id];
            let (checked, ()) = tokio::join!(core.sync_accounts(Some(&accounts)), change);
            checked.unwrap();
            complete(core, account_id, &["Inbox"], &server.subjects()).await;
            if first_sync {
                // The full sync continues, and gets no message again.
                assert_eq!(server.jmap_fetched("receivedAt"), server.subjects());
            }
        })
        .await;
    }
}

/// The app quits in the middle of the catch-up of a folder that syncs again.
#[tokio::test(flavor = "multi_thread")]
async fn a_jmap_folder_synced_again_is_completed_after_a_restart() {
    let server = jmap_server(&["Inbox", "Lists"]).await;
    server.receive("Inbox", "hello", 1);
    server.receive("Lists", "list-0", 9);
    let profile = tempfile::tempdir().unwrap();
    let oldest = |line: &str| line.contains(" Email/get ") && line.contains("\"list-1\"");

    let app_server = server.clone();
    let account_id = app(profile.path(), async move |core| {
        let server = app_server;
        let account_id = add_account(core, MailProtocol::Jmap, server.port).await;
        complete(core, account_id, &["Inbox", "Lists"], &server.subjects()).await;
        let lists = folder_id(core, "Lists").await;
        core.set_folder_synced(lists, false).await.unwrap();
        for (subject, days_old) in [("list-1", 8), ("list-2", 7), ("list-3", 6), ("list-4", 5)] {
            server.receive("Lists", subject, days_old);
        }
        server.receive("Inbox", "lunch", 0);
        core.sync_accounts(Some(&[account_id])).await.unwrap();
        let here = sorted(&["hello", "list-0", "lunch"]);
        complete(core, account_id, &["Inbox"], &here).await;

        // The newest two messages of the folder come, and then the app quits.
        let held = server.hold(oldest);
        core.set_folder_synced(lists, true).await.unwrap();
        held.reached().await;
        let here = sorted(&["hello", "list-0", "list-3", "list-4", "lunch"]);
        assert_eq!(stored(core).await, here);
        account_id
    })
    .await;

    // The app gets the oldest two messages again, because it did not store
    // them. It gets no other message again.
    server.forget_log();
    let held = server.hold(oldest);
    app(profile.path(), async move |core| {
        let folders = ["Inbox", "Lists"];
        held.reached().await;
        held.release();
        complete(core, account_id, &folders, &server.subjects()).await;
        assert_eq!(server.jmap_fetched("receivedAt"), ["list-1", "list-2"]);
    })
    .await;
}

/// The user leaves a folder out while a check runs that began before. The
/// check stores no new mail of the folder, neither what the server lists after
/// the change nor what it is sending already.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_jmap_check_brings_nothing_of_a_folder_left_out_meanwhile() {
    for sending in [false, true] {
        let server = jmap_server(&["Inbox", "Lists"]).await;
        server.receive("Inbox", "hello", 1);
        server.receive("Lists", "list-0", 9);
        let profile = tempfile::tempdir().unwrap();
        app(profile.path(), async move |core| {
            let account_id = add_account(core, MailProtocol::Jmap, server.port).await;
            complete(core, account_id, &["Inbox", "Lists"], &server.subjects()).await;
            let lists = folder_id(core, "Lists").await;
            let held = server.hold(move |line| {
                if sending {
                    line.contains(" Email/get ") && line.contains("\"receivedAt\"")
                } else {
                    line.contains(" Email/changes ")
                }
            });
            server.receive("Lists", "list-1", 8);
            server.receive("Inbox", "lunch", 0);
            let change = async {
                held.reached().await;
                core.set_folder_synced(lists, false).await.unwrap();
                server.receive("Lists", "list-2", 7);
                held.release();
            };
            let accounts = [account_id];
            let (checked, ()) = tokio::join!(core.sync_accounts(Some(&accounts)), change);
            checked.unwrap();
            // The check that the change of the setting asked for is over too.
            core.sync_accounts(Some(&accounts)).await.unwrap();
            assert_eq!(stored(core).await, ["hello", "list-0", "lunch"]);

            // The mail comes once the user opens the folder.
            core.check_folder(lists).await.unwrap();
            complete(core, account_id, &["Inbox"], &server.subjects()).await;
        })
        .await;
    }
}

/// A shorter history keeps the mail that is here, and the next check gets only
/// the new message.
#[tokio::test(flavor = "multi_thread")]
async fn a_shorter_jmap_history_keeps_the_mail_and_a_check_gets_only_new_mail() {
    let server = jmap_server(&["Inbox"]).await;
    for (subject, days_old) in [("new-1", 1), ("middle", 90), ("old-1", 400)] {
        server.receive("Inbox", subject, days_old);
    }
    let profile = tempfile::tempdir().unwrap();
    app(profile.path(), async move |core| {
        let account_id = add_account(core, MailProtocol::Jmap, server.port).await;
        for history in [MailHistory::All, MailHistory::OneMonth] {
            core.set_account_mail_history(account_id, history)
                .await
                .unwrap();
            complete(core, account_id, &["Inbox"], &server.subjects()).await;
            texts_stored(core).await;
        }
        // The pass that the change of the setting asked for is over too.
        core.sync_accounts(Some(&[account_id])).await.unwrap();
        server.forget_log();
        server.receive("Inbox", "new-2", 0);
        core.sync_accounts(Some(&[account_id])).await.unwrap();
        complete(core, account_id, &["Inbox"], &server.subjects()).await;
        texts_stored(core).await;
        assert_eq!(server.jmap_fetched("receivedAt"), ["new-2"]);
        assert_eq!(server.jmap_fetched("bodyValues"), ["new-2"]);
    })
    .await;
}

/// More new messages than one request reads (200), for an account that checks
/// only when the user asks. They come after one check: at the start of the
/// app, or when the folder syncs again.
#[tokio::test(flavor = "multi_thread")]
async fn all_the_new_mail_of_an_imap_folder_comes_after_one_check() {
    for left_out in [false, true] {
        let server = imap_server(&["INBOX", "Lists"]).await;
        server.receive("INBOX", "hello", 1);
        server.receive("Lists", "list-000", 1);
        let profile = tempfile::tempdir().unwrap();
        let app_server = server.clone();
        let account_id = app(profile.path(), async move |core| {
            let server = app_server;
            let account_id = add_account(core, MailProtocol::Imap, server.port).await;
            complete(core, account_id, &["INBOX", "Lists"], &server.subjects()).await;
            if left_out {
                let lists = folder_id(core, "Lists").await;
                core.set_folder_synced(lists, false).await.unwrap();
            }
            account_id
        })
        .await;

        for number in 1..=450 {
            server.receive("Lists", &format!("list-{number:03}"), 0);
        }
        server.forget_log();
        app(profile.path(), async move |core| {
            if left_out {
                complete(
                    core,
                    account_id,
                    &["INBOX"],
                    &sorted(&["hello", "list-000"]),
                )
                .await;
                let lists = folder_id(core, "Lists").await;
                core.set_folder_synced(lists, true).await.unwrap();
                until("all the mail of the folder", async || {
                    stored(core).await == server.subjects()
                })
                .await;
            }
            complete(core, account_id, &["INBOX", "Lists"], &server.subjects()).await;
            let each_once: Vec<_> = (2..=451).collect();
            assert_eq!(server.imap_fetched("Lists", true), each_once);
        })
        .await;
    }
}

/// The user leaves a folder out before the app ever read it, and opens it
/// later. The mail it had before comes too, as far as the account's history
/// goes, and then nothing more until the user opens it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_left_out_from_the_start_shows_its_older_mail_once_opened() {
    for protocol in [MailProtocol::Imap, MailProtocol::Jmap] {
        let imap = protocol == MailProtocol::Imap;
        let (inbox, server) = if imap {
            ("INBOX", imap_server(&["INBOX", "Lists"]).await)
        } else {
            ("Inbox", jmap_server(&["Inbox", "Lists"]).await)
        };
        server.receive(inbox, "hello", 1);
        for (subject, days_old) in [("list-0", 400), ("list-1", 90), ("list-2", 30)] {
            server.receive("Lists", subject, days_old);
        }
        let profile = tempfile::tempdir().unwrap();
        let app_server = server.clone();
        let account_id = app(profile.path(), async move |core| {
            // The first connection only tries the sign-in.
            let held = app_server.hold(move |line| {
                if imap {
                    !line.starts_with("1 ") && line.contains(" SELECT \"INBOX\"")
                } else {
                    line.contains(" Email/get ") && line.contains("\"receivedAt\"")
                }
            });
            let account_id = add_account(core, protocol, app_server.port).await;
            held.reached().await;
            let lists = folder_id(core, "Lists").await;
            core.set_folder_synced(lists, false).await.unwrap();
            account_id
        })
        .await;

        app(profile.path(), async move |core| {
            complete(core, account_id, &[inbox], &sorted(&["hello"])).await;
            let lists = folder_id(core, "Lists").await;
            core.check_folder(lists).await.unwrap();
            let older = sorted(&["hello", "list-1", "list-2"]);
            complete(core, account_id, &[inbox, "Lists"], &older).await;

            server.receive("Lists", "list-3", 0);
            for _ in 0..2 {
                core.sync_accounts(Some(&[account_id])).await.unwrap();
            }
            assert_eq!(stored(core).await, older);
            core.check_folder(lists).await.unwrap();
            let newer = sorted(&["hello", "list-1", "list-2", "list-3"]);
            complete(core, account_id, &[inbox], &newer).await;
        })
        .await;
    }
}

/// The user opens a folder left out while the Inbox gets much new mail from a
/// slow server, which takes more than one cycle. The folder is checked once,
/// after the Inbox, also if the server doesn't open it.
#[tokio::test(flavor = "multi_thread")]
async fn an_opened_imap_folder_is_checked_after_much_new_mail_in_the_inbox() {
    for name in ["Lists", "Refused"] {
        let server = imap_server(&["INBOX", name]).await;
        server.receive("INBOX", "hello", 1);
        let profile = tempfile::tempdir().unwrap();
        app(profile.path(), async move |core| {
            let account_id = add_account(core, MailProtocol::Imap, server.port).await;
            complete(core, account_id, &["INBOX"], &sorted(&["hello"])).await;
            let folder = folder_id(core, name).await;
            core.set_folder_synced(folder, false).await.unwrap();
            for _ in 0..2 {
                core.sync_accounts(Some(&[account_id])).await.unwrap();
            }

            for number in 1..=650 {
                server.receive("INBOX", &format!("new-{number:03}"), 0);
            }
            let mut expected = server.subjects();
            server.receive(name, "list-1", 0);
            if name == "Lists" {
                expected = server.subjects();
            }
            server.forget_log();
            let slow = [(); 2].map(|()| {
                server.hold(|line| line.contains(" INBOX UID FETCH ") && line.contains("SUBJECT"))
            });
            core.check_folder(folder).await.unwrap();
            // A cycle reads the Inbox for two seconds at most.
            for held in slow {
                held.reached().await;
                tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
                held.release();
            }
            let opens = format!(" SELECT \"{name}\"");
            let opened = || {
                let log = server.log();
                log.iter().filter(|line| line.contains(&opens)).count()
            };
            until("the check of the folder", async || opened() > 0).await;
            complete(core, account_id, &["INBOX"], &expected).await;
            for _ in 0..2 {
                core.sync_accounts(Some(&[account_id])).await.unwrap();
            }
            assert_eq!(opened(), 1);
        })
        .await;
    }
}

/// The user selects all mail while the app downloads the last part of the
/// shorter history, and quits before the download sees the new setting.
#[tokio::test(flavor = "multi_thread")]
async fn a_longer_imap_history_is_not_lost_when_the_app_quits() {
    let server = imap_server(&["INBOX"]).await;
    for number in 1..=20 {
        server.receive("INBOX", &format!("old-{number:02}"), 400);
    }
    for number in 1..=5 {
        server.receive("INBOX", &format!("new-{number:02}"), 1);
    }
    let profile = tempfile::tempdir().unwrap();
    let app_server = server.clone();
    let account_id = app(profile.path(), async move |core| {
        let server = app_server;
        let held = server.hold(|line| line.contains(" INBOX UID SEARCH SINCE "));
        let account_id = add_account(core, MailProtocol::Imap, server.port).await;
        let line = held.reached().await;
        core.set_account_mail_history(account_id, MailHistory::All)
            .await
            .unwrap();
        // The download ends with a sign-out, before it reads the setting.
        let connection = line.split(' ').next().unwrap().to_owned();
        let signs_out = server.hold(move |line| {
            line.split(' ').next() == Some(&connection) && line.ends_with(" LOGOUT")
        });
        held.release();
        signs_out.reached().await;
        let mut new = server.subjects();
        new.retain(|subject| subject.starts_with("new-"));
        assert_eq!(stored(core).await, new);
        account_id
    })
    .await;

    app(profile.path(), async move |core| {
        complete(core, account_id, &["INBOX"], &server.subjects()).await;
        // The headers of each message came one time, in the two runs together.
        let each_once: Vec<_> = (1..=25).collect();
        assert_eq!(server.imap_fetched("INBOX", true), each_once);
    })
    .await;
}

/// As [`a_shorter_jmap_history_keeps_the_mail_and_a_check_gets_only_new_mail`].
#[tokio::test(flavor = "multi_thread")]
async fn a_shorter_imap_history_keeps_the_mail_and_a_check_gets_only_new_mail() {
    let server = imap_server(&["INBOX"]).await;
    for (subject, days_old) in [("old-1", 400), ("middle", 90), ("new-1", 1)] {
        server.receive("INBOX", subject, days_old);
    }
    let profile = tempfile::tempdir().unwrap();
    app(profile.path(), async move |core| {
        let account_id = add_account(core, MailProtocol::Imap, server.port).await;
        for history in [MailHistory::All, MailHistory::OneMonth] {
            core.set_account_mail_history(account_id, history)
                .await
                .unwrap();
            complete(core, account_id, &["INBOX"], &server.subjects()).await;
            texts_stored(core).await;
        }
        server.forget_log();
        server.receive("INBOX", "new-2", 0);
        core.sync_accounts(Some(&[account_id])).await.unwrap();
        complete(core, account_id, &["INBOX"], &server.subjects()).await;
        texts_stored(core).await;
        assert_eq!(server.imap_fetched("INBOX", true), [4]);
        let mut fetched = server.imap_fetched("INBOX", false);
        fetched.dedup();
        assert_eq!(fetched, [4], "{:#?}", server.log());
    })
    .await;
}

/// The user selects all mail while a session runs. The session after it gets
/// the older mail. A shorter history then keeps that mail. A worker that reads
/// its inputs in a random order can pass one round by luck.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_pop3_session_uses_the_new_history() {
    let server = pop3_server().await;
    server.receive("Inbox", "new-0", 1);
    let profile = tempfile::tempdir().unwrap();
    app(profile.path(), async move |core| {
        let account_id = add_account(core, MailProtocol::Pop3, server.port).await;
        complete(core, account_id, &["Inbox"], &server.subjects()).await;
        for round in 1..=6 {
            let here = server.subjects();
            server.receive("Inbox", &format!("old-{round}"), 400);
            let old = server.mail().len();
            core.sync_accounts(Some(&[account_id])).await.unwrap();
            complete(core, account_id, &["Inbox"], &here).await;

            server.receive("Inbox", &format!("new-{round}"), 0);
            let retrieved = format!(" RETR {}", old + 1);
            let held = server.hold(move |line| line.ends_with(&retrieved));
            let change = async {
                let line = held.reached().await;
                core.set_account_mail_history(account_id, MailHistory::All)
                    .await
                    .unwrap();
                held.release();
                line.split(' ').next().unwrap().parse::<usize>().unwrap()
            };
            let accounts = [account_id];
            let (checked, session) = tokio::join!(core.sync_accounts(Some(&accounts)), change);
            checked.unwrap();
            complete(core, account_id, &["Inbox"], &server.subjects()).await;
            let next = format!("{} RETR {old}", session + 1);
            assert!(server.log().contains(&next), "{round}: {:#?}", server.log());

            core.set_account_mail_history(account_id, MailHistory::SixMonths)
                .await
                .unwrap();
            core.sync_accounts(Some(&[account_id])).await.unwrap();
            complete(core, account_id, &["Inbox"], &server.subjects()).await;
        }
        // No session got a message a second time.
        let log = server.log();
        let retrieved = log.iter().filter(|line| line.contains(" RETR ")).count();
        assert_eq!(retrieved, server.mail().len(), "{log:#?}");
    })
    .await;
}
