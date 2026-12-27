//! Sends that go out beside the account's sync (#1704).

use super::*;

/// How long the server holds back what a test wants held back.
const HELD: Duration = Duration::from_secs(5);

/// A page with more than one Email.
fn held_page(method: &str, args: &Value) -> Option<Duration> {
    let ids = args["ids"].as_array()?;
    (method == "Email/get" && ids.len() > 1).then_some(HELD)
}

/// The list of a full sync, which no filter narrows, unlike what a send looks
/// for.
fn held_listing(method: &str, args: &Value) -> Option<Duration> {
    (method == "Email/query" && args["filter"].is_null()).then_some(HELD)
}

fn held_submission(method: &str, _: &Value) -> Option<Duration> {
    (method == "EmailSubmission/set").then_some(Duration::from_secs(1))
}

fn held_page_and_submission(method: &str, args: &Value) -> Option<Duration> {
    held_page(method, args).or((method == "EmailSubmission/set").then_some(HELD))
}

/// `server` with the draft of [`with_draft`] and one more message, `E2`.
fn two(server: MockJmap) -> MockJmap {
    let mut plans = plans_draft("E1");
    plans["to"] = json!([{"name": "Alice", "email": "alice@mail.example"}]);
    MockJmap {
        emails: vec![plans, email("E2", "T2")],
        places: draft_e1(),
        mail_log: Some(Arc::default()),
        ..server
    }
}

async fn with_mail(server: MockJmap) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64) {
    let kept = with_draft(two(server)).await;
    reader_identity(&kept.1, &kept.2).await;
    kept
}

/// [`with_mail`] in a whole core, whose worker is the test.
pub(super) async fn core_with_mail(
    server: MockJmap,
) -> (
    tempfile::TempDir,
    crate::Core,
    SyncCtx,
    AccountConfig,
    Mock,
    i64,
) {
    let dir = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let paths = Paths::for_tests(dir.path());
    let core = crate::Core::start_mail_ui_with_credentials(paths, credentials)
        .await
        .unwrap();
    let ctx = core.sync_ctx();
    let config = jmap_account(&ctx).await;
    let (mock, draft) = add_draft(two(server), &ctx, &config).await;
    reader_identity(&ctx, &config).await;
    (dir, core, ctx, config, mock, draft)
}

/// The part of a pass that sends go out beside. Returns whether another one
/// follows at once.
pub(super) async fn pass(
    ctx: &SyncCtx,
    config: &AccountConfig,
    mock: &Mock,
    wake: &mut mpsc::Receiver<()>,
) -> Result<bool> {
    let (checks, now) = (FolderChecks::default(), now_ms());
    let mail = sync_mail(ctx, config, &mock.connected, now, &checks, now, None);
    let (more, sent) = sends::beside(ctx, config, &mock.connected, wake, mail).await?;
    Ok(sent.leaves_work(ctx, config.id).await? || more)
}

/// Waits until the server was asked for `method` with arguments that `fit`.
async fn asked(mock: &Mock, method: &str, fit: impl Fn(&Value) -> bool) {
    let asked = async {
        while !mock.calls(method).iter().any(&fit) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), asked)
        .await
        .unwrap_or_else(|_| panic!("no {method}"));
}

fn whole_page(args: &Value) -> bool {
    args["ids"].as_array().is_some_and(|ids| ids.len() > 1)
}

/// Waits until the send is done.
async fn sent(ctx: &SyncCtx, send: i64) {
    let sent = async {
        while action(ctx, send).await.0 != "done" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), sent)
        .await
        .expect("nothing was sent");
}

/// Whether the message of the Email is here.
async fn is_here(ctx: &SyncCtx, email: &'static str) -> bool {
    ctx.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE jmap_id = ?1)",
                [email],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// The message is one that was sent, and shows as that.
pub(super) async fn shows_as_sent(ctx: &SyncCtx, message: i64) {
    assert!(!is_draft(ctx, message).await);
    let role = folder_role_of(ctx, message).await;
    assert_eq!(role.as_deref(), Some(roles::SENT));
}

