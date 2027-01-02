//! The IDLE signal of a Gmail account against a local IMAP server.
use super::*;
use crate::models::CheckInterval;
use crate::sync::gmail::tests::gmail_account;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const CERT: &str = include_str!("../../../tests/fixtures/tls/server.pem");
const KEY: &str = include_str!("../../../tests/fixtures/tls/server-key.pem");

/// Short waits, so a test takes a second or two.
const FAST: Timing = Timing {
    debounce: Duration::from_millis(500),
    renew: Duration::from_secs(60),
    steady: Duration::from_secs(60),
    reconnect: Duration::from_millis(100),
    failed_first: Duration::from_millis(200),
    failed_most: Duration::from_secs(1),
    refused_first: Duration::from_secs(20),
    refused_most: Duration::from_secs(60),
};

/// What the server sends for a command.
type Answers = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// What a client did on the local server.
#[derive(Default)]
struct Seen {
    /// Every line each client sent, without its tag, in order.
    commands: Vec<String>,
    connections: usize,
    /// The server closes this many of the first connections at once.
    turn_away: usize,
    /// The first connection goes unanswered from now on, as one from before
    /// a sleep does.
    dead: bool,
    /// The server keeps its answer to EXAMINE back while this is true.
    hold_examine: bool,
    /// What the server sends for a command before it says OK, for those
    /// that the Inbox's tests don't need.
    answer: Option<Answers>,
}

/// A local IMAP server with Gmail's Inbox. Lines sent on the returned
/// sender go to the client that waits in IDLE; `DROP` ends its connection.
pub(in crate::sync::gmail) struct Server {
    port: u16,
    seen: Arc<Mutex<Seen>>,
    push: mpsc::UnboundedSender<String>,
}

impl Server {
    /// `refuse` turns every sign-in down, as Gmail does when IMAP is off.
    pub(in crate::sync::gmail) async fn start(refuse: bool) -> Self {
        Self::answering(refuse.then_some("[AUTHENTICATIONFAILED] Invalid credentials (Failure)"))
            .await
    }

