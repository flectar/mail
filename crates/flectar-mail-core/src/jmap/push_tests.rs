use super::*;
use crate::Core;
use crate::accounts::credentials::{self, DevelopmentFileCredentialStore, Slot};
use crate::config::Paths;
use crate::models::{
    AccountSettings, AuthKind, ConnectionSecurity, MailConnectionSettings, MailProtocol, Provider,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// What the open event source of a [`Server`] does next.
enum Next {
    Send(String),
    End,
    /// Ends the connection in the middle of a chunk.
    Break,
}

/// A stand-in JMAP server. Each GET of its event source stays open and
/// sends what the test says until the test ends it or the client goes. Any
/// other GET has its Session.
struct Server {
    origin: String,
    /// The head of each GET of the event source as it opens, in lowercase.
    opened: mpsc::UnboundedReceiver<String>,
    next: mpsc::UnboundedSender<Next>,
    /// Each time the client left an event source.
    left: mpsc::UnboundedReceiver<()>,
    /// What it answers any GET with instead, if anything. Nothing at all in
    /// it ends the connection.
    instead: Arc<Mutex<Option<&'static str>>>,
    /// How many GETs it answered that way.
    turned_away: Arc<AtomicUsize>,
    /// Whether an event source comes in chunks, whose end can be missing.
    chunked: Arc<AtomicBool>,
}

/// A Session for me@example.test, whose own account is "a1", which also
/// reaches the account "t1" shared with it, and whose server offers
/// contacts but not calendars.
fn session(origin: &str) -> Value {
    let mail = json!({
        "maxMailboxesPerEmail": null,
        "maxMailboxDepth": 10,
        "maxSizeMailboxName": 255,
        "maxSizeAttachmentsPerEmail": 50_000_000,
        "emailQuerySortOptions": ["receivedAt"],
        "mayCreateTopLevelMailbox": true
    });
    let submission = json!({ "maxDelayedSend": 0, "submissionExtensions": [] });
    let account = |name: &str, personal: bool| {
        json!({
            "name": name,
            "isPersonal": personal,
            "isReadOnly": false,
            "accountCapabilities": {
                "urn:ietf:params:jmap:mail": mail.clone(),
                "urn:ietf:params:jmap:submission": submission.clone(),
            },
        })
    };
    json!({
        "capabilities": {
            "urn:ietf:params:jmap:core": {
                "maxSizeUpload": 50_000_000,
                "maxConcurrentUpload": 4,
                "maxSizeRequest": 10_000_000,
                "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16,
                "maxObjectsInGet": 500,
                "maxObjectsInSet": 500,
                "collationAlgorithms": []
            },
            "urn:ietf:params:jmap:mail": mail,
            "urn:ietf:params:jmap:submission": submission,
            "urn:ietf:params:jmap:contacts": {},
        },
        "accounts": {
            "a1": account("me@example.test", true),
            "t1": account("team@example.test", false),
        },
        "primaryAccounts": {
            "urn:ietf:params:jmap:mail": "a1",
            "urn:ietf:params:jmap:submission": "a1",
        },
        "username": "me@example.test",
        "apiUrl": format!("{origin}/api"),
        "downloadUrl": format!("{origin}/download/{{accountId}}/{{blobId}}/{{name}}?accept={{type}}"),
        "uploadUrl": format!("{origin}/upload/{{accountId}}"),
        "eventSourceUrl": format!("{origin}/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"),
        "state": "session-1"
    })
}

async fn server() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (opened_tx, opened) = mpsc::unbounded_channel();
    let (next, nexts) = mpsc::unbounded_channel();
    let (left_tx, left) = mpsc::unbounded_channel();
    // One event source sends at a time, as a hub holds one.
    let nexts = Arc::new(tokio::sync::Mutex::new(nexts));
    let session = session(&origin).to_string();
    let instead = Arc::new(Mutex::new(None::<&'static str>));
    let turned_away = Arc::new(AtomicUsize::new(0));
    let chunked = Arc::new(AtomicBool::new(false));
    let (away, times) = (instead.clone(), turned_away.clone());
    let in_chunks = chunked.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (opened, left, nexts, session) = (
                opened_tx.clone(),
                left_tx.clone(),
                Arc::clone(&nexts),
                session.clone(),
            );
            let (away, times) = (away.clone(), times.clone());
            let chunks = in_chunks.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut read = BufReader::new(read);
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if read.read_line(&mut line).await.unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                let instead = *away.lock().unwrap();
                if let Some(instead) = instead {
                    let _ = write.write_all(instead.as_bytes()).await;
                    drop(write);
                    times.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                if !head.starts_with("GET /events") {
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{session}",
                        session.len()
                    );
                    let _ = write.write_all(response.as_bytes()).await;
                    return;
                }
                let _ = write
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                          Cache-Control: no-store\r\nConnection: close\r\n",
                    )
                    .await;
                let chunked = chunks.load(Ordering::SeqCst);
                let _ = write
                    .write_all(if chunked {
                        b"Transfer-Encoding: chunked\r\n\r\n"
                    } else {
                        b"\r\n"
                    })
                    .await;
                let mut nexts = nexts.lock().await;
                let _ = opened.send(head.to_lowercase());
                let mut rest = [0; 1];
                loop {
                    tokio::select! {
                        read = read.read(&mut rest) => if matches!(read, Ok(0) | Err(_)) {
                            let _ = left.send(());
                            return;
                        },
                        next = nexts.recv() => match next {
                            Some(Next::Send(event)) => {
                                if write.write_all(event.as_bytes()).await.is_err() {
                                    let _ = left.send(());
                                    return;
                                }
                            }
                            Some(Next::Break) => {
                                let _ = write.write_all(b"5\r\n").await;
                                return;
                            }
                            Some(Next::End) | None => return,
                        },
                    }
                }
            });
        }
    });
    Server {
        origin,
        opened,
        next,
        left,
        instead,
        turned_away,
        chunked,
    }
}