/// A message goes out while the server holds back a page of mail. The page is
/// from before it went, and doesn't turn it into a draft again.
#[tokio::test]
async fn issue_1704_a_message_goes_out_while_a_page_is_on_its_way() {
    let (_dir, ctx, config, mock, draft) = with_mail(MockJmap {
        delay: Some(held_page),
        ..MockJmap::default()
    })
    .await;
    // What a full sync that starts again skips can be looked at afterwards.
    let kept = ctx.db.write(|conn| {
        Ok(conn.execute_batch(
            "CREATE TEMP TRIGGER kept BEFORE DELETE ON jmap_full_sync_stored
             WHEN (SELECT full_sync_state FROM jmap_sync_state) IS NULL
             BEGIN SELECT RAISE(IGNORE); END",
        )?)
    });
    kept.await.unwrap();
    let (tell, mut wake) = mpsc::channel(1);
    let send = async {
        asked(&mock, "Email/get", whole_page).await;
        let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
        tell.try_send(()).unwrap();
        sent(&ctx, send).await;
        assert!(!is_here(&ctx, "E2").await, "it waited for the page");
    };
    let (again, ()) = tokio::join!(pass(&ctx, &config, &mock, &mut wake), send);
    assert!(again.unwrap(), "what the pass left alone is read again");
    assert!(is_here(&ctx, "E2").await);
    shows_as_sent(&ctx, draft).await;
    let skipped = full_sync_stored(&ctx, 1).await.unwrap();
    assert_eq!(skipped, HashSet::from(["E2".to_owned()]));

    // One more pass follows, and no third one.
    assert!(!pass(&ctx, &config, &mock, &mut wake).await.unwrap());
    shows_as_sent(&ctx, draft).await;
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    mock.task.abort();
}

/// A pass that ends without a checkpoint is followed by another at once.
#[tokio::test]
async fn issue_1704_a_pass_without_a_checkpoint_is_followed_by_another() {
    let (_dir, ctx, config, mock, _) = with_mail(MockJmap::default()).await;
    let run = |sql: &'static str| ctx.db.write(move |conn| Ok(conn.execute_batch(sql)?));
    run(
        "CREATE TEMP TRIGGER unfinished AFTER UPDATE OF full_sync_state ON jmap_sync_state
         WHEN NEW.full_sync_state IS NULL
         BEGIN UPDATE jmap_sync_state SET full_sync_state = OLD.full_sync_state; END",
    )
    .await
    .unwrap();
    let (_tell, mut wake) = mpsc::channel(1);
    assert!(pass(&ctx, &config, &mock, &mut wake).await.unwrap());
    run("DROP TRIGGER unfinished").await.unwrap();
    assert!(!pass(&ctx, &config, &mock, &mut wake).await.unwrap());
    mock.task.abort();
}

/// Nothing wakes the worker for a send whose time comes during a long pass.
#[tokio::test]
async fn issue_1704_a_scheduled_message_goes_out_during_a_long_pass() {
    let (_dir, ctx, config, mock, draft) = with_mail(MockJmap {
        delay: Some(held_page),
        ..MockJmap::default()
    })
    .await;
    let (_tell, mut wake) = mpsc::channel(1);
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    let due = now_ms() + 1_000;
    let later = ctx.db.write(move |conn| {
        let sql = "UPDATE pending_actions SET not_before = ?1 WHERE id = ?2";
        Ok(conn.execute(sql, [due, send])?)
    });
    later.await.unwrap();
    let watch = async {
        sent(&ctx, send).await;
        assert!(now_ms() >= due);
        assert!(!is_here(&ctx, "E2").await, "it waited for the page");
    };
    let (passed, ()) = tokio::join!(pass(&ctx, &config, &mock, &mut wake), watch);
    passed.unwrap();
    shows_as_sent(&ctx, draft).await;
    mock.task.abort();
}

/// The list of a full sync is from before the message went out, and lacks its
/// Email. The message stays.
#[tokio::test]
async fn issue_1704_a_full_sync_keeps_what_was_sent_meanwhile() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![email("E2", "T2")],
        imported: Some(Arc::default()),
        mail_log: Some(Arc::default()),
        delay: Some(held_listing),
        ..MockJmap::default()
    })
    .await;
    reader_identity(&ctx, &config).await;
    let unsaved = ctx.db.write(move |conn| {
        let sql = "UPDATE messages SET jmap_id = NULL WHERE id = ?1";
        Ok(conn.execute(sql, [draft])?)
    });
    unsaved.await.unwrap();
    let (tell, mut wake) = mpsc::channel(1);
    let send = async {
        asked(&mock, "Email/query", |_| true).await;
        let send = send_of(&ctx, draft, json!({})).await;
        tell.try_send(()).unwrap();
        sent(&ctx, send).await;
        assert!(!is_here(&ctx, "E2").await, "it waited for the list");
    };
    let (again, ()) = tokio::join!(pass(&ctx, &config, &mock, &mut wake), send);
    assert!(again.unwrap(), "what the pass left alone is read again");
    shows_as_sent(&ctx, draft).await;
    assert!(is_here(&ctx, "E-uploaded-1").await);

    assert!(!pass(&ctx, &config, &mock, &mut wake).await.unwrap());
    shows_as_sent(&ctx, draft).await;
    mock.task.abort();
}

