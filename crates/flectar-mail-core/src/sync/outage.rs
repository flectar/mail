//! A mail server that is away for five seconds while the user makes ten
//! changes, for the tests of each kind of account's worker (#1501). The
//! clock moves only when a test moves it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub(crate) struct Outage {
    pub(crate) port: u16,
    connections: Arc<AtomicUsize>,
}

impl Outage {
    /// A server that closes each connection at once, and counts them.
    pub(crate) async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        tokio::spawn(async move {
            while let Ok((connection, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(connection);
            }
        });
        Self { port, connections }
    }

    /// How many connections it closed so far.
    pub(crate) fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Waits for the first try of the worker, spawned just before, which can
    /// take long on a busy machine.
    async fn first_try(&self) {
        let started = std::time::Instant::now();
        while self.connections.load(Ordering::SeqCst) == 0 {
            let waited = started.elapsed();
            assert!(waited < Duration::from_secs(60), "the worker never tried");
            std::thread::sleep(Duration::from_micros(200));
            tokio::task::yield_now().await;
        }
    }

    /// Lets the worker do all it does at this moment of the clock. The runtime
    /// is never idle meanwhile, so the clock stands still however long its
    /// connections and its database take.
    async fn settle(&self) -> usize {
        let mut seen = self.connections.load(Ordering::SeqCst);
        let mut since = std::time::Instant::now();
        while since.elapsed() < Duration::from_millis(60) {
            std::thread::sleep(Duration::from_micros(200));
            tokio::task::yield_now().await;
            let now = self.connections.load(Ordering::SeqCst);
            if now != seen {
                (seen, since) = (now, std::time::Instant::now());
            }
        }
        seen
    }

    /// However long the server is away, an account that checks every minute
    /// goes on trying it that often.
    #[cfg(desktop)]
    pub(crate) async fn is_tried_each_minute(&self) {
        tokio::time::pause();
        self.first_try().await;
        for minute in 1..=10 {
            let seen = self.settle().await;
            // A check comes up to 3 s late, so that not all come together.
            tokio::time::advance(Duration::from_secs(64)).await;
            assert!(self.settle().await > seen, "no try in minute {minute}");
        }
    }

    /// Ten changes, each of which `change` tells the worker of, while the
    /// server is away for five seconds. The worker may try a few times, not
    /// once for each, and has to be back within five seconds of the server.
    pub(crate) async fn passes(&self, mut change: impl FnMut()) {
        tokio::time::pause();
        // A try can take more than one connection.
        self.first_try().await;
        let a_try = self.settle().await;
        let mut seen = a_try;
        for _ in 0..10 {
            tokio::time::advance(Duration::from_millis(500)).await;
            change();
            seen = self.settle().await;
        }
        assert!(
            seen <= 5 * a_try,
            "{seen} connections for ten changes, {a_try} a try"
        );
        let mut waited = Duration::ZERO;
        while self.settle().await == seen {
            assert!(
                waited < Duration::from_secs(5),
                "the worker stays offline after the server is back"
            );
            tokio::time::advance(Duration::from_millis(250)).await;
            waited += Duration::from_millis(250);
        }
    }

    /// The server is away until its account waits for minutes between two
    /// tries. Once `back` tells the worker that the network is back, it tries
    /// at once.
    pub(crate) async fn is_tried_once_the_network_is_back(&self, back: impl FnOnce()) {
        tokio::time::pause();
        self.first_try().await;
        let mut seen = self.settle().await;
        // Each time a try, whose wait is over a minute by the last.
        for _ in 0..12 {
            let before = seen;
            while seen == before {
                tokio::time::advance(Duration::from_secs(20)).await;
                seen = self.settle().await;
            }
        }
        // Its push may have tried last, so the next try of its sync can be
        // close.
        let mut quiet = false;
        for _ in 0..10 {
            tokio::time::advance(Duration::from_secs(20)).await;
            let now = self.settle().await;
            quiet = now == seen;
            seen = now;
            if quiet {
                break;
            }
        }
        assert!(quiet, "the worker doesn't wait");
        back();
        self.settle().await;
        // A timer due now fires at the next millisecond.
        tokio::time::advance(Duration::from_millis(2)).await;
        assert!(
            self.settle().await > seen,
            "no try once the network is back"
        );
    }
}

/// Lets everything run that can at this moment of the paused clock.
pub(crate) async fn settle() {
    let since = std::time::Instant::now();
    while since.elapsed() < Duration::from_millis(100) {
        std::thread::sleep(Duration::from_micros(200));
        tokio::task::yield_now().await;
    }
}

/// Waits until `done`, while the paused clock stands still: it only goes on
/// by itself when nothing runs.
pub(crate) async fn until(done: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(60), "it never came");
        std::thread::sleep(Duration::from_micros(200));
        tokio::task::yield_now().await;
    }
}