    /// As [`Self::start`], and turns every sign-in down with the words of
    /// `refusal`, if any.
    async fn answering(refusal: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (push, pushes) = mpsc::unbounded_channel::<String>();
        let pushes = Arc::new(tokio::sync::Mutex::new(pushes));
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap()],
            PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap(),
        )
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let kept = seen.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                {
                    let mut seen = kept.lock().unwrap();
                    seen.connections += 1;
                    if seen.connections <= seen.turn_away {
                        continue;
                    }
                }
                let (acceptor, seen, pushes) = (acceptor.clone(), kept.clone(), pushes.clone());
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let _ = serve(BufReader::new(tls), refusal, seen, pushes).await;
                });
            }
        });
        Self { port, seen, push }
    }

    pub(in crate::sync::gmail) fn answer_with(
        &self,
        answer: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) {
        self.seen.lock().unwrap().answer = Some(Arc::new(answer));
    }

    pub(in crate::sync::gmail) fn endpoint(&self) -> Endpoint {
        Endpoint {
            host: "127.0.0.1",
            port: self.port,
            trusted_certificate_pem: CERT,
        }
    }

    pub(in crate::sync::gmail) fn commands(&self) -> Vec<String> {
        self.seen.lock().unwrap().commands.clone()
    }

    fn connections(&self) -> usize {
        self.seen.lock().unwrap().connections
    }

    /// How many times a client started IDLE.
    fn idles(&self) -> usize {
        self.commands()
            .iter()
            .filter(|line| *line == "IDLE")
            .count()
    }

    /// Wait until a client waits in IDLE for the `nth` time.
    async fn idling(&self, nth: usize) {
        use crate::sync::outage::{A_LONG_TIME, some_turns};
        let waited = tokio::time::timeout(A_LONG_TIME, async {
            while self.idles() < nth {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        waited
            .await
            .unwrap_or_else(|_| panic!("no IDLE {nth}: {:?}", self.commands()));
        // The client reads the continuation before it waits.
        tokio::time::sleep(Duration::from_millis(100)).await;
        some_turns().await;
    }

    fn send(&self, line: &str) {
        self.push.send(line.to_owned()).unwrap();
    }
}

async fn serve(
    mut stream: BufReader<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>,
    refusal: Option<&'static str>,
    seen: Arc<Mutex<Seen>>,
    pushes: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<String>>>,
) -> std::io::Result<()> {
    stream
        .write_all(b"* OK [CAPABILITY IMAP4rev1 IDLE AUTH=XOAUTH2] Gimap ready\r\n")
        .await?;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap_or(("", ""));
        let tag = tag.to_owned();
        seen.lock().unwrap().commands.push(command.to_owned());
        let verb = command.split(' ').next().unwrap_or_default();
        let answer = match verb {
            "AUTHENTICATE" => {
                stream.write_all(b"+ \r\n").await?;
                let mut response = String::new();
                stream.read_line(&mut response).await?;
                if let Some(words) = refusal {
                    format!("{tag} NO {words}\r\n")
                } else {
                    format!("{tag} OK me@gmail.example authenticated (Success)\r\n")
                }
            }
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE ID\r\n{tag} OK Success\r\n"),
            "ID" => format!("* ID (\"name\" \"GImap\")\r\n{tag} OK Success\r\n"),
            "EXAMINE" => {
                while seen.lock().unwrap().hold_examine {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                format!(
                    "* FLAGS (\\Seen)\r\n* OK [PERMANENTFLAGS ()] Flags permitted.\r\n\
                     * OK [UIDVALIDITY 3] UIDs valid.\r\n* 3 EXISTS\r\n* 0 RECENT\r\n\
                     * OK [UIDNEXT 4] Predicted next UID.\r\n{tag} OK [READ-ONLY] INBOX selected. (Success)\r\n"
                )
            }
            "IDLE" => {
                stream.write_all(b"+ idling\r\n").await?;
                let mut pushes = pushes.lock().await;
                loop {
                    let mut done = String::new();
                    tokio::select! {
                        read = stream.read_line(&mut done) => {
                            if read? == 0 {
                                return Ok(());
                            }
                            if seen.lock().unwrap().dead {
                                seen.lock().unwrap().dead = false;
                                std::future::pending::<()>().await;
                            }
                            seen.lock().unwrap().commands.push(done.trim_end().to_owned());
                            break;
                        }
                        push = pushes.recv() => match push.as_deref() {
                            Some("DROP") | None => return Ok(()),
                            Some(push) => stream.write_all(format!("{push}\r\n").as_bytes()).await?,
                        },
                    }
                }
                format!("{tag} OK IDLE terminated (Success)\r\n")
            }
            "LOGOUT" => {
                let bye = format!("* BYE LOGOUT Requested\r\n{tag} OK 73 good day (Success)\r\n");
                stream.write_all(bye.as_bytes()).await?;
                return Ok(());
            }
            _ => {
                let answer = seen.lock().unwrap().answer.clone();
                match answer.and_then(|answer| answer(command)) {
                    Some(lines) => {
                        stream.write_all(&lines).await?;
                        format!("{tag} OK Success\r\n")
                    }
                    None => format!("{tag} BAD Unknown command\r\n"),
                }
            }
        };
        stream.write_all(answer.as_bytes()).await?;
    }
}

/// An account that has a token.
pub(in crate::sync::gmail) async fn with_token() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let (dir, ctx, mut config) = gmail_account().await;
    ctx.tokens
        .store_initial(
            config.id,
            "access".into(),
            Some(3600),
            Some("refresh".into()),
            "client".into(),
            None,
        )
        .await
        .unwrap();
    config.email = "me@gmail.example".into();
    config.username = "me@gmail.example".into();
    (dir, ctx, config)
}

/// A started signal and what it tells the sync.
struct Signal {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    settings: watch::Sender<AccountSettings>,
    signed_in: watch::Sender<bool>,
    in_front: watch::Sender<bool>,
    wakes: mpsc::Receiver<()>,
    returns: pacing::Pace,
    task: tokio::task::JoinHandle<()>,
}

impl Signal {
    /// The signal of a Gmail account whose IMAP server is `server`, with
    /// `change` made to its settings, once a pass reached Gmail.
    async fn start(server: &Server, change: impl FnOnce(&mut AccountSettings)) -> Self {
        Self::start_with(server, change, true, FAST).await
    }

    /// As [`Self::start`], while the app isn't in front: a check in the
    /// background started the account.
    async fn start_behind(server: &Server) -> Self {
        Self::start_at(server, |_| {}, true, false, FAST).await
    }

    async fn start_with(
        server: &Server,
        change: impl FnOnce(&mut AccountSettings),
        signed_in: bool,
        timing: Timing,
    ) -> Self {
        Self::start_at(server, change, signed_in, true, timing).await
    }

    async fn start_at(
        server: &Server,
        change: impl FnOnce(&mut AccountSettings),
        signed_in: bool,
        in_front: bool,
        timing: Timing,
    ) -> Self {
        let (dir, ctx, mut config) = with_token().await;
        // The signal ignores the servers that the account stores.
        config.incoming_host = "127.0.0.1".into();
        config.incoming_port = 1;
        change(&mut config.settings);
        let endpoint = server.endpoint();
        let (settings, settings_rx) = watch::channel(config.settings.clone());
        let (signed_in, signed_in_rx) = watch::channel(signed_in);
        let (in_front, in_front_rx) = watch::channel(in_front);
        let (wake, wakes) = mpsc::channel(8);
        let returns = pacing::Pace::default();
        let actor = Actor {
            wake,
            signed_in: signed_in_rx,
            in_front: in_front_rx,
            catch_up: false,
            returned: returns.returned(1),
            back: false,
        };
        let task = tokio::spawn(run_with(
            ctx.clone(),
            config,
            settings_rx,
            actor,
            endpoint,
            timing,
        ));
        Self {
            _dir: dir,
            ctx,
            settings,
            signed_in,
            in_front,
            wakes,
            returns,
            task,
        }
    }

    /// How many times the signal woke the sync in `within`.
    async fn wakes_in(&mut self, within: Duration) -> usize {
        let mut count = 0;
        let until = Instant::now() + within;
        while let Ok(Some(())) = tokio::time::timeout_at(until, self.wakes.recv()).await {
            count += 1;
        }
        count
    }

    fn change(&self, change: impl FnOnce(&mut AccountSettings)) {
        self.settings.send_modify(change);
    }
}

/// The client only signed in, opened the Inbox read-only and waited: it
/// never read or changed mail.
fn assert_read_only(commands: &[String]) {
    const ALLOWED: [&str; 7] = [
        "AUTHENTICATE",
        "CAPABILITY",
        "ID",
        "EXAMINE",
        "IDLE",
        "DONE",
        "LOGOUT",
    ];
    for command in commands {
        let verb = command.split(' ').next().unwrap_or_default();
        assert!(ALLOWED.contains(&verb), "{command} in {commands:?}");
    }
    assert!(
        commands
            .iter()
            .any(|command| command == "EXAMINE INBOX" || command == "EXAMINE \"INBOX\""),
        "{commands:?}"
    );
}

#[tokio::test]
async fn new_mail_in_the_inbox_wakes_the_sync_once() {
    let server = Server::start(false).await;
    let mut signal = Signal::start(&server, |_| {}).await;
    server.idling(1).await;
    assert_eq!(signal.wakes_in(Duration::from_millis(300)).await, 0);

    server.send("* 4 EXISTS");
    assert_eq!(signal.wakes_in(Duration::from_secs(2)).await, 1);
    // It waits in IDLE again for the next mail.
    server.idling(2).await;
    server.send("* 5 EXISTS");
    assert_eq!(signal.wakes_in(Duration::from_secs(2)).await, 1);

    assert_eq!(server.connections(), 1);
    assert_read_only(&server.commands());
    signal.task.abort();
}

#[tokio::test]
async fn a_burst_of_changes_wakes_the_sync_once() {
    let server = Server::start(false).await;
    // A long debounce, so that a slow computer still sends the three pushes
    // before it ends.
    let timing = Timing {
        debounce: Duration::from_secs(3),
        ..FAST
    };
    let mut signal = Signal::start_with(&server, |_| {}, true, timing).await;
    server.idling(1).await;

    // New mail, a message deleted and one read elsewhere, 100 ms apart.
    for (nth, push) in ["* 4 EXISTS", "* 2 EXPUNGE", "* 3 FETCH (FLAGS (\\Seen))"]
        .into_iter()
        .enumerate()
    {
        server.idling(nth + 1).await;
        server.send(push);
    }
    assert_eq!(signal.wakes_in(Duration::from_secs(5)).await, 1);
    assert_read_only(&server.commands());
    signal.task.abort();
}

#[tokio::test]
async fn push_off_or_manual_checks_open_no_connection_until_push_is_on() {
    let server = Server::start(false).await;
    let mut off = Signal::start(&server, |settings| settings.push = false).await;
    let mut manual = Signal::start(&server, |settings| {
        settings.check_interval = CheckInterval::Manual;
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.connections(), 0);

    // The setting applies at once, as for IMAP accounts.
    off.change(|settings| settings.push = true);
    server.idling(1).await;
    assert_eq!(server.connections(), 1);
    off.change(|settings| settings.push = false);
    logged_out(&server, 1).await;
    server.send("* 4 EXISTS");
    assert_eq!(off.wakes_in(Duration::from_secs(1)).await, 0);
    assert_eq!(manual.wakes_in(Duration::ZERO).await, 0);
    assert_eq!(server.connections(), 1);
    off.task.abort();
    manual.task.abort();
}

#[tokio::test]
async fn nothing_connects_before_the_sync_reached_gmail() {
    let server = Server::start(false).await;
    let signal = Signal::start_with(&server, |_| {}, false, FAST).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.connections(), 0);
    signal.signed_in.send_replace(true);
    server.idling(1).await;
    signal.task.abort();
}

/// Wait until a client sent `LOGOUT` for the `nth` time.
async fn logged_out(server: &Server, nth: usize) {
    let waited = tokio::time::timeout(Duration::from_secs(5), async {
        while server
            .commands()
            .iter()
            .filter(|line| *line == "LOGOUT")
            .count()
            < nth
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    waited
        .await
        .unwrap_or_else(|_| panic!("no LOGOUT {nth}: {:?}", server.commands()));
}

#[tokio::test]
async fn the_connection_stays_closed_while_the_account_needs_a_new_sign_in() {
    let server = Server::start(false).await;
    let mut signal = Signal::start(&server, |_| {}).await;
    server.idling(1).await;
    // The sync found that the account needs a new sign-in.
    signal.signed_in.send_replace(false);
    logged_out(&server, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.connections(), 1);
    assert_eq!(signal.wakes_in(Duration::ZERO).await, 0);
    // Signed in again, it waits for new mail again.
    signal.signed_in.send_replace(true);
    server.idling(2).await;
    assert_eq!(server.connections(), 2);
    server.send("* 4 EXISTS");
    assert_eq!(signal.wakes_in(Duration::from_secs(2)).await, 1);
    assert_read_only(&server.commands());
    signal.task.abort();
}

#[tokio::test]
async fn the_connection_waits_until_the_app_is_in_front() {
    let server = Server::start(false).await;
    // A check in the background reached Gmail, with no window.
    let mut signal = Signal::start_behind(&server).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.connections(), 0);

    // The same worker connects once the app comes to the front, and checks
    // for the mail that came in before.
    signal.in_front.send_replace(true);
    server.idling(1).await;
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 1);

    // The connection closes when the app leaves the front, and comes back
    // with it.
    signal.in_front.send_replace(false);
    logged_out(&server, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.connections(), 1);
    assert_eq!(signal.wakes_in(Duration::ZERO).await, 0);
    signal.in_front.send_replace(true);
    server.idling(2).await;
    assert_eq!(server.connections(), 2);
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 1);
    assert_read_only(&server.commands());
    signal.task.abort();
}