/// A server that takes no second request gets the send once the pass is done.
/// Nobody hears of it, so whoever waits for the send goes on waiting.
#[tokio::test]
async fn issue_1704_a_send_refused_beside_the_pass_goes_out_after_it() {
    let (_dir, core, ctx, config, mock, draft) = core_with_mail(MockJmap {
        delay: Some(held_page),
        at_once: Arc::new(AtomicUsize::new(1)),
        ..MockJmap::default()
    })
    .await;
    let (tell, mut wake) = mpsc::channel(1);
    let send = async {
        asked(&mock, "Email/get", whole_page).await;
        let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
        tell.try_send(()).unwrap();
        core.wait_for_send(send).await.expect("it came back");
        assert!(is_here(&ctx, "E2").await);
    };
    let (passed, ()) = tokio::join!(pass(&ctx, &config, &mock, &mut wake), send);
    passed.unwrap();
    assert_eq!(mock.calls("refused request").len(), 1);
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    shows_as_sent(&ctx, draft).await;
    mock.task.abort();
}

/// A server that says it takes one request at a time gets the send after the
/// mail.
#[tokio::test]
async fn issue_1704_a_server_that_takes_one_request_gets_the_send_afterwards() {
    let (_dir, ctx, config, mock, draft) = with_mail(MockJmap {
        takes_at_once: 1,
        at_once: Arc::new(AtomicUsize::new(1)),
        delay: Some(held_page),
        ..MockJmap::default()
    })
    .await;
    let (_tell, mut wake) = mpsc::channel(1);
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    pass(&ctx, &config, &mock, &mut wake).await.unwrap();
    assert!(mock.calls("refused request").is_empty());
    assert!(is_here(&ctx, "E2").await);
    assert_eq!(action(&ctx, send).await.0, "done");
    shows_as_sent(&ctx, draft).await;
    mock.task.abort();
}

/// A send under way is finished when the pass beside it fails.
#[tokio::test]
async fn issue_1704_a_send_is_finished_though_the_pass_fails() {
    let (_dir, ctx, config, mock, draft) = with_mail(MockJmap {
        delay: Some(held_submission),
        ..MockJmap::default()
    })
    .await;
    let (_tell, mut wake) = mpsc::channel(1);
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    let fails = async {
        asked(&mock, "EmailSubmission/set", |_| true).await;
        Err::<(), _>(CoreError::Jmap("The page is broken".into()))
    };
    let ended = sends::beside(&ctx, &config, &mock.connected, &mut wake, fails).await;
    assert!(matches!(ended, Err(CoreError::Jmap(_))));
    assert_eq!(action(&ctx, send).await.0, "done");
    shows_as_sent(&ctx, draft).await;
    mock.task.abort();
}

