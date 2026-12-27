//! An IMAP account once the device's network is back: what it does with the
//! connection it has, and what it leaves alone. The clock moves only when a
//! test moves it.
use super::sync_cycle_tests::{
    check_now, deleted_mail_context, refusing_server, spawn_actor, tls_acceptor,
};
use super::*;
use crate::sync::outage::{at_this_moment, settle, settle_with, until};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A server with an empty Inbox.
struct Server {
    port: u16,
    /// What each connection asked, with its number.
    asked: Arc<Mutex<Vec<(usize, String)>>>,
    /// The connections made so far go unanswered from now on, as those from
    /// before a sleep do.
    dead: Arc<AtomicBool>,
    /// A dead connection was asked something.
    unanswered: Arc<AtomicBool>,
}

impl Server {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let dead = Arc::new(AtomicBool::new(false));
        let unanswered = Arc::new(AtomicBool::new(false));
        let (kept, died, waits) = (asked.clone(), dead.clone(), unanswered.clone());
        tokio::spawn(async move {
            let mut number = 0;
            while let Ok((tcp, _)) = listener.accept().await {
                number += 1;
                let (asked, dead, unanswered) = (kept.clone(), died.clone(), waits.clone());
                tokio::spawn(async move {
                    let Ok(tls) = tls_acceptor().accept(tcp).await else {
                        return;
                    };
                    let mut stream = BufReader::new(tls);
                    let mut idle = String::new();
                    let mut reply = "* OK ready\r\n".to_owned();
                    loop {
                        if stream.write_all(reply.as_bytes()).await.is_err() {
                            return;
                        }
                        let mut line = String::new();
                        if !matches!(stream.read_line(&mut line).await, Ok(1..)) {
                            return;
                        }
                        while number == 1 && dead.load(Ordering::SeqCst) {
                            unanswered.store(true, Ordering::SeqCst);
                            tokio::task::yield_now().await;
                        }
                        let fields: Vec<_> = line.split_whitespace().collect();
                        let tag = fields[0].to_owned();
                        let verb = fields.get(1).copied().unwrap_or("DONE").to_owned();
                        asked.lock().unwrap().push((number, verb.clone()));
                        reply = match verb.as_str() {
                            "CAPABILITY" => format!(
                                "* CAPABILITY IMAP4rev1 IDLE LIST-STATUS\r\n{tag} OK done\r\n"
                            ),
                            "LIST" => format!(
                                "* LIST () \"/\" INBOX\r\n* STATUS INBOX (MESSAGES 0 UIDNEXT 1 \
                                 UNSEEN 0 UIDVALIDITY 7)\r\n{tag} OK done\r\n"
                            ),
                            "SELECT" => format!(
                                "* 0 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                                 * OK [UIDNEXT 1] next\r\n{tag} OK [READ-WRITE] done\r\n"
                            ),
                            "IDLE" => {
                                idle = tag;
                                "+ idling\r\n".into()
                            }
                            "DONE" => format!("{idle} OK done\r\n"),
                            "LOGOUT" => format!("* BYE closing\r\n{tag} OK done\r\n"),
                            _ => format!("{tag} OK done\r\n"),
                        };
                    }
                });
            }
        });
        Self {
            port,
            asked,
            dead,
            unanswered,
        }
    }

    /// Waits until a dead connection was asked something, whose answer has a
    /// time limit from then on.
    async fn asked_in_vain(&self) {
        until(|| self.unanswered.load(Ordering::SeqCst)).await;
    }

    /// How often `verb` was asked, on every connection or on one.
    fn count(&self, verb: &str, connection: Option<usize>) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(number, asked)| {
                asked == verb && connection.is_none_or(|connection| connection == *number)
            })
            .count()
    }

    fn last(&self) -> Option<String> {
        self.asked
            .lock()
            .unwrap()
            .last()
            .map(|(_, verb)| verb.clone())
    }
}

/// An account on `server` whose first pass is done, with `change` made to its
/// settings.
async fn started(
    server: &Server,
    change: impl FnOnce(&mut AccountSettings),
) -> (
    (tempfile::TempDir, SyncCtx, AccountConfig),
    mpsc::Sender<SyncCmd>,
    tokio::task::JoinHandle<()>,
) {
    let (dir, ctx, mut config, _) = deleted_mail_context(server.port).await;
    change(&mut config.settings);
    crate::db::testutil::store_settings(&ctx.db, &config).await;
    let mut events = ctx.bus.subscribe();
    let (tx, actor) = spawn_actor(&ctx, &config);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(CoreEvent::AccountCaughtUp { .. }) = events.recv().await {
                break;
            }
        }
        while ctx.pace.checks_run() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a first pass");
    ((dir, ctx, config), tx, actor)
}

#[tokio::test]
async fn a_connection_that_lives_is_kept_and_mail_checked() {
    let server = Server::start().await;
    let (kept, tx, actor) = started(&server, |settings| settings.push = true).await;
    tokio::time::pause();
    until(|| server.last().as_deref() == Some("IDLE")).await;
    settle_with(&kept.1.db).await;
    let passes = server.count("LIST", None);

    tx.try_send(SyncCmd::NetworkBack).unwrap();
    until(|| server.count("LIST", None) > passes && server.last().as_deref() == Some("IDLE")).await;
    assert_eq!(server.count("DONE", None), 1);
    assert_eq!(server.count("LOGIN", None), 1);
    actor.abort();
}

