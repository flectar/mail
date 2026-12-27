//! A mail server that is away for five seconds while the user makes ten
//! changes, for the tests of each kind of account's worker (#1501). The
//! clock moves only when a test moves it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::FutureExt;

use super::engine::SyncCtx;
use crate::db::Db;

/// More than a busy machine takes for anything here.
pub(crate) const A_LONG_TIME: Duration = Duration::from_secs(60);

/// More turns than a worker takes from the end of a try to its next wait.
const TURNS: usize = 50;

/// What `work` gives, while the paused clock stands still: it only goes on by
/// itself when nothing runs.
pub(crate) async fn at_this_moment<T>(work: impl Future<Output = T>) -> T {
    let started = Instant::now();
    let mut work = std::pin::pin!(work);
    loop {
        assert!(started.elapsed() < A_LONG_TIME, "it never came");
        if let Some(done) = work.as_mut().now_or_never() {
            return done;
        }
        std::thread::sleep(Duration::from_micros(200));
        tokio::task::yield_now().await;
    }
}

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

    /// Waits for a connection after the first `seen`, which can take long on a
    /// busy machine. The clock stands still meanwhile.
    async fn next_try(&self, seen: usize, missing: &str) {
        let started = Instant::now();
        while self.connections.load(Ordering::SeqCst) == seen {
            assert!(started.elapsed() < A_LONG_TIME, "{missing}");
            std::thread::sleep(Duration::from_micros(200));
            tokio::task::yield_now().await;
        }
    }

    /// Lets the worker do all it does at this moment of the clock, and returns
    /// the connections so far. It waits for the database at most, which serves
    /// in turn: with each turn taken here the worker gets one as well, however
    /// slow the machine is.
    async fn settle(&self, db: &Db) -> usize {
        let mut seen = self.connections.load(Ordering::SeqCst);
        let mut turns = 0;
        while turns < TURNS {
            at_this_moment(db.write(|_| Ok(()))).await.unwrap();
            at_this_moment(db.read(|_| Ok(()))).await.unwrap();
            turns += 1;
            let now = self.connections.load(Ordering::SeqCst);
            if now != seen {
                (seen, turns) = (now, 0);
            }
        }
        seen
    }

    /// However long the server is away, an account that checks every minute
    /// goes on trying it that often.
    #[cfg(desktop)]
    pub(crate) async fn is_tried_each_minute(&self, db: &Db) {
        tokio::time::pause();
        self.next_try(0, "the worker never tried").await;
        for minute in 1..=10 {
            let seen = self.settle(db).await;
            // A check comes up to 3 s late, so that not all come together.
            tokio::time::advance(Duration::from_secs(64)).await;
            self.next_try(seen, &format!("no try in minute {minute}"))
                .await;
        }
    }

    /// Ten changes, each of which `change` tells the worker of, while the
    /// server is away for five seconds. The worker may try a few times, not
    /// once for each, and has to be back within five seconds of the server.
    /// Agents hear that no sync from before the outage counts.
    pub(crate) async fn passes(&self, ctx: &SyncCtx, account_id: i64, mut change: impl FnMut()) {
        let db = &ctx.db;
        let counts_from = || ctx.sync_baseline.of(account_id);
        let before = counts_from();
        std::thread::sleep(Duration::from_millis(2));
        tokio::time::pause();
        // A try can take more than one connection.
        self.next_try(0, "the worker never tried").await;
        let a_try = self.settle(db).await;
        until(|| counts_from() > before).await;
        let mut seen = a_try;
        for _ in 0..10 {
            tokio::time::advance(Duration::from_millis(500)).await;
            change();
            seen = self.settle(db).await;
        }
        assert!(
            seen <= 5 * a_try,
            "{seen} connections for ten changes, {a_try} a try"
        );
        tokio::time::advance(Duration::from_secs(5)).await;
        self.next_try(seen, "the worker stays offline after the server is back")
            .await;
    }

    /// The server is away until its account waits for minutes between two
    /// tries. Once `back` tells the worker that the network is back, it tries
    /// at once.
    pub(crate) async fn is_tried_once_the_network_is_back(&self, db: &Db, back: impl FnOnce()) {
        tokio::time::pause();
        self.next_try(0, "the worker never tried").await;
        let mut seen = self.settle(db).await;
        // Each time a try, whose wait is over a minute by the last.
        for _ in 0..12 {
            let before = seen;
            while seen == before {
                tokio::time::advance(Duration::from_secs(20)).await;
                seen = self.settle(db).await;
            }
        }
        // Its push may have tried last, so the next try of its sync can be
        // close.
        let mut quiet = false;
        for _ in 0..10 {
            tokio::time::advance(Duration::from_secs(20)).await;
            let now = self.settle(db).await;
            quiet = now == seen;
            seen = now;
            if quiet {
                // A try can still be on its way, such as while its password
                // is read.
                settle().await;
                let later = self.settle(db).await;
                quiet = later == seen;
                seen = later;
            }
            if quiet {
                break;
            }
        }
        assert!(quiet, "the worker doesn't wait");
        back();
        self.settle(db).await;
        // A timer due now fires at the next millisecond.
        tokio::time::advance(Duration::from_millis(2)).await;
        self.next_try(seen, "no try once the network is back").await;
    }
}

/// Lets everything run that can at this moment of the paused clock. All the
/// tasks of a test share its thread, so counted turns bring each of them on,
/// however slow the machine is. Work that waits for the database needs
/// [`settle_with`].
pub(crate) async fn settle() {
    let since = Instant::now();
    let mut turns = 0;
    while turns < 4 * TURNS || since.elapsed() < Duration::from_millis(100) {
        std::thread::sleep(Duration::from_micros(200));
        tokio::task::yield_now().await;
        turns += 1;
    }
}

/// Gives every task of a test some turns, for one whose clock runs: it takes
/// next to no time.
pub(crate) async fn some_turns() {
    for _ in 0..TURNS {
        tokio::task::yield_now().await;
    }
}

/// As [`settle`], for work that waits for the database too, which serves in
/// turn.
pub(crate) async fn settle_with(db: &Db) {
    for _ in 0..TURNS {
        at_this_moment(db.write(|_| Ok(()))).await.unwrap();
        at_this_moment(db.read(|_| Ok(()))).await.unwrap();
    }
    settle().await;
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
