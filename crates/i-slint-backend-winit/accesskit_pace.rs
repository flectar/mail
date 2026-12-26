// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! How often a window's changes reach AccessKit.

use std::time::Duration;

/// The least time between two updates. Building the tree takes several times as long as drawing
/// a frame, so it isn't built in every frame of a scroll.
pub const PACE: Duration = Duration::from_millis(150);

/// How long a change waits. The first one after a pause doesn't, and none waits longer than the
/// pace, however long the window keeps moving.
pub fn wait(since_last_update: Option<Duration>) -> Duration {
    since_last_update.map_or(Duration::ZERO, |since| PACE.saturating_sub(since))
}
