//! Waiting for a time of day, such as the end of a snooze. The runtime's
//! timers count the time the computer is awake: they stand still while it
//! sleeps, and know nothing of a clock that is set.

use crate::models::now_ms;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::time::Instant;

/// How often the clock is read where the system has no timer for a time of
/// day, so how late a wait can end after the computer slept.
const BEAT: Duration = Duration::from_secs(30);

/// Wait until the clock shows `at`, in milliseconds since 1970, or a later
/// time: also when the computer slept or its clock was set meanwhile.
pub async fn until(at: i64) {
    while now_ms() < at {
        #[cfg(clock_timers)]
        match timer::rings(at).await {
            // The time has come, or the clock was set and is read again.
            Ok(()) => continue,
            Err(error) => tracing::debug!(%error, "no timer for a time of day"),
        }
        let left = u64::try_from(at.saturating_sub(now_ms())).unwrap_or(0);
        let now = Instant::now();
        let look = (now + BEAT.min(Duration::from_millis(left))).min(next_beat(now));
        tokio::time::sleep_until(look).await;
    }
}

/// When the clock is read next. Everything that waits reads it at the same
/// moments, so that together they wake the processor once.
fn next_beat(now: Instant) -> Instant {
    static FIRST: LazyLock<Instant> = LazyLock::new(Instant::now);
    let since = now.saturating_duration_since(*FIRST).as_millis();
    let into = u64::try_from(since % BEAT.as_millis()).unwrap_or(0);
    now + BEAT - Duration::from_millis(into)
}

/// Linux's timers for a time of day. One goes off as the computer wakes when
/// its time passed during sleep, and as the clock is set.
#[cfg(clock_timers)]
mod timer {
    use rustix::time::{
        Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create,
        timerfd_settime,
    };
    use tokio::io::{Interest, unix::AsyncFd};

    /// Wait until the clock shows `at` or is set.
    pub(super) async fn rings(at: i64) -> std::io::Result<()> {
        let timer = timerfd_create(
            TimerfdClockId::Realtime,
            TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC,
        )?;
        let once = Itimerspec {
            it_interval: Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: Timespec {
                tv_sec: at.div_euclid(1_000),
                tv_nsec: (at.rem_euclid(1_000) * 1_000_000) as _,
            },
        };
        let flags = TimerfdTimerFlags::ABSTIME | TimerfdTimerFlags::CANCEL_ON_SET;
        timerfd_settime(&timer, flags, &once)?;
        // SAFETY: the `AsyncFd` owns the timer, which nothing closes or replaces.
        let timer = unsafe { AsyncFd::register_with_interest(timer, Interest::READABLE)? };
        let _ready = timer.readable().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_wait_ends_at_its_time() {
        let at = now_ms() + 300;
        let waited = tokio::time::timeout(Duration::from_secs(10), until(at));
        waited.await.expect("the clock got there");
        assert!(now_ms() >= at);
        // One that passed holds nothing up.
        for passed in [at, 0, i64::MIN] {
            until(passed).await;
        }
    }

    #[tokio::test]
    async fn waits_share_their_looks_at_the_clock() {
        let now = Instant::now();
        let first = next_beat(now);
        assert!(first > now && first <= now + BEAT);
        for later in [1, 7_000, 29_000].map(|ms| now + Duration::from_millis(ms)) {
            let next = next_beat(later);
            assert!(next > later && next <= later + BEAT);
            // Rounded to a millisecond, which is what a timer keeps.
            let apart = next.saturating_duration_since(first).as_millis();
            assert!([0, 1, 29_999, 30_000].contains(&apart), "{apart} ms apart");
        }
    }

    /// A time of day the timer takes, and one that rings at once: after the
    /// computer slept, its time has passed by the clock.
    #[cfg(clock_timers)]
    #[tokio::test]
    async fn the_system_times_a_time_of_day() {
        let soon = |at| tokio::time::timeout(Duration::from_secs(10), timer::rings(at));
        soon(now_ms() - 60_000).await.unwrap().unwrap();
        let at = now_ms() + 200;
        soon(at).await.unwrap().unwrap();
        assert!(now_ms() >= at);
        // The furthest one an account can hold.
        let far = timer::rings(crate::db::repo::actions::HELD);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), far)
                .await
                .is_err()
        );
    }
}
