//! How long this device slept. The timers here stand still while it sleeps
//! on Linux, Android, HarmonyOS and Apple's systems, so a wait that a server named
//! would last a night longer than it asked for.

#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How long the device slept since it started, as far as its timers missed
/// it. Taken from two clocks of the system that nobody can set, one of which
/// goes on during sleep. In whole milliseconds, and never less than before.
/// Zero on Windows, whose `Instant` counts sleep.
pub fn slept() -> Duration {
    #[cfg(test)]
    let made_up = MADE_UP.get();
    #[cfg(not(test))]
    let made_up = Duration::ZERO;
    system() + made_up
}

/// `CLOCK_BOOTTIME` is `CLOCK_MONOTONIC` and the time the system was
/// suspended (clock_gettime(2)).
#[cfg(all(unix, not(target_vendor = "apple")))]
fn system() -> Duration {
    longest(asleep(
        || read(libc::CLOCK_BOOTTIME),
        || read(libc::CLOCK_MONOTONIC),
    ))
}

/// `CLOCK_MONOTONIC_RAW` goes on while the system is asleep, and
/// `CLOCK_UPTIME_RAW` is the same clock without that time (clock_gettime(3)).
#[cfg(target_vendor = "apple")]
fn system() -> Duration {
    longest(asleep(
        || read(libc::CLOCK_MONOTONIC_RAW),
        || read(libc::CLOCK_UPTIME_RAW),
    ))
}

#[cfg(not(unix))]
fn system() -> Duration {
    Duration::ZERO
}

/// The whole milliseconds that `always`, the clock that goes on during
/// sleep, is ahead of `awake`. Some time passes between the two reads, so
/// `always` is read first: that time then never looks like sleep.
#[cfg(any(unix, test))]
fn asleep(always: impl FnOnce() -> Duration, awake: impl FnOnce() -> Duration) -> u64 {
    let always = always();
    u64::try_from(always.saturating_sub(awake()).as_millis()).unwrap_or(u64::MAX)
}

/// The most that was measured so far. A measurement comes out shorter when
/// more time passed between its two reads.
#[cfg(unix)]
fn longest(millis: u64) -> Duration {
    static LONGEST: AtomicU64 = AtomicU64::new(0);
    Duration::from_millis(LONGEST.fetch_max(millis, Ordering::Relaxed).max(millis))
}

#[cfg(unix)]
fn read(clock: libc::clockid_t) -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is valid for the call, which only writes to it.
    if unsafe { libc::clock_gettime(clock, &raw mut time) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(
        u64::try_from(time.tv_sec).unwrap_or_default(),
        u32::try_from(time.tv_nsec).unwrap_or_default(),
    )
}

#[cfg(test)]
thread_local! {
    static MADE_UP: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

/// The device sleeps for `time`, for what a test runs on this thread.
#[cfg(test)]
pub(crate) fn sleep_for(time: Duration) {
    MADE_UP.set(MADE_UP.get() + time);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sleep_counts() {
        let before = slept();
        std::thread::sleep(Duration::from_millis(20));
        assert!(slept().saturating_sub(before) < Duration::from_millis(15));
        sleep_for(Duration::from_secs(3600));
        assert!(slept() - before >= Duration::from_secs(3599));
    }

    /// Both clocks go on between the two reads.
    #[test]
    fn the_time_between_the_reads_is_no_sleep() {
        let night = Duration::from_secs(8 * 3600);
        for nanos in [1, 684, 24_000, 999_999] {
            let between = Duration::from_nanos(nanos);
            let time = std::cell::Cell::new(Duration::from_secs(4163));
            let tick = || {
                time.set(time.get() + between);
                time.get()
            };
            for _ in 0..1000 {
                assert_eq!(asleep(tick, tick), 0);
                let slept = night + Duration::from_millis(1);
                assert_eq!(asleep(|| tick() + slept, tick), 8 * 3_600_000);
            }
        }
        // A busy device can take far longer over it.
        let long = || Duration::from_secs(5);
        assert_eq!(asleep(Duration::default, long), 0);
    }

    #[test]
    fn the_time_slept_never_goes_back() {
        let mut last = slept();
        for _ in 0..100_000 {
            let now = slept();
            assert!(now >= last, "{last:?} to {now:?}");
            last = now;
        }
    }
}
