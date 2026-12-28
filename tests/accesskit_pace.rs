//! A moving window doesn't build its accessibility tree in every frame.
//!
//! These check the rule, not that the adapter in accesskit.rs goes by it. The
//! proof of that is the try on Windows with a screen reader.

#[path = "../crates/i-slint-backend-winit/accesskit_pace.rs"]
mod accesskit_pace;

use accesskit_pace::{GATHER, PACE, wait, wait_for_frame};
use std::time::Duration;

const FRAME: Duration = Duration::from_millis(16);

#[test]
fn the_first_change_waits_for_the_frame() {
    assert_eq!(wait(None), GATHER);
    assert_eq!(wait(Some(PACE)), GATHER);
    assert_eq!(wait(Some(Duration::from_secs(60))), GATHER);

    // The frame that shows the change is drawn after 50 ms.
    let mut now = wait(None);
    while let Some(more) = wait_for_frame(now < Duration::from_millis(50), now) {
        now += more;
    }
    assert!(
        (Duration::from_millis(50)..Duration::from_millis(60)).contains(&now),
        "{now:?}"
    );
}

#[test]
fn no_change_waits_longer_than_the_pace() {
    // A frame is always still to be drawn, in a window nobody can see for example.
    for since_last_update in (0..400).step_by(7).map(Duration::from_millis) {
        let mut now = wait(Some(since_last_update));
        while let Some(more) = wait_for_frame(true, now) {
            assert!(!more.is_zero());
            now += more;
        }
        assert_eq!(now, PACE);
    }
}

#[test]
fn a_moving_window_keeps_the_pace() {
    let (mut now, mut updates) = (Duration::ZERO, Vec::new());
    let mut due = None;
    while now < Duration::from_secs(3) {
        if due.is_some_and(|due| due <= now) {
            due = None;
            updates.push(now);
        }
        // Every frame changes something.
        due = due.or(Some(now + wait(updates.last().map(|last| now - *last))));
        now += FRAME;
    }
    let gaps: Vec<_> = updates.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(gaps.len() > 15);
    assert!(
        gaps.iter()
            .all(|gap| (PACE..=PACE + 2 * FRAME).contains(gap)),
        "{gaps:?}"
    );
}
