//! Bodies a reader asked for while the account's worker has enough of them to
//! download (#1181).
//!
//! A worker takes what it is asked for in turn, so it is asked for only
//! [`AT_ONCE`] at a time. The rest wait here, unclaimed, so a download of
//! older mail can still bring one. The reader that asked last goes first.
//! When the worker has room again, the other readers' requests go away, as a
//! reader that went on to another message no longer needs its body, and
//! somebody going through a long list would line up one after the other in
//! front of the message on the screen. Those conversations are announced, so a
//! window that still shows one asks again.

use crate::Core;
use crate::db::repo;
use crate::events::CoreEvent;
use crate::sync::body_failures::{self, BodyFailure};
use crate::sync::engine::PriorityFetchCmd;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

/// The most bodies for a reader that a worker is asked for and hasn't brought
/// yet.
const AT_ONCE: usize = 4;

/// How soon a body that the worker is through with is noticed at the latest.
/// Most often it is announced at once.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// The bodies that wait for room, by account.
#[derive(Debug, Default)]
pub(crate) struct WaitingBodies {
    waiting: Mutex<HashMap<i64, Waiting>>,
    /// The bodies for a reader that the account's worker was asked for, until
    /// it is seen that it is through with them.
    asked: Mutex<HashMap<i64, Vec<i64>>>,
}

#[derive(Debug, Default)]
struct Waiting {
    /// Tells these from what waits for the account's next worker.
    worker: Arc<()>,
    /// What each open conversation waits for, the one that asked last at the
    /// end. Its bodies are in the order it asked for them.
    readers: Vec<Reader>,
}

#[derive(Debug)]
struct Reader {
    thread_id: Option<i64>,
    message_ids: VecDeque<i64>,
}

/// What to do with the room for one request.
struct Next {
    message_id: i64,
    /// The requests that go away.
    gone: Vec<Reader>,
    /// Nothing waits any more.
    last: bool,
}

impl WaitingBodies {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Waiting>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn asked(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Vec<i64>>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The account's worker was asked for a body for a reader.
    pub(crate) fn asked_worker(&self, account_id: i64, message_id: i64) {
        let mut asked = self.asked();
        let asked = asked.entry(account_id).or_default();
        if !asked.contains(&message_id) {
            asked.push(message_id);
        }
    }

    /// Have a body wait, ahead of what other conversations wait for. Returns
    /// the mark of the account's worker when nothing waited for it yet.
    fn add(&self, account_id: i64, thread_id: Option<i64>, message_id: i64) -> Option<Arc<()>> {
        let mut map = self.map();
        let first = !map.contains_key(&account_id);
        let waiting = map.entry(account_id).or_default();
        let mut reader = match waiting
            .readers
            .iter()
            .position(|reader| reader.thread_id == thread_id)
        {
            Some(at) => waiting.readers.remove(at),
            None => Reader {
                thread_id,
                message_ids: VecDeque::new(),
            },
        };
        if !reader.message_ids.contains(&message_id) {
            reader.message_ids.push_back(message_id);
        }
        waiting.readers.push(reader);
        first.then(|| Arc::clone(&waiting.worker))
    }

    /// The body to ask `worker` for next. `None` once nothing waits for it.
    fn next(&self, account_id: i64, worker: &Arc<()>) -> Option<Next> {
        let mut map = self.map();
        let waiting = map
            .get_mut(&account_id)
            .filter(|waiting| Arc::ptr_eq(&waiting.worker, worker))?;
        let mut reader = waiting.readers.pop()?;
        let message_id = reader.message_ids.pop_front()?;
        let gone = std::mem::take(&mut waiting.readers);
        let last = reader.message_ids.is_empty();
        if last {
            map.remove(&account_id);
        } else {
            waiting.readers.push(reader);
        }
        Some(Next {
            message_id,
            gone,
            last,
        })
    }

    /// All that waits for `worker`, which ended.
    fn take(&self, account_id: i64, worker: &Arc<()>) -> Vec<i64> {
        let mut map = self.map();
        if !map
            .get(&account_id)
            .is_some_and(|waiting| Arc::ptr_eq(&waiting.worker, worker))
        {
            return Vec::new();
        }
        map.remove(&account_id)
            .into_iter()
            .flat_map(|waiting| waiting.readers)
            .flat_map(|reader| reader.message_ids)
            .collect()
    }

    /// The account's worker is replaced: readers ask the next one.
    pub(crate) fn forget_account(&self, account_id: i64) {
        self.map().remove(&account_id);
        self.asked().remove(&account_id);
    }
}

impl Core {
    /// Whether the account's worker can be asked for another body for a
    /// reader now. Not while others wait, which would then come after it. The
    /// caller holds `worker_swap_lock`.
    pub(crate) async fn has_room_ahead(&self, account_id: i64) -> bool {
        let others_wait = self.waiting_bodies.map().contains_key(&account_id);
        !others_wait && self.bodies_ahead(account_id).await < AT_ONCE
    }

