//! Exercises the read-only Outlook signal against a scripted loopback peer.
use flectar_mail_core::{
    error::{CoreError, Result},
    imap::Session,
    net::MailStream,
    sync::graph_idle::{Check, is_idle_unavailable, watch_inbox, watch_inbox_ready},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Duration, Instant, advance, pause, resume, timeout},
};

const IO_LIMIT: Duration = Duration::from_secs(5);

struct Wire {
    commands: Lines<BufReader<OwnedReadHalf>>,
    reply: OwnedWriteHalf,
}

impl Wire {
    async fn next(&mut self) -> Option<String> {
        timeout(IO_LIMIT, self.commands.next_line())
            .await
            .expect("IMAP command deadline")
            .unwrap()
    }

    async fn command(&mut self, expected: &str) -> String {
        let line = self.next().await.expect("client closed the connection");
        let (tag, command) = line.split_once(' ').expect("missing IMAP tag");
        assert_eq!(command, expected);
        tag.to_owned()
    }

    async fn send(&mut self, response: &str) {
        self.reply.write_all(response.as_bytes()).await.unwrap();
    }

    async fn ok(&mut self, tag: &str) {
        self.send(&format!("{tag} OK completed\r\n")).await;
    }

    async fn capability(&mut self, supports_idle: bool) {
        let tag = self.command("CAPABILITY").await;
        let idle = if supports_idle { " IDLE" } else { "" };
        self.send(&format!("* CAPABILITY IMAP4rev1{idle}\r\n"))
            .await;
        self.ok(&tag).await;
    }

    async fn expect_silent(&mut self) {
        assert!(
            timeout(Duration::from_millis(100), self.commands.next_line())
                .await
                .is_err(),
            "Graph timers must leave the socket in IDLE"
        );
    }
}

async fn connect() -> (Session, Wire) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = async {
        let socket = TcpStream::connect(address).await.unwrap();
        socket.set_nodelay(true).unwrap();
        let mut client = async_imap::Client::new(MailStream::Plain(socket));
        assert!(client.read_response().await.unwrap().is_some());
        client
            .login("signal@outlook.example", "test")
            .await
            .unwrap()
    };
    let server = async {
        let (socket, client) = listener.accept().await.unwrap();
        assert!(client.ip().is_loopback());
        socket.set_nodelay(true).unwrap();
        let (read, reply) = socket.into_split();
        let mut wire = Wire {
            commands: BufReader::new(read).lines(),
            reply,
        };
        wire.send("* OK loopback fixture\r\n").await;
        let login = wire
            .command("LOGIN \"signal@outlook.example\" \"test\"")
            .await;
        wire.ok(&login).await;
        wire
    };
    timeout(IO_LIMIT, async { tokio::join!(client, server) })
        .await
        .unwrap()
}

struct Watch {
    wire: Wire,
    first_idle: String,
    ready: oneshot::Receiver<()>,
    wake: mpsc::Receiver<Check>,
    worker: JoinHandle<Result<()>>,
}

impl Watch {
    async fn awaiting_idle() -> Self {
        let (session, mut wire) = connect().await;
        let (sender, wake) = mpsc::channel(1);
        let (ready_tx, ready) = oneshot::channel();
        let worker = tokio::spawn(watch_inbox_ready(session, sender, || {
            let _ = ready_tx.send(());
        }));
        wire.capability(true).await;
        let examine = wire.command("EXAMINE \"INBOX\"").await;
        wire.send("* 10 EXISTS\r\n* OK [UIDVALIDITY 1] selected\r\n")
            .await;
        wire.ok(&examine).await;
        let first_idle = wire.command("IDLE").await;
        Self {
            wire,
            first_idle,
            ready,
            wake,
            worker,
        }
    }

    async fn accept_idle(&mut self) {
        self.wire.send("+ idling\r\n").await;
        timeout(IO_LIMIT, &mut self.ready).await.unwrap().unwrap();
    }

