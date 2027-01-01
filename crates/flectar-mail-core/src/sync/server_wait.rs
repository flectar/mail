//! When a connection apart from the mail, a calendar's or the contacts',
//! asks its server again. One that wasn't reached is tried again soon, as
//! mail is (see [`super::pacing`]), rather than at the next check. One whose
//! server asked to wait isn't asked before, not even by a check someone asks
//! for when the server named the wait, of which a day counts at most. One
//! that refused the sign-in is asked again as seldom as mail signs in then,
//! unless someone asks: servers block an address for a password that fails
//! too often. The time a device sleeps counts as waited. Where the system
//! wakes the app in the background, nothing is tried again until the app is in
//! front.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::time::Instant;

use super::pacing::{NAMED_MOST, REFUSED_FIRST, REFUSED_MOST, Retry, doubled, earlier};
use crate::error::{CoreError, Result};

/// The time by a clock that goes on while the device sleeps. It is only for
/// comparing with itself: a timer set to it would wait for the time slept.
pub(crate) fn now() -> Instant {
    Instant::now() + crate::net::slept()
}

/// Why a check runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// Someone asked for it, or did something that needs it, such as a change
    /// to send or a new password.
    Asked,
    /// The app found a reason by itself, such as a change to send again.
    Woken,
    /// The network came back or changed.
    Returned,
    /// The time between checks is over.
    Due,
    /// A connection that failed is to be tried again.
    Again,
    /// A connection has more to send than went at once.
    More,
}

/// Why a task was nudged, as a nudge itself doesn't say: several that come
/// together are one.
#[derive(Debug, Clone, Default)]
pub(crate) struct Reasons {
    asked: Arc<AtomicBool>,
    returned: Arc<AtomicBool>,
}

impl Reasons {
    /// Someone asked for the check, see [`Check::Asked`].
    pub fn note_asked(&self) {
        self.asked.store(true, Ordering::Relaxed);
    }

    /// The network came back, see [`Check::Returned`].
    pub fn note_return(&self) {
        self.returned.store(true, Ordering::Relaxed);
    }

    /// Why the check runs that comes now, for `check` unless someone asked
    /// for it or the network came back. None of it is left for a later one.
    pub fn take(&self, check: Check) -> Check {
        let returned = self.returned.swap(false, Ordering::Relaxed);
        if self.asked.swap(false, Ordering::Relaxed) || check == Check::Asked {
            Check::Asked
        } else if returned {
            Check::Returned
        } else {
            check
        }
    }
}

/// How the last try of a connection went, and when the next is due.
#[derive(Debug, Default)]
pub(crate) struct ServerWait {
    retry: Retry,
    next: Option<Next>,
    refused: Option<Refused>,
    /// How long the device had slept when that was last looked at.
    slept: Duration,
}

/// The server refused the sign-in.
#[derive(Debug, Clone, Copy)]
struct Refused {
    times: u32,
    /// When to sign in again, unless someone asks before.
    again: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Next {
    at: Instant,
    /// The server asked to wait.
    limited: bool,
    /// And said how long.
    named: bool,
}

impl ServerWait {
    /// Keep how a try went. After a server answered, the next check comes in
    /// its time.
    pub fn tried<T>(&mut self, result: &Result<T>) {
        self.tried_with(result.as_ref().err());
    }

    /// As [`Self::tried`], after several tries of one server with these
    /// `failures`, the first of which that has the next try wait counts for
    /// all.
    pub fn tried_with<'a>(&mut self, failures: impl IntoIterator<Item = &'a CoreError>) {
        self.count_sleep();
        let error = failures.into_iter().find(|error| {
            matches!(
                error,
                CoreError::NeedsReauth | CoreError::RateLimited { .. }
            ) || unreached(error)
        });
        let Some(error) = error else {
            return self.reached();
        };
        if matches!(error, CoreError::NeedsReauth) {
            return self.refused();
        }
        let named = match error {
            CoreError::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        };
        let at = self.retry.failed(error);
        self.next = Some(Next {
            // A try that came before its time leaves the wait as it was, but
            // the server may have named a longer one.
            at: named.map_or(at, |wait| at.max(Instant::now() + wait.min(NAMED_MOST))),
            limited: matches!(error, CoreError::RateLimited { .. }),
            named: named.is_some(),
        });
    }