    /// How many bodies for a reader the account's worker was asked for and is
    /// still to bring.
    async fn bodies_ahead(&self, account_id: i64) -> usize {
        let asked = self.waiting_bodies.asked().get(&account_id).cloned();
        let Some(asked) = asked.filter(|asked| !asked.is_empty()) else {
            return 0;
        };
        let through = self
            .db
            .read(move |conn| repo::messages::not_fetching(conn, asked))
            .await
            .unwrap_or_default();
        let mut asked = self.waiting_bodies.asked();
        let Some(asked) = asked.get_mut(&account_id) else {
            return 0;
        };
        asked.retain(|message_id| !through.contains(message_id));
        asked.len()
    }

    /// Wait until the account's worker can be asked for another body for a
    /// reader. An error once it ended.
    async fn room_ahead<'a>(
        &self,
        account_id: i64,
        queue: &'a mpsc::Sender<PriorityFetchCmd>,
    ) -> Result<mpsc::Permit<'a, PriorityFetchCmd>, mpsc::error::SendError<()>> {
        let mut events = self.bus.subscribe();
        loop {
            let room = queue.reserve().await?;
            if self.bodies_ahead(account_id).await < AT_ONCE {
                return Ok(room);
            }
            drop(room);
            let brought = async {
                while matches!(events.recv().await, Ok(event) if !matches!(event, CoreEvent::MailUpdated { .. }))
                {
                }
            };
            tokio::select! {
                () = queue.closed() => {}
                () = brought => {}
                () = tokio::time::sleep(LOOK_AGAIN) => {}
            }
        }
    }

    /// Have a claimed body wait until there is room for it in `queue`, the one
    /// of the account's worker. The caller holds `worker_swap_lock`.
    pub(crate) async fn wait_for_room(
        &self,
        account_id: i64,
        message_id: i64,
        queue: mpsc::Sender<PriorityFetchCmd>,
    ) {
        let thread_id = self
            .db
            .write(move |conn| {
                repo::messages::cancel_body_fetch(conn, message_id)?;
                Ok(repo::messages::get_row(conn, message_id)?.and_then(|row| row.thread_id))
            })
            .await
            .unwrap_or_default();
        if let Some(worker) = self.waiting_bodies.add(account_id, thread_id, message_id) {
            let core = self.clone();
            crate::tasks::spawn(
                async move { core.send_waiting(account_id, &queue, &worker).await },
            );
        }
    }

    /// Have the readers of these conversations look at them again.
    fn announce_waiting(&self, thread_ids: Vec<i64>) {
        if !thread_ids.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
    }

    /// Ask the account's worker for the bodies that wait, as it gets room for
    /// each.
    async fn send_waiting(
        &self,
        account_id: i64,
        queue: &mpsc::Sender<PriorityFetchCmd>,
        worker: &Arc<()>,
    ) {
        loop {
            let room = self.room_ahead(account_id, queue).await;
            // As in `request_body`: a claim reaches the worker that runs.
            let _swap = self.worker_swap_lock.lock().await;
            let Ok(room) = room else {
                let waiting = self.waiting_bodies.take(account_id, worker);
                self.fail_bodies(account_id, waiting).await;
                return;
            };
            let Some(next) = self.waiting_bodies.next(account_id, worker) else {
                return;
            };
            let message_id = next.message_id;
            // Stored by now, or asked for again when there was room.
            let claimed = self
                .db
                .write(move |conn| repo::messages::begin_body_fetch(conn, message_id))
                .await;
            if matches!(claimed, Ok(true)) {
                room.send(PriorityFetchCmd::Body(message_id));
                self.waiting_bodies.asked_worker(account_id, message_id);
            }
            for message_id in next.gone.iter().flat_map(|reader| &reader.message_ids) {
                self.body_failures.forget(*message_id);
            }
            let gone = next.gone.iter().filter_map(|reader| reader.thread_id);
            self.announce_waiting(gone.collect());
            if next.last {
                return;
            }
        }
    }

    /// The account's worker ended by itself, so nothing downloads these
    /// bodies that a reader waits for: it says that they couldn't be.
    pub(crate) async fn fail_bodies(&self, account_id: i64, message_ids: Vec<i64>) {
        if message_ids.is_empty() {
            return;
        }
        let failures = self.body_failures.clone();
        let failed = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                for message_id in &message_ids {
                    repo::messages::begin_body_fetch(&tx, *message_id)?;
                }
                let failed = message_ids.into_iter().map(|id| (id, BodyFailure::Failed));
                let thread_ids = body_failures::release_in(&tx, &failures, account_id, failed)?;
                tx.commit()?;
                Ok(thread_ids)
            })
            .await;
        match failed {
            Ok(thread_ids) => self.announce_waiting(thread_ids),
            Err(error) => {
                tracing::warn!(account_id, %error, "could not release the bodies of a worker that ended");
            }
        }
    }

    /// Tell the readers that wait for a body of the account to ask its worker,
    /// which just started: what the one before it was to download, and what
    /// was asked for while none ran.
    pub(crate) async fn announce_asked(&self, account_id: i64) {
        // Most often none does, as at every start of the app.
        if !self.body_failures.asked_any(account_id) {
            return;
        }
        let failures = self.body_failures.clone();
        let waiting = self
            .db
            .read(move |conn| Ok(failures.asked_threads(conn, account_id)?))
            .await;
        match waiting {
            Ok(thread_ids) => self.announce_waiting(thread_ids),
            Err(error) => {
                tracing::warn!(account_id, %error, "could not tell which conversations wait for a body");
            }
        }
    }
}
