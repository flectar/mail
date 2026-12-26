//! How long this device slept. The timers here stand still while it sleeps
//! on Linux, Android, HarmonyOS and Apple's systems, so a wait that a server named
//! would last a night longer than it asked for.

use std::time::Duration;

/// How long the device slept since it started, as far as its timers missed
/// it. Taken from two clocks of the system that nobody can set, one of which
/// goes on during sleep. Zero on Windows, whose `Instant` counts sleep.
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
    let awake = read(libc::CLOCK_MONOTONIC);
    read(libc::CLOCK_BOOTTIME).saturating_sub(awake)
}

/// `CLOCK_MONOTONIC_RAW` goes on while the system is asleep, and
/// `CLOCK_UPTIME_RAW` is the same clock without that time (clock_gettime(3)).
#[cfg(target_vendor = "apple")]
fn system() -> Duration {
    let awake = read(libc::CLOCK_UPTIME_RAW);
    read(libc::CLOCK_MONOTONIC_RAW).saturating_sub(awake)
}

#[cfg(not(unix))]
fn system() -> Duration {
    Duration::ZERO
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
}
