//! A moving window doesn't build its accessibility tree in every frame.
//!
//! These check the rule, not that the adapter in accesskit.rs goes by it. The
//! proof of that is the try on Windows with a screen reader.

#[path = "../crates/i-slint-backend-winit/accesskit_pace.rs"]
mod accesskit_pace;

use accesskit_pace::{PACE, wait};
use std::time::Duration;

const FRAME: Duration = Duration::from_millis(16);

#[test]
fn the_first_change_is_sent_at_once() {
    assert_eq!(wait(None), Duration::ZERO);
    assert_eq!(wait(Some(PACE)), Duration::ZERO);
    assert_eq!(wait(Some(Duration::from_secs(60))), Duration::ZERO);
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