#[tokio::test]
async fn a_dead_connection_is_replaced_within_seconds() {
    let server = Server::start().await;
    let (kept, tx, actor) = started(&server, |settings| settings.push = true).await;
    tokio::time::pause();
    until(|| server.last().as_deref() == Some("IDLE")).await;
    settle_with(&kept.1.db).await;
    server.dead.store(true, Ordering::SeqCst);

    tx.try_send(SyncCmd::NetworkBack).unwrap();
    server.asked_in_vain().await;
    assert_eq!(server.count("LOGIN", None), 1);
    tokio::time::advance(Duration::from_millis(5_100)).await;
    until(|| server.count("LIST", Some(2)) > 0).await;
    actor.abort();
}

#[tokio::test]
async fn an_account_without_push_checks_its_connection_and_its_mail() {
    let server = Server::start().await;
    let (kept, tx, actor) = started(&server, |settings| settings.push = false).await;
    tokio::time::pause();
    settle_with(&kept.1.db).await;
    let passes = server.count("LIST", None);

    tx.try_send(SyncCmd::NetworkBack).unwrap();
    until(|| server.count("LIST", None) > passes).await;
    assert_eq!(server.count("NOOP", None), 1);
    assert_eq!(server.count("LOGIN", None), 1);
    settle_with(&kept.1.db).await;

    // A connection that doesn't answer is replaced.
    server.dead.store(true, Ordering::SeqCst);
    tx.try_send(SyncCmd::NetworkBack).unwrap();
    server.asked_in_vain().await;
    tokio::time::advance(Duration::from_millis(5_100)).await;
    until(|| server.count("LIST", Some(2)) > 0).await;
    actor.abort();
}

/// What someone opens right after waking gets a new connection though it isn't
/// the account's turn yet.
#[tokio::test]
async fn the_reader_replaces_a_dead_connection_before_the_account_s_turn() {
    let server = Server::start().await;
    let (_dir, ctx, config, _) = deleted_mail_context(server.port).await;
    let (tx, rx) = mpsc::channel(1);
    let reader = tokio::spawn(run_body_fetcher(ctx.clone(), config, rx));
    let search = || {
        let (complete, found) = oneshot::channel();
        tx.try_send(PriorityFetchCmd::Search {
            tree: crate::search::parse("lunch").tree.unwrap(),
            cursor: ServerSearchCursor::default(),
            limit: 10,
            complete,
        })
        .unwrap();
        found
    };
    search().await.unwrap().unwrap();
    tokio::time::pause();
    server.dead.store(true, Ordering::SeqCst);

    ctx.pace.note_network_return();
    let found = search();
    server.asked_in_vain().await;
    tokio::time::advance(Duration::from_millis(5_100)).await;
    until(|| server.count("SELECT", Some(2)) > 0).await;
    at_this_moment(found).await.unwrap().unwrap();
    reader.abort();
}

#[tokio::test]
async fn an_account_that_checks_only_when_asked_is_left_alone() {
    let server = Server::start().await;
    let (kept, tx, actor) = started(&server, |settings| {
        settings.check_interval = crate::models::CheckInterval::Manual;
    })
    .await;
    tokio::time::pause();
    settle_with(&kept.1.db).await;
    let before = server.asked.lock().unwrap().len();
    tx.try_send(SyncCmd::NetworkBack).unwrap();
    settle().await;
    assert_eq!(server.asked.lock().unwrap().len(), before);
    tokio::time::resume();
    check_now(&tx).await.unwrap();
    actor.abort();
}

#[tokio::test]
async fn a_refused_sign_in_is_not_tried_again() {
    let (port, sign_ins) =
        refusing_server("NO [AUTHENTICATIONFAILED] Authentication failed.").await;
    let (_dir, ctx, config, _) = deleted_mail_context(port).await;
    let (tx, actor) = spawn_actor(&ctx, &config);
    let tries = || sign_ins.load(Ordering::SeqCst);
    tokio::time::pause();
    until(|| tries() == 1).await;
    settle_with(&ctx.db).await;
    for _ in 0..3 {
        tx.try_send(SyncCmd::NetworkBack).unwrap();
        settle().await;
    }
    assert_eq!(tries(), 1);
    // Someone who asks for a check still gets a try.
    tx.try_send(SyncCmd::SyncNow { complete: None }).unwrap();
    until(|| tries() == 2).await;
    actor.abort();
}

/// A wait the server named goes on when the network is back, and ends when
/// the device slept through it.
#[tokio::test]
async fn a_named_wait_counts_the_time_asleep() {
    let server = Server::start().await;
    let (_dir, ctx, config, _) = deleted_mail_context(server.port).await;
    tokio::time::pause();
    ctx.pace
        .account(config.id)
        .limited(&CoreError::RateLimited {
            service: "imap.example.test".into(),
            kind: crate::error::LimitKind::Requests,
            retry_after: Some(Duration::from_secs(3600)),
            detail: "wait an hour".into(),
        });
    let (tx, actor) = spawn_actor(&ctx, &config);
    settle_with(&ctx.db).await;
    tx.try_send(SyncCmd::NetworkBack).unwrap();
    settle().await;
    assert_eq!(server.count("LOGIN", None), 0);

    // Half of it asleep, a quarter awake.
    crate::net::sleep_for(Duration::from_secs(1800));
    tokio::time::advance(Duration::from_secs(900)).await;
    tx.try_send(SyncCmd::NetworkBack).unwrap();
    settle().await;
    assert_eq!(server.count("LOGIN", None), 0);

    crate::net::sleep_for(Duration::from_secs(1800));
    tx.try_send(SyncCmd::NetworkBack).unwrap();
    until(|| server.count("LOGIN", None) == 1).await;
    actor.abort();
}
