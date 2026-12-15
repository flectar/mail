//! Whether a click on a notification is opening the app's own window.
//!
//! macOS brings an application to the front when the user clicks one of its
//! notifications. An application with no visible window is asked to reopen
//! instead, and AppKit answers that with a reopen Apple Event. Flectar Mail
//! answers it by bringing its main window up (see
//! [`crate::window_controller`]), which is right for a click on the Dock
//! icon and wrong for a click on a notification: the notification opens the
//! conversation in a window of its own, and the main window would come up
//! beside it.
//!
//! This module is the meeting point of the two. The notification records that
//! it has taken the click over; the reopen handler asks whether it may still
//! bring the main window up. The record is short-lived, so a reopen that
//! follows for another reason is answered as usual.
//!
//! The two arrive from the same system call, in either order, so both are
//! covered: a reopen waits a moment for a click to claim it, and a click
//! that arrives after a reopen raised the main window puts it back down.

use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a notification's claim on the app's front stays valid. The
/// reopen event and the click arrive together, within milliseconds of each
/// other, so the claim only has to outlive that pair.
const CLAIM: Duration = Duration::from_millis(500);

/// How long a reopen that brought the main window up is remembered. The
/// click that came with it follows within milliseconds; a later one means
/// the window came up for another reason and must stay.
///
/// The reopen and the click are two deliveries of one user action, and the
/// reopen is the one that arrives first. A raise this recent therefore
/// belongs to the click that follows it, and the window goes back down.
/// The window is only remembered when the reopen raised a window that was
/// hidden, so a window the user had open is never touched.
const RAISED: Duration = Duration::from_millis(500);

/// The moment the process started, the base the times below count from.
fn base() -> Instant {
    static BASE: OnceLock<Instant> = OnceLock::new();
    *BASE.get_or_init(Instant::now)
}

/// The time in milliseconds since [`base`], counted from one, so that zero
/// means "never" and a time of zero is still a time.
fn now() -> u64 {
    base().elapsed().as_millis() as u64 + 1
}

/// Whether `at` is a time this module recorded, as opposed to "never".
fn recorded(at: u64) -> bool {
    at != 0
}

/// When a notification last took a click over, or zero for never. The
/// platform hands the click to the app on the main thread, but a handler may
/// run on another, so the times are shared by every thread.
static CLAIMED_AT: AtomicU64 = AtomicU64::new(0);

/// When a reopen last brought the main window up, or zero for never.
static RAISED_AT: AtomicU64 = AtomicU64::new(0);

/// Record that a click on a notification is opening a window of its own, so
/// the reopen event macOS sends with it does not bring the main window up.
pub(crate) fn claim() {
    CLAIMED_AT.store(now(), Ordering::Release);
}

/// Give up the claim, so the next reopen brings the main window up as usual.
/// Used when the notification could not open its own window.
pub(crate) fn release() {
    CLAIMED_AT.store(0, Ordering::Release);
}

/// Whether the app may still bring its main window up for a reopen.
///
/// True while a notification's claim holds: the notification opens its own
/// window, and the main window would come up beside it. False once the
/// claim is stale, or when no notification has claimed the click.
pub(crate) fn may_raise_main_window() -> bool {
    let claimed = CLAIMED_AT.load(Ordering::Acquire);
    !recorded(claimed) || now().saturating_sub(claimed) >= CLAIM.as_millis() as u64
}

/// Record what a reopen did to the main window, so a click on a
/// notification that arrives afterwards can put it back down.
///
/// Only a window that was hidden counts: a window the user already had open
/// was merely brought forward, and it stays. A reopen that raised nothing
/// clears an earlier record, so the newest reopen is the one that counts.
pub(crate) fn note_raised(raised: bool) {
    if raised {
        RAISED_AT.store(now(), Ordering::Release);
    } else {
        RAISED_AT.store(0, Ordering::Release);
    }
}

/// Whether a reopen brought the main window up a moment ago. The window is
/// then one this click caused, and must go back down.
pub(crate) fn raised_moments_ago() -> bool {
    let raised = RAISED_AT.load(Ordering::Acquire);
    recorded(raised) && now().saturating_sub(raised) < RAISED.as_millis() as u64
}

/// How long a reopen waits for a click to claim it. The two arrive from the
/// same system call, but the click may come second.
pub(crate) const REOPEN_WAIT: Duration = Duration::from_millis(150);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The module's state is global, as it must be, so its tests take turns.
    static LOCK: Mutex<()> = Mutex::new(());

    /// Take the module's state for the duration of a test.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn a_notification_claim_keeps_the_main_window_down() {
        let _guard = alone();
        release();
        assert!(
            may_raise_main_window(),
            "without a claim, the window may come up"
        );
        claim();
        assert!(
            !may_raise_main_window(),
            "a claimed click must not raise it"
        );
        release();
        assert!(
            may_raise_main_window(),
            "a released claim lets it come up"
        );
    }

    #[test]
    fn a_raised_window_is_remembered_briefly() {
        let _guard = alone();
        assert!(!raised_moments_ago(), "nothing raised it yet");
        note_raised(true);
        assert!(raised_moments_ago(), "a reopen just raised it");
    }

    #[test]
    fn a_window_that_was_already_open_is_not_remembered() {
        let _guard = alone();
        note_raised(false);
        assert!(
            !raised_moments_ago(),
            "a window the user had open stays"
        );
    }

    #[test]
    fn a_raise_is_only_remembered_for_the_click_that_came_with_it() {
        // The window must not be put back down for a click that arrives
        // long after the reopen, such as the user opening the app from the
        // Dock and then clicking a notification a moment later.
        assert!(
            RAISED < Duration::from_secs(1),
            "a raise must not be remembered for long"
        );
        assert!(
            RAISED >= CLAIM,
            "the raise must outlive the wait for the click"
        );
    }
}
