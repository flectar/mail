//! A moving window builds its accessibility tree once it stands still, not in every frame.

#[path = "../crates/i-slint-backend-winit/accesskit_pace.rs"]
mod accesskit_pace;

use accesskit_pace::{SETTLE, waits};
use std::time::Duration;

const FRAME: Duration = Duration::from_millis(16);

#[test]
fn the_tree_waits_while_the_window_changes() {
    assert!(waits(Duration::from_millis(500), FRAME, false));
    // The last frames of an animation may change nothing the tree tells of.
    assert!(waits(Duration::from_millis(500), SETTLE, true));
}

#[test]
fn a_window_that_stands_still_has_its_tree_built() {
    assert!(!waits(SETTLE, SETTLE, false));
}

#[test]
fn a_window_that_never_stands_still_has_its_tree_built_each_second() {
    assert!(!waits(Duration::from_secs(1), Duration::ZERO, true));
}
