// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! How often a window's changes reach AccessKit.

use std::time::Duration;

/// The least time between two updates. Building the tree takes several times as long as drawing
/// a frame, so it isn't built in every frame of a scroll.
pub const PACE: Duration = Duration::from_millis(150);

/// How long the first change after a pause waits. What belongs together goes out together then,
/// and the frame that shows it is drawn first.
pub const GATHER: Duration = Duration::from_millis(30);

/// How soon an update looks again whether the frame it waits for was drawn.
const AGAIN: Duration = Duration::from_millis(8);

/// How long a change waits. None waits longer than the pace, however long the window keeps moving.
pub fn wait(since_last_update: Option<Duration>) -> Duration {
    since_last_update.map_or(GATHER, |since| PACE.saturating_sub(since).max(GATHER))
}

/// How much longer an update waits for a frame that is still to be drawn, if it does.
pub fn wait_for_frame(redraw_pending: bool, since_change: Duration) -> Option<Duration> {
    let left = PACE.saturating_sub(since_change);
    (redraw_pending && !left.is_zero()).then(|| left.min(AGAIN))
}
