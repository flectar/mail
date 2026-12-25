//! When a connection apart from the mail, a calendar's or the contacts',
//! asks its server again. One that wasn't reached is tried again soon, as
//! mail is (see [`super::pacing`]), rather than at the next check. One whose
//! server asked to wait isn't asked before, not even by a check someone asks
//! for when the server named the wait. Where the system wakes the app in the
//! background, nothing is tried again until the app is in front.

use std::time::Duration;

use tokio::time::Instant;

use super::pacing::{NAMED_MOST, Retry};
use crate::error::{CoreError, Result};

/// Why a check runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// Someone or something asked for it, such as a change to send.
    Asked,
    /// The time between checks is over.
    Due,
    /// A connection that failed is to be tried again.
    Again,
}

/// How the last try of a connection went, and when the next is due.
#[derive(Debug, Default)]
pub(crate) struct ServerWait {
    retry: Retry,
    next: Option<Next>,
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
    /// Keep how a try went. A server that answered, or refused the sign-in,
    /// was reached: the next check comes in its time.
    pub fn tried<T>(&mut self, result: &Result<T>) {
        let Err(error) = result else {
            return self.reached();
        };
        let named = match error {
            CoreError::RateLimited { retry_after, .. } => *retry_after,
            _ if unreached(error) => None,
            _ => return self.reached(),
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

    fn reached(&mut self) {
        self.retry.reset();
        self.next = None;
    }

    /// When to try again, if the last try failed that way.
    pub fn again_at(&self) -> Option<Instant> {
        self.next.map(|next| next.at)
    }

    /// Whether `check` leaves the connection out.
    pub fn sits_out(&self, check: Check) -> bool {
        let waits = |next: Next| next.at > Instant::now();
        match check {
            Check::Asked => self.next.is_some_and(|next| next.named && waits(next)),
            Check::Due => self.next.is_some_and(|next| next.limited && waits(next)),
            Check::Again => self.next.is_none_or(waits),
        }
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
            assert!(!wait.sits_out(Check::Asked));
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
    async fn a_refused_sign_in_and_an_answer_wait_for_the_next_check() {
        for error in [CoreError::NeedsReauth, CoreError::CalDav("HTTP 500".into())] {
            let mut wait = ServerWait::default();
            wait.tried::<()>(&Err(CoreError::Offline));
            wait.tried::<()>(&Err(error));
            assert_eq!(wait.again_at(), None);
            assert!(!wait.sits_out(Check::Asked) && !wait.sits_out(Check::Due));
            assert!(wait.sits_out(Check::Again));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_the_server_named_holds_for_every_check() {
        let mut wait = ServerWait::default();
        wait.tried(&limited(Some(Duration::from_secs(600))));
        tokio::time::advance(Duration::from_secs(599)).await;
        for check in [Check::Asked, Check::Due, Check::Again] {
            assert!(wait.sits_out(check), "{check:?}");
        }
        tokio::time::sleep_until(wait.again_at().unwrap()).await;
        for check in [Check::Asked, Check::Due, Check::Again] {
            assert!(!wait.sits_out(check), "{check:?}");
        }
    }

    /// Without a named wait someone may ask again, and the answer to that
    /// may name one that is longer than what was left.
    #[tokio::test(start_paused = true)]
    async fn a_wait_without_a_time_is_only_for_checks_nobody_asked_for() {
        let mut wait = ServerWait::default();
        wait.tried(&limited(None));
        assert!(!wait.sits_out(Check::Asked));
        assert!(wait.sits_out(Check::Due) && wait.sits_out(Check::Again));
        wait.tried(&limited(Some(Duration::from_secs(3600))));
        assert!(wait.again_at().unwrap() - Instant::now() >= Duration::from_secs(3600));
        assert!(wait.sits_out(Check::Asked));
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
