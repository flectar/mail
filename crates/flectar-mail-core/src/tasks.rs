//! How tasks start. Tokio compiles its own functions once more for every
//! kind of future it is given, and moves that future over the stack of the
//! thread that starts or ends it, in frames up to twice its size. A thread
//! keeps the stack it once used. So Tokio gets a box here, which makes its
//! functions the same for all tasks with the same result, and their frames
//! small.
//!
//! The work runs, ends, panics and is cancelled as with Tokio's own
//! functions: the box drops with the task, and what it holds with the box.

use std::future::Future;
use std::pin::Pin;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

/// A task's work as Tokio gets it.
pub type Work<T> = Pin<Box<dyn Future<Output = T> + Send>>;

type BlockingWork<T> = Box<dyn FnOnce() -> T + Send>;

/// `tokio::spawn`, with the work in a box.
#[track_caller]
pub fn spawn<F>(work: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let work: Work<F::Output> = Box::pin(work);
    tokio::spawn(work)
}

/// [`spawn`] for a function that starts several large tasks. Work made in
/// place takes room in that function's frame until it returns, that of each
/// task beside the others.
#[inline(never)]
#[track_caller]
pub fn spawn_with<F>(make: impl FnOnce() -> F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    spawn(make())
}

/// `tokio::task::spawn_blocking`, with the work in a box.
#[track_caller]
pub fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<T> {
    let work: BlockingWork<T> = Box::new(work);
    tokio::task::spawn_blocking(work)
}

/// The same on a runtime's handle.
pub trait SpawnTask {
    /// [`Handle::spawn`], with the work in a box.
    fn spawn_task<F>(&self, work: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static;

    /// [`Handle::spawn_blocking`], with the work in a box.
    fn spawn_blocking_task<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T>;
}

impl SpawnTask for Handle {
    #[track_caller]
    fn spawn_task<F>(&self, work: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let work: Work<F::Output> = Box::pin(work);
        self.spawn(work)
    }

    #[track_caller]
    fn spawn_blocking_task<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        let work: BlockingWork<T> = Box::new(work);
        self.spawn_blocking(work)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn fail() {
        panic!("in the task");
    }

    #[tokio::test]
    async fn a_task_gives_its_result_or_its_panic() {
        assert_eq!(spawn(async { 7 }).await.unwrap(), 7);
        assert_eq!(spawn_with(|| async { 7 }).await.unwrap(), 7);
        assert_eq!(spawn_blocking(|| 7).await.unwrap(), 7);
        let handle = Handle::current();
        assert_eq!(handle.spawn_task(async { 7 }).await.unwrap(), 7);
        assert_eq!(handle.spawn_blocking_task(|| 7).await.unwrap(), 7);

        let panic = spawn(async { fail() }).await.unwrap_err().into_panic();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"in the task"));
        assert!(spawn_blocking(fail).await.unwrap_err().is_panic());
    }

    #[tokio::test]
    async fn a_cancelled_task_has_dropped_its_work_when_the_handle_says_so() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(dropped.clone());
        let task = spawn(async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        assert!(!dropped.load(Ordering::SeqCst));
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_finished_task_has_dropped_its_work_while_its_handle_is_kept() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(dropped.clone());
        let task = spawn(async move {
            let _flag = &flag;
        });
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(dropped.load(Ordering::SeqCst));
        task.await.unwrap();
    }
}
