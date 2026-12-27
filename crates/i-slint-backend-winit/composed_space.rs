// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

/// Whether winit composes accents itself, with xkbcommon.
const XKB: bool = cfg!(unix) && !cfg!(any(target_vendor = "apple", target_os = "android"));

/// What the space key types: a space, the accent of the dead key before it, or nothing while a
/// sequence of the Compose key goes on. `text` is the text of the key event.
///
/// With xkbcommon a press has no text only when it belongs to a sequence. Ctrl, Alt and Super
/// leave the text as it is, and repeats and releases are never composed.
///
/// Always a space on Apple systems, where the space key with Option gives a no-break space.
pub fn text_of_space(text: Option<&str>, pressed: bool) -> &str {
    match text {
        _ if cfg!(target_vendor = "apple") => " ",
        None if XKB && pressed => "",
        Some(text) if !text.is_empty() && !text.chars().any(char::is_control) => text,
        _ => " ",
    }
}
