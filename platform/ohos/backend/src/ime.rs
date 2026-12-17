//! Soft-keyboard (IME) integration.
//!
//! Slint asks the window adapter to enable/disable the input method whenever
//! an editable field gains or loses focus (`InputMethodRequest`). The shell
//! registers ArkTS hooks that attach the OHOS input-method controller and
//! show/hide the system keyboard; committed text, deletions, the action key
//! and the input method's editing actions come back through the exported NAPI
//! functions and are dispatched to Slint as ordinary key events.

use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::event::BackendEvent;
use crate::{ffi, xcomponent};

/// ArkTS hooks installed by the shell (`show` attaches the controller and
/// raises the keyboard, `hide` lowers it).
struct Hooks {
    show: fn(bool, i32),
    hide: fn(),
    update_cursor: fn(f32, f32, f32, f32),
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// Install the platform hooks. First registration wins; the shell calls this
/// once during startup, before any text field can gain focus.
pub fn set_hooks(show: fn(bool, i32), hide: fn(), update_cursor: fn(f32, f32, f32, f32)) {
    let _ = HOOKS.set(Hooks {
        show,
        hide,
        update_cursor,
    });
}

/// Called by the window adapter when Slint enables or disables the input
/// method (i.e. a text field gained or lost focus). The focus event's input
/// source goes with the request so the input method decides whether to raise
/// the soft keyboard, as it does for ArkUI's own text fields.
pub(crate) fn request(enable: bool, password: bool) {
    let Some(hooks) = HOOKS.get() else {
        return;
    };
    if enable {
        (hooks.show)(password, xcomponent::input_reason());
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
pub(crate) enum ExtendAction {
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

    /// The action of a key pressed with Ctrl.
    pub(crate) fn from_key(code: i32) -> Option<Self> {
        match code {
            ffi::KEY_A => Some(Self::SelectAll),
            ffi::KEY_X => Some(Self::Cut),
            ffi::KEY_C => Some(Self::Copy),
            ffi::KEY_V => Some(Self::Paste),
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

/// An input method that turns a shortcut into an extend action usually keeps
/// the key. One that passes the key on as well would have the shortcut act
/// twice, so whichever of the two arrives second within this window is
/// dropped.
const ECHO_WINDOW: Duration = Duration::from_millis(200);

/// The last shortcut from each route: the key that reached Slint, and the
/// extend action that was replayed.
struct Echo {
    key: Option<(ExtendAction, Instant)>,
    action: Option<(ExtendAction, Instant)>,
}

impl Echo {
    const fn new() -> Self {
        Self {
            key: None,
            action: None,
        }
    }

    /// A shortcut key went down. Returns whether it should reach Slint.
    fn key(&mut self, shortcut: ExtendAction, now: Instant) -> bool {
        if let Some((action, at)) = self.action
            && action == shortcut
            && now.duration_since(at) < ECHO_WINDOW
        {
            self.action = None;
            return false;
        }
        self.key = Some((shortcut, now));
        true
    }

    /// An extend action arrived. Returns whether to replay it.
    fn action(&mut self, action: ExtendAction, now: Instant) -> bool {
        if let Some((key, at)) = self.key
            && key == action
            && now.duration_since(at) < ECHO_WINDOW
        {
            self.key = None;
            return false;
        }
        self.action = Some((action, now));
        true
    }
}

static ECHO: Mutex<Echo> = Mutex::new(Echo::new());

fn echo() -> MutexGuard<'static, Echo> {
    ECHO.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a shortcut key pressed with Ctrl should reach Slint, or repeats an
/// extend action that was just replayed.
pub(crate) fn shortcut_key(shortcut: ExtendAction) -> bool {
    echo().key(shortcut, Instant::now())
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
    if !echo().action(action, Instant::now()) {
        return;
    }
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
        let key = |code| ExtendAction::from_key(code).map(ExtendAction::shortcut);
        assert_eq!(key(ffi::KEY_A), Some("a"));
        assert_eq!(key(ffi::KEY_X), Some("x"));
        assert_eq!(key(ffi::KEY_C), Some("c"));
        assert_eq!(key(ffi::KEY_V), Some("v"));
        assert_eq!(key(ffi::KEY_Z), None);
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

    #[test]
    fn a_shortcut_acts_once_when_both_routes_deliver_it() {
        let start = Instant::now();
        let soon = start + Duration::from_millis(20);

        // The action first, then the key the input method passed on.
        let mut echo = Echo::new();
        assert!(echo.action(ExtendAction::Paste, start));
        assert!(!echo.key(ExtendAction::Paste, soon));
        // The echo is used up: the next press acts again.
        assert!(echo.key(ExtendAction::Paste, soon));

        // The key first, then the action.
        let mut echo = Echo::new();
        assert!(echo.key(ExtendAction::Copy, start));
        assert!(!echo.action(ExtendAction::Copy, soon));
        assert!(echo.action(ExtendAction::Copy, soon));
    }

    #[test]
    fn different_or_later_shortcuts_are_not_echoes() {
        let start = Instant::now();
        let mut echo = Echo::new();
        assert!(echo.action(ExtendAction::Paste, start));
        assert!(echo.key(ExtendAction::Copy, start));
        assert!(echo.key(ExtendAction::Paste, start + ECHO_WINDOW));

        let mut echo = Echo::new();
        assert!(echo.key(ExtendAction::SelectAll, start));
        assert!(echo.action(ExtendAction::SelectAll, start + ECHO_WINDOW));
        // Only one route at a time: repeated actions all act.
        assert!(echo.action(ExtendAction::SelectAll, start + ECHO_WINDOW));
    }
}
