//! When an Android display runs at its high refresh rate: while something
//! moves that a finger, a mouse or a wheel has set going, and not at rest.

use std::time::{Duration, Instant};

#[path = "../crates/i-slint-backend-android-activity/frame_rate.rs"]
mod frame_rate;
use frame_rate::FrameRate;

/// A window and its clock, which shows milliseconds since the start.
struct RatedWindow {
    start: Instant,
    rate: FrameRate,
}

impl RatedWindow {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            rate: FrameRate::default(),
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.start + Duration::from_millis(ms)
    }

    fn touch(&mut self, ms: u64) -> Option<bool> {
        let now = self.at(ms);
        self.rate.touched(now);
        self.rate.change(now)
    }

    /// An animation that draws a picture every 8 ms until it ends. Returns
    /// when the surface was asked for something, and for what.
    fn animate(&mut self, from: u64, to: u64) -> Vec<(u64, bool)> {
        (from..to)
            .step_by(8)
            .filter_map(|ms| {
                let now = self.at(ms);
                self.rate.animated(now);
                self.rate.change(now).map(|high| (ms, high))
            })
            .collect()
    }

    fn look(&mut self, ms: u64) -> Option<bool> {
        let now = self.at(ms);
        self.rate.change(now)
    }

    fn wakes_in(&self, ms: u64) -> Option<u64> {
        let left = self.rate.time_left(self.at(ms))?;
        Some(left.as_millis() as u64)
    }
}

#[test]
fn a_touch_asks_once_and_a_second_later_the_rate_goes_back() {
    let mut window = RatedWindow::new();
    assert_eq!(window.touch(0), Some(true));
    for ms in (8..2_000).step_by(8) {
        assert_eq!(window.touch(ms), None, "asked again at {ms} ms");
    }
    assert_eq!(window.look(2_991), None);
    assert_eq!(window.look(2_992), Some(false));
    assert_eq!(window.look(9_000), None);
    assert_eq!(window.touch(10_000), Some(true));
}

#[test]
fn a_glide_keeps_the_rate_until_a_second_after_its_end() {
    let mut window = RatedWindow::new();
    window.touch(0);
    assert_eq!(window.animate(0, 1_500), []);
    // Its last picture was at 1,496 ms.
    assert_eq!(window.look(2_495), None);
    assert_eq!(window.look(2_496), Some(false));
}

#[test]
fn a_loading_ring_holds_the_rate_for_three_seconds_after_the_touch() {
    let mut window = RatedWindow::new();
    window.touch(0);
    assert_eq!(window.animate(0, 20_000), [(3_000, false)]);
}

#[test]
fn an_animation_without_a_touch_asks_for_nothing() {
    let mut window = RatedWindow::new();
    assert_eq!(window.animate(0, 5_000), []);
    assert_eq!(window.wakes_in(5_000), None);

    // Nor does one that starts more than three seconds after the last touch.
    window.touch(6_000);
    assert_eq!(window.look(7_000), Some(false));
    assert_eq!(window.animate(9_000, 15_000), []);
}

#[test]
fn a_new_surface_is_asked_again_while_something_moves() {
    let mut window = RatedWindow::new();
    assert_eq!(window.touch(0), Some(true));
    window.rate.new_surface();
    assert_eq!(window.look(500), Some(true));
    assert_eq!(window.look(508), None);

    window.rate.new_surface();
    assert_eq!(window.look(5_000), None);
}

#[test]
fn nothing_wakes_the_app_at_rest() {
    let mut window = RatedWindow::new();
    assert_eq!(window.wakes_in(0), None);
    window.touch(0);
    assert_eq!(window.wakes_in(400), Some(600));
    assert_eq!(window.wakes_in(1_000), None);
}

#[test]
fn an_animation_that_starts_late_counts_within_three_seconds_of_a_touch() {
    let mut window = RatedWindow::new();
    window.touch(0);
    assert_eq!(window.look(1_000), Some(false));
    assert_eq!(
        window.animate(2_000, 6_000),
        [(2_000, true), (3_000, false)]
    );
}
