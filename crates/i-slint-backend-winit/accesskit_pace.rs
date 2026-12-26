// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! When a moving window's changes reach AccessKit.

use std::time::Duration;

/// How long the window has to stand still before its accessibility tree is built again.
pub const SETTLE: Duration = Duration::from_millis(100);

/// A window that never stands still, such as one with a spinner, has it built this often.
const LONGEST_WAIT: Duration = Duration::from_secs(1);

/// Whether the tree still waits. Building it takes several times as long as drawing a frame, so
/// it isn't built in every frame of a scroll.
pub fn waits(since_first_change: Duration, since_last_change: Duration, animating: bool) -> bool {
    since_first_change < LONGEST_WAIT && (animating || since_last_change < SETTLE)
}