/// A push of changed states, with the event id `id` if any.
fn state(changed: Value, id: Option<&str>) -> String {
    let id = id.map(|id| format!("id: {id}\n")).unwrap_or_default();
    format!(
        "event: state\n{id}data: {}\n\n",
        json!({ "@type": "StateChange", "changed": changed })
    )
}

/// A core with the JMAP account me@example.test on the server at `origin`,
/// with its password.
async fn owner(directory: &tempfile::TempDir, origin: &str) -> (Core, i64) {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    let origin = origin.to_owned();
    let owner = core
        .db
        .write(move |conn| {
            repo::accounts::insert(
                conn,
                &repo::accounts::NewAccount {
                    email: "me@example.test",
                    display_name: None,
                    avatar_url: None,
                    provider: Provider::Generic,
                    auth_kind: AuthKind::Password,
                    mail_protocol: MailProtocol::Jmap,
                    username: "me@example.test",
                    jmap_url: &origin,
                    jmap_account_id: Some("a1"),
                    ews_url: "",
                    incoming_host: "",
                    incoming_port: 0,
                    smtp_host: "",
                    smtp_port: 0,
                },
                &AccountSettings::new(MailConnectionSettings::new(
                    ConnectionSecurity::Tls,
                    ConnectionSecurity::Tls,
                )),
            )
        })
        .await
        .unwrap();
    credentials::store_async(
        core.credentials.clone(),
        owner,
        Slot::Password,
        "secret".into(),
    )
    .await
    .unwrap();
    (core, owner)
}

async fn soon<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("nothing came in time")
}

/// Whether `listener` hears nothing for a while.
async fn hears_nothing(listener: &mut Listener) -> bool {
    tokio::time::timeout(Duration::from_millis(300), listener.next())
        .await
        .is_err()
}

