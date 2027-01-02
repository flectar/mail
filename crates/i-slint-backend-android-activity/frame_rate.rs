// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! When the display should run at its high rate. The Java side asks for it.

use std::time::{Duration, Instant};

/// How long the rate stays high after the last movement.
const AFTER_MOVEMENT: Duration = Duration::from_secs(1);
/// How long an animation counts as a movement after the last touch. A loading ring turns on, but
/// nobody needs it at a high rate. Android's own views get the same time.
const AFTER_TOUCH: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(crate) struct FrameRate {
    touched: Option<Instant>,
    high_until: Option<Instant>,
    /// Whether the surface has been asked for the high rate.
    asked: bool,
}

impl FrameRate {
    /// A finger, a pressed mouse or a wheel did something.
    pub(crate) fn touched(&mut self, now: Instant) {
        self.touched = Some(now);
        self.high_until = Some(now + AFTER_MOVEMENT);
    }

    /// An animation runs. It counts within three seconds of a touch, also when it starts late.
    pub(crate) fn animated(&mut self, now: Instant) {
        if let Some(touched) = self.touched {
            self.high_until = Some((now + AFTER_MOVEMENT).min(touched + AFTER_TOUCH));
        }
    }

    /// A new surface knows nothing of what the last one was asked for.
    pub(crate) fn new_surface(&mut self) {
        self.asked = false;
    }

    /// What to ask the surface for now, if that has changed.
    pub(crate) fn change(&mut self, now: Instant) -> Option<bool> {
        let high = self.time_left(now).is_some();
        (std::mem::replace(&mut self.asked, high) != high).then_some(high)
    }

    /// How long the rate stays high if nothing more happens.
    pub(crate) fn time_left(&self, now: Instant) -> Option<Duration> {
        self.high_until?
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
    }
}
