//! Soft-keyboard (IME) integration.
//!
//! Slint asks the window adapter to enable/disable the input method whenever
//! an editable field gains or loses focus (`InputMethodRequest`). The shell
//! registers ArkTS hooks that attach the OHOS input-method controller and
//! show/hide the system keyboard; committed text, deletions, the action key
//! and the input method's editing actions come back through the exported NAPI
//! functions and are dispatched to Slint as ordinary key events.

use std::sync::OnceLock;

use crate::event::BackendEvent;
use crate::xcomponent;

/// ArkTS hooks installed by the shell (`show` attaches the controller and
/// raises the keyboard, `hide` lowers it).
struct Hooks {
    show: fn(bool),
    hide: fn(),
    update_cursor: fn(f32, f32, f32, f32),
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// Install the platform hooks. First registration wins; the shell calls this
/// once during startup, before any text field can gain focus.
pub fn set_hooks(show: fn(bool), hide: fn(), update_cursor: fn(f32, f32, f32, f32)) {
    let _ = HOOKS.set(Hooks {
        show,
        hide,
        update_cursor,
    });
}

/// Called by the window adapter when Slint enables or disables the input
/// method (i.e. a text field gained or lost focus).
pub(crate) fn request(enable: bool, password: bool) {
    let Some(hooks) = HOOKS.get() else {
        return;
    };
    if enable {
        (hooks.show)(password);
    } else {
        (hooks.hide)();
    }
}

/// Forward the editable field's cursor rectangle to the system keyboard so
/// composing text and the candidate window follow the caret.
pub(crate) fn update_cursor(left: f32, top: f32, width: f32, height: f32) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.update_cursor)(left, top, width, height);
    }
}

/// Committed text from the IME. Multi-character commits (autocomplete) arrive
/// as one event; Slint inserts the whole string.
pub fn commit_text(text: &str) {
    if text.is_empty() {
        return;
    }
    xcomponent::send(BackendEvent::Key {
        text: text.into(),
        down: true,
        repeat: false,
    });
}

/// Backspace from the soft keyboard. `count` mirrors the IME's `deleteLeft`
/// length (some keyboards delete a whole word).
pub fn delete_left(count: usize) {
    let text: slint::SharedString = slint::platform::Key::Backspace.into();
    for _ in 0..count.max(1) {
        xcomponent::send(BackendEvent::Key {
            text: text.clone(),
            down: true,
            repeat: false,
        });
    }
}

/// The keyboard's action key (e.g. Enter/Newline).
pub fn function_key_enter() {
    // Send the complete press/release pair, like a physical Enter key.
    let text: slint::SharedString = slint::platform::Key::Return.into();
    for down in [true, false] {
        xcomponent::send(BackendEvent::Key {
            text: text.clone(),
            down,
            repeat: false,
        });
    }
}

/// A shortcut that an input method reports as an extend action. Values match
/// `inputMethod.ExtendAction` on the ArkTS side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtendAction {
    SelectAll,
    Cut,
    Copy,
    Paste,
}

impl ExtendAction {
    fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::SelectAll),
            3 => Some(Self::Cut),
            4 => Some(Self::Copy),
            5 => Some(Self::Paste),
            _ => None,
        }
    }

    /// The key whose Ctrl shortcut performs this action in Slint.
    fn shortcut(self) -> &'static str {
        match self {
            Self::SelectAll => "a",
            Self::Cut => "x",
            Self::Copy => "c",
            Self::Paste => "v",
        }
    }

    /// The key events that perform this action in Slint. Ctrl goes around the
    /// key only when it is not held already: releasing a Ctrl the user still
    /// holds would turn the next key of a shortcut into typing.
    fn replay(self, ctrl_held: bool) -> Vec<(slint::SharedString, bool)> {
        let key: slint::SharedString = self.shortcut().into();
        if ctrl_held {
            return vec![(key.clone(), true), (key, false)];
        }
        let control: slint::SharedString = slint::platform::Key::Control.into();
        vec![
            (control.clone(), true),
            (key.clone(), true),
            (key, false),
            (control, false),
        ]
    }
}

/// Select-all, cut, copy or paste from the input method.
///
/// While a client is attached, the input method may turn Ctrl+A/C/X/V into
/// these actions instead of passing the key on to the XComponent, and its
/// soft keyboard's editing panel sends them too. Replay the equivalent Ctrl
/// shortcut through Slint's normal key path, which lets the focused text field
/// or the application's own shortcut handler perform the action.
pub fn extend_action(code: i32) {
    let Some(action) = ExtendAction::from_code(code) else {
        return;
    };
    for (text, down) in action.replay(xcomponent::ctrl_held()) {
        xcomponent::send(BackendEvent::Key {
            text,
            down,
            repeat: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_actions_map_to_the_standard_shortcuts() {
        let shortcut = |code| ExtendAction::from_code(code).map(ExtendAction::shortcut);
        assert_eq!(shortcut(0), Some("a"));
        assert_eq!(shortcut(3), Some("x"));
        assert_eq!(shortcut(4), Some("c"));
        assert_eq!(shortcut(5), Some("v"));
        assert_eq!(shortcut(1), None);
        assert_eq!(shortcut(-1), None);
    }

    #[test]
    fn a_replay_keeps_a_held_ctrl_held() {
        let control: slint::SharedString = slint::platform::Key::Control.into();
        let v = slint::SharedString::from("v");
        assert_eq!(
            ExtendAction::Paste.replay(true),
            vec![(v.clone(), true), (v.clone(), false)]
        );
        assert_eq!(
            ExtendAction::Paste.replay(false),
            vec![
                (control.clone(), true),
                (v.clone(), true),
                (v, false),
                (control, false)
            ]
        );
    }
}
