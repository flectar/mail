//! What the app asks of a text field and its input method, where Slint
//! doesn't by itself.

use i_slint_core::{items::TextInput, window::WindowInner};

/// Put a word that an input method hasn't finished into the text it is typed
/// in, as Slint does once the cursor leaves the field. Typing goes on behind
/// it. A command that leaves the cursor where it is, as those of the Mac's
/// menu bar, works on the text without that word, and so does saving a message
/// as the app quits. Returns whether there was such a word.
pub(crate) fn finish_word(window: &slint::Window) -> bool {
    let window = WindowInner::from_pub(window);
    let focused = window.focus_item.borrow().upgrade();
    let unfinished = focused
        .as_ref()
        .and_then(|item| item.downcast::<TextInput>())
        .is_some_and(|field| !field.as_pin_ref().preedit_text().is_empty());
    if unfinished {
        // As when another window comes to the front and this one returns.
        window.set_active(false);
        window.set_active(true);
    }
    unfinished
}

/// Bring back the keyboard that was put away on a phone or tablet while its
/// field kept the focus, as a tap into the field does. The app draws a
/// message's text and an event's description itself, and the area over them
/// takes the touches, so their fields never hear of a tap.
#[cfg_attr(desktop, allow(dead_code))]
pub(crate) fn show_keyboard_again(window: &slint::Window) {
    let window = WindowInner::from_pub(window);
    let focused = window.focus_item.borrow().upgrade();
    if let Some(item) = focused
        && let Some(field) = item.downcast::<TextInput>()
        && field.as_pin_ref().enabled()
    {
        field
            .as_pin_ref()
            .ensure_focus_and_ime(&window.window_adapter(), &item);
    }
}
