// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! A swipe on a touchpad under Linux: how fast it is, and how the content glides on after it.

use super::animation::FlickAnimationParameter;
use super::velocity_tracker::Velocity;
use crate::animations::Instant;
use crate::input::SwipeGlide;
use crate::lengths::LogicalVector;
use alloc::vec::Vec;
use core::time::Duration;

/// GTK 4 takes the speed from as much of the swipe (`SCROLL_CAPTURE_THRESHOLD_MS`).
const MEASURED: Duration = Duration::from_millis(150);

/// Measures the speed as GTK 4 does: all motion of the last moment before the fingers lift, over
/// the time it took. A short flick has only a few events.
#[derive(Default)]
pub(super) struct Swipe(Vec<(Instant, Velocity)>);

impl Swipe {
    pub(super) fn push(&mut self, time: Instant, delta: LogicalVector) {
        self.0.retain(|(moved, _)| time - *moved <= MEASURED);
        self.0.push((time, delta.cast()));
    }

    pub(super) fn velocity(&self, lifted: Instant) -> Velocity {
        let mut moves = self.0.iter().filter(|(moved, _)| lifted - *moved <= MEASURED).peekable();
        let time = moves.peek().map_or(0., |(first, _)| (lifted - *first).as_secs_f32());
        let distance = moves.fold(Velocity::default(), |sum, (_, delta)| sum + *delta);
        if time > 0. { distance / time } else { Velocity::default() }
    }
}

/// How the content goes on that a swipe moved with `velocity`.
pub(super) fn glide(kind: SwipeGlide, velocity: f32) -> FlickAnimationParameter {
    match kind {
        // Along the curve this starts at the speed of the swipe
        SwipeGlide::Gtk => FlickAnimationParameter::Distance {
            delta: velocity / 4.,
            duration: Duration::from_millis(590),
        },
        SwipeGlide::Kirigami { scale } => {
            // No line at all may be set, which scrolls nothing
            let speed = 2.5 * velocity / scale.max(1.);
            FlickAnimationParameter::Distance {
                delta: speed * speed.abs() / 20_000.,
                duration: Duration::from_secs_f32(speed.abs() / 10_000.),
            }
        }
    }
}
