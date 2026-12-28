// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use core::cell::Cell;
use core::time::Duration;

use i_slint_core::animations::Instant;

/// Tells when a swipe on a touchpad moved, on the clock of the animations. The compositor's times
/// have a start of their own.
#[derive(Default)]
pub struct SwipeClock(Cell<Option<(Duration, Instant)>>);

impl SwipeClock {
    /// `time` is the compositor's, and `now` is when the event got here.
    pub fn at(&self, time: Duration, starts: bool, now: Instant) -> Instant {
        let (start, tick) = self.0.get().filter(|_| !starts).unwrap_or((time, now));
        self.0.set(Some((start, tick)));
        tick + time.saturating_sub(start)
    }
}
