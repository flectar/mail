//! What the space key types after an accent key or the Compose key
//! (patches/slint-winit, 0024).
#![cfg(not(target_vendor = "apple"))]

#[path = "../crates/i-slint-backend-winit/composed_space.rs"]
mod composed_space;

use composed_space::text_of_space;

#[test]
fn space_after_an_accent_key_types_the_accent() {
    for accent in ["'", "\"", "^", "~", "`", "´", "¨"] {
        assert_eq!(text_of_space(Some(accent), true), accent);
    }
}

#[test]
fn the_space_key_alone_stays_a_space() {
    // A shortcut and a repeat have this text too.
    assert_eq!(text_of_space(Some(" "), true), " ");
    // Ctrl and Space can give a control character.
    for text in ["", "\0"] {
        assert_eq!(text_of_space(Some(text), true), " ");
    }
}

/// Only winit's code for Linux gives a key no text because of a sequence.
#[test]
fn space_types_nothing_while_a_sequence_goes_on() {
    let typed = if cfg!(target_os = "linux") { "" } else { " " };
    assert_eq!(text_of_space(None, true), typed);
}

#[test]
fn a_release_is_always_of_the_space_key() {
    assert_eq!(text_of_space(None, false), " ");
    assert_eq!(text_of_space(Some(" "), false), " ");
}
