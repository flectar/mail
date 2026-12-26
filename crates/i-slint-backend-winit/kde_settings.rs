// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! What the entries in the `[KDE]` group of `kdeglobals` mean, as KDE's own platform theme reads
//! them (`khintssettings.cpp` in plasma-integration). The settings portal hands them out as text.

use std::time::Duration;

/// The blink period of the text cursor from `CursorBlinkRate`: a whole cycle in milliseconds.
/// Zero, for a cursor that stays still, when it is 0 or less.
pub fn cursor_blink_time(entry: &str) -> Option<Duration> {
    let ms = entry.trim().parse::<i32>().ok()?;
    if ms <= 0 {
        return Some(Duration::ZERO);
    }
    Some(Duration::from_millis(ms.clamp(200, 2000) as u64))
}

/// How many lines a step of the wheel scrolls, from `WheelScrollLines`.
pub fn wheel_lines(entry: &str) -> Option<u32> {
    entry.trim().parse().ok()
}