/// The account is removed while the server holds back both a page and the
/// answer to a send. Neither goes on.
#[tokio::test]
async fn issue_1704_an_account_removed_during_both_leaves_nothing_behind() {
    let unchanged = json!({
        "created": [], "updated": [], "destroyed": [], "hasMoreChanges": false
    });
    let (_dir, ctx, _, mock, draft) = with_mail(MockJmap {
        mailbox_changes: Some(unchanged),
        delay: Some(held_page_and_submission),
        ..MockJmap::default()
    })
    .await;
    credentials::store_async(
        ctx.credentials.clone(),
        1,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    let mut config = ctx
        .db
        .read(|conn| Ok(repo::accounts::get_config(conn, 1)?.unwrap()))
        .await
        .unwrap();
    config.settings.mail_history = MailHistory::All;
    config.settings.check_interval = crate::models::CheckInterval::Manual;
    let (commands, rx) = mpsc::channel(4);
    let (_contacts, contacts_rx) = mpsc::channel(1);
    let (_settings, settings) = watch::channel(config.settings.clone());
    let (tell, send_rx) = mpsc::channel(1);
    commands
        .try_send(SyncCmd::SyncNow { complete: None })
        .unwrap();
    let worker = tokio::spawn(actor(
        ctx.clone(),
        config,
        rx,
        settings,
        FolderChecks::default(),
        (
            ContactRequests {
                rx: contacts_rx,
                waiting: Vec::new(),
            },
            send_rx,
        ),
    ));
    asked(&mock, "Email/get", whole_page).await;
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    tell.try_send(()).unwrap();
    asked(&mock, "EmailSubmission/set", |_| true).await;
    assert_eq!(action(&ctx, send).await.0, "inflight");
    assert!(!is_here(&ctx, "E2").await);

    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    let removed = ctx
        .db
        .write(|conn| Ok(conn.execute("DELETE FROM accounts WHERE id = 1", [])?));
    assert_eq!(removed.await.unwrap(), 1);
    let requests = mock.calls("request").len();
    tokio::time::sleep(HELD).await;
    assert_eq!(mock.calls("request").len(), requests);
    let left = ctx.db.read(|conn| {
        let sql = "SELECT (SELECT COUNT(*) FROM messages) + (SELECT COUNT(*) FROM pending_actions)";
        Ok(conn.query_row(sql, [], |row| row.get::<_, i64>(0))?)
    });
    assert_eq!(left.await.unwrap(), 0);
    mock.task.abort();
}

/// A star and a move that were planned before the draft went out change the
/// Email that it is by then, and the message stays (#1704).
#[tokio::test]
async fn issue_1704_changes_planned_before_a_send_reach_the_sent_message() {
    let (_dir, ctx, config, mock, draft) = with_mail(MockJmap {
        imported: Some(Arc::default()),
        ..MockJmap::default()
    })
    .await;
    let queue = |kind: &'static str| {
        ctx.db.write(move |conn| {
            let drafts = repo::folders::by_jmap_role(conn, 1, roles::DRAFTS)?.unwrap();
            let payload = json!({"srcFolderId": drafts.id, "targetFolderId": 1});
            repo::actions::enqueue(conn, 1, kind, Some(draft), Some(40), &payload, None)
        })
    };
    let star = queue("star").await.unwrap();
    let send = send_of(&ctx, draft, json!({})).await;
    let moved = queue("move").await.unwrap();
    let mut plan = ctx.db.read(|conn| changes::plan(conn, 1)).await.unwrap();

    let claimed = ctx
        .db
        .write(|conn| repo::actions::claim_independent_send(conn, 1, now_ms()))
        .await
        .unwrap()
        .expect("neither holds the send up");
    execute_claimed(&ctx, &config, &mock.connected, claimed, true)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "done");
    let email = "E-uploaded-1";
    assert!(is_here(&ctx, email).await);

    let ends = Instant::now() + Duration::from_secs(60);
    changes::send(&ctx, 1, &mock.connected, &mut plan, ends)
        .await
        .unwrap();
    assert_eq!(action(&ctx, star).await.0, "done");
    assert_eq!(action(&ctx, moved).await.0, "done");
    assert!(is_here(&ctx, email).await, "the sent message is gone");
    let place = mock.places.lock().unwrap()[email].clone();
    assert_eq!(place["keywords"]["$flagged"], true);
    let changed = mock.calls("Email/set");
    let old = changed
        .iter()
        .filter(|call| !call["update"]["E1"].is_null());
    assert_eq!(old.count(), 0, "{changed:?}");
    mock.task.abort();
}

/// A server that holds scheduled mail, and a page of a pass.
fn holds_mail_and_page() -> MockJmap {
    MockJmap {
        max_delayed_send: 30 * 86_400,
        guard_scheduled: true,
        delay: Some(held_page),
        ..MockJmap::default()
    }
}

/// Has the server hold the draft for an hour. Returns its send.
async fn held_send(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock, draft: i64) -> i64 {
    let send = scheduled_on_server(ctx, draft, now_ms() + 3_600_000).await;
    execute_actions(ctx, config, &mock.connected).await.unwrap();
    assert_eq!(mock.places.lock().unwrap()["E1"], waiting());
    send
}