fn changed_accounts(heard: Option<Heard>) -> Vec<String> {
    let changes = match heard {
        Some(Heard::Changed(changes)) => changes,
        other => panic!("not a change: {other:?}"),
    };
    let mut accounts = changes.changed_accounts().cloned().collect::<Vec<_>>();
    accounts.sort();
    accounts
}

/// The workers of an account and of a shared mailbox it opens hear every
/// change over one connection, which goes once neither listens.
#[tokio::test]
async fn one_connection_carries_the_pushes_of_a_sign_in() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    let (core, owner) = owner(&directory, &server.origin).await;
    let ctx = core.sync_ctx();
    let mut account = ctx.push_hubs.listen(&ctx, owner);
    let mut shared = ctx.push_hubs.listen(&ctx, owner);

    // It's kept open and pinged every half minute, for mail and the
    // contacts the server offers.
    let head = soon(server.opened.recv()).await.unwrap();
    assert!(
        head.starts_with(
            "get /events?types=email,mailbox,emailsubmission,addressbook,contactcard&closeafter=no&ping=30 "
        ),
        "{head}"
    );
    assert!(head.contains("accept: text/event-stream"), "{head}");
    assert!(!head.contains("last-event-id"), "{head}");
    for listener in [&mut account, &mut shared] {
        assert!(matches!(
            soon(listener.next()).await,
            Some(Heard::Opened { .. })
        ));
    }

    // Pings and blank lines tell of nothing.
    server
        .next
        .send(Next::Send(
            ": keep open\n\nevent: ping\ndata: {\"interval\": 30}\n\n".into(),
        ))
        .unwrap();
    server
        .next
        .send(Next::Send(state(
            json!({"a1": {"Email": "s1"}, "t1": {"Mailbox": "s2"}}),
            None,
        )))
        .unwrap();
    for listener in [&mut account, &mut shared] {
        assert_eq!(changed_accounts(soon(listener.next()).await), ["a1", "t1"]);
    }

    // Another listener shares it too, and it goes with the last of them.
    let third = ctx.push_hubs.listen(&ctx, owner);
    drop((account, shared, third));
    soon(server.left.recv()).await.unwrap();
    assert!(server.opened.try_recv().is_err());
}

/// A connection that ends after it lasted opens again at once, and tells its
/// listeners, which may have missed changes meanwhile.
#[tokio::test]
async fn a_connection_that_ends_opens_again_and_says_so() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    let (core, owner) = owner(&directory, &server.origin).await;
    let mut ctx = core.sync_ctx();
    ctx.push_hubs = Arc::new(PushHubs::with_times(Times {
        lasted: Duration::ZERO,
        ..Times::default()
    }));
    let mut listener = ctx.push_hubs.listen(&ctx, owner);
    soon(server.opened.recv()).await.unwrap();
    let Some(Heard::Opened { at: first }) = soon(listener.next()).await else {
        panic!("not opened");
    };

    server
        .next
        .send(Next::Send(state(json!({"a1": {"Email": "s1"}}), Some("7"))))
        .unwrap();
    assert_eq!(changed_accounts(soon(listener.next()).await), ["a1"]);
    server.next.send(Next::End).unwrap();

    // It asks for what changed since the last change it heard, for a server
    // that keeps event ids.
    let head = soon(server.opened.recv()).await.unwrap();
    assert!(head.contains("closeafter=no"), "{head}");
    assert!(head.contains("last-event-id: 7"), "{head}");
    let Some(Heard::Opened { at: again }) = soon(listener.next()).await else {
        panic!("not opened again");
    };
    assert!(again > first);
}

