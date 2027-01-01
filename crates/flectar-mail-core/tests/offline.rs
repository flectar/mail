//! Real-offline behavior: with the account's servers unreachable, the app
//! must (1) report the account offline, (2) apply actions locally and keep
//! them queued as pending (never failed), (3) accept a send into the durable
//! queue, and (4) preserve all pending actions across a restart.
//!
//! No live server needed - an immediately-refused localhost port stands in
//! for "no network". The replay-on-reconnect half is covered by the gated
//! send_e2e/dovecot_e2e tests.
#[path = "support/closed_port.rs"]
mod closed_port;
#[path = "support/core.rs"]
mod test_core;

use closed_port::closed_loopback_port;
use flectar_mail_core::Core;
use flectar_mail_core::accounts::credentials::{self, DevelopmentFileCredentialStore, Slot};
use flectar_mail_core::config::Paths;
use flectar_mail_core::db::{Db, repo};
use flectar_mail_core::models::*;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

async fn wait_for<T, F, Fut>(what: &str, timeout: Duration, mut f: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let start = Instant::now();
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(
            start.elapsed() < timeout,
            "timed out after {timeout:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Seed an account (pointing at unreachable servers), its folders, and one
/// unread inbox message directly in the database - the normal add-account
/// flow probes IMAP first, which can't succeed offline.
async fn seed(db: &Db, port: u16) -> (i64, i64) {
    db.write(move |conn| {
        let account_id = repo::accounts::insert(
            conn,
            &repo::accounts::NewAccount {
                email: "offline@example.com",
                display_name: Some("Offline User"),
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: flectar_mail_core::models::MailProtocol::Imap,
                username: "offline",
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "127.0.0.1",
                incoming_port: port,
                smtp_host: "127.0.0.1",
                smtp_port: port,
            },
            &AccountSettings::new(MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            )),
        )?;
        let inbox = repo::folders::upsert(conn, account_id, "INBOX", None, Some(roles::INBOX))?;
        repo::folders::upsert(conn, account_id, "Archive", None, Some(roles::ARCHIVE))?;
        repo::folders::upsert(conn, account_id, "Sent", None, Some(roles::SENT))?;
        repo::folders::upsert(conn, account_id, "Drafts", None, Some(roles::DRAFTS))?;
        repo::folders::upsert(conn, account_id, "Trash", None, Some(roles::TRASH))?;

        let thread_id = repo::threads::create(conn, account_id, None, "quarterly report")?;
        let msg = repo::messages::NewMessage {
            account_id,
            folder_id: inbox,
            uid: Some(7),
            message_id: Some("m1@example.com".into()),
            gm_msgid: None,
            gm_thrid: None,
            subject: "Quarterly report".into(),
            from: Some(Address {
                name: Some("Alice Chen".into()),
                email: "alice@example.com".into(),
            }),
            to: vec![Address {
                name: None,
                email: "offline@example.com".into(),
            }],
            cc: vec![],
            bcc: vec![],
            reply_to: vec![],
            date: now_ms(),
            internal_date: None,
            is_read: false,
            is_starred: false,
            is_draft: false,
            is_outgoing: false,
            is_automated: false,
            has_attachments: false,
            size: None,
            snippet: "please review".into(),
            references: vec![],
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            list_id: None,
            list_post: None,
            sender_addr: None,
            sender_verification: Default::default(),
            receipt_to: Vec::new(),
            receipt_confirm: false,
            receipt_handled: false,
            importance: Default::default(),
        };
        repo::messages::insert(conn, &msg, thread_id)?;
        repo::threads::recompute(conn, thread_id)?;
        Ok((account_id, thread_id))
    })
    .await
    .expect("seed")
}

/// (kind, state, attempts) for every queued action, oldest first.
async fn actions(db: &Db) -> Vec<(String, String, i64)> {
    db.read(|conn| {
        let mut stmt =
            conn.prepare("SELECT kind, state, attempts FROM pending_actions ORDER BY id")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .await
    .expect("query actions")
}

/// The queued actions once all of them wait. The send has a worker of its own,
/// which tries the server again after a second, two, four and so on, and right
/// after a restart when that time has passed. For the moment of a try the send
/// is in flight, and nothing else ever is. No try may cost it an attempt.
async fn waiting_actions(db: &Db) -> Vec<String> {
    wait_for("every action to wait", Duration::from_secs(15), || async {
        let rows = actions(db).await;
        for (kind, state, attempts) in &rows {
            let trying = kind == "send" && state == "inflight";
            assert!(
                state == "pending" || trying,
                "{kind} must stay pending while offline, not {state}"
            );
            assert_eq!(*attempts, 0, "{kind} must not burn attempts while offline");
        }
        rows.iter()
            .all(|(_, state, _)| state == "pending")
            .then(|| rows.into_iter().map(|(kind, _, _)| kind).collect())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_actions_queue_locally_and_survive_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let (port, _port_in_use) = closed_loopback_port();

    let db = Db::open(&paths.db_file()).unwrap();
    let (account_id, thread_id) = seed(&db, port).await;
    let store = Arc::new(DevelopmentFileCredentialStore::for_profile(&paths));
    credentials::store_async(store, account_id, Slot::Password, "pass".into())
        .await
        .unwrap();

    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();
    core.notify_ui_ready();

    // The sync actor detects the dead server and marks the account offline.
    wait_for("offline sync state", Duration::from_secs(15), || async {
        let accs = core.list_accounts().await.unwrap();
        (accs[0].sync_state == "offline").then_some(())
    })
    .await;

    // Triage while offline: local mutation is immediate, intent is queued.
    core.perform_action(PerformActionArgs {
        kind: ActionKind::MarkRead,
        target: ActionTarget::Threads(vec![thread_id]),
        params: None,
    })
    .await
    .expect("mark read offline");
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Archive,
        target: ActionTarget::Threads(vec![thread_id]),
        params: None,
    })
    .await
    .expect("archive offline");

    let inbox = core
        .list_threads(View::Inbox, None, None, None, None, (None, 10))
        .await
        .unwrap();
    assert!(inbox.threads.is_empty(), "archive applied locally");
    let done = core
        .list_threads(View::Done, None, None, None, None, (None, 10))
        .await
        .unwrap();
    assert_eq!(done.threads.len(), 1, "thread visible in Done");
    assert_eq!(done.threads[0].unread_count, 0, "mark_read applied locally");

    // Compose and send while offline: accepted into the durable queue.
    let draft_id = core
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id,
            from: None,
            to: vec![Address {
                name: Some("Alice Chen".into()),
                email: "alice@example.com".into(),
            }],
            cc: vec![],
            bcc: vec![],
            subject: "Written on a plane".into(),
            body_text: "Sending this from 30,000 feet.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![],
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .expect("save draft offline");
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(now_ms()),
        remind_at: None,
    })
    .await
    .expect("queue send offline");

    // Give the scheduler time to make the send due and the actor several
    // failed reconnect attempts: nothing may be marked failed or retried
    // against the server while offline.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let queued = ["mark_read", "archive", "send"];
    assert_eq!(waiting_actions(&db).await, queued);

    // Restart: the queue and the optimistic local state are durable.
    drop(core);
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();
    core.notify_ui_ready();
    assert_eq!(waiting_actions(&db).await, queued, "queue survives restart");
    let inbox = core
        .list_threads(View::Inbox, None, None, None, None, (None, 10))
        .await
        .unwrap();
    assert!(inbox.threads.is_empty(), "archived state survives restart");
}

/// An Outlook account this device has no sign-in for, as one that arrives
/// through Flectar Mail Sync from another kind of device.
async fn seed_unsigned_outlook(db: &Db, port: u16) -> i64 {
    db.write(move |conn| {
        let account_id = repo::accounts::insert(
            conn,
            &repo::accounts::NewAccount {
                email: "outlook@example.com",
                display_name: None,
                avatar_url: None,
                provider: Provider::Microsoft,
                auth_kind: AuthKind::Oauth2,
                mail_protocol: flectar_mail_core::models::MailProtocol::Imap,
                username: "outlook@example.com",
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "127.0.0.1",
                incoming_port: port,
                smtp_host: "127.0.0.1",
                smtp_port: port,
            },
            &AccountSettings::new(MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            )),
        )?;
        repo::folders::upsert(conn, account_id, "INBOX", None, Some(roles::INBOX))?;
        Ok(account_id)
    })
    .await
    .expect("seed")
}

