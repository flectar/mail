//! Coalesced, event-driven delivery from worker threads to Slint's UI thread.

use crate::AppWindow;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const UI_UPDATE_QUEUE_CAPACITY: usize = 16;

/// Create a bounded worker-to-UI queue. The Slint wake coalescer normally
/// drains updates on the next event-loop turn; the bound prevents a suspended
/// or blocked window from retaining an unlimited number of materialized
/// models, images, or task results.
///
/// The updates wait in boxes: tokio sets up room for 32 at a time in each
/// queue, which took up to 27 KB for the largest ones without any waiting.
pub(crate) fn bounded_ui_channel<T>() -> (mpsc::Sender<Box<T>>, UiReceiver<T>) {
    let (sender, receiver) = mpsc::channel(UI_UPDATE_QUEUE_CAPACITY);
    (sender, UiReceiver(receiver))
}

/// The UI thread's end of a [`bounded_ui_channel`].
pub(crate) struct UiReceiver<T>(mpsc::Receiver<Box<T>>);

impl<T> UiReceiver<T> {
    pub(crate) fn try_recv(&mut self) -> Result<T, mpsc::error::TryRecvError> {
        self.0.try_recv().map(|update| *update)
    }
}

#[derive(Clone)]
pub(crate) struct UiWake {
    app: slint::Weak<AppWindow>,
    pending: Arc<AtomicBool>,
    invoke: fn(&AppWindow),
}

impl UiWake {
    pub(crate) fn new(app: slint::Weak<AppWindow>, invoke: fn(&AppWindow)) -> Self {
        Self {
            app,
            pending: Arc::new(AtomicBool::new(false)),
            invoke,
        }
    }

    pub(crate) fn wake(&self) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let app = self.app.clone();
        let pending = Arc::clone(&self.pending);
        let invoke = self.invoke;
        if slint::invoke_from_event_loop(move || {
            // Clear before draining. A producer racing with the drain schedules
            // one more pass, so no channel item can become stranded.
            pending.store(false, Ordering::Release);
            if let Some(app) = app.upgrade() {
                invoke(&app);
            }
        })
        .is_err()
        {
            self.pending.store(false, Ordering::Release);
        }
    }
}

pub(crate) struct UiSender<T> {
    sender: mpsc::Sender<Box<T>>,
    wake: UiWake,
}

impl<T> Clone for UiSender<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            wake: self.wake.clone(),
        }
    }
}

impl<T> UiSender<T> {
    pub(crate) fn new(sender: mpsc::Sender<Box<T>>, wake: UiWake) -> Self {
        Self { sender, wake }
    }

    pub(crate) async fn send(&self, update: T) -> Result<(), mpsc::error::SendError<T>> {
        self.sender
            .send(Box::new(update))
            .await
            .map_err(|refused| mpsc::error::SendError(*refused.0))?;
        self.wake.wake();
        Ok(())
    }
}

/// Waits up to `longest` for the next update, None if it takes longer. The
/// window stands still meanwhile, thus this is for what the user just asked
/// to see and nearly always comes at once.
pub(crate) fn recv_within<T>(updates: &mut UiReceiver<T>, longest: Duration) -> Option<T> {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let until = Instant::now() + longest;
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(update) = updates.0.poll_recv(&mut context) {
            return update.map(|update| *update);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        std::thread::park_timeout(left);
    }
}

/// Enqueue UI-triggered work without blocking, deduplicating outstanding IDs.
/// The caller removes IDs when completions arrive; rejection releases them here.
pub(crate) fn enqueue_once<T, K: std::hash::Hash + Eq + Copy>(
    sender: &mpsc::Sender<T>,
    pending: &std::cell::RefCell<std::collections::HashSet<K>>,
    id: K,
    request: T,
) -> Result<(), ()> {
    if !pending.borrow_mut().insert(id) {
        return Ok(());
    }
    if sender.try_send(request).is_err() {
        pending.borrow_mut().remove(&id);
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{UI_UPDATE_QUEUE_CAPACITY, bounded_ui_channel, recv_within};
    use std::time::{Duration, Instant};
    use tokio::sync::mpsc::error::TrySendError;

    #[test]
    fn a_wait_ends_with_the_update_or_when_it_takes_too_long() {
        let (sender, mut receiver) = bounded_ui_channel();
        let started = Instant::now();
        assert_eq!(
            recv_within::<u8>(&mut receiver, Duration::from_millis(20)),
            None
        );
        assert!(started.elapsed() >= Duration::from_millis(20));

        let long = Duration::from_secs(60);
        let started = Instant::now();
        let from = sender.clone();
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            from.try_send(Box::new(1)).unwrap();
        });
        assert_eq!(recv_within(&mut receiver, long), Some(1));
        answer.join().unwrap();
        sender.try_send(Box::new(2)).unwrap();
        assert_eq!(recv_within(&mut receiver, Duration::ZERO), Some(2));
        // Nothing more can come.
        drop(sender);
        assert_eq!(recv_within(&mut receiver, long), None);
        assert!(started.elapsed() < long);
    }

    #[test]
    fn queued_work_deduplicates_and_full_queues_release_retry_ids() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let pending = Default::default();
        assert!(super::enqueue_once(&sender, &pending, 1, "first").is_ok());
        assert!(super::enqueue_once(&sender, &pending, 1, "duplicate").is_ok());
        assert!(super::enqueue_once(&sender, &pending, 2, "next").is_err());
        assert!(!pending.borrow().contains(&2));
        assert_eq!(receiver.try_recv().unwrap(), "first");
        assert!(super::enqueue_once(&sender, &pending, 2, "retry").is_ok());
        assert_eq!(receiver.try_recv().unwrap(), "retry");
    }

    #[test]
    fn ui_update_queue_has_a_hard_capacity() {
        let (sender, _receiver) = bounded_ui_channel();
        for update in 0..UI_UPDATE_QUEUE_CAPACITY {
            sender
                .try_send(Box::new(update))
                .expect("queue has advertised room");
        }
        assert!(matches!(
            sender.try_send(Box::new(UI_UPDATE_QUEUE_CAPACITY)),
            Err(TrySendError::Full(refused)) if *refused == UI_UPDATE_QUEUE_CAPACITY
        ));
    }
}
