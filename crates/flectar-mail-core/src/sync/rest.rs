//! How a worker that downloads in the background rests between two looks for
//! something to download.

use crate::models::AccountSettings;
use crate::wall_clock;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// Between two looks, at least.
const MINUTE: Duration = Duration::from_secs(60);
/// A check writes to the store several times. After a long rest one look
/// comes after all of them.
pub(super) const SETTLE: Duration = Duration::from_secs(5);

/// What a look left behind, which says when the next one is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rest {
    /// Something is left, or the look didn't get to the end, and no write to
    /// the store tells when it can go on: the server asked to wait or refused
    /// the sign-in or a folder, a connection failed, or the network is
    /// metered. The next look comes in a minute.
    Minute,
    /// Nothing is left, as far as the store tells. Only a write to it can
    /// change that, or that `retry_at` comes, when mail that failed gets
    /// another try.
    UntilChanged { retry_at: Option<i64> },
}

impl Rest {
    /// Wait until the next look is due: a nudge or changed settings bring it
    /// at once. `writes` was last marked unchanged before the last look read
    /// the store. False when the sync stopped.
    pub(crate) async fn over(
        self,
        nudges: &mut mpsc::Receiver<()>,
        settings: &mut watch::Receiver<AccountSettings>,
        writes: &mut watch::Receiver<u64>,
    ) -> bool {
        let minute = Instant::now() + MINUTE;
        let look = async {
            if let Self::UntilChanged { retry_at } = self {
                more_to_download(writes, retry_at).await;
                let now = Instant::now();
                if now >= minute {
                    return tokio::time::sleep_until(now + SETTLE).await;
                }
            }
            tokio::time::sleep_until(minute).await;
        };
        tokio::select! {
            () = look => true,
            nudge = nudges.recv() => nudge.is_some(),
            changed = settings.changed() => changed.is_ok(),
        }
    }
}

/// Wait until there can be something to download again: something was written
/// to the store, or `retry_at` came, when one that failed gets another try.
pub(crate) async fn more_to_download(writes: &mut watch::Receiver<u64>, retry_at: Option<i64>) {
    let retry = async {
        match retry_at {
            Some(at) => wall_clock::until(at).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        Ok(()) = writes.changed() => {}
        () = retry => {}
    }
}