    /// The time the device slept since counts as waited, which the timers
    /// miss.
    fn count_sleep(&mut self) {
        let slept = crate::net::slept();
        let missed = slept.saturating_sub(self.slept);
        self.slept = slept;
        if missed.is_zero() {
            return;
        }
        self.retry.count_sleep(missed);
        if let Some(next) = &mut self.next {
            next.at = earlier(next.at, missed);
        }
        if let Some(refused) = &mut self.refused {
            refused.again = earlier(refused.again, missed);
        }
    }

    fn reached(&mut self) {
        self.retry.reset();
        self.next = None;
        self.refused = None;
    }

    fn refused(&mut self) {
        self.retry.reset();
        self.next = None;
        self.refused = Some(match self.refused {
            // Someone asked before its time: the wait goes on.
            Some(refused) if refused.again > Instant::now() => refused,
            before => {
                let times = before.map_or(0, |refused| refused.times);
                Refused {
                    times: times.saturating_add(1),
                    again: Instant::now() + doubled(REFUSED_FIRST, REFUSED_MOST, times),
                }
            }
        });
    }

    /// When to try again, if the server wasn't reached or asked to wait.
    pub fn again_at(&self) -> Option<Instant> {
        self.next.map(|next| match self.refused {
            Some(refused) => next.at.max(refused.again),
            None => next.at,
        })
    }

    /// Whether the server named a wait that goes on.
    pub fn is_named(&self) -> bool {
        self.next
            .is_some_and(|next| next.named && next.at > Instant::now())
    }

    /// Whether `check` leaves the connection out. One that is asked for
    /// brings the next try forward, though not to a moment after the last, as
    /// it does for mail (see [`Retry::sooner`]).
    pub fn sits_out(&mut self, check: Check) -> bool {
        self.count_sleep();
        let now = Instant::now();
        if check != Check::Asked && self.refused.is_some_and(|refused| refused.again > now) {
            return true;
        }
        if matches!(check, Check::Asked | Check::Woken)
            && let Some(next) = &mut self.next
            && !next.named
        {
            next.at = self.retry.sooner(next.at);
        }
        let waits = |next: Next| next.at > now;
        match check {
            Check::Asked | Check::Woken | Check::More => self.next.is_some_and(waits),
            Check::Due | Check::Returned => {
                self.next.is_some_and(|next| next.limited && waits(next))
            }
            Check::Again => self.next.is_none_or(waits),
        }
    }
}

/// How many times in a row a server that answers otherwise didn't say which
/// calendars or address books it has.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListFailures(u32);

impl ListFailures {
    /// It wasn't reached, so it is asked with the next check.
    pub const NONE: Self = Self(0);
    const AGAIN_FIRST: Duration = Duration::from_secs(60);
    const AGAIN_MOST: Duration = Duration::from_secs(60 * 60);

    /// One more after those `before`.
    pub fn after(before: Option<Self>) -> Self {
        Self(before.map_or(1, |failures| failures.0.saturating_add(1)))
    }

    /// How long it isn't asked again: one failure may be over by the next
    /// check, and a server that never says is asked once an hour in the end.
    pub fn wait(self) -> Duration {
        self.0.checked_sub(2).map_or(Duration::ZERO, |times| {
            doubled(Self::AGAIN_FIRST, Self::AGAIN_MOST, times)
        })
    }
}

/// Whether the server wasn't reached, or the connection to it broke.
fn unreached(error: &CoreError) -> bool {
    error.never_connected() || matches!(error, CoreError::Network(_))
}

