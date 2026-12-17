//! macOS may send a reopen Apple Event with a notification click, in either
//! order. Only that reopen should leave the main window alone. A later click
//! on the Dock must work even while the reader is still opening.

use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

pub(crate) const REOPEN_WAIT: Duration = Duration::from_millis(100);

// The notification delegate can run off the main thread.
static CLICK: Mutex<Option<Instant>> = Mutex::new(None);

pub(crate) fn record(at: Instant) {
    *CLICK.lock().unwrap_or_else(PoisonError::into_inner) = Some(at);
}

/// Compare event times, even if the UI thread ran the timer late.
pub(crate) fn take_for(reopen: Instant) -> bool {
    CLICK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take_if(|&mut click| click <= reopen + REOPEN_WAIT && reopen <= click + REOPEN_WAIT)
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_click_claims_one_nearby_reopen_in_either_order() {
        let start = Instant::now();
        let shortly_after = start + Duration::from_millis(10);
        let later = start + REOPEN_WAIT + Duration::from_millis(1);
        assert!(!take_for(start));
        record(start);
        assert!(take_for(shortly_after));
        assert!(!take_for(shortly_after));

        record(start);
        assert!(!take_for(later));

        // The reopen came first. A late timer for it must leave a newer
        // click for the reopen that goes with it.
        record(later);
        assert!(!take_for(start));
        assert!(take_for(shortly_after));
        assert!(!take_for(later));
    }
}
