//! New mail of a Graph account sooner than at the account's interval (#1928):
//! between two checks of every folder, the Inbox is asked for its changes on
//! its own, about every half a minute.
//!
//! Microsoft Graph tells of changes only at an address that it can reach, or
//! through a service in Azure
//! (https://learn.microsoft.com/graph/change-notifications-overview), and this
//! device has neither. So it asks, with the delta query that Microsoft advises
//! for a local copy of a folder
//! (https://learn.microsoft.com/graph/delta-query-messages). With nothing new
//! that is one small request. The limit is 10,000 in ten minutes for an app and
//! a mailbox (https://learn.microsoft.com/graph/throttling-limits), of which
//! this takes 20.
//!
//! The account's worker does it as a pass of one folder, so it never runs
//! beside another pass, and both go on from the same stored state.

use super::push::Scope;
use crate::exchange::notifications::Changes;
use crate::net::slept;
use crate::sync::pacing;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// The time from one look at the account to the next one at its Inbox.
pub(super) const EVERY: Duration = Duration::from_secs(30);

/// A check of every folder that comes this soon after makes a look at the
/// Inbox needless.
const SPARED: Duration = Duration::from_secs(15);

/// When the account's Inbox is next asked for on its own.
pub(super) struct Look {
    at: Option<Instant>,
    /// How long the device had slept when that was set.
    slept: Duration,
    /// It was late, and waited once for word of the network.
    waited: bool,
    /// Whether the app is in front of the user ([`crate::foreground`]).
    in_front: watch::Receiver<bool>,
}

impl Look {
    pub(super) fn new(in_front: watch::Receiver<bool>) -> Self {
        Self {
            at: None,
            slept: Duration::ZERO,
            waited: false,
            in_front,
        }
    }

    /// Sets the next one after a pass, before the check of every folder that is
    /// due at `check`. Without one there, as in an account that checks only
    /// when asked, there is none here either.
    pub(super) fn plan(&mut self, check: Option<Instant>) {
        let at = Instant::now() + pacing::varied(EVERY);
        self.at = check.is_some_and(|check| at + SPARED < check).then_some(at);
        self.slept = slept();
        self.waited = false;
    }

    /// Waits for it, and as long as the app isn't in front. One that is late
    /// then, as after sleep, waits a moment more: the connection may be dead,
    /// and the word that the network is back has everything checked over a new
    /// one. With many accounts that word can come later than this, and the look
    /// then fails first, within the time a request may take.
    pub(super) async fn due(&mut self) {
        loop {
            let Some(at) = self.at else {
                return std::future::pending().await;
            };
            tokio::time::sleep_until(at).await;
            if self.in_front.wait_for(|in_front| *in_front).await.is_err() {
                return std::future::pending().await;
            }
            let late =
                Instant::now().saturating_duration_since(at) + slept().saturating_sub(self.slept);
            if self.waited || late < pacing::SOONEST {
                return;
            }
            self.waited = true;
            self.at = Some(Instant::now() + pacing::SOONEST);
        }
    }
}

/// A pass of the folder with the id `inbox` alone.
pub(super) fn only(inbox: String) -> Scope {
    Scope::Pushed(Changes {
        folders: [inbox].into(),
        tree: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long a look waits, or None if it is still to come after ten minutes.
    async fn waits(look: &mut Look) -> Option<Duration> {
        let started = Instant::now();
        let due = tokio::time::timeout(Duration::from_secs(600), look.due());
        due.await.ok().map(|()| started.elapsed())
    }

    fn in_minutes(minutes: u64) -> Option<Instant> {
        Some(Instant::now() + Duration::from_secs(minutes * 60))
    }

    fn about_half_a_minute(waited: Option<Duration>) -> bool {
        waited.is_some_and(|waited| (28..=32).contains(&waited.as_secs()))
    }

    #[tokio::test(start_paused = true)]
    async fn the_inbox_is_looked_at_between_two_checks() {
        let (_front, in_front) = watch::channel(true);
        let mut look = Look::new(in_front);
        assert_eq!(waits(&mut look).await, None, "before the first check");
        look.plan(in_minutes(5));
        assert!(about_half_a_minute(waits(&mut look).await));
        // Once between two checks a minute apart.
        look.plan(in_minutes(1));
        assert!(about_half_a_minute(waits(&mut look).await));
        look.plan(Some(Instant::now() + EVERY));
        assert_eq!(waits(&mut look).await, None, "a check comes anyway");
        look.plan(None);
        assert_eq!(waits(&mut look).await, None, "only when asked");
    }

    #[tokio::test(start_paused = true)]
    async fn the_inbox_rests_while_the_app_is_not_in_front() {
        let (front, in_front) = watch::channel(false);
        let mut look = Look::new(in_front);
        look.plan(in_minutes(60));
        assert_eq!(waits(&mut look).await, None);
        front.send_replace(true);
        assert_eq!(waits(&mut look).await.unwrap().as_secs(), 5);
    }

    #[tokio::test(start_paused = true)]
    async fn after_sleep_the_inbox_leaves_time_for_a_new_connection() {
        let (_front, in_front) = watch::channel(true);
        let mut look = Look::new(in_front);
        look.plan(in_minutes(60));
        crate::net::sleep_for(Duration::from_secs(3600));
        let waited = waits(&mut look).await.unwrap();
        assert!(waited >= Duration::from_secs(33), "{waited:?}");
        // A worker that was busy waits once, not each time.
        look.plan(in_minutes(60));
        tokio::time::advance(Duration::from_secs(50)).await;
        assert!(
            tokio::time::timeout(Duration::from_secs(1), look.due())
                .await
                .is_err()
        );
        tokio::time::advance(Duration::from_secs(50)).await;
        assert_eq!(waits(&mut look).await, Some(Duration::ZERO));
    }
}