    async fn settled() -> Self {
        let mut watch = Self::awaiting_idle().await;
        assert!(matches!(
            watch.ready.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        watch.accept_idle().await;
        watch.check().await;
        jump(Duration::from_secs(3)).await;
        watch.check().await;
        watch
    }

    async fn check(&mut self) {
        assert!(
            timeout(IO_LIMIT, self.wake.recv())
                .await
                .expect("Graph wake deadline")
                .is_some(),
            "Graph wake was lost"
        );
    }

    async fn expect_no_check(&mut self, duration: Duration) {
        assert!(
            timeout(duration, self.wake.recv()).await.is_err(),
            "unexpected Graph wake"
        );
    }

    async fn close(mut self) {
        drop(self.wake);
        timeout(IO_LIMIT, self.worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(self.wire.next().await, None);
    }
}

// Keep real loopback I/O deadlines running before and after each clock jump.
async fn jump(duration: Duration) {
    pause();
    advance(duration).await;
    resume();
}

#[tokio::test]
async fn burst_and_eventual_consistency_retry_leave_the_socket_in_idle() {
    let mut watch = Watch::settled().await;
    watch.wire.expect_silent().await;
    watch
        .wire
        .send("* 11 EXISTS\r\n* 12 EXISTS\r\n* 13 EXISTS\r\n* 14 EXISTS\r\n* 15 EXISTS\r\n")
        .await;
    watch.check().await;
    watch.wire.send(&"* 15 EXISTS\r\n".repeat(40)).await;
    watch.wire.expect_silent().await;
    jump(Duration::from_secs(3)).await;
    watch.check().await;
    watch.wire.expect_silent().await;
    jump(Duration::from_secs(3)).await;
    watch.expect_no_check(Duration::from_millis(100)).await;
    watch.close().await;
}

#[tokio::test]
async fn two_arrivals_each_get_a_later_graph_check() {
    let mut watch = Watch::settled().await;

    // Graph sees neither arrival on the first burst's initial or retry wake.
    watch.wire.send("* 11 EXISTS\r\n").await;
    watch.check().await;
    jump(Duration::from_secs(3)).await;
    watch.check().await;

    // An Inbox delta here could contain only the earlier arrival. The later
    // arrival still gets another check, regardless of what that delta found.
    watch.wire.send("* 12 EXISTS\r\n").await;
    watch.check().await;
    jump(Duration::from_secs(3)).await;
    watch.check().await;
    watch.wire.expect_silent().await;
    watch.close().await;
}

#[tokio::test]
async fn changed_counts_are_rate_limited_and_expunge_allows_a_same_count_arrival() {
    let mut watch = Watch::settled().await;
    jump(Duration::from_secs(1)).await;
    watch.wire.send("* 3 EXPUNGE\r\n").await;
    watch.expect_no_check(Duration::from_millis(350)).await;

    watch.wire.send("* 10 EXISTS\r\n").await;
    watch.check().await;
    let first_check = Instant::now();

    watch.wire.send("* 11 EXISTS\r\n* 12 EXISTS\r\n").await;
    watch.check().await;
    assert!(first_check.elapsed() >= Duration::from_secs(1));
    jump(Duration::from_secs(3)).await;
    watch.check().await;
    watch.close().await;
}

#[tokio::test]
async fn exists_during_idle_start_wakes_graph_before_readiness() {
    let mut watch = Watch::awaiting_idle().await;
    watch.wire.send("* 11 EXISTS\r\n").await;
    watch.check().await;
    assert!(matches!(
        watch.ready.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    watch.accept_idle().await;
    watch.close().await;
}

#[tokio::test]
async fn exists_after_done_wakes_graph_before_the_tagged_reply() {
    let mut watch = Watch::settled().await;
    jump(Duration::from_secs(25 * 60)).await;
    assert_eq!(watch.wire.next().await.as_deref(), Some("DONE"));

    watch.wire.send("* 11 EXISTS\r\n").await;
    watch.check().await;
    watch.wire.ok(&watch.first_idle).await;

    watch.wire.command("IDLE").await;
    // Drain the renewal's own pair of checks before acknowledging the new
    // IDLE. A subsequent wake then proves the client read beyond the "+".
    watch.check().await;
    jump(Duration::from_secs(3)).await;
    watch.check().await;
    watch.wire.send("+ idling\r\n* 12 EXISTS\r\n").await;
    watch.check().await;
    watch.wire.expect_silent().await;
    watch.close().await;
}

#[tokio::test]
async fn disconnect_flushes_an_arrival_still_in_its_burst_window() {
    let mut watch = Watch::settled().await;
    watch.wire.send("* 11 EXISTS\r\n").await;
    watch.wire.reply.shutdown().await.unwrap();

    let error = timeout(IO_LIMIT, watch.worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(!is_idle_unavailable(&error));
    assert!(watch.wake.recv().await.is_some());
    assert!(watch.wake.recv().await.is_none());
    assert_eq!(watch.wire.next().await, None);
}

#[tokio::test]
async fn missing_idle_capability_is_classified() {
    let (session, mut wire) = connect().await;
    let (sender, mut wake) = mpsc::channel(1);
    let worker = tokio::spawn(watch_inbox(session, sender));
    wire.capability(false).await;
    let logout = wire.command("LOGOUT").await;
    wire.send("* BYE logout\r\n").await;
    wire.ok(&logout).await;
    let error = timeout(IO_LIMIT, worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(is_idle_unavailable(&error));
    assert!(wake.recv().await.is_none());
}

#[tokio::test]
async fn permanent_idle_refusal_is_classified_without_marking_ready() {
    let mut watch = Watch::awaiting_idle().await;
    watch
        .wire
        .send(&format!("{} BAD IDLE disabled\r\n", watch.first_idle))
        .await;
    let error = timeout(IO_LIMIT, watch.worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(is_idle_unavailable(&error));
    assert!(watch.ready.await.is_err());
    assert!(watch.wake.recv().await.is_none());
}

#[tokio::test]
async fn a_stalled_idle_start_is_transient() {
    let mut watch = Watch::awaiting_idle().await;
    jump(Duration::from_secs(31)).await;
    let error = timeout(IO_LIMIT, watch.worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, CoreError::Imap(ref reason) if reason == "IDLE start timed out"));
    assert!(!is_idle_unavailable(&error));
    assert!(watch.ready.await.is_err());
    assert!(watch.wake.recv().await.is_none());
}
