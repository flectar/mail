//! Tasks that wait most of the time.
use std::{future::Future, pin::Pin};

/// A step of such a task that takes much memory while it runs. A task is as
/// large as its largest step, also while it only waits, thus this one gets
/// memory of its own until it is done.
pub(crate) fn large_step<F: Future>(step: F) -> Pin<Box<F>> {
    Box::pin(step)
}

/// Run `work`, which may block for a while. On a worker thread of Tokio's
/// multi-threaded runtime, the worker's other tasks move to another thread
/// meanwhile. Elsewhere, as on a thread for blocking work, it just runs.
pub(crate) fn blocking<T>(work: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}
