//! The Tokio runtime behind one run of the app.

use std::time::Duration;
use tokio::runtime::{Handle, Runtime};

/// How long shutdown waits for blocking work that is already running, such as
/// a credential or file write. Work still running after that ends with the
/// process, so a stuck call can't keep a closed app alive.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Owns the runtime and shuts it down when dropped.
///
/// Callbacks and controllers hold [`Handle`]s, which don't keep the runtime
/// alive, so it always shuts down here, on the UI thread, while its threads
/// are still running. With shared ownership, shutdown would happen wherever
/// the last owner was dropped. That could be a thread-local destructor during
/// process exit, which on Windows runs after every other thread has been
/// terminated, and joining the runtime's threads there aborts the process.
pub(crate) struct AppRuntime {
    runtime: Option<Runtime>,
    handle: Handle,
    grace: Duration,
}

impl AppRuntime {
    /// Start the app's runtime.
    pub(crate) fn start() -> std::io::Result<Self> {
        Ok(Self::new(builder().build()?))
    }

    pub(crate) fn new(runtime: Runtime) -> Self {
        Self::with_grace(runtime, SHUTDOWN_GRACE)
    }

    fn with_grace(runtime: Runtime, grace: Duration) -> Self {
        Self {
            handle: runtime.handle().clone(),
            runtime: Some(runtime),
            grace,
        }
    }

    pub(crate) fn handle(&self) -> &Handle {
        &self.handle
    }
}

/// How the app's runtime is set up.
fn builder() -> tokio::runtime::Builder {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    // Mail sync is I/O-bound. Avoid reserving one Tokio worker per logical
    // CPU in a desktop shell while leaving room for the UI, Blitz renderer,
    // and the core's dedicated DB threads.
    //
    // The threads for blocking work keep Tokio's own limit. They start when
    // work needs one and end after ten idle seconds, so an idle app has none.
    // Every account that starts reads its password, asks for the system's
    // proxy and resolves its server on them, files are read on them, and a
    // worker that blocks in place hands its tasks to one. With only a few,
    // one slow answer, as when Windows takes seconds to look for a proxy,
    // held up every task, the ones the window waits for included.
    builder.worker_threads(2).enable_all();
    builder
}

impl Drop for AppRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(self.grace);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::Instant;

    fn runtime() -> Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap()
    }

    /// Records that the value holding it was dropped.
    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn blocked_work_leaves_the_window_its_answers() {
        use std::sync::{Condvar, Mutex};

        // More accounts than the runtime has workers, all waiting at once
        // on a slow answer, such as the system's proxy.
        const ACCOUNTS: usize = 8;
        let owner = AppRuntime::start().unwrap();
        let answered = Arc::new((Mutex::new(false), Condvar::new()));
        let (waiting_tx, waiting_rx) = mpsc::channel();
        for _ in 0..ACCOUNTS {
            let answered = answered.clone();
            let waiting_tx = waiting_tx.clone();
            owner.handle().spawn(async move {
                // The password, read off the async threads.
                tokio::task::spawn_blocking(|| ()).await.unwrap();
                tokio::task::block_in_place(|| {
                    waiting_tx.send(()).unwrap();
                    let (done, changed) = &*answered;
                    let _unused = changed
                        .wait_while(done.lock().unwrap(), |done| !*done)
                        .unwrap();
                });
            });
        }
        let limit = Duration::from_secs(10);
        for _ in 0..ACCOUNTS {
            waiting_rx
                .recv_timeout(limit)
                .expect("every account gets to ask");
        }

        // The window asks for a task's answer and for a file's worth of
        // blocking work while they all wait.
        let (reply_tx, reply_rx) = mpsc::channel();
        owner.handle().spawn(async move {
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            reply_tx.send(()).unwrap();
        });
        let reply = reply_rx.recv_timeout(limit);

        let (done, changed) = &*answered;
        *done.lock().unwrap() = true;
        changed.notify_all();
        reply.expect("the window is answered while accounts wait");
    }

    #[test]
    fn dropping_the_owner_stops_tasks_spawned_through_handles() {
        let owner = AppRuntime::new(runtime());
        let handle = owner.handle().clone();
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(dropped.clone());
        let (started_tx, started_rx) = mpsc::channel();
        handle.spawn(async move {
            let _flag = flag;
            started_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        started_rx.recv().unwrap();

        drop(owner);

        assert!(dropped.load(Ordering::SeqCst));
        // A handle that outlives the owner did not keep the runtime running.
        drop(handle);
    }

    #[test]
    fn dropping_the_owner_lets_running_blocking_work_finish() {
        let owner = AppRuntime::new(runtime());
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let (started_tx, started_rx) = mpsc::channel();
        owner.handle().spawn_blocking(move || {
            started_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            done.store(true, Ordering::SeqCst);
        });
        started_rx.recv().unwrap();

        drop(owner);

        assert!(finished.load(Ordering::SeqCst));
    }

    #[test]
    fn dropping_the_owner_stops_waiting_after_the_grace() {
        let owner = AppRuntime::with_grace(runtime(), Duration::from_millis(100));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        owner.handle().spawn_blocking(move || {
            started_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        started_rx.recv().unwrap();
        let dropping = Instant::now();

        drop(owner);

        assert!(dropping.elapsed() < Duration::from_secs(10));
        // Lets the abandoned blocking thread end.
        drop(release_tx);
    }
}
