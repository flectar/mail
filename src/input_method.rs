//! What the app asks of a text field and its input method, where Slint
//! doesn't by itself.

use i_slint_core::{
    InternalToken,
    input::FocusReason,
    items::{DrawnText, TextInput},
    window::WindowInner,
};
use std::rc::Rc;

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
        // A one-line field shows its start without the keyboard. The word went
        // in then, so say again where the cursor is.
        if let Some(item) = focused
            && let Some(field) = item.downcast::<TextInput>()
            && field.as_pin_ref().single_line()
        {
            let field = field.as_pin_ref();
            field.set_selection_offsets(
                &window.window_adapter(),
                &item,
                field.anchor_position_byte_offset(),
                field.cursor_position_byte_offset(),
            );
        }
    }
    unfinished
}

/// Take the cursor out of the text field that has it, before the next key.
pub(crate) fn leave_field(window: &slint::Window) {
    let window = WindowInner::from_pub(window);
    let focused = window.focus_item.borrow().upgrade();
    if let Some(item) = focused
        && item.downcast::<TextInput>().is_some()
    {
        window.set_focus_item(&item, false, FocusReason::Programmatic);
    }
}

/// Where an input method has the cursor in the word that it hasn't finished in
/// the focused field, in bytes, for a text that the app draws itself. A tap on
/// an iPhone moves it there. On computers the app shows it behind the word.
pub(crate) fn cursor_in_word(window: &slint::Window) -> Option<usize> {
    if cfg!(desktop) {
        return None;
    }
    let focused = WindowInner::from_pub(window).focus_item.borrow().upgrade();
    let field = focused.as_ref()?.downcast::<TextInput>()?;
    field.as_pin_ref().cursor_in_preedit()
}

/// Say that a press has moved the cursor in a text that the app draws itself,
/// as a text field does. On Android the cursor's handle then shows once the
/// finger lifts. iOS hears it as soon as a finger lands there.
#[cfg_attr(desktop, allow(dead_code))]
pub(crate) fn text_pressed(window: &slint::Window) {
    let adapter = WindowInner::from_pub(window).window_adapter();
    if let Some(adapter) = adapter.internal(InternalToken) {
        adapter.text_pressed();
    }
}

/// Say that a finger has been held on such a text on Android, and that the app
/// has selected the word there. The finger feels it, and the menu waits until
/// it lifts.
#[cfg_attr(desktop, allow(dead_code))]
pub(crate) fn text_held(window: &slint::Window) {
    let adapter = WindowInner::from_pub(window).window_adapter();
    if let Some(adapter) = adapter.internal(InternalToken) {
        adapter.text_held();
    }
}

/// Say that the app answers a tap on such a text with something of its own, as
/// with corrections for the word there. The menu that iOS shows then stays away.
pub(crate) fn tap_is_answered(window: &slint::Window) {
    let adapter = WindowInner::from_pub(window).window_adapter();
    if let Some(adapter) = adapter.internal(InternalToken) {
        adapter.tap_is_answered();
    }
}

/// Say that `text` shows in place of what the focused field holds. Android's
/// handles at a selection then hang from the letters that show, and take the
/// letters under the finger that drags them.
pub(crate) fn shows_in_field(window: &slint::Window, text: Rc<dyn DrawnText>) {
    let focused = WindowInner::from_pub(window).focus_item.borrow().upgrade();
    if let Some(item) = focused
        && let Some(field) = item.downcast::<TextInput>()
    {
        field.as_pin_ref().set_drawn_text(text);
    }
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