/// A connection that the server ends soon after it opened, after a change or
/// not, opens again only after a wait, as after a failure, and tells its
/// listeners.
#[tokio::test]
async fn a_connection_that_ends_at_once_opens_again_later() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    let (core, owner) = owner(&directory, &server.origin).await;
    let ctx = core.sync_ctx();
    let mut listener = ctx.push_hubs.listen(&ctx, owner);
    soon(server.opened.recv()).await.unwrap();
    let Some(Heard::Opened { at: first }) = soon(listener.next()).await else {
        panic!("not opened");
    };

    server
        .next
        .send(Next::Send(state(json!({"a1": {"Email": "s1"}}), None)))
        .unwrap();
    server.next.send(Next::End).unwrap();
    assert_eq!(changed_accounts(soon(listener.next()).await), ["a1"]);
    soon(server.opened.recv()).await.unwrap();
    let Some(Heard::Opened { at: again }) = soon(listener.next()).await else {
        panic!("not opened again");
    };
    // The first wait after a failure, less a quarter at most.
    assert!(again.duration_since(first) >= Duration::from_millis(750));
}

/// RFC 8620 has a client ask the server to end each connection after a
/// change when pings don't arrive, as behind a proxy that holds what the
/// server sends until the end. Once pings arrive as sent, it stays open
/// again.
#[tokio::test]
async fn a_silent_connection_ends_after_each_change() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    let (core, owner) = owner(&directory, &server.origin).await;
    let mut ctx = core.sync_ctx();
    ctx.push_hubs = Arc::new(PushHubs::with_times(Times {
        silence: Some(Duration::from_secs(1)),
        lasted: Duration::ZERO,
        held: Duration::from_millis(250),
    }));
    let mut listener = ctx.push_hubs.listen(&ctx, owner);
    let head = soon(server.opened.recv()).await.unwrap();
    assert!(head.contains("closeafter=no"), "{head}");
    assert!(matches!(
        soon(listener.next()).await,
        Some(Heard::Opened { .. })
    ));

    // Nothing arrives: the next connection is asked to end after a change.
    let head = soon(server.opened.recv()).await.unwrap();
    assert!(head.contains("closeafter=state"), "{head}");
    assert!(matches!(
        soon(listener.next()).await,
        Some(Heard::Opened { .. })
    ));

    // A connection that ended after a change opens again at once, and
    // missed nothing but what changed in that moment, so it says nothing.
    server
        .next
        .send(Next::Send(state(json!({"t1": {"Email": "s1"}}), None)))
        .unwrap();
    server.next.send(Next::End).unwrap();
    assert_eq!(changed_accounts(soon(listener.next()).await), ["t1"]);
    let head = soon(server.opened.recv()).await.unwrap();
    assert!(head.contains("closeafter=state"), "{head}");
    assert!(hears_nothing(&mut listener).await);

    // Pings that come with the change, as a proxy that held them lets them
    // through, show nothing.
    let ping = "event: ping\ndata: {\"interval\": 30}\n\n";
    server
        .next
        .send(Next::Send(
            ping.to_owned() + &state(json!({"a1": {"Email": "s2"}}), None),
        ))
        .unwrap();
    server.next.send(Next::End).unwrap();
    assert_eq!(changed_accounts(soon(listener.next()).await), ["a1"]);
    let head = soon(server.opened.recv()).await.unwrap();
    assert!(head.contains("closeafter=state"), "{head}");
    assert!(hears_nothing(&mut listener).await);

    // Pings that come a while before show nothing holds them back.
    server.next.send(Next::Send(ping.to_owned())).unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    server
        .next
        .send(Next::Send(state(json!({"a1": {"Email": "s3"}}), None)))
        .unwrap();
    server.next.send(Next::End).unwrap();
    assert_eq!(changed_accounts(soon(listener.next()).await), ["a1"]);
    let head = soon(server.opened.recv()).await.unwrap();
    assert!(head.contains("closeafter=no"), "{head}");
    assert!(hears_nothing(&mut listener).await);
}

/// After the server refused the sign-in, the hub waits as the account's
/// other work in the background does, and asks nothing.
#[tokio::test]
async fn a_refused_sign_in_holds_the_connection() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    let (core, owner) = owner(&directory, &server.origin).await;
    let ctx = core.sync_ctx();
    ctx.pace.account(owner).sign_in_refused();
    let mut listener = ctx.push_hubs.listen(&ctx, owner);
    assert!(hears_nothing(&mut listener).await);
    assert!(server.opened.try_recv().is_err());
}

