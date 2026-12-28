//! Optional, read-only IMAP signal for an Outlook Inbox. Microsoft Graph
//! remains the only transport for messages, state changes and submission.
use crate::error::{CoreError, Result};
use crate::imap;
use std::future::pending;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

pub(crate) use crate::oauth::providers::MS_IMAP_SCOPE as IMAP_SCOPE;

const RENEW: Duration = Duration::from_secs(25 * 60);
const BURST: Duration = Duration::from_millis(250);
const RETRY: Duration = Duration::from_secs(3);
const MIN_WAKE_INTERVAL: Duration = Duration::from_secs(1);

/// A request to check Graph's Inbox. The signal carries no message data.
#[derive(Clone, Debug, Default)]
pub struct Check {
    _private: (),
}

/// Whether this server does not offer IDLE or refused to start it.
pub fn is_idle_unavailable(error: &CoreError) -> bool {
    imap::is_idle_unavailable(error)
}

pub async fn watch_inbox(session: imap::Session, wake: mpsc::Sender<Check>) -> Result<()> {
    watch_inbox_ready(session, wake, || {}).await
}

/// The owner drops this future to close the dedicated socket. `on_ready` runs
/// once, when the server has selected Inbox read-only and accepted IDLE.
pub async fn watch_inbox_ready(
    session: imap::Session,
    wake: mpsc::Sender<Check>,
    on_ready: impl FnOnce(),
) -> Result<()> {
    let (changed, mut changes) = mpsc::channel(1);
    let mut schedule = WakeSchedule::default();
    let result = tokio::select! {
        _ = wake.closed() => return Ok(()),
        result = imap::watch_inbox_idle(session, RENEW, on_ready, || {
            let _ = changed.try_send(());
        }) => result,
        _ = schedule.run(&wake, &mut changes) => return Ok(()),
    };
    // A socket failure can race a buffered EXISTS or the end of the burst.
    // Preserve that check before the supervisor starts its reconnect backoff.
    if schedule.burst.is_some() || schedule.retry.is_some() || !changes.is_empty() {
        let _ = wake.try_send(Check::default());
    }
    result
}

#[derive(Default)]
struct WakeSchedule {
    burst: Option<Instant>,
    retry: Option<Instant>,
}

impl WakeSchedule {
    async fn run(&mut self, wake: &mpsc::Sender<Check>, changes: &mut mpsc::Receiver<()>) {
        let mut next_allowed = Instant::now();
        loop {
            let due = self
                .burst
                .into_iter()
                .chain(self.retry)
                .min()
                .map(|due| due.max(next_allowed));
            tokio::select! {
                biased;
                _ = wait_until(due) => {
                    let now = Instant::now();
                    if self.burst.is_some_and(|burst| burst <= now) {
                        self.burst = None;
                        // The delta may contain earlier arrivals. Always give
                        // Graph another chance to see this burst.
                        self.retry = Some(now + RETRY);
                    } else {
                        self.retry = None;
                    }
                    let _ = wake.try_send(Check::default());
                    next_allowed = now + MIN_WAKE_INTERVAL;
                }
                change = changes.recv() => {
                    if change.is_none() {
                        return;
                    }
                    self.burst.get_or_insert_with(|| Instant::now() + BURST);
                }
            }
        }
    }
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => pending().await,
    }
}
