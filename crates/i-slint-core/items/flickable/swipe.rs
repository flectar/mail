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
#[allow(unused)]
use num_traits::Float;

/// GTK 4 takes the speed from as much of the swipe (`SCROLL_CAPTURE_THRESHOLD_MS`).
const MEASURED: Duration = Duration::from_millis(150);

/// Measures the speed as GTK 4 does: all motion of the last moment before the fingers lift, over
/// the time it took. A short flick has only a few events.
#[derive(Default)]
pub(super) struct Swipe {
    moves: Vec<(Instant, Velocity)>,
    /// When the fingers lifted from the last swipe, and how fast it let the content glide on.
    last: Option<(Instant, Velocity)>,
    /// How fast GTK's glide would still have been when this swipe started.
    left: Velocity,
}

impl Swipe {
    /// Takes over what is left of the last swipe. GTK's glide slows by e^(-4t) and so moves longer
    /// than the 590 ms of ours.
    pub(super) fn start(&mut self, time: Instant) {
        let left = self.last.map_or_else(Velocity::default, |(lifted, velocity)| {
            velocity * (-4. * (time - lifted).as_secs_f32()).exp()
        });
        *self = Self { left, ..Default::default() };
    }

    pub(super) fn push(&mut self, time: Instant, delta: LogicalVector) {
        self.moves.retain(|(moved, _)| time - *moved <= MEASURED);
        self.moves.push((time, delta.cast()));
    }

    /// How fast the content glides on. With `add_up` that has what is left of the last swipe in it.
    pub(super) fn lift(&mut self, lifted: Instant, add_up: bool) -> Velocity {
        let recent = |(moved, _): &&(Instant, Velocity)| lifted - *moved <= MEASURED;
        let mut moves = self.moves.iter().filter(recent).peekable();
        let time = moves.peek().map_or(0., |(first, _)| (lifted - *first).as_secs_f32());
        let distance = moves.fold(Velocity::default(), |sum, (_, delta)| sum + *delta);
        let mut velocity = if time > 0. { distance / time } else { Velocity::default() };
        if add_up {
            velocity.x += carried(velocity.x, self.left.x);
            velocity.y += carried(velocity.y, self.left.y);
        }
        self.last = Some((lifted, velocity));
        velocity
    }
}

/// What the speed `left` of the last swipe adds to one with `velocity`, as in GTK 4
/// (`gtk_scrolled_window_accumulate_velocity`).
fn carried(velocity: f32, left: f32) -> f32 {
    let (new, floor) = (velocity.abs(), 0.33 * left.abs());
    if velocity * left <= 0. || new < floor {
        return 0.;
    }
    left * ((new - floor) / (left.abs() - floor)).min(6.)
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