/// When the next check of a task runs by itself, and why: the first of
/// `again`, when its connections are to be tried again, and the time after
/// `last`, the last check of them all. Only an app that is `in_front` tries
/// again before that.
pub(crate) fn next_check(
    last: Instant,
    interval: Duration,
    again: impl IntoIterator<Item = Instant>,
    in_front: bool,
) -> (Instant, Check) {
    let due = last + interval;
    match again.into_iter().min().filter(|_| in_front) {
        Some(again) if again < due => (again, Check::Again),
        _ => (due, Check::Due),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LimitKind;

    fn limited(retry_after: Option<Duration>) -> Result<()> {
        Err(CoreError::RateLimited {
            service: "dav.example.com".into(),
            kind: LimitKind::Requests,
            retry_after,
            detail: "HTTP 429".into(),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn one_that_was_not_reached_is_tried_again_soon_and_later_each_time() {
        let mut wait = ServerWait::default();
        let mut waits = Vec::new();
        for _ in 0..12 {
            wait.tried::<()>(&Err(CoreError::Offline));
            assert!(!wait.sits_out(Check::Due));
            assert!(wait.sits_out(Check::Again));
            let at = wait.again_at().unwrap();
            waits.push(at - Instant::now());
            tokio::time::sleep_until(at).await;
            assert!(!wait.sits_out(Check::Again));
        }
        assert!(waits[0] <= Duration::from_secs(2), "{waits:?}");
        assert!(waits[4] > waits[0] * 4, "{waits:?}");
        assert!(waits[11] <= Duration::from_secs(6 * 60 + 15), "{waits:?}");

        wait.tried(&Ok(()));
        assert_eq!(wait.again_at(), None);
        wait.tried::<()>(&Err(CoreError::Network("reset".into())));
        assert!(wait.again_at().unwrap() - Instant::now() <= Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_waits_for_the_next_check() {
        let mut wait = ServerWait::default();
        wait.tried::<()>(&Err(CoreError::Offline));
        wait.tried::<()>(&Err(CoreError::CalDav("HTTP 500".into())));
        assert_eq!(wait.again_at(), None);
        assert!(!wait.sits_out(Check::Asked) && !wait.sits_out(Check::Due));
        assert!(wait.sits_out(Check::Again));
    }

    /// The same password won't do, and may get the address blocked.
    #[tokio::test(start_paused = true)]
    async fn a_refused_sign_in_is_tried_again_as_seldom_as_mail_does() {
        let mut wait = ServerWait::default();
        let mut waited = Duration::from_secs(5 * 60);
        for _ in 0..8 {
            wait.tried::<()>(&Err(CoreError::NeedsReauth));
            assert_eq!(wait.again_at(), None);
            tokio::time::advance(waited - Duration::from_secs(1)).await;
            for check in [Check::Due, Check::Woken, Check::Again] {
                assert!(wait.sits_out(check), "{check:?} after {waited:?}");
            }
            // Someone who asks is heard, and what that comes to doesn't make
            // the wait longer.
            assert!(!wait.sits_out(Check::Asked));
            wait.tried::<()>(&Err(CoreError::NeedsReauth));
            // Nor is it shorter as the network goes meanwhile.
            wait.tried::<()>(&Err(CoreError::Offline));
            assert!(wait.sits_out(Check::Due) && wait.sits_out(Check::Again));
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(!wait.sits_out(Check::Due));
            waited = (waited * 2).min(Duration::from_secs(5 * 60 * 60));
        }
        wait.tried(&Ok(()));
        assert!(!wait.sits_out(Check::Due));
    }

    /// Someone who asks again and again doesn't have the server asked more
    /// than every few seconds while it is away.
    #[tokio::test(start_paused = true)]
    async fn a_check_someone_asks_for_brings_the_next_try_forward() {
        for error in [|| Err::<(), _>(CoreError::Offline), || limited(None)] {
            let mut wait = ServerWait::default();
            for _ in 0..8 {
                wait.tried(&error());
                tokio::time::sleep_until(wait.again_at().unwrap()).await;
            }
            wait.tried(&error());
            let last = Instant::now();
            assert!(wait.again_at().unwrap() - last > Duration::from_secs(60));
            tokio::time::advance(Duration::from_secs(2)).await;
            assert!(wait.sits_out(Check::Asked));
            assert_eq!(wait.again_at(), Some(last + Duration::from_secs(5)));
            tokio::time::advance(Duration::from_secs(3)).await;
            for check in [Check::Asked, Check::Woken, Check::Again] {
                assert!(!wait.sits_out(check), "{check:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_the_server_named_holds_for_every_check() {
        let mut wait = ServerWait::default();
        wait.tried(&limited(Some(Duration::from_secs(600))));
        tokio::time::advance(Duration::from_secs(599)).await;
        for check in [Check::Asked, Check::Woken, Check::Due, Check::Again] {
            assert!(wait.sits_out(check), "{check:?}");
        }
        tokio::time::sleep_until(wait.again_at().unwrap()).await;
        for check in [Check::Asked, Check::Woken, Check::Due, Check::Again] {
            assert!(!wait.sits_out(check), "{check:?}");
        }
    }

    /// It is the longer of the server's wait and the app's own, and no more
    /// than about a day.
    #[tokio::test(start_paused = true)]
    async fn a_named_wait_is_no_shorter_than_the_apps_own() {
        let day = Duration::from_secs(24 * 60 * 60);
        let mut wait = ServerWait::default();
        wait.tried(&limited(Some(day * 30)));
        let named = wait.again_at().unwrap() - Instant::now();
        assert!(
            named >= day && named < day + Duration::from_secs(60 * 60),
            "{named:?}"
        );

        let mut wait = ServerWait::default();
        for _ in 0..6 {
            wait.tried(&limited(None));
            tokio::time::sleep_until(wait.again_at().unwrap()).await;
        }
        wait.tried(&limited(Some(Duration::from_secs(1))));
        assert!(wait.again_at().unwrap() - Instant::now() >= Duration::from_secs(60));
    }

    /// Without a named wait someone may ask again, and the answer to that
    /// may name one that is longer than what was left.
    #[tokio::test(start_paused = true)]
    async fn a_wait_without_a_time_is_only_for_checks_nobody_asked_for() {
        let mut wait = ServerWait::default();
        wait.tried(&limited(None));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(wait.sits_out(Check::Due) && wait.sits_out(Check::Again));
        assert!(!wait.sits_out(Check::Asked));
        wait.tried(&limited(Some(Duration::from_secs(3600))));
        assert!(wait.again_at().unwrap() - Instant::now() >= Duration::from_secs(3600));
        assert!(wait.sits_out(Check::Asked));
    }

    /// A server that asked to wait or refused the sign-in isn't asked sooner
    /// because the network is back, and one that wasn't reached is.
    #[tokio::test(start_paused = true)]
    async fn the_network_s_return_ends_only_waits_for_the_network() {
        let mut wait = ServerWait::default();
        wait.tried(&limited(None));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(wait.sits_out(Check::Returned));
        assert!(!wait.sits_out(Check::Asked));

        let mut wait = ServerWait::default();
        wait.tried::<()>(&Err(CoreError::NeedsReauth));
        assert!(wait.sits_out(Check::Returned));

        let mut wait = ServerWait::default();
        wait.tried::<()>(&Err(CoreError::Offline));
        assert!(!wait.sits_out(Check::Returned));
    }

    #[tokio::test(start_paused = true)]
    async fn time_asleep_counts_as_waited() {
        // What it slept before the wait doesn't.
        crate::net::sleep_for(Duration::from_secs(8 * 3600));
        let hour = Duration::from_secs(3600);
        let mut wait = ServerWait::default();
        wait.tried(&limited(Some(hour)));
        let left = wait.again_at().unwrap() - Instant::now();
        assert!(left >= hour && left < hour * 2, "{left:?}");
        assert!(wait.sits_out(Check::Returned) && wait.is_named());
        crate::net::sleep_for(hour / 2);
        assert!(wait.sits_out(Check::Returned));
        crate::net::sleep_for(hour);
        assert!(!wait.sits_out(Check::Returned));
        assert!(wait.again_at().unwrap() <= Instant::now());
        assert!(!wait.is_named());

        let mut wait = ServerWait::default();
        wait.tried::<()>(&Err(CoreError::NeedsReauth));
        assert!(wait.sits_out(Check::Due));
        crate::net::sleep_for(REFUSED_FIRST);
        assert!(!wait.sits_out(Check::Due));
    }

    #[test]
    fn a_check_runs_for_the_strongest_reason_and_leaves_none_behind() {
        let reasons = Reasons::default();
        assert_eq!(reasons.take(Check::Woken), Check::Woken);
        reasons.note_return();
        assert_eq!(reasons.take(Check::Again), Check::Returned);
        reasons.note_return();
        reasons.note_asked();
        assert_eq!(reasons.take(Check::Woken), Check::Asked);
        assert_eq!(reasons.take(Check::Due), Check::Due);
        // A check someone asked for stays one, whatever comes behind it.
        reasons.note_return();
        assert_eq!(reasons.take(Check::Asked), Check::Asked);
        assert_eq!(reasons.take(Check::Woken), Check::Woken);
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_check_is_the_first_that_is_due() {
        let last = Instant::now();
        let at = |seconds| last + Duration::from_secs(seconds);
        let interval = Duration::from_secs(300);
        assert_eq!(next_check(last, interval, [], true), (at(300), Check::Due));
        assert_eq!(
            next_check(last, interval, [at(40), at(2)], true),
            (at(2), Check::Again)
        );
        assert_eq!(
            next_check(last, interval, [at(400)], true),
            (at(300), Check::Due)
        );
        // Behind other apps it waits for the check.
        assert_eq!(
            next_check(last, interval, [at(2)], false),
            (at(300), Check::Due)
        );
    }
}