#[tokio::test]
async fn a_return_to_the_front_does_not_try_a_refused_sign_in_again() {
    let server = Server::start(true).await;
    let signal = Signal::start(&server, |_| {}).await;
    let refused = tokio::time::timeout(Duration::from_secs(5), async {
        while server.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    refused.await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    for in_front in [false, true] {
        signal.in_front.send_replace(in_front);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(server.connections(), 1);
    signal.task.abort();
}

#[tokio::test]
async fn a_return_during_the_wait_after_a_failure_catches_up() {
    let server = Server::start(false).await;
    server.seen.lock().unwrap().turn_away = 1;
    let timing = Timing {
        failed_first: Duration::from_secs(3),
        failed_most: Duration::from_secs(3),
        ..FAST
    };
    let mut signal = Signal::start_with(&server, |_| {}, true, timing).await;
    let failed = tokio::time::timeout(Duration::from_secs(5), async {
        while server.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    failed.await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The app leaves and returns while the task waits to connect again.
    for in_front in [false, true] {
        signal.in_front.send_replace(in_front);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(server.connections(), 1);
    server.idling(1).await;
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 1);
    signal.task.abort();
}

#[tokio::test]
async fn a_return_before_the_first_connection_catches_up() {
    let server = Server::start(false).await;
    let mut signal = Signal::start_with(&server, |_| {}, false, FAST).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The first pass reaches Gmail while the app is away.
    signal.in_front.send_replace(false);
    tokio::time::sleep(Duration::from_millis(100)).await;
    signal.signed_in.send_replace(true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.connections(), 0);
    signal.in_front.send_replace(true);
    server.idling(1).await;
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 1);
    signal.task.abort();
}

#[tokio::test]
async fn an_absence_that_ends_before_the_task_sees_it_catches_up() {
    let server = Server::start(false).await;
    let mut signal = Signal::start(&server, |_| {}).await;
    server.idling(1).await;
    // Both changes come while the task waits in IDLE, before it runs again.
    signal.in_front.send_replace(false);
    signal.in_front.send_replace(true);
    server.idling(2).await;
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 1);
    assert_eq!(server.connections(), 1);
    signal.task.abort();
}

#[tokio::test]
async fn an_absence_while_the_connection_opens_catches_up() {
    let server = Server::start(false).await;
    server.seen.lock().unwrap().hold_examine = true;
    let mut signal = Signal::start(&server, |_| {}).await;
    let opening = tokio::time::timeout(Duration::from_secs(5), async {
        while !server
            .commands()
            .iter()
            .any(|line| line.starts_with("EXAMINE"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    opening.await.unwrap();
    // The app leaves and returns before the connection is ready.
    signal.in_front.send_replace(false);
    signal.in_front.send_replace(true);
    server.seen.lock().unwrap().hold_examine = false;
    server.idling(1).await;
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 1);
    assert_eq!(server.connections(), 1);
    signal.task.abort();
}

#[tokio::test]
async fn a_refused_sign_in_leaves_the_interval_checks_with_no_error() {
    let server = Server::start(true).await;
    let mut signal = Signal::start(&server, |_| {}).await;
    let mut bus = signal.ctx.bus.subscribe();
    let tried = tokio::time::timeout(Duration::from_secs(5), async {
        while !server
            .commands()
            .iter()
            .any(|line| line.starts_with("AUTHENTICATE"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    tried.await.unwrap();
    // No second sign-in soon after a refused one, and nothing for the sync.
    assert_eq!(signal.wakes_in(Duration::from_secs(1)).await, 0);
    assert_eq!(server.connections(), 1);
    assert!(
        !server
            .commands()
            .iter()
            .any(|line| line.starts_with("EXAMINE")),
        "{:?}",
        server.commands()
    );
    // The account shows no error: it checks at its interval as before.
    assert!(bus.try_recv().is_err());
    let error = signal
        .ctx
        .db
        .read(|conn| {
            conn.query_row("SELECT sync_error FROM accounts WHERE id = 1", [], |row| {
                row.get::<_, Option<String>>(0)
            })
            .map_err(Into::into)
        })
        .await
        .unwrap();
    assert_eq!(error, None);
    signal.task.abort();
}

#[tokio::test]
async fn a_dropped_connection_comes_back_and_catches_up() {
    let server = Server::start(false).await;
    let mut signal = Signal::start(&server, |_| {}).await;
    server.idling(1).await;
    server.send("DROP");
    server.idling(2).await;
    assert_eq!(server.connections(), 2);
    // Mail may have come in while no connection waited for it.
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 1);
    assert_read_only(&server.commands());
    signal.task.abort();
}

#[tokio::test]
async fn the_connection_closes_when_the_sync_ends() {
    let server = Server::start(false).await;
    let signal = Signal::start(&server, |_| {}).await;
    server.idling(1).await;
    // The sync drops what tells that it is signed in as it ends.
    drop(signal.signed_in);
    tokio::time::timeout(Duration::from_secs(5), signal.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.commands().last().unwrap(), "LOGOUT");
}

#[test]
fn waits_after_failures_grow_to_a_limit() {
    let mut failures = 0;
    let waits: Vec<_> = (0..8)
        .map(|_| retry_wait(TIMING.failed_first, TIMING.failed_most, &mut failures))
        .map(|wait| wait.as_secs())
        .collect();
    // No longer than an IMAP account waits.
    assert_eq!(waits, [30, 60, 120, 240, 300, 300, 300, 300]);
    let mut refusals = 0;
    let waits: Vec<_> = (0..8)
        .map(|_| retry_wait(TIMING.refused_first, TIMING.refused_most, &mut refusals))
        .map(|wait| wait.as_secs() / 60)
        .collect();
    assert_eq!(waits, [5, 10, 20, 40, 80, 160, 300, 300]);
    // IDLE starts again before servers may end it.
    assert!(TIMING.renew < Duration::from_secs(29 * 60));
}

#[test]
fn only_gmail_s_own_server_receives_the_token() {
    assert_eq!((GMAIL.host, GMAIL.port), ("imap.gmail.com", 993));
    assert_eq!(GMAIL.trusted_certificate_pem, "");
}

#[tokio::test]
async fn a_connection_that_lives_is_kept_once_the_network_is_back() {
    let server = Server::start(false).await;
    let mut signal = Signal::start(&server, |_| {}).await;
    server.idling(1).await;
    signal.returns.note_return(1);
    server.idling(2).await;
    assert_eq!(server.connections(), 1);
    server.send("* 4 EXISTS");
    assert_eq!(signal.wakes_in(Duration::from_secs(2)).await, 1);
    signal.task.abort();
}

#[tokio::test]
async fn a_dead_connection_is_replaced_once_the_network_is_back() {
    use crate::sync::outage::{settle, until};
    let server = Server::start(false).await;
    // As after an hour in IDLE.
    let timing = Timing {
        steady: Duration::ZERO,
        ..FAST
    };
    let signal = Signal::start_with(&server, |_| {}, true, timing).await;
    server.idling(1).await;
    server.seen.lock().unwrap().dead = true;
    tokio::time::pause();
    signal.returns.note_return(1);
    until(|| !server.seen.lock().unwrap().dead).await;
    tokio::time::advance(Duration::from_millis(5_100)).await;
    // The wait before the next connection.
    settle().await;
    tokio::time::advance(Duration::from_millis(200)).await;
    until(|| server.connections() == 2).await;
    signal.task.abort();
}

#[tokio::test]
async fn the_network_s_return_does_not_try_a_refused_sign_in_again() {
    let server = Server::start(true).await;
    let mut signal = Signal::start(&server, |_| {}).await;
    let tried = tokio::time::timeout(Duration::from_secs(5), async {
        while server.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    tried.await.unwrap();
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 0);
    signal.returns.note_return(1);
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 0);
    assert_eq!(server.connections(), 1);
    signal.task.abort();
}

/// Waits until the first connection ended and the wait after it began.
async fn first_failed(server: &Server) {
    let tried = tokio::time::timeout(Duration::from_secs(5), async {
        while server.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    tried.await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.connections(), 1);
}

#[tokio::test]
async fn a_check_someone_asks_for_ends_the_wait_after_a_failure() {
    use crate::sync::outage::{settle, until};
    let server = Server::start(false).await;
    server.seen.lock().unwrap().turn_away = 1;
    let timing = Timing {
        failed_first: Duration::from_secs(240),
        failed_most: pacing::FAILURE_MOST,
        ..FAST
    };
    let signal = Signal::start_with(&server, |_| {}, true, timing).await;
    first_failed(&server).await;
    tokio::time::pause();
    // Other accounts' checks don't.
    signal.ctx.pace.note_asked(2);
    settle().await;
    tokio::time::advance(pacing::SOONEST).await;
    settle().await;
    assert_eq!(server.connections(), 1);
    signal.ctx.pace.note_asked(1);
    until(|| server.connections() == 2).await;
    signal.task.abort();
}

#[tokio::test]
async fn a_check_someone_asks_for_does_not_try_a_refused_sign_in_again() {
    use crate::sync::outage::settle;
    let server = Server::start(true).await;
    let signal = Signal::start(&server, |_| {}).await;
    first_failed(&server).await;
    tokio::time::pause();
    signal.ctx.pace.note_asked(1);
    settle().await;
    tokio::time::advance(pacing::SOONEST * 2).await;
    settle().await;
    assert_eq!(server.connections(), 1);
    signal.task.abort();
}

#[tokio::test]
async fn a_limit_gmail_names_is_waited_out_as_an_imap_account_does() {
    use crate::sync::outage::{settle, until};
    let server =
        Server::answering(Some("[ALERT] Too many simultaneous connections. (Failure)")).await;
    // The waits after plain failures would be over long before.
    let signal = Signal::start(&server, |_| {}).await;
    first_failed(&server).await;
    tokio::time::pause();
    let nobody_cuts_it_short = async |tries: usize| {
        signal.ctx.pace.note_asked(1);
        signal.returns.note_return(1);
        settle().await;
        tokio::time::advance(Duration::from_secs(40)).await;
        settle().await;
        assert_eq!(server.connections(), tries);
    };
    // The first wait is a minute, a quarter longer or shorter.
    nobody_cuts_it_short(1).await;
    tokio::time::advance(Duration::from_secs(40)).await;
    until(|| server.connections() == 2).await;
    settle().await;
    // The next is twice as long.
    nobody_cuts_it_short(2).await;
    nobody_cuts_it_short(2).await;
    // A night's sleep counts as waited.
    crate::net::sleep_for(Duration::from_secs(8 * 3600));
    signal.returns.note_return(1);
    until(|| server.connections() == 3).await;
    signal.task.abort();
}

#[tokio::test]
async fn a_check_asked_for_while_connected_does_not_cut_a_later_wait_short() {
    use crate::sync::outage::settle;
    let server = Server::start(false).await;
    let timing = Timing {
        failed_first: Duration::from_secs(240),
        failed_most: pacing::FAILURE_MOST,
        ..FAST
    };
    let signal = Signal::start_with(&server, |_| {}, true, timing).await;
    server.idling(1).await;
    signal.ctx.pace.note_asked(1);
    server.send("DROP");
    tokio::time::sleep(Duration::from_millis(500)).await;
    tokio::time::pause();
    tokio::time::advance(pacing::SOONEST * 2).await;
    settle().await;
    assert_eq!(server.connections(), 1);
    signal.task.abort();
}