/// Once the network is back, a connection that lives shows it by its next
/// ping, and a dead one is replaced when that is overdue.
#[tokio::test]
async fn once_the_network_is_back_the_next_ping_is_waited_for() {
    use crate::sync::outage::{settle, until};
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    let (core, owner) = owner(&directory, &server.origin).await;
    let ctx = core.sync_ctx();
    let mut listener = ctx.push_hubs.listen(&ctx, owner);
    soon(server.opened.recv()).await.unwrap();
    soon(listener.next()).await.unwrap();
    let ping = "event: ping\ndata: {\"interval\": 30}\n\n";
    server.next.send(Next::Send(ping.into())).unwrap();
    tokio::time::pause();
    settle().await;

    ctx.pace.note_return(owner);
    settle().await;
    tokio::time::advance(Duration::from_secs(30)).await;
    server.next.send(Next::Send(ping.into())).unwrap();
    settle().await;
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    assert!(server.opened.is_empty());

    ctx.pace.note_return(owner);
    settle().await;
    tokio::time::advance(Duration::from_secs(36)).await;
    until(|| !server.left.is_empty()).await;
}

impl Server {
    fn answers_instead(&self, answer: Option<&'static str>) {
        *self.instead.lock().unwrap() = answer;
    }

    fn turned_away(&self) -> usize {
        self.turned_away.load(Ordering::SeqCst)
    }
}

/// Ends the connection without an answer, as a server does that restarts.
const NOTHING: &str = "";
const BAD_GATEWAY: &str =
    "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const UNAVAILABLE: &str =
    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const FORBIDDEN: &str = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const RETRY_LATER: &str = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 600\r\n\
                           Content-Length: 0\r\nConnection: close\r\n\r\n";

/// A hub whose server answers with `answer` until it waits for a while, with
/// the clock paused.
async fn waiting_after(
    directory: &tempfile::TempDir,
    answer: &'static str,
) -> (Core, SyncCtx, i64, Server, Listener) {
    use crate::sync::outage::settle_with;
    let server = server().await;
    let (core, owner) = owner(directory, &server.origin).await;
    let ctx = core.sync_ctx();
    server.answers_instead(Some(answer));
    tokio::time::pause();
    let listener = ctx.push_hubs.listen(&ctx, owner);
    crate::sync::outage::until(|| server.turned_away() > 0).await;
    settle_with(&ctx.db).await;
    // Each time past a wait, the last of which is over a minute.
    for _ in 0..8 {
        tokio::time::advance(Duration::from_secs(70)).await;
        settle_with(&ctx.db).await;
    }
    (core, ctx, owner, server, listener)
}

/// A check that reached the server ends the wait after one that couldn't be
/// reached, and the listeners hear that the connection opened.
#[tokio::test]
async fn a_check_that_reaches_the_server_ends_the_wait() {
    use crate::sync::outage::{at_this_moment, until};
    for answer in [NOTHING, BAD_GATEWAY, UNAVAILABLE] {
        let directory = tempfile::tempdir().unwrap();
        let (_core, ctx, owner, server, mut listener) = waiting_after(&directory, answer).await;
        server.answers_instead(None);
        assert!(server.opened.is_empty(), "it didn't wait");

        ctx.push_hubs.reached(owner);
        until(|| !server.opened.is_empty()).await;
        assert!(matches!(
            at_this_moment(listener.next()).await,
            Some(Heard::Opened { .. })
        ));
        tokio::time::resume();
    }
}

