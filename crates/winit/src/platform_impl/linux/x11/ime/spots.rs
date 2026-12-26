use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::ffi;

/// How long nothing may have come from the input method before a spot is sent.
///
/// Measured on 24 December 2026 on Debian 13 with 12 threads, as the longest silence before the
/// input method's next message. IBus with Korean and Chinese, fcitx5 with Korean and Japanese:
/// - idle: 14 ms
/// - 24 busy processes, a key every 50 ms: 46 ms
/// - 24 busy processes, a key every 30 ms, so that keys pile up: 116 ms
const SETTLE_TIME: Duration = Duration::from_millis(150);

/// How long nothing may have come from the input method before a spot is sent ahead of a key press
/// or release.
///
/// Someone who types without a pause never leaves `SETTLE_TIME`, and the window with the
/// candidates would stay where the typing began. A spot waits only once an answer has begun, and
/// the longest silence inside one was 18 ms on the busy machine, unless keys piled up.
const KEY_SETTLE_TIME: Duration = Duration::from_millis(30);

/// The IME spots that wait until the input method is quiet.
///
/// Setting the spot waits for the input method's reply. Text and keys that the input method sends
/// meanwhile are put back at the front of Xlib's queue one by one, so they come out in reverse, and
/// all but the last are given to the input method again. With IBus, the space that ends a Korean
/// word then lands before the word's last syllable. The input method sends them in answer to a key,
/// or to a click on a candidate.
#[derive(Debug, Default)]
pub struct ImeSpots {
    waiting: HashMap<ffi::Window, (i16, i16)>,
    last_active: Option<Instant>,
}

/// A spot that can be sent now. Only `ImeSpots` makes one, so none is sent without the wait.
#[derive(Debug, PartialEq, Eq)]
pub struct QuietSpot {
    window: ffi::Window,
    x: i16,
    y: i16,
}

impl QuietSpot {
    pub fn into_parts(self) -> (ffi::Window, i16, i16) {
        (self.window, self.x, self.y)
    }
}

impl ImeSpots {
    /// Keeps the latest spot of a window until it can be sent.
    pub fn request(&mut self, window: ffi::Window, x: i16, y: i16) {
        self.waiting.insert(window, (x, y));
    }

    /// Notes that the input method was given a key or sent something.
    pub fn input_method_active(&mut self, now: Instant) {
        self.last_active = Some(now);
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// How long until the waiting spots can be sent, if there are any.
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        (!self.is_empty()).then(|| self.remaining(SETTLE_TIME, now))
    }

    /// The spots to send now, none while the input method may still be answering.
    pub fn take_due(&mut self, now: Instant) -> Vec<QuietSpot> {
        self.take_after(SETTLE_TIME, now)
    }

    /// Whether a key press or release is a new one, and not part of an answer.
    pub fn key_may_follow(&self, now: Instant) -> bool {
        self.remaining(KEY_SETTLE_TIME, now).is_zero()
    }

    /// The spots to send before the input method is given a key press or release.
    pub fn take_before_key(&mut self, now: Instant) -> Vec<QuietSpot> {
        self.take_after(KEY_SETTLE_TIME, now)
    }

    fn remaining(&self, settle_time: Duration, now: Instant) -> Duration {
        self.last_active.map_or(Duration::ZERO, |last| {
            settle_time.saturating_sub(now.saturating_duration_since(last))
        })
    }

    fn take_after(&mut self, settle_time: Duration, now: Instant) -> Vec<QuietSpot> {
        if !self.remaining(settle_time, now).is_zero() {
            return Vec::new();
        }
        self.waiting.drain().map(|(window, (x, y))| QuietSpot { window, x, y }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spot_waits_until_the_input_method_is_quiet() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut spots = ImeSpots::default();
        assert_eq!(spots.timeout(start), None);

        // The key, then the emptied preedit, which moves the cursor. The commit and the key that
        // the input method gives back are still to come.
        spots.input_method_active(start);
        spots.input_method_active(after(5));
        spots.request(1, 10, 20);
        assert!(spots.take_due(after(6)).is_empty());

        // The key that comes back is no new one.
        spots.input_method_active(after(7));
        assert!(!spots.key_may_follow(after(8)));
        assert!(spots.take_before_key(after(8)).is_empty());

        // The commit moves the cursor again, and only the last spot is sent.
        spots.request(1, 30, 20);
        assert_eq!(spots.timeout(after(7)), Some(SETTLE_TIME));
        assert!(spots.take_due(after(156)).is_empty());
        assert_eq!(spots.take_due(after(157)), [QuietSpot { window: 1, x: 30, y: 20 }]);
        assert_eq!(spots.timeout(after(157)), None);
    }

    #[test]
    fn a_spot_goes_out_before_the_next_key_without_a_pause() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut spots = ImeSpots::default();

        // A key every 140 ms, held for 80 ms, with an answer 5 ms after each press and release.
        for key in 0..5 {
            let press = key * 140;
            assert!(spots.key_may_follow(after(press)));
            assert!(spots.take_before_key(after(press)).is_empty());
            spots.input_method_active(after(press));
            spots.input_method_active(after(press + 5));
            spots.request(1, key as i16, 0);
            assert!(spots.take_due(after(press + 79)).is_empty());

            // The release is the first chance.
            assert!(spots.key_may_follow(after(press + 80)));
            assert_eq!(spots.take_before_key(after(press + 80)).len(), 1);
            spots.input_method_active(after(press + 80));
            spots.input_method_active(after(press + 85));
        }

        // Released too soon after the answer, the spot goes out before the next press.
        spots.input_method_active(after(705));
        spots.request(1, 5, 0);
        assert!(spots.take_before_key(after(720)).is_empty());
        spots.input_method_active(after(720));
        assert_eq!(spots.take_before_key(after(770)).len(), 1);
    }

    #[test]
    fn a_spot_is_sent_at_once_without_a_key_to_answer() {
        let mut spots = ImeSpots::default();
        spots.request(1, 10, 20);
        assert_eq!(spots.take_due(Instant::now()), [QuietSpot { window: 1, x: 10, y: 20 }]);
        assert!(spots.is_empty());
    }
}