/// Start a core over `dir` with its own credential store, so these tests
/// don't share one through the environment.
async fn start_with_store(dir: &std::path::Path) -> (Core, Arc<DevelopmentFileCredentialStore>) {
    let store = Arc::new(DevelopmentFileCredentialStore::new(
        dir.join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(dir), store.clone())
        .await
        .unwrap();
    core.notify_ui_ready();
    (core, store)
}

/// Checking an account whose server can't be reached answers at once, so a
/// list pulled down to check stops spinning instead of waiting for the
/// check to give up.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_of_an_unreachable_account_answers_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let (account_id, _) = seed(&db, port).await;
    let store = Arc::new(DevelopmentFileCredentialStore::new(
        tmp.path().join("credentials.json"),
    ));
    credentials::store_async(store, account_id, Slot::Password, "pass".into())
        .await
        .unwrap();
    let (core, _) = start_with_store(tmp.path()).await;
    wait_for("offline sync state", Duration::from_secs(15), || async {
        let accounts = core.list_accounts().await.unwrap();
        (accounts[0].sync_state == "offline").then_some(())
    })
    .await;

    let started = Instant::now();
    assert!(core.sync_accounts(Some(&[account_id])).await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "answered after {:?}",
        started.elapsed()
    );
}

/// So does checking an account that needs a sign-in on this device.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_of_an_account_that_needs_a_sign_in_answers_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed_unsigned_outlook(&db, port).await;
    let (core, _) = start_with_store(tmp.path()).await;
    // Its worker tried and gave up, as on a device it never signed in on.
    wait_for("a failed connect", Duration::from_secs(15), || async {
        let accounts = core.list_accounts().await.unwrap();
        matches!(accounts[0].sync_state.as_str(), "needs_reauth" | "offline").then_some(())
    })
    .await;

    let started = Instant::now();
    assert!(core.sync_accounts(Some(&[account_id])).await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "answered after {:?}",
        started.elapsed()
    );
}