/// When push alone fails, though the checks go through, they bring one
/// attempt forward and leave the next to its time.
#[tokio::test]
async fn checks_bring_only_one_attempt_forward() {
    use crate::sync::outage::{settle_with, until};
    let directory = tempfile::tempdir().unwrap();
    let (_core, ctx, owner, server, _listener) = waiting_after(&directory, BAD_GATEWAY).await;
    let before = server.turned_away();
    ctx.push_hubs.reached(owner);
    until(|| server.turned_away() > before).await;
    settle_with(&ctx.db).await;

    let after = server.turned_away();
    for _ in 0..3 {
        ctx.push_hubs.reached(owner);
        settle_with(&ctx.db).await;
    }
    assert_eq!(server.turned_away(), after);

    // It still comes in its time.
    server.answers_instead(None);
    tokio::time::advance(Duration::from_secs(6 * 60)).await;
    until(|| !server.opened.is_empty()).await;
}

/// A server that turned push down, or named a wait, isn't asked again
/// because a check went through.
#[tokio::test]
async fn a_check_leaves_the_wait_after_a_refusal() {
    use crate::sync::outage::settle_with;
    for answer in [FORBIDDEN, NOT_FOUND, RETRY_LATER] {
        let directory = tempfile::tempdir().unwrap();
        let (_core, ctx, owner, server, _listener) = waiting_after(&directory, answer).await;
        let before = server.turned_away();
        for _ in 0..3 {
            ctx.push_hubs.reached(owner);
            settle_with(&ctx.db).await;
        }
        assert_eq!(server.turned_away(), before, "{answer}");
        tokio::time::resume();
    }
}

/// Nor is one whose connections end soon after they open.
#[tokio::test]
async fn a_check_leaves_the_wait_after_a_connection_that_ended_soon() {
    use crate::sync::outage::{settle_with, until};
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    let (core, owner) = owner(&directory, &server.origin).await;
    let ctx = core.sync_ctx();
    tokio::time::pause();
    let _listener = ctx.push_hubs.listen(&ctx, owner);
    let ping = "event: ping\ndata: {\"interval\": 30}\n\n";
    // The end alone, and after a ping.
    for said in ["", ping] {
        until(|| !server.opened.is_empty()).await;
        server.opened.try_recv().unwrap();
        server.next.send(Next::Send(said.into())).unwrap();
        server.next.send(Next::End).unwrap();
        settle_with(&ctx.db).await;
        for _ in 0..3 {
            ctx.push_hubs.reached(owner);
            settle_with(&ctx.db).await;
        }
        assert!(server.opened.is_empty(), "after {said:?}");
        tokio::time::advance(Duration::from_secs(10)).await;
    }
}

/// Nor is one whose connections break after a while with nothing sent, as at
/// a proxy's time limit. Each that opens brings a check, which must not open
/// the next at once.
#[tokio::test]
async fn a_check_leaves_the_wait_after_a_connection_that_broke() {
    use crate::sync::outage::{settle_with, until};
    let directory = tempfile::tempdir().unwrap();
    let mut server = server().await;
    server.chunked.store(true, Ordering::SeqCst);
    let (core, owner) = owner(&directory, &server.origin).await;
    let ctx = core.sync_ctx();
    tokio::time::pause();
    let mut listener = ctx.push_hubs.listen(&ctx, owner);
    until(|| !server.opened.is_empty()).await;
    server.opened.try_recv().unwrap();
    settle_with(&ctx.db).await;
    assert!(matches!(
        crate::sync::outage::at_this_moment(listener.next()).await,
        Some(Heard::Opened { .. })
    ));
    ctx.push_hubs.reached(owner);
    tokio::time::advance(Duration::from_secs(40)).await;
    settle_with(&ctx.db).await;
    assert!(server.opened.is_empty() && server.left.is_empty());

    server.next.send(Next::Break).unwrap();
    settle_with(&ctx.db).await;
    assert!(server.opened.is_empty(), "opened again at once");
    // It opens again in its time.
    tokio::time::advance(Duration::from_secs(10)).await;
    until(|| !server.opened.is_empty()).await;
}
