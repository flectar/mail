//! What a pass asks the server for, and in which order.

use super::*;

const TRIPS: &str = "trips-remote";

/// A server with an Inbox and a mailbox that isn't here yet, in which the new
/// message `new` is.
fn with_news() -> MockJmap {
    let mut new = email("new", "conversation-new");
    new["mailboxIds"] = json!({TRIPS: true});
    MockJmap {
        mailboxes: vec![
            mailbox("inbox-remote", "Inbox", Some("inbox")),
            mailbox(TRIPS, "Trips", None),
        ],
        emails: vec![new],
        changes: Some(json!({"created": ["new"], "updated": [], "destroyed": []})),
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
}

/// An account that caught up with the server's mail before.
async fn caught_up_before() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let (dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO jmap_sync_state (account_id, mailbox_state, email_state)
                 VALUES (1, 'mailboxes-0', 'state-0')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (dir, ctx, config)
}

/// Goes through a pass over `connected`.
async fn pass(
    ctx: &SyncCtx,
    config: &AccountConfig,
    connected: impl Into<Arc<ConnectedClient>>,
    kept: &mut Kept,
) -> Result<Arc<ConnectedClient>> {
    let (_wake, mut send_rx) = mpsc::channel(1);
    let checks = FolderChecks::default();
    let now = now_ms();
    let pass = large_step(sync_pass(
        ctx,
        config,
        Some(connected.into()),
        None,
        kept,
        &mut send_rx,
        &checks,
        now,
        now,
    ));
    let done = tokio::time::timeout(Duration::from_secs(20), pass);
    Ok(done.await.expect("the pass ends")?.0)
}

type Calls = Arc<std::sync::Mutex<Vec<(String, Value)>>>;

/// The calls since the last look, one list for each request.
fn requests(calls: &Calls) -> Vec<Vec<String>> {
    let mut requests: Vec<Vec<String>> = Vec::new();
    for (method, _) in std::mem::take(&mut *calls.lock().unwrap()) {
        match requests.last_mut() {
            Some(last) if method != "request" => last.push(method),
            _ => requests.push(Vec::new()),
        }
    }
    requests
}

/// The position of the first request with `method`.
fn first(requests: &[Vec<String>], method: &str) -> Option<usize> {
    requests
        .iter()
        .position(|calls| calls.iter().any(|call| call == method))
}

/// The folder paths of the message of the Email, if it is here.
async fn folder_of(ctx: &SyncCtx, email: &'static str) -> Option<String> {
    ctx.db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT f.path FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.jmap_id = ?1",
                    [email],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
        .unwrap()
}

async fn email_state(ctx: &SyncCtx) -> Option<String> {
    saved_email_state(ctx, 1).await.unwrap()
}

const TOGETHER: [&str; 4] = ["Mailbox/get", "Email/changes", "Email/get", "Email/get"];

/// New mail comes with the first answer of a start, with the mailbox it is
/// the first in. The senders are asked for later, and not again by the pass
/// of a push.
#[tokio::test]
async fn new_mail_comes_with_the_first_answer() {
    let (_dir, ctx, config) = caught_up_before().await;
    let mock = with_news().start().await;
    let calls = mock.calls.clone();
    let mut kept = Kept::default();
    let connected = pass(&ctx, &config, mock.connected, &mut kept)
        .await
        .unwrap();
    let asked = requests(&calls);
    assert_eq!(asked[0], TOGETHER);
    assert!(first(&asked, "Identity/get").unwrap() > 0);
    // No other request was for mail.
    let again = |requests: &[Vec<String>]| first(&requests[1..], "Email/changes");
    assert_eq!(again(&asked), None, "{asked:?}");
    assert_eq!(folder_of(&ctx, "new").await.as_deref(), Some("Trips"));
    assert_eq!(email_state(&ctx).await.as_deref(), Some("state-1"));
    assert!(kept.identities_synced_at.is_some());

    pass(&ctx, &config, connected, &mut kept).await.unwrap();
    let asked = requests(&calls);
    assert_eq!(asked[0], TOGETHER);
    assert_eq!(first(&asked, "Identity/get"), None);
    assert_eq!(again(&asked), None, "{asked:?}");
    mock.task.abort();
}

/// A first sync asks for the senders first, and for each thing apart. So does
/// one with a change that waits to go out.
#[tokio::test]
async fn a_first_sync_asks_as_before() {
    for waits in [false, true] {
        let (_dir, ctx, config) = caught_up_before().await;
        ctx.db
            .write(move |conn| {
                if waits {
                    conn.execute(
                        "INSERT INTO pending_actions
                           (account_id, kind, payload, created_at)
                         VALUES (1, 'unknown', '{}', 0)",
                        [],
                    )?;
                } else {
                    conn.execute("UPDATE jmap_sync_state SET email_state = NULL", [])?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let mock = with_news().start().await;
        let calls = mock.calls.clone();
        let mut kept = Kept::default();
        let _ = pass(&ctx, &config, mock.connected, &mut kept).await;
        let asked = requests(&calls);
        assert_eq!(asked[0], ["Identity/get"], "{waits}");
        assert!(!asked.iter().any(|calls| calls == &TOGETHER), "{waits}");
        assert_eq!(folder_of(&ctx, "new").await.as_deref(), Some("Trips"));
        mock.task.abort();
    }
}

/// A server that doesn't answer one of the calls is asked for each apart, and
/// not again in one request over that connection.
#[tokio::test]
async fn a_server_that_fails_one_call_is_asked_apart() {
    let (_dir, ctx, config) = caught_up_before().await;
    let fails = Arc::new(AtomicBool::new(true));
    let mock = MockJmap {
        fail_on: Some(("new", fails.clone())),
        ..with_news()
    }
    .start()
    .await;
    let calls = mock.calls.clone();
    let mut kept = Kept::default();
    let failed = pass(&ctx, &config, mock.connected, &mut kept).await;
    failed.err().expect("the server gives no mail");
    let asked = requests(&calls);
    assert_eq!(asked[0], TOGETHER);
    assert_eq!(
        asked[1..4],
        [["Mailbox/get"], ["Email/changes"], ["Email/get"]]
    );
    assert!(first(&asked, "Identity/get").is_some());
    assert_eq!(folder_of(&ctx, "new").await, None);
    assert_eq!(email_state(&ctx).await.as_deref(), Some("state-0"));
    mock.task.abort();

    // The server answers what is asked apart.
    let mock = with_news().start().await;
    mock.connected.asks_apart.store(true, Ordering::Relaxed);
    let calls = mock.calls.clone();
    pass(&ctx, &config, mock.connected, &mut kept)
        .await
        .unwrap();
    assert_eq!(requests(&calls)[0], ["Mailbox/get"]);
    assert_eq!(folder_of(&ctx, "new").await.as_deref(), Some("Trips"));
    mock.task.abort();
}

/// New mail that is only in a mailbox this device leaves out doesn't come
/// here, and mail that is here keeps up with its changes there (#253).
#[tokio::test]
async fn mail_in_a_mailbox_left_out_stays_there() {
    let (_dir, ctx, mut config) = caught_up_before().await;
    let mock = with_news().start().await;
    let mut kept = Kept::default();
    sync_mailboxes(&ctx, 1, &mock.connected).await.unwrap();
    config.settings.unsynced_folders.insert("Trips".into());
    let connected = pass(&ctx, &config, mock.connected, &mut kept)
        .await
        .unwrap();
    assert_eq!(folder_of(&ctx, "new").await, None);
    assert_eq!(email_state(&ctx).await.as_deref(), Some("state-1"));
    drop(connected);
    mock.task.abort();
}

/// What doesn't fit in the first answer follows, from where that ended.
#[tokio::test]
async fn more_changes_go_on_from_the_first_ones() {
    let (_dir, ctx, config) = caught_up_before().await;
    set_email_state(&ctx, "s0").await;
    let ids = ["a", "b", "c", "d"];
    let log = ids.map(|id| (id.to_owned(), Change::Created));
    let mock = MockJmap {
        emails: ids.map(|id| email(id, id)).into(),
        mail_log: Some(Arc::new(std::sync::Mutex::new(log.into()))),
        max_objects_in_get: 3,
        ..with_news()
    }
    .start()
    .await;
    let calls = mock.calls.clone();
    pass(&ctx, &config, mock.connected, &mut Kept::default())
        .await
        .unwrap();
    let since = |calls: &Calls| {
        let calls = calls.lock().unwrap();
        let changes = calls.iter().filter(|(method, _)| method == "Email/changes");
        changes
            .map(|(_, args)| args["sinceState"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(since(&calls), ["s0", "s3"]);
    for id in ids {
        assert_eq!(folder_of(&ctx, id).await.as_deref(), Some("Inbox"), "{id}");
    }
    assert_eq!(email_state(&ctx).await.as_deref(), Some("s4"));
    mock.task.abort();
}

/// A server that no longer knows the state lists the mail anew, and answers
/// in one request again after that.
#[tokio::test]
async fn a_forgotten_state_starts_over() {
    let (_dir, ctx, config) = caught_up_before().await;
    let mock = MockJmap {
        mail_log: Some(Arc::default()),
        ..with_news()
    }
    .start()
    .await;
    let calls = mock.calls.clone();
    let connected = pass(&ctx, &config, mock.connected, &mut Kept::default())
        .await
        .unwrap();
    assert!(!connected.asks_apart.load(Ordering::Relaxed));
    assert!(first(&requests(&calls), "Email/query").is_some());
    assert_eq!(folder_of(&ctx, "new").await.as_deref(), Some("Trips"));
    mock.task.abort();
}

/// An account that caught up with a server that keeps a log of its mail, and
/// that log. The Email `later` isn't in it yet.
async fn caught_up_with_log() -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, MailLog) {
    let (dir, ctx, config) = caught_up_before().await;
    set_email_state(&ctx, "s0").await;
    let log = MailLog::default();
    log.lock().unwrap().push(("new".into(), Change::Created));
    let mut mock = with_news();
    mock.emails.push(email("later", "later"));
    mock.mail_log = Some(log.clone());
    (dir, ctx, config, mock.start().await, log)
}

/// Goes through the pass that brings the new mailbox and the one that finds it
/// caught up, after which nothing is new.
async fn settled(
    ctx: &SyncCtx,
    config: &AccountConfig,
    connected: ConnectedClient,
    kept: &mut Kept,
) -> Arc<ConnectedClient> {
    let connected = pass(ctx, config, connected, kept).await.unwrap();
    pass(ctx, config, connected, kept).await.unwrap()
}

/// A pass without news asks once and writes only that the account is caught
/// up. It tells whether anything is left to download.
#[tokio::test]
async fn a_pass_without_news_takes_one_step() {
    let (_dir, ctx, config, mock, log) = caught_up_with_log().await;
    let calls = mock.calls.clone();
    let mut kept = Kept::default();
    let connected = settled(&ctx, &config, mock.connected, &mut kept).await;
    requests(&calls);

    let writes = ctx.db.writes();
    let before = now_ms();
    let connected = pass(&ctx, &config, connected, &mut kept).await.unwrap();
    assert_eq!(requests(&calls), [TOGETHER]);
    assert!(!writes.has_changed().unwrap());
    let caught_up = ctx
        .db
        .read(|conn| repo::accounts::caught_up(conn))
        .await
        .unwrap();
    assert!(caught_up[&1] >= before);
    // The text of the new message isn't here yet.
    assert!(!kept.all_downloaded);
    ctx.db
        .write(|conn| {
            conn.execute("UPDATE messages SET body_state = 'cached'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let connected = pass(&ctx, &config, connected, &mut kept).await.unwrap();
    assert!(kept.all_downloaded);

    // What comes after it is still seen.
    log.lock().unwrap().push(("later".into(), Change::Created));
    pass(&ctx, &config, connected, &mut kept).await.unwrap();
    assert_eq!(folder_of(&ctx, "later").await.as_deref(), Some("Inbox"));
    assert!(!kept.all_downloaded);
    mock.task.abort();
}

/// What waits here has its turn in a pass without news.
#[tokio::test]
async fn a_pass_without_news_still_does_what_waits() {
    let (_dir, ctx, config, mock, _log) = caught_up_with_log().await;
    let calls = mock.calls.clone();
    let mut kept = Kept::default();
    let connected = settled(&ctx, &config, mock.connected, &mut kept).await;
    requests(&calls);

    // A folder that is no longer as the server has it.
    ctx.db
        .write(|conn| {
            conn.execute("UPDATE folders SET path = 'Job' WHERE path = 'Trips'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let connected = pass(&ctx, &config, connected, &mut kept).await.unwrap();
    assert_eq!(folder_of(&ctx, "new").await.as_deref(), Some("Trips"));

    // An Email the last pass left to this one.
    requests(&calls);
    ctx.jmap_sends.leave(vec!["new".into()]);
    let connected = pass(&ctx, &config, connected, &mut kept).await.unwrap();
    assert!(first(&requests(&calls)[1..], "Email/get").is_some());

    // The calendars, once they were left alone for long enough.
    kept.calendars_as_offered_at = None;
    pass(&ctx, &config, connected, &mut kept).await.unwrap();
    assert!(kept.calendars_as_offered_at.is_some());
    mock.task.abort();
}

async fn set_email_state(ctx: &SyncCtx, state: &'static str) {
    ctx.db
        .write(move |conn| {
            conn.execute("UPDATE jmap_sync_state SET email_state = ?1", [state])?;
            Ok(())
        })
        .await
        .unwrap();
}

/// A whole check of the account's mail, as the worker makes one over a
/// connection that it keeps.
async fn check(
    ctx: &SyncCtx,
    config: &AccountConfig,
    connected: Arc<ConnectedClient>,
    kept: &mut Kept,
) -> (Arc<ConnectedClient>, PassEnd) {
    let (_changes, mut settings) = watch::channel(config.settings.clone());
    let account_id = config.id;
    let started = now_ms();
    let (_, start) = begin_pass(ctx, account_id, &mut settings, move |conn| {
        Start::read(conn, account_id)
    })
    .await;
    assert!(start.is_some());
    let (_wake, mut send_rx) = mpsc::channel(1);
    let checks = FolderChecks::default();
    let pass = large_step(sync_pass(
        ctx,
        config,
        Some(connected),
        start,
        kept,
        &mut send_rx,
        &checks,
        started,
        started,
    ));
    let done = tokio::time::timeout(Duration::from_secs(20), pass);
    done.await.expect("the pass ends").unwrap()
}

/// Each job wakes the store's thread and the account's worker. A check that
/// finds nothing new has one before it asks the server and one after.
#[cfg(desktop)]
#[tokio::test]
async fn a_check_without_news_takes_two_jobs_of_the_store() {
    let (_dir, ctx, config, mock, _log) = caught_up_with_log().await;
    let mut kept = Kept::default();
    let connected = settled(&ctx, &config, mock.connected, &mut kept).await;
    set_state(&ctx, 1, "idle").await;
    let calendar_jobs = ctx.calendar_db.jobs();
    let before = ctx.db.jobs();
    let (connected, end) = check(&ctx, &config, connected, &mut kept).await;
    assert_eq!(ctx.db.jobs() - before, 2);
    assert_eq!(ctx.calendar_db.jobs(), calendar_jobs);
    assert!(!end.more);
    assert_eq!(end.at_rest, Some(crate::sync::engine::sync_interval(5)));
    assert!(ctx.pace.account(1).hidden_check().is_none());

    // The senders are due, so the account isn't at rest before they came.
    kept.identities_synced_at = None;
    let (_, end) = check(&ctx, &config, connected, &mut kept).await;
    assert_eq!(end.at_rest, None);
    assert!(ctx.pace.account(1).hidden_check().is_some());
    mock.task.abort();
}

/// What someone does while a check waits for its answer goes out with it, and
/// stays as they left it.
#[tokio::test]
async fn what_is_done_during_a_check_is_kept() {
    use super::filing_tests::{INBOX, PROJECT, TRASH, act, filed, here};
    for (kind, target, place) in [
        (ActionKind::MarkRead, None, INBOX),
        (ActionKind::Move, Some(PROJECT), PROJECT),
        (ActionKind::Trash, None, TRASH),
    ] {
        let pause = Pause::at("Email/changes");
        let server = MockJmap {
            pause: Some(pause.clone()),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock) = filed(server, &[("E1", &[INBOX])]).await;
        let places = mock.places.clone();
        let mut kept = Kept::default();
        let connected = settled(&ctx, &config, mock.connected, &mut kept).await;
        let (connected, end) = check(&ctx, &config, connected, &mut kept).await;
        assert!(end.at_rest.is_some(), "{kind:?}, before");

        let change = async {
            act(&ctx, "E1", kind, (target, None)).await;
        };
        let checked = check(&ctx, &config, connected, &mut kept);
        let (connected, end) = pause.during(checked, change).await;
        assert!(end.at_rest.is_none(), "{kind:?}");
        // The next ones bring back what the server made of it.
        let connected = pass(&ctx, &config, connected, &mut kept).await.unwrap();
        pass(&ctx, &config, connected, &mut kept).await.unwrap();
        let there = places.lock().unwrap()["E1"].clone();
        assert_eq!(there["mailboxIds"], json!({place: true}), "{kind:?}");
        assert_eq!(here(&ctx, "E1").await, [place], "{kind:?}");
        let read = ctx.db.read(|conn| {
            let waits = repo::actions::has_due(conn, 1, now_ms())?;
            let message = repo::messages::by_jmap_id(conn, 1, "E1")?.unwrap();
            let read = "SELECT is_read FROM messages WHERE id = ?1";
            let read: bool = conn.query_row(read, [message.id], |row| row.get(0))?;
            Ok((waits, read))
        });
        let (waits, read) = read.await.unwrap();
        assert!(!waits, "{kind:?}");
        if kind == ActionKind::MarkRead {
            assert!(read);
            assert_eq!(there["keywords"]["$seen"], true);
        }
        mock.task.abort();
    }
}
