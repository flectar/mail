// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Hands on the moves of the mouse no more often than anybody can see. Some mice report 1000
//! positions a second, and each one goes through the whole window.

use core::cell::Cell;
use core::time::Duration;
use i_slint_core::animations::Instant;

/// A little less than the 8 ms between the reports of an ordinary mouse, some of which come early.
const INTERVAL: Duration = Duration::from_millis(7);

/// The newest move of the mouse over a window `W`, which waits until it is due or another event
/// follows. At most one window has one.
pub struct PointerMoves<W, P> {
    pending: Cell<Option<(W, P)>>,
    last: Cell<Option<Instant>>,
}

impl<W, P> Default for PointerMoves<W, P> {
    fn default() -> Self {
        Self {
            pending: Default::default(),
            last: Default::default(),
        }
    }
}

impl<W, P> PointerMoves<W, P> {
    /// Keeps the move in place of an earlier one. Returns that one if it belongs to another
    /// window, which has to get it first.
    pub fn keep(&self, window: W, position: P, same: impl Fn(&W, &W) -> bool) -> Option<(W, P)> {
        let earlier = self.pending.take();
        let earlier = earlier.filter(|(earlier, _)| !same(earlier, &window));
        self.pending.set(Some((window, position)));
        earlier
    }

    /// The move that waits, if any, for an event that comes after it.
    pub fn take(&self, now: Instant) -> Option<(W, P)> {
        let pending = self.pending.take();
        if pending.is_some() {
            self.last.set(Some(now));
        }
        pending
    }

    /// The move if its time has come, or how long that still takes.
    pub fn take_due(&self, now: Instant) -> Result<Option<(W, P)>, Duration> {
        let Some(pending) = self.pending.take() else {
            return Ok(None);
        };
        // The clock can go backwards on buggy hardware.
        let since = self
            .last
            .get()
            .filter(|last| *last <= now)
            .map(|last| now - last);
        match since
            .and_then(|since| INTERVAL.checked_sub(since))
            .filter(|rest| !rest.is_zero())
        {
            Some(rest) => {
                self.pending.set(Some(pending));
                Err(rest)
            }
            None => {
                self.last.set(Some(now));
                Ok(Some(pending))
            }
        }
    }
}
