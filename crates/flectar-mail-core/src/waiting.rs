//! Tasks that wait most of the time.
use std::{future::Future, pin::Pin};

/// A step of such a task that takes much memory while it runs. A task is as
/// large as its largest step, also while it only waits, thus this one gets
/// memory of its own until it is done.
pub(crate) fn large_step<F: Future>(step: F) -> Pin<Box<F>> {
    Box::pin(step)
}