/// Gives the core a worker that is busy with a pass and takes no command.
/// Returns its commands, with room for one, and what wakes its sends.
async fn busy_worker(core: &crate::Core) -> (mpsc::Receiver<SyncCmd>, mpsc::Receiver<()>) {
    let (commands, taken) = mpsc::channel(1);
    let (tell, wake) = mpsc::channel(1);
    let worker = crate::sync::engine::AccountHandle::for_test_sends(1, commands, tell);
    core.handles.write().await.insert(1, worker);
    (taken, wake)
}

/// Taking back a message that the server holds doesn't wait for the pass, though
/// the worker has no room for another command.
#[tokio::test]
async fn issue_1704_a_held_message_is_cancelled_during_a_long_pass() {
    let (_dir, core, ctx, config, mock, draft) = core_with_mail(MockJmap {
        full_after_cancel: AtomicBool::new(true),
        ..holds_mail_and_page()
    })
    .await;
    let send = held_send(&ctx, &config, &mock, draft).await;
    let (_taken, mut wake) = busy_worker(&core).await;
    core.handles.read().await[&1].send(SyncCmd::SyncNow { complete: None });
    let cancel = async {
        asked(&mock, "Email/get", whole_page).await;
        core.unhold_send(send).await.unwrap();
        assert!(!is_here(&ctx, "E2").await, "it waited for the page");
    };
    let (passed, ()) = tokio::join!(pass(&ctx, &config, &mock, &mut wake), cancel);
    passed.unwrap();
    // The server had no room for the question after the cancel.
    assert_eq!(mock.calls("refused request").len(), 1);
    assert_eq!(action(&ctx, send).await.0, "cancelled");
    assert_eq!(mock.places.lock().unwrap()["E1"], draft_in("drafts-remote"));
    assert!(is_draft(&ctx, draft).await);
    let role = folder_role_of(&ctx, draft).await;
    assert_eq!(role.as_deref(), Some(roles::DRAFTS));
    mock.task.abort();
}

/// "Send now" takes the message back first, and then sends it, though the
/// server has no room for the question after the cancel, and the worker none
/// for another command.
#[tokio::test]
async fn issue_1704_a_held_message_is_sent_now_during_a_long_pass() {
    let (_dir, core, ctx, config, mock, draft) = core_with_mail(MockJmap {
        full_after_cancel: AtomicBool::new(true),
        ..holds_mail_and_page()
    })
    .await;
    let send = held_send(&ctx, &config, &mock, draft).await;
    let (_taken, mut wake) = busy_worker(&core).await;
    core.handles.read().await[&1].send(SyncCmd::SyncNow { complete: None });
    let now = async {
        asked(&mock, "Email/get", whole_page).await;
        assert!(core.send_now(send).await.unwrap());
        assert!(!is_here(&ctx, "E2").await, "it waited for the page");
    };
    let (passed, ()) = tokio::join!(pass(&ctx, &config, &mock, &mut wake), now);
    passed.unwrap();
    assert_eq!(mock.calls("refused request").len(), 1);
    assert_eq!(action(&ctx, send).await.0, "cancelled");
    let queued = ctx.db.read(move |conn| {
        let sql = "SELECT id FROM pending_actions
                   WHERE message_id = ?1 AND kind = 'send' AND state = 'pending'";
        Ok(conn.query_row(sql, [draft], |row| row.get::<_, i64>(0))?)
    });
    let (_, _, queued) = action(&ctx, queued.await.unwrap()).await;
    assert_eq!(queued["scheduled"], false);
    assert!(queued["jmapHeld"].is_null());
    mock.task.abort();
}

/// A cancel that the server puts off ends the wait with the server's reason.
#[tokio::test]
async fn issue_1704_a_cancel_the_server_puts_off_says_why() {
    let (_dir, core, ctx, config, mock, draft) = core_with_mail(holds_mail_and_page()).await;
    let send = held_send(&ctx, &config, &mock, draft).await;
    let (_taken, mut wake) = busy_worker(&core).await;
    let put_off = async {
        wake.recv().await.unwrap();
        let later = ctx.db.write(move |conn| {
            repo::actions::defer_offline(conn, send, now_ms() + 60_000, "too many requests")
        });
        later.await.unwrap();
    };
    let (cancelled, ()) = tokio::join!(core.unhold_send(send), put_off);
    let error = cancelled.unwrap_err().to_string();
    assert!(error.contains("too many requests"), "{error}");
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(state, "pending");
    assert!(payload["unsend"].is_null(), "it is still scheduled");
    mock.task.abort();
}
