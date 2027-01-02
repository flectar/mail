//! The keys people give actions in Settings > Keyboard shortcuts (#255).
//!
//! ui/shortcuts.slint holds each action's default keys. This module reads
//! them from the main window before anything replaces them, lays the keys
//! saved for this device's operating system over them, and gives every
//! window the result. A key runs one action at a time: giving it to an
//! action takes it from the one that had it. The tab keys and Quit, which
//! Rust matches before Slint sees a key, read the same keys here.

use super::*;
use slint::Keys;
use std::cell::Cell;
use std::collections::BTreeMap;

/// The keys saved for one operating system: each changed action's keys, as
/// the parts `Keys::to_parts` gives.
type Saved = BTreeMap<String, Vec<Vec<String>>>;

/// Each action's keys property, in the order Settings lists them. Between
/// two changed actions with the same key, as when two devices gave it to
/// different actions at once, the one earlier here keeps it.
macro_rules! actions {
    ($($id:literal => $get:ident $set:ident,)*) => {
        const ACTIONS: &[&str] = &[$($id),*];

        fn keys_in(shortcuts: &Shortcuts<'_>, action: &str) -> ModelRc<Shortcut> {
            match action {
                $($id => shortcuts.$get(),)*
                _ => ModelRc::default(),
            }
        }

        fn set_keys_in(shortcuts: &Shortcuts<'_>, action: &str, keys: ModelRc<Shortcut>) {
            match action {
                $($id => shortcuts.$set(keys),)*
                _ => {}
            }
        }
    };
}

actions! {
    "compose" => get_compose set_compose,
    "reply" => get_reply set_reply,
    "reply-all" => get_reply_all set_reply_all,
    "reply-list" => get_reply_list set_reply_list,
    "forward" => get_forward set_forward,
    "edit-as-new" => get_edit_as_new set_edit_as_new,
    "message-source" => get_message_source set_message_source,
    "open-in-browser" => get_open_in_browser set_open_in_browser,
    "undo" => get_undo set_undo,
    "send-and-archive" => get_send_and_archive set_send_and_archive,
    "external-editor" => get_external_editor set_external_editor,
    "check-mail" => get_check_mail set_check_mail,
    "check-all-mail" => get_check_all_mail set_check_all_mail,
    "search" => get_search set_search,
    "toggle-read" => get_toggle_read set_toggle_read,
    "mark-read" => get_mark_read set_mark_read,
    "mark-unread" => get_mark_unread set_mark_unread,
    "toggle-star" => get_toggle_star set_toggle_star,
    "archive" => get_archive set_archive,
    "move-to" => get_move_to set_move_to,
    "copy-to" => get_copy_to set_copy_to,
    "spam" => get_spam set_spam,
    "trash" => get_trash set_trash,
    "label-1" => get_label_1 set_label_1,
    "label-2" => get_label_2 set_label_2,
    "label-3" => get_label_3 set_label_3,
    "label-4" => get_label_4 set_label_4,
    "label-5" => get_label_5 set_label_5,
    "label-6" => get_label_6 set_label_6,
    "label-7" => get_label_7 set_label_7,
    "label-8" => get_label_8 set_label_8,
    "label-9" => get_label_9 set_label_9,
    "labels-none" => get_labels_none set_labels_none,
    "previous-message" => get_previous_message set_previous_message,
    "next-message" => get_next_message set_next_message,
    "open-message" => get_open_message set_open_message,
    "open-message-in-window" => get_open_message_in_window set_open_message_in_window,
    "select-message" => get_select_message set_select_message,
    "switch-pane" => get_switch_pane set_switch_pane,
    "switch-pane-back" => get_switch_pane_back set_switch_pane_back,
    "find" => get_find set_find,
    "zoom-in" => get_zoom_in set_zoom_in,
    "zoom-out" => get_zoom_out set_zoom_out,
    "zoom-reset" => get_zoom_reset set_zoom_reset,
    "caret-browsing" => get_caret_browsing set_caret_browsing,
    "new-tab" => get_new_tab set_new_tab,
    "close-tab" => get_close_tab set_close_tab,
    "reopen-tab" => get_reopen_tab set_reopen_tab,
    "next-tab" => get_next_tab set_next_tab,
    "previous-tab" => get_previous_tab set_previous_tab,
    "quit" => get_quit set_quit,
}

/// The actions Rust runs before Slint sees a key, wherever the focus is:
/// a key that types a character, or one text fields use, would never reach
/// the text.
const RUST_HANDLED: &[&str] = &[
    "new-tab",
    "close-tab",
    "reopen-tab",
    "next-tab",
    "previous-tab",
    "quit",
];

/// It works while a message is written, where a character is text.
const SEND_AND_ARCHIVE: &str = "send-and-archive";
const EXTERNAL_EDITOR: &str = "external-editor";

thread_local! {
    /// Settings have a command for the external editor. Without one its key
    /// does nothing and is free for others.
    static OFFERS_EDITOR: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn offer_external_editor(offers: bool) {
    OFFERS_EDITOR.set(offers);
}

/// The action that has the external editor's own key, and that key, where the
/// editor has none left.
#[cfg(desktop)]
pub(crate) fn has_the_editors_key() -> Option<(&'static str, Keys)> {
    STATE.with_borrow(|state| {
        let state = state.as_ref()?;
        let editor = index_of(EXTERNAL_EDITOR)?;
        if !state.keys[editor].is_empty() {
            return None;
        }
        state.defaults[editor].iter().find_map(|own| {
            let chord = Chord::of(own);
            let (action, _) = ACTIONS.iter().zip(&state.keys).find(|(action, keys)| {
                conflicts_with(EXTERNAL_EDITOR, action)
                    && keys.iter().any(|key| Chord::of(key).overlaps(&chord))
            })?;
            Some((*action, own.clone()))
        })
    })
}

fn composer_action(action: &str) -> bool {
    matches!(action, SEND_AND_ARCHIVE | EXTERNAL_EDITOR)
}

/// Whether two actions can run in the same context and therefore cannot share
/// a key. `external-editor` runs only inside the composer, so it may keep
/// Ctrl+E alongside `edit-as-new` in the message list while still avoiding
/// collisions with other composer actions and global keys.
fn conflicts_with(a: &str, b: &str) -> bool {
    if a == EXTERNAL_EDITOR || b == EXTERNAL_EDITOR {
        let other = if a == EXTERNAL_EDITOR { b } else { a };
        return other == SEND_AND_ARCHIVE || RUST_HANDLED.contains(&other);
    }
    true
}

/// The most keys an action has, as `most-keys` in ui/shortcuts.slint:
/// menus, the rows in Settings and what screen readers say of them show
/// this many.
const MOST_KEYS: usize = 4;

/// Whether this build has the action: Quit is a Linux desktop's key, and
/// tabs, message windows and opening mail in a browser are a computer's.
fn available(action: &str) -> bool {
    if action == "quit" {
        return cfg!(linux_desktop);
    }
    if action == EXTERNAL_EDITOR {
        return cfg!(desktop);
    }
    cfg!(desktop)
        || !matches!(
            action,
            "new-tab"
                | "close-tab"
                | "reopen-tab"
                | "next-tab"
                | "previous-tab"
                | "open-message-in-window"
                | "open-in-browser"
        )
}

#[cfg(mobile)]
const SYSTEM: &str = crate::platform::NAME;
#[cfg(desktop)]
const SYSTEM: &str = std::env::consts::OS;

/// The operating system whose keys this device uses. Keyboards and the
/// keys a system keeps for itself differ between systems, so each keeps
/// its own, as editors that sync key bindings do.
pub(crate) fn system() -> &'static str {
    SYSTEM
}

/// Whether Command plays the part Ctrl has elsewhere.
fn apple() -> bool {
    matches!(SYSTEM, "macos" | "ios")
}

// The text Slint gives named keys, from i-slint-common's key codes.
const TAB: &str = "\t";
const RETURN: &str = "\n";
const ESCAPE: &str = "\u{1b}";
const BACKTAB: &str = "\u{19}";
const BACKSPACE: &str = "\u{8}";
const DELETE: &str = "\u{7f}";
const SPACE: &str = " ";
const UP: &str = "\u{F700}";
const DOWN: &str = "\u{F701}";
const LEFT: &str = "\u{F702}";
const RIGHT: &str = "\u{F703}";
const F1: char = '\u{F704}';
const F4: &str = "\u{F707}";
const F10: &str = "\u{F70D}";
const F24: char = '\u{F71B}';
const INSERT: &str = "\u{F727}";
const HOME: &str = "\u{F729}";
const END: &str = "\u{F72B}";
const PAGE_UP: &str = "\u{F72C}";
const PAGE_DOWN: &str = "\u{F72D}";
const MENU: &str = "\u{F735}";
const BACK: &str = "\u{F748}";

/// Keys that move through lists, text and the message, or press the
/// focused control.
const NAVIGATION: &[&str] = &[
    UP, DOWN, LEFT, RIGHT, HOME, END, PAGE_UP, PAGE_DOWN, RETURN, SPACE,
];

/// A key press, with the text and modifiers Slint gives it: `control` is
/// Command on Apple platforms and `meta` is Control there.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Press {
    pub(crate) text: String,
    pub(crate) control: bool,
    pub(crate) alt: bool,
    pub(crate) shift: bool,
    pub(crate) meta: bool,
}

/// A key and its modifiers, from `Keys::to_parts`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Chord {
    pub(crate) key: String,
    pub(crate) control: bool,
    pub(crate) alt: bool,
    pub(crate) shift: bool,
    pub(crate) meta: bool,
    /// Shift may be held or not, for keys whose character moves with the
    /// layout, such as + or 1.
    pub(crate) any_shift: bool,
    pub(crate) any_alt: bool,
}

impl Chord {
    fn of(keys: &Keys) -> Self {
        Self::from_parts(keys.to_parts())
    }

    pub(crate) fn from_parts<'a>(parts: impl IntoIterator<Item = &'a str>) -> Self {
        let mut chord = Self::default();
        for part in parts {
            match part {
                "Control" => chord.control = true,
                "Alt" => chord.alt = true,
                "Shift" => chord.shift = true,
                "Meta" => chord.meta = true,
                "Shift?" => chord.any_shift = true,
                "Alt?" => chord.any_alt = true,
                key => chord.key = key.to_owned(),
            }
        }
        chord
    }

    /// Whether one press would run both.
    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.key == other.key
            && self.control == other.control
            && self.meta == other.meta
            && (self.any_shift || other.any_shift || self.shift == other.shift)
            && (self.any_alt || other.any_alt || self.alt == other.alt)
    }

    /// Whether a press runs it, as Slint's `KeyBinding` matches: the text
    /// lowercased, and the same modifiers but those that may be either.
    pub(crate) fn matches(&self, press: &Press) -> bool {
        !self.key.is_empty()
            && press
                .text
                .chars()
                .flat_map(char::to_lowercase)
                .eq(self.key.chars())
            && press.control == self.control
            && press.meta == self.meta
            && (self.any_shift || press.shift == self.shift)
            && (self.any_alt || press.alt == self.alt)
    }

    /// A key that types a character, with no Control, Alt or Command, such
    /// as A or Shift+I: the Single-key switch turns these off.
    fn types_character(&self) -> bool {
        !self.control && !self.alt && !self.meta && self.key.chars().next().is_some_and(printable)
    }

    /// Control, Alt or Command, which a key needs to act while typing.
    fn has_command_modifier(&self) -> bool {
        self.control || self.alt || self.meta
    }
}

/// A character that shows when typed: not a named key, which Slint gives
/// as a control character or one from Unicode's private use area.
fn printable(character: char) -> bool {
    !character.is_control()
        && !character.is_whitespace()
        && !('\u{F700}'..='\u{F8FF}').contains(&character)
}

fn function_key(key: &str) -> bool {
    key.chars()
        .next()
        .is_some_and(|first| (F1..=F24).contains(&first))
        && key.chars().count() == 1
}

/// The keys of a pressed combination. Letters keep Shift as pressed, so
/// Shift+A differs from A. Symbols and digits match with or without
/// Shift, as `@keys` has them, since layouts put them on different levels.
fn record(press: &Press) -> Option<Keys> {
    let key: String = press.text.chars().flat_map(char::to_lowercase).collect();
    let mut characters = key.chars();
    let first = characters.next()?;
    let symbol = characters.next().is_none()
        && printable(first)
        && !first.is_lowercase()
        && !first.is_uppercase();
    let mut parts = Vec::new();
    if press.meta {
        parts.push("Meta");
    }
    if press.control {
        parts.push("Control");
    }
    if press.alt {
        parts.push("Alt");
    }
    if symbol {
        parts.push("Shift?");
    } else if press.shift {
        parts.push("Shift");
    }
    parts.push(&key);
    Keys::from_parts(parts).ok()
}

/// Whether a press is only a modifier going down, with the key still to
/// come.
fn modifier_only(text: &str) -> bool {
    // Shift, Control, Alt, AltGr, Caps Lock, right Shift, right Control,
    // Meta and right Meta.
    text.is_empty() || text.chars().all(|key| ('\u{10}'..='\u{18}').contains(&key))
}

/// Keys the system keeps for itself. Most never reach the app; these are
/// the ones a crafted backup or another version could still name.
fn system_key(chord: &Chord) -> bool {
    let key = chord.key.as_str();
    if apple() {
        // Command with Q quits, H hides, M minimizes, Tab and ` switch apps
        // and windows, and Space searches; Control+Space picks the input
        // source.
        (chord.control && !chord.meta && ["q", "h", "m", TAB, "`", SPACE].contains(&key))
            || (chord.meta && !chord.control && key == SPACE)
    } else {
        // Alt+Tab, Alt+Space and Alt+F4 are the window manager's, and GNOME
        // keeps Alt+F1 to Alt+F10.
        let alt_only = chord.alt && !chord.control && !chord.meta;
        alt_only
            && ([TAB, SPACE, F4].contains(&key)
                || (cfg!(linux_desktop)
                    && key.chars().next().is_some_and(|first| {
                        (F1..='\u{F70D}').contains(&first) && key.chars().count() == 1
                    })))
    }
}

/// Keys text fields copy, cut, paste and select all with.
fn editing_key(chord: &Chord) -> bool {
    let key = chord.key.as_str();
    if chord.alt || chord.meta {
        return false;
    }
    (chord.control && !chord.shift && ["a", "c", "v", "x", INSERT].contains(&key))
        || (chord.shift && !chord.control && [INSERT, DELETE].contains(&key))
}

/// Control+1 to Control+9, which go to a tab by its place.
fn tab_number(chord: &Chord) -> bool {
    cfg!(desktop)
        && chord.control
        && !chord.alt
        && !chord.meta
        && chord.key.len() == 1
        && ('1'..='9').contains(&chord.key.chars().next().unwrap_or_default())
}

/// Control+Return, with Shift or without, sends the message being written. Send
/// has no row in Settings, and looks at the key after Send and archive did.
fn sends(chord: &Chord) -> bool {
    chord.key == RETURN && chord.control && !chord.meta
}

/// Keys the text of a message uses itself, as `key-pressed` in
/// ui/components/email-composer.slint has them, with those Slint's text input
/// takes after it. Send and archive looks at a key before the text does.
fn writing_key(chord: &Chord) -> bool {
    if !chord.has_command_modifier() {
        return false;
    }
    let command = chord.control || chord.meta;
    let shift = chord.shift || chord.any_shift;
    match chord.key.as_str() {
        // Formats, pasting, undo and redo, and moving a paragraph in and out.
        "b" | "i" | "u" | "v" | "x" | "z" | "\\" | "[" | "]" => command,
        "c" => command && !chord.shift,
        "l" | "e" | "r" => command && shift,
        "y" => cfg!(windows) && command,
        // Finding, and a link.
        "f" | "k" => chord.control && !chord.shift && !chord.alt,
        // Headings.
        "0" | "1" | "2" | "3" => command && chord.alt,
        // Lists and quotes.
        "7" | "8" | "9" => list_key(chord.control, chord.alt, shift, chord.meta),
        F10 | INSERT => shift,
        UP | DOWN | LEFT | RIGHT | HOME | END | PAGE_UP | PAGE_DOWN | BACKSPACE | DELETE => true,
        _ => false,
    }
}

/// The modifiers that make a list or a quote with the keys 7, 8 and 9.
fn list_key(control: bool, alt: bool, shift: bool, meta: bool) -> bool {
    control && shift && !alt && !meta
}

/// Whether the key pressed last has 7, 8 or 9 printed on it. With Shift most
/// keyboards type something else on those.
#[cfg(desktop)]
fn on_list_digit() -> bool {
    matches!(crate::label_keys::digit_on_key(), Some('7'..='9'))
}

/// The digit in what it types is all a phone's system tells of a key.
#[cfg(mobile)]
fn on_list_digit() -> bool {
    false
}

/// Why a key can't be one of an action's keys, as Settings explains it, or
/// `None` when it can. An action's own defaults are always allowed.
fn refusal(action: &str, chord: &Chord, defaults: &[Chord]) -> Option<&'static str> {
    let key = chord.key.as_str();
    if key.is_empty() || key == BACK {
        return Some("system");
    }
    if key == ESCAPE {
        return Some("escape");
    }
    if (key == TAB || key == BACKTAB) && !chord.has_command_modifier() {
        return Some("tab");
    }
    if !apple() && chord.meta {
        return Some("super");
    }
    if !apple() && chord.control && chord.alt {
        return Some("altgr");
    }
    if system_key(chord) {
        return Some("system");
    }
    if key == MENU || (key == F10 && chord.shift && !chord.has_command_modifier()) {
        return Some("menu");
    }
    if editing_key(chord) {
        return Some("editing");
    }
    if tab_number(chord) {
        return Some("tab-number");
    }
    if defaults.iter().any(|default| default.overlaps(chord)) {
        return None;
    }
    if NAVIGATION.contains(&key) && !chord.has_command_modifier() {
        return Some("navigation");
    }
    if composer_action(action) && writing_key(chord) {
        return Some("writing");
    }
    if (RUST_HANDLED.contains(&action) || composer_action(action))
        && !chord.has_command_modifier()
        && !function_key(key)
    {
        return Some("typing");
    }
    None
}

#[derive(Default)]
struct State {
    /// Each action's default keys, in `ACTIONS` order, read from the main
    /// window before anything replaced them.
    defaults: Vec<Vec<Keys>>,
    /// The keys saved for this operating system.
    saved: Saved,
    /// Each action's keys now.
    keys: Vec<Vec<Keys>>,
    /// Whether saved keys were applied yet.
    applied: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static RECORDING: Cell<bool> = const { Cell::new(false) };
}

/// Whether Settings' shortcut editor waits for a key: the keys Rust
/// handles wait with it, so the editor gets them.
#[cfg(desktop)]
pub(crate) fn recording() -> bool {
    RECORDING.get()
}

/// Wait for a key as Settings' shortcut editor does, or stop waiting.
#[cfg(test)]
pub(crate) fn set_recording(on: bool) {
    RECORDING.set(on);
}

/// Read the defaults from the main window's `Shortcuts` once, before any
/// change replaces them.
fn ensure_defaults(shortcuts: &Shortcuts<'_>) {
    STATE.with_borrow_mut(|state| {
        if state.is_some() {
            return;
        }
        let defaults: Vec<Vec<Keys>> = ACTIONS
            .iter()
            .map(|action| {
                if !available(action) {
                    return Vec::new();
                }
                keys_in(shortcuts, action)
                    .iter()
                    .map(|shortcut| shortcut.keys)
                    .collect()
            })
            .collect();
        *state = Some(State {
            keys: defaults.clone(),
            defaults,
            ..State::default()
        });
    });
}

/// Each action's keys: its saved ones, those the app takes, or else its
/// defaults. A key given to an action leaves the defaults of every other,
/// so one key never runs two actions, even when defaults change later.
fn resolve(defaults: &[Vec<Keys>], saved: &Saved) -> Vec<Vec<Keys>> {
    let mut lists: Vec<(bool, Vec<Keys>)> = ACTIONS
        .iter()
        .zip(defaults)
        .map(|(action, defaults)| {
            if !available(action) {
                return (false, Vec::new());
            }
            let Some(saved) = saved.get(*action) else {
                return (false, defaults.clone());
            };
            let default_chords: Vec<Chord> = defaults.iter().map(Chord::of).collect();
            let mut keys: Vec<Keys> = Vec::new();
            for parts in saved {
                if keys.len() == MOST_KEYS {
                    break;
                }
                let Ok(key) = Keys::from_parts(parts.iter().map(String::as_str)) else {
                    continue;
                };
                let chord = Chord::of(&key);
                if refusal(action, &chord, &default_chords).is_none()
                    && !keys.iter().any(|kept| Chord::of(kept).overlaps(&chord))
                {
                    keys.push(key);
                }
            }
            (true, keys)
        })
        .collect();
    let claimed: Vec<(usize, Chord)> = lists
        .iter()
        .enumerate()
        .filter(|(_, (changed, _))| *changed)
        .flat_map(|(index, (_, keys))| keys.iter().map(move |key| (index, Chord::of(key))))
        .collect();
    for (index, (changed, keys)) in lists.iter_mut().enumerate() {
        keys.retain(|key| {
            let chord = Chord::of(key);
            !claimed.iter().any(|(owner, claim)| {
                *owner != index
                    && conflicts_with(ACTIONS[index], ACTIONS[*owner])
                    && claim.overlaps(&chord)
                    && (!*changed || *owner < index)
            })
        });
    }
    lists.into_iter().map(|(_, keys)| keys).collect()
}

fn same_keys(left: &[Keys], right: &[Keys]) -> bool {
    left.len() == right.len() && left.iter().all(|key| right.contains(key))
}

/// What to save for an action given these keys: nothing when they are its
/// defaults, so it follows them if they change.
fn saved_entry(defaults: &[Keys], keys: &[Keys]) -> Option<Vec<Vec<String>>> {
    (!same_keys(defaults, keys)).then(|| {
        keys.iter()
            .map(|key| key.to_parts().map(str::to_owned).collect())
            .collect()
    })
}

fn index_of(action: &str) -> Option<usize> {
    ACTIONS.iter().position(|known| *known == action)
}

fn shortcut(keys: &Keys) -> Shortcut {
    Shortcut {
        keys: keys.clone(),
        character: Chord::of(keys).types_character(),
    }
}

/// The number of an action that puts the label at that place on mail or
/// takes it off, or 0 for the one that takes all labels off.
fn label_number(action: &str) -> Option<i32> {
    if action == "labels-none" {
        return Some(0);
    }
    action.strip_prefix("label-")?.parse().ok()
}

/// The label action that has `digit` as its key, by its number, for a press
/// of the key with that digit printed on it that typed `text` instead.
/// `None` where an action has `text`, or where the digit is another's.
#[cfg(any(desktop, test))]
pub(crate) fn label_on_digit(digit: char, text: &str) -> Option<i32> {
    let mut typed = text.chars();
    let character = typed.next()?;
    if typed.next().is_some() || !printable(character) || character.is_ascii_digit() {
        return None;
    }
    STATE.with_borrow(|state| {
        let keys = &state.as_ref()?.keys;
        let on = |text: String| {
            let press = Press {
                text,
                ..Press::default()
            };
            keys.iter()
                .position(|keys| keys.iter().any(|key| Chord::of(key).matches(&press)))
        };
        if on(text.to_owned()).is_some() {
            return None;
        }
        label_number(ACTIONS[on(digit.to_string())?])
    })
}

/// The keys of every action for labels, in one list for the views to bind.
fn label_keys(keys: &[Vec<Keys>]) -> Vec<LabelKey> {
    let numbered = ACTIONS
        .iter()
        .zip(keys)
        .filter_map(|(action, keys)| Some((label_number(action)?, keys)));
    numbered
        .flat_map(|(number, keys)| {
            keys.iter().map(move |keys| LabelKey {
                number,
                shortcut: shortcut(keys),
            })
        })
        .collect()
}

/// Give a window's `Shortcuts` each action's keys, setting only the lists
/// that changed so the others' key bindings stay built.
pub(crate) fn show_in(shortcuts: &Shortcuts<'_>) {
    STATE.with_borrow(|state| {
        let Some(state) = state else {
            return;
        };
        for (action, keys) in ACTIONS.iter().zip(&state.keys) {
            let list: Vec<Shortcut> = keys.iter().map(shortcut).collect();
            let current = keys_in(shortcuts, action);
            if current.row_count() != list.len() || !current.iter().zip(&list).all(|(a, b)| a == *b)
            {
                set_keys_in(shortcuts, action, ModelRc::new(VecModel::from(list)));
            }
        }
        let label_keys = label_keys(&state.keys);
        if !shortcuts
            .get_label_keys()
            .iter()
            .eq(label_keys.iter().cloned())
        {
            shortcuts.set_label_keys(ModelRc::new(VecModel::from(label_keys)));
        }
    });
}

/// Show the keys now in every window, and what Settings marks as changed.
fn show(app: &AppWindow) {
    let shortcuts = app.global::<Shortcuts>();
    show_in(&shortcuts);
    shortcuts.set_any_changed(STATE.with_borrow(|state| {
        state.as_ref().is_some_and(|state| {
            state
                .keys
                .iter()
                .zip(&state.defaults)
                .any(|(keys, defaults)| !same_keys(keys, defaults))
        })
    }));
    shortcuts.set_revision(shortcuts.get_revision().wrapping_add(1));
    #[cfg(desktop)]
    crate::reader_window::shortcuts_changed();
}

/// Apply the keys saved for this operating system, at startup and when a
/// restore or another device changes them.
pub(crate) fn apply(app: &AppWindow, saved: &BTreeMap<String, Saved>) {
    ensure_defaults(&app.global::<Shortcuts>());
    let mine = saved.get(system()).cloned().unwrap_or_default();
    let changed = STATE.with_borrow_mut(|state| {
        let Some(state) = state else {
            return false;
        };
        if state.applied && state.saved == mine {
            return false;
        }
        state.keys = resolve(&state.defaults, &mine);
        state.saved = mine;
        state.applied = true;
        true
    });
    if changed {
        show(app);
    }
}

/// What a key pressed in the editor would do for an action.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// Only modifiers so far, or nothing the editor can use.
    Waiting,
    Refused(&'static str),
    /// The action has the key already.
    Same,
    /// This action has it, or "send".
    Taken(&'static str, Keys),
    Add(Keys),
}

fn check(action: &str, press: &Press) -> Outcome {
    if modifier_only(&press.text) {
        return Outcome::Waiting;
    }
    let Some(keys) = record(press) else {
        return Outcome::Waiting;
    };
    let chord = Chord::of(&keys);
    STATE.with_borrow(|state| {
        let (Some(state), Some(index)) = (state, index_of(action)) else {
            return Outcome::Waiting;
        };
        let defaults: Vec<Chord> = state.defaults[index].iter().map(Chord::of).collect();
        if let Some(reason) = refusal(action, &chord, &defaults) {
            return Outcome::Refused(reason);
        }
        if composer_action(action)
            && list_key(press.control, press.alt, press.shift, press.meta)
            && on_list_digit()
        {
            return Outcome::Refused("writing");
        }
        if state.keys[index]
            .iter()
            .any(|key| Chord::of(key).overlaps(&chord))
        {
            return Outcome::Same;
        }
        if state.keys[index].len() >= MOST_KEYS {
            return Outcome::Refused("full");
        }
        match state.keys.iter().enumerate().find(|(other, keys)| {
            *other != index
                && (ACTIONS[*other] != EXTERNAL_EDITOR || OFFERS_EDITOR.get())
                && conflicts_with(action, ACTIONS[*other])
                && keys.iter().any(|key| Chord::of(key).overlaps(&chord))
        }) {
            Some((other, _)) => Outcome::Taken(ACTIONS[other], keys),
            None if composer_action(action) && sends(&chord) => Outcome::Taken("send", keys),
            None => Outcome::Add(keys),
        }
    })
}

fn check_for_slint(action: &str, press: &Press) -> ShortcutCheck {
    let (outcome, keys, other, reason) = match check(action, press) {
        Outcome::Waiting => ("waiting", Keys::default(), "", ""),
        Outcome::Refused(reason) => ("refused", Keys::default(), "", reason),
        Outcome::Same => ("same", record(press).unwrap_or_default(), "", ""),
        Outcome::Taken(other, keys) => ("taken", keys, other, ""),
        Outcome::Add(keys) => ("add", keys, "", ""),
    };
    ShortcutCheck {
        outcome: outcome.into(),
        shortcut: shortcut(&keys),
        other: other.into(),
        reason: reason.into(),
    }
}

/// A change made in the editor.
enum Edit {
    /// Give the action a key, taking it from any action that has it.
    Add(String, Keys),
    /// Take the action's key at this index away.
    Remove(String, usize),
    /// Give the action its default keys back, taking them from any action
    /// that has them now.
    Reset(String),
    ResetAll,
}

/// The saved entries an edit changes, `None` putting an action back to its
/// defaults.
fn changes(state: &State, edit: &Edit) -> Vec<(String, Option<Vec<Vec<String>>>)> {
    let mut lists: BTreeMap<usize, Vec<Keys>> = BTreeMap::new();
    let take_from_others =
        |index: usize, taken: &[Chord], lists: &mut BTreeMap<usize, Vec<Keys>>| {
            for (other, keys) in state.keys.iter().enumerate() {
                if other != index
                    && conflicts_with(ACTIONS[index], ACTIONS[other])
                    && keys
                        .iter()
                        .any(|key| taken.iter().any(|chord| Chord::of(key).overlaps(chord)))
                {
                    lists.insert(
                        other,
                        keys.iter()
                            .filter(|key| !taken.iter().any(|chord| Chord::of(key).overlaps(chord)))
                            .cloned()
                            .collect(),
                    );
                }
            }
        };
    match edit {
        Edit::Add(action, key) => {
            let Some(index) = index_of(action) else {
                return Vec::new();
            };
            let chord = Chord::of(key);
            let mut keys = state.keys[index].clone();
            if !keys.iter().any(|kept| Chord::of(kept).overlaps(&chord)) {
                if keys.len() >= MOST_KEYS {
                    return Vec::new();
                }
                keys.push(key.clone());
            }
            take_from_others(index, std::slice::from_ref(&chord), &mut lists);
            lists.insert(index, keys);
        }
        Edit::Remove(action, position) => {
            let Some(index) = index_of(action) else {
                return Vec::new();
            };
            let mut keys = state.keys[index].clone();
            if *position < keys.len() {
                keys.remove(*position);
            }
            lists.insert(index, keys);
        }
        Edit::Reset(action) => {
            let Some(index) = index_of(action) else {
                return Vec::new();
            };
            let defaults: Vec<Chord> = state.defaults[index].iter().map(Chord::of).collect();
            take_from_others(index, &defaults, &mut lists);
            lists.insert(index, state.defaults[index].clone());
        }
        Edit::ResetAll => {
            return state
                .saved
                .keys()
                .map(|action| (action.clone(), None))
                .collect();
        }
    }
    lists
        .into_iter()
        .map(|(index, keys)| {
            (
                ACTIONS[index].to_owned(),
                saved_entry(&state.defaults[index], &keys),
            )
        })
        .collect()
}

/// Make an edit: the windows show it at once, and the settings keep it.
fn edit(
    app: &AppWindow,
    inbox: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    edit: Edit,
) {
    let changes = STATE.with_borrow_mut(|state| {
        let Some(state) = state else {
            return Vec::new();
        };
        let changes = changes(state, &edit);
        for (action, change) in &changes {
            match change {
                Some(keys) => state.saved.insert(action.clone(), keys.clone()),
                None => state.saved.remove(action),
            };
        }
        state.keys = resolve(&state.defaults, &state.saved);
        changes
    });
    if changes.is_empty() {
        return;
    }
    show(app);
    let Some(core) = inbox.borrow().core.clone() else {
        return;
    };
    // The keys work until the app quits either way; a notice says they
    // won't come back after that.
    if let Err(error) = runtime.block_on(core.set_keyboard_shortcuts(system(), changes)) {
        crate::undo::warn(
            app,
            UiMessage::detail("Could not save the shortcut preference: {}", error),
        );
    }
}

/// Connect Settings' shortcut editor.
pub(crate) fn install(
    app: &AppWindow,
    inbox: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let shortcuts = app.global::<Shortcuts>();
    ensure_defaults(&shortcuts);
    shortcuts.on_changed(|action, _revision| {
        STATE.with_borrow(|state| {
            let (Some(state), Some(index)) = (state, index_of(&action)) else {
                return false;
            };
            !same_keys(&state.keys[index], &state.defaults[index])
        })
    });
    shortcuts.on_check(|action, text, control, alt, shift, meta| {
        check_for_slint(
            &action,
            &Press {
                text: text.into(),
                control,
                alt,
                shift,
                meta,
            },
        )
    });
    shortcuts.on_recording(|on| RECORDING.set(on));
    shortcuts.on_types(|text| text.chars().next().is_some_and(printable));

    let connect = |make: fn(slint::SharedString, Shortcut, i32) -> Option<Edit>| {
        let weak = app.as_weak();
        let inbox = Rc::clone(inbox);
        let runtime = runtime.clone();
        move |action: slint::SharedString, shortcut: Shortcut, index: i32| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if let Some(change) = make(action, shortcut, index) {
                edit(&app, &inbox, &runtime, change);
            }
        }
    };
    let add = connect(|action, shortcut, _| Some(Edit::Add(action.into(), shortcut.keys)));
    shortcuts.on_add(move |action, shortcut| add(action, shortcut, 0));
    let remove = connect(|action, _, index| {
        usize::try_from(index)
            .ok()
            .map(|index| Edit::Remove(action.into(), index))
    });
    shortcuts.on_remove(move |action, index| remove(action, Shortcut::default(), index));
    let reset = connect(|action, _, _| Some(Edit::Reset(action.into())));
    shortcuts.on_reset(move |action| reset(action, Shortcut::default(), 0));
    let reset_all = connect(|_, _, _| Some(Edit::ResetAll));
    shortcuts.on_reset_all(move || reset_all("".into(), Shortcut::default(), 0));
}

/// Use these defaults, as `install` reads them from the main window.
#[cfg(test)]
pub(crate) fn use_defaults(defaults: impl Fn(&str) -> Vec<Keys>) {
    let defaults: Vec<Vec<Keys>> = ACTIONS
        .iter()
        .map(|action| {
            if available(action) {
                defaults(action)
            } else {
                Vec::new()
            }
        })
        .collect();
    STATE.set(Some(State {
        keys: defaults.clone(),
        defaults,
        ..State::default()
    }));
}

/// The keys ui/shortcuts.slint lists, without the rest of the main window.
#[cfg(all(test, desktop))]
pub(crate) mod listed {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/flectar"]
        export { Shortcuts } from "../ui/shortcuts.slint";
        export component ShortcutList inherits Window {}
    }
}

/// Give the keys ui/shortcuts.slint lists to the Rust handlers, as the app
/// gives them at startup.
#[cfg(all(test, desktop))]
pub(crate) fn use_listed_defaults() -> listed::ShortcutList {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Headless(std::rc::Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<std::rc::Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    slint::platform::set_platform(Box::new(Headless(MinimalSoftwareWindow::new(
        RepaintBufferType::NewBuffer,
    ))))
    .unwrap();
    let list = listed::ShortcutList::new().unwrap();
    let shortcuts = list.global::<listed::Shortcuts>();
    use_defaults(|action| {
        let keys = match action {
            "new-tab" => shortcuts.get_new_tab(),
            "close-tab" => shortcuts.get_close_tab(),
            "reopen-tab" => shortcuts.get_reopen_tab(),
            "next-tab" => shortcuts.get_next_tab(),
            "previous-tab" => shortcuts.get_previous_tab(),
            "quit" => shortcuts.get_quit(),
            "zoom-in" => shortcuts.get_zoom_in(),
            "zoom-out" => shortcuts.get_zoom_out(),
            "zoom-reset" => shortcuts.get_zoom_reset(),
            _ => ModelRc::default(),
        };
        keys.iter().map(|shortcut| shortcut.keys).collect()
    });
    list
}

/// The keys an action has now that work while text is typed, for the Mac's
/// menu bar: with Command or Control, and then function keys, which a menu
/// there shows only for want of another.
#[cfg(any(target_os = "macos", all(test, desktop)))]
pub(crate) fn command_keys(action: &str) -> Vec<Chord> {
    STATE.with_borrow(|state| {
        let keys = state.as_ref().zip(index_of(action));
        let mut keys: Vec<_> = keys
            .map_or(&[][..], |(state, index)| &state.keys[index])
            .iter()
            .map(Chord::of)
            .filter(|chord| chord.control || chord.meta || function_key(&chord.key))
            .collect();
        keys.sort_by_key(|chord| function_key(&chord.key));
        keys
    })
}

/// The action among `actions` a press runs, for the keys Rust handles,
/// which only desktop systems have.
#[cfg(any(desktop, test))]
pub(crate) fn pressed<'a>(press: &Press, actions: &[&'a str]) -> Option<&'a str> {
    STATE.with_borrow(|state| {
        let state = state.as_ref()?;
        actions.iter().copied().find(|action| {
            index_of(action).is_some_and(|index| {
                state.keys[index]
                    .iter()
                    .any(|key| Chord::of(key).matches(press))
            })
        })
    })
}

/// Whether a press runs `action` as its key bindings would: a key that types
/// a character waits for the Single-key switch, `single_keys`.
pub(crate) fn runs(press: &Press, action: &str, single_keys: bool) -> bool {
    STATE.with_borrow(|state| {
        let keys = state.as_ref().zip(index_of(action));
        keys.is_some_and(|(state, index)| {
            state.keys[index]
                .iter()
                .map(Chord::of)
                .any(|chord| chord.matches(press) && (single_keys || !chord.types_character()))
        })
    })
}

/// Whether a press runs an action while a message is written, where characters
/// are text and the text keeps the keys it uses itself.
pub(crate) fn runs_while_writing(press: &Press, action: &str) -> bool {
    let pressed = Chord {
        key: press.text.to_lowercase(),
        control: press.control,
        alt: press.alt,
        shift: press.shift,
        meta: press.meta,
        ..Chord::default()
    };
    runs(press, action, false) && !writing_key(&pressed)
}

/// A winit key press as Slint gives it to key bindings: the named keys'
/// text from its key codes, and Command as `control` on macOS.
#[cfg(desktop)]
pub(crate) fn winit_press(
    key: &slint::winit_030::winit::keyboard::Key,
    modifiers: slint::winit_030::winit::keyboard::ModifiersState,
) -> Option<Press> {
    use slint::platform::Key as K;
    use slint::winit_030::winit::keyboard::{Key, NamedKey as N};
    let text: slint::SharedString = match key {
        Key::Character(text) => text.as_str().into(),
        Key::Named(named) => match named {
            N::Backspace => K::Backspace,
            N::Tab => K::Tab,
            N::Enter => K::Return,
            N::Escape => K::Escape,
            N::Delete => K::Delete,
            N::Space => K::Space,
            N::ArrowUp => K::UpArrow,
            N::ArrowDown => K::DownArrow,
            N::ArrowLeft => K::LeftArrow,
            N::ArrowRight => K::RightArrow,
            N::F1 => K::F1,
            N::F2 => K::F2,
            N::F3 => K::F3,
            N::F4 => K::F4,
            N::F5 => K::F5,
            N::F6 => K::F6,
            N::F7 => K::F7,
            N::F8 => K::F8,
            N::F9 => K::F9,
            N::F10 => K::F10,
            N::F11 => K::F11,
            N::F12 => K::F12,
            N::F13 => K::F13,
            N::F14 => K::F14,
            N::F15 => K::F15,
            N::F16 => K::F16,
            N::F17 => K::F17,
            N::F18 => K::F18,
            N::F19 => K::F19,
            N::F20 => K::F20,
            N::F21 => K::F21,
            N::F22 => K::F22,
            N::F23 => K::F23,
            N::F24 => K::F24,
            N::Insert => K::Insert,
            N::Home => K::Home,
            N::End => K::End,
            N::PageUp => K::PageUp,
            N::PageDown => K::PageDown,
            N::ScrollLock => K::ScrollLock,
            N::Pause => K::Pause,
            N::PrintScreen => K::SysReq,
            N::ContextMenu => K::Menu,
            _ => return None,
        }
        .into(),
        _ => return None,
    };
    let apple = cfg!(target_os = "macos");
    Some(Press {
        text: text.into(),
        control: if apple {
            modifiers.super_key()
        } else {
            modifiers.control_key()
        },
        alt: modifiers.alt_key(),
        shift: modifiers.shift_key(),
        meta: if apple {
            modifiers.control_key()
        } else {
            modifiers.super_key()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(parts: &[&str]) -> Keys {
        Keys::from_parts(parts.iter().copied()).unwrap()
    }

    fn press(text: &str) -> Press {
        Press {
            text: text.into(),
            ..Press::default()
        }
    }

    fn control(text: &str) -> Press {
        Press {
            control: true,
            ..press(text)
        }
    }

    /// Defaults for the actions named, the others without keys.
    fn defaults(given: &[(&str, &[&[&str]])]) -> Vec<Vec<Keys>> {
        ACTIONS
            .iter()
            .map(|action| {
                given
                    .iter()
                    .find(|(name, _)| name == action)
                    .map(|(_, list)| list.iter().map(|parts| keys(parts)).collect())
                    .unwrap_or_default()
            })
            .collect()
    }

    fn keys_of<'a>(lists: &'a [Vec<Keys>], action: &str) -> &'a [Keys] {
        &lists[index_of(action).unwrap()]
    }

    fn saved(entries: &[(&str, &[&[&str]])]) -> Saved {
        entries
            .iter()
            .map(|(action, list)| {
                (
                    (*action).to_owned(),
                    list.iter()
                        .map(|parts| parts.iter().map(|part| (*part).to_owned()).collect())
                        .collect(),
                )
            })
            .collect()
    }

    fn state(defaults: Vec<Vec<Keys>>, saved: Saved) -> State {
        State {
            keys: resolve(&defaults, &saved),
            defaults,
            saved,
            applied: true,
        }
    }

    #[test]
    fn every_action_has_a_title_and_keys_in_slint() {
        let slint =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/shortcuts.slint"))
                .unwrap();
        assert!(slint.contains(&format!("out property <int> most-keys: {MOST_KEYS};")));
        for action in ACTIONS {
            assert!(
                slint.contains(&format!("in property <[Shortcut]> {action}:")),
                "{action} has no keys in ui/shortcuts.slint"
            );
            assert!(
                slint.contains(&format!("if action == \"{action}\" {{ return @tr(")),
                "{action} has no title"
            );
            assert!(
                slint.contains(&format!("if action == \"{action}\" {{ return {action}; }}")),
                "{action} is missing from keys-of"
            );
        }
    }

    #[test]
    fn a_press_records_what_key_bindings_match() {
        // Letters keep Shift as pressed.
        let shift_a = Press {
            shift: true,
            ..press("A")
        };
        assert_eq!(record(&shift_a), Some(keys(&["Shift", "A"])));
        assert_eq!(record(&control("r")), Some(keys(&["Control", "R"])));
        // Symbols and digits match with or without Shift, as @keys has them.
        let plus = Press {
            shift: true,
            ..control("+")
        };
        assert_eq!(record(&plus), Some(keys(&["Control", "Plus"])));
        assert_eq!(record(&control("1")), Some(keys(&["Control", "Digit1"])));
        assert_eq!(record(&press("?")), Some(keys(&["QuestionMark"])));
        // Named keys keep Shift too.
        let f5: char = slint::platform::Key::F5.into();
        let shift_f5 = Press {
            shift: true,
            ..press(&f5.to_string())
        };
        assert_eq!(record(&shift_f5), Some(keys(&["Shift", "F5"])));
        assert_eq!(record(&press("é")), Some(keys(&["é"])));
        assert_eq!(record(&press("")), None);
        // What a press records matches that press.
        for press in [shift_a, plus, shift_f5, control("r"), press("é")] {
            assert!(
                Chord::of(&record(&press).unwrap()).matches(&press),
                "{press:?}"
            );
        }
    }

    #[test]
    fn keys_that_type_a_character_are_told_apart() {
        let character = |parts: &[&str]| Chord::of(&keys(parts)).types_character();
        assert!(character(&["A"]));
        assert!(character(&["Shift", "I"]));
        assert!(character(&["Slash"]));
        assert!(character(&["é"]));
        assert!(!character(&["Control", "A"]));
        assert!(!character(&["Alt", "A"]));
        assert!(!character(&["Delete"]));
        assert!(!character(&["Insert"]));
        assert!(!character(&["Space"]));
        assert!(!character(&["Return"]));
        assert!(!character(&["F5"]));
    }

    #[test]
    fn overlapping_keys_are_those_one_press_runs() {
        let overlaps = |a: &[&str], b: &[&str]| Chord::of(&keys(a)).overlaps(&Chord::of(&keys(b)));
        assert!(overlaps(&["Control", "R"], &["Control", "R"]));
        assert!(!overlaps(&["Control", "R"], &["Control", "Shift", "R"]));
        // Plus matches with Shift or without.
        assert!(overlaps(&["Control", "Plus"], &["Control", "Shift", "+"]));
        assert!(overlaps(&["Control", "Plus"], &["Control", "+"]));
        assert!(!overlaps(&["Control", "Plus"], &["Alt", "Plus"]));
        assert!(!overlaps(&["A"], &["Shift", "A"]));
    }

    #[test]
    fn keys_text_and_the_system_need_are_refused_with_a_reason() {
        let refused = |action: &str, parts: &[&str]| refusal(action, &Chord::of(&keys(parts)), &[]);
        assert_eq!(refused("archive", &["Tab"]), Some("tab"));
        assert_eq!(refused("archive", &["Shift", "Tab"]), Some("tab"));
        assert_eq!(refused("archive", &["Control", "Escape"]), Some("escape"));
        assert_eq!(refused("archive", &["UpArrow"]), Some("navigation"));
        assert_eq!(refused("archive", &["Shift", "Space"]), Some("navigation"));
        assert_eq!(refused("archive", &["Return"]), Some("navigation"));
        assert_eq!(refused("archive", &["Control", "C"]), Some("editing"));
        assert_eq!(refused("archive", &["Shift", "Insert"]), Some("editing"));
        assert_eq!(refused("archive", &["Menu"]), Some("menu"));
        assert_eq!(refused("archive", &["Shift", "F10"]), Some("menu"));
        if cfg!(desktop) {
            assert_eq!(
                refused("archive", &["Control", "Digit3"]),
                Some("tab-number")
            );
        }
        assert_eq!(refused("archive", &["Alt", "Digit9"]), None);
        if apple() {
            assert_eq!(refused("archive", &["Control", "Q"]), Some("system"));
            assert_eq!(refused("archive", &["Meta", "Space"]), Some("system"));
            assert_eq!(refused("archive", &["Control", "Alt", "E"]), None);
        } else {
            assert_eq!(refused("archive", &["Meta", "E"]), Some("super"));
            assert_eq!(refused("archive", &["Control", "Alt", "E"]), Some("altgr"));
            assert_eq!(refused("archive", &["Alt", "F4"]), Some("system"));
            assert_eq!(refused("archive", &["Alt", "Tab"]), Some("system"));
        }
        // Keys Rust handles act while typing, so they need a modifier or a
        // function key.
        assert_eq!(refused("new-tab", &["T"]), Some("typing"));
        assert_eq!(refused("quit", &["Delete"]), Some("typing"));
        assert_eq!(refused("new-tab", &["F2"]), None);
        assert_eq!(refused("new-tab", &["Alt", "T"]), None);
        // What stays free.
        assert_eq!(refused("archive", &["E"]), None);
        assert_eq!(refused("archive", &["Control", "Shift", "A"]), None);
        assert_eq!(refused("archive", &["Control", "UpArrow"]), None);
        assert_eq!(refused("archive", &["Delete"]), None);
        assert_eq!(refused("archive", &["F9"]), None);
        assert_eq!(refused("archive", &["Digit9"]), None);
        // An action's defaults are always its own.
        let up = [Chord::of(&keys(&["UpArrow"]))];
        assert_eq!(refusal("previous-message", &up[0], &up), None);
    }

    #[test]
    fn saved_keys_replace_the_defaults_and_leave_other_actions() {
        let defaults = defaults(&[
            ("reply", &[&["Control", "R"]]),
            ("archive", &[&["A"]]),
            ("spam", &[&["J"]]),
        ]);
        // Archive took Ctrl+R; Reply, saved without it, keeps none.
        let lists = resolve(
            &defaults,
            &saved(&[("archive", &[&["A"], &["Control", "r"]]), ("reply", &[])]),
        );
        assert_eq!(
            keys_of(&lists, "archive"),
            [keys(&["A"]), keys(&["Control", "R"])]
        );
        assert!(keys_of(&lists, "reply").is_empty());
        assert_eq!(keys_of(&lists, "spam"), [keys(&["J"])]);

        // Even when Reply's entry is missing, as after an update that gave
        // it a new default, the key Archive was given stays Archive's.
        let lists = resolve(&defaults, &saved(&[("archive", &[&["Control", "r"]])]));
        assert!(keys_of(&lists, "reply").is_empty());

        // Two devices gave J to different actions at once: the earlier
        // action in Settings keeps it.
        let lists = resolve(
            &defaults,
            &saved(&[("spam", &[&["J"]]), ("archive", &[&["J"]])]),
        );
        assert_eq!(keys_of(&lists, "archive"), [keys(&["J"])]);
        assert!(keys_of(&lists, "spam").is_empty());

        // Keys this version refuses or can't read are left out.
        let lists = resolve(
            &defaults,
            &saved(&[(
                "archive",
                &[&["Tab"], &["Control", "C"], &["Bogus", "x"], &["E"], &["e"]],
            )]),
        );
        assert_eq!(keys_of(&lists, "archive"), [keys(&["E"])]);
    }

    #[test]
    fn a_number_used_for_something_else_leaves_only_its_label() {
        let defaults = defaults(&[
            ("archive", &[&["A"]]),
            ("label-1", &[&["Digit1"]]),
            ("label-3", &[&["Digit3"]]),
            ("labels-none", &[&["Digit0"]]),
        ]);
        let numbers = |saved: &Saved| {
            label_keys(&resolve(&defaults, saved))
                .into_iter()
                .map(|key| (key.number, key.shortcut.keys, key.shortcut.character))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            numbers(&Saved::new()),
            [
                (1, keys(&["Digit1"]), true),
                (3, keys(&["Digit3"]), true),
                (0, keys(&["Digit0"]), true),
            ]
        );
        assert_eq!(
            numbers(&saved(&[
                ("archive", &[&["Digit3"]]),
                ("label-1", &[&["Alt", "e"], &["W"]]),
            ])),
            [
                (1, keys(&["Alt", "E"]), false),
                (1, keys(&["W"]), true),
                (0, keys(&["Digit0"]), true),
            ]
        );
    }

    /// French keyboards type & é " on the keys of 1, 2 and 3 without Shift.
    #[test]
    fn a_digits_key_works_where_it_types_another_character() {
        let defaults = defaults(&[
            ("archive", &[&["A"]]),
            ("label-1", &[&["Digit1"]]),
            ("label-2", &[&["Digit2"]]),
            ("label-3", &[&["Digit3"]]),
            ("labels-none", &[&["Digit0"]]),
        ]);
        STATE.set(Some(state(defaults.clone(), Saved::new())));
        assert_eq!(label_on_digit('1', "&"), Some(1));
        assert_eq!(label_on_digit('0', "à"), Some(0));
        // No label has it, and a digit typed is a key of its own.
        assert_eq!(label_on_digit('7', "è"), None);
        assert_eq!(label_on_digit('1', "2"), None);
        assert_eq!(label_on_digit('1', ""), None);

        let changed = saved(&[("archive", &[&["é"], &["Digit3"]]), ("label-1", &[&["W"]])]);
        STATE.set(Some(state(defaults, changed)));
        for (digit, text) in [('1', "&"), ('2', "é"), ('3', "\"")] {
            assert_eq!(label_on_digit(digit, text), None, "{digit}");
        }
        STATE.set(None);
    }

    #[test]
    fn a_key_moves_to_the_action_it_is_given() {
        let state = state(
            defaults(&[("reply", &[&["Control", "R"]]), ("archive", &[&["A"]])]),
            Saved::new(),
        );
        let changes = changes(
            &state,
            &Edit::Add("archive".into(), keys(&["Control", "R"])),
        );
        assert_eq!(
            changes,
            [
                ("reply".to_owned(), Some(Vec::new())),
                (
                    "archive".to_owned(),
                    Some(vec![
                        vec!["a".to_owned()],
                        vec!["Control".to_owned(), "r".to_owned()]
                    ])
                ),
            ]
        );
    }

    /// What formats, moves or finds in the text of a message goes on doing so.
    #[test]
    fn send_and_archive_leaves_the_keys_of_the_text_alone() {
        let refused = |action: &str, parts: &[&str]| refusal(action, &Chord::of(&keys(parts)), &[]);
        for parts in [
            &["Control", "B"][..],
            &["Control", "I"],
            &["Control", "U"],
            &["Control", "Shift", "B"],
            &["Control", "Shift", "X"],
            &["Control", "Shift", "L"],
            &["Control", "Shift", "E"],
            &["Control", "Shift", "R"],
            &["Control", "Shift?", "\\"],
            &["Control", "Shift?", "["],
            &["Control", "Shift?", "]"],
            &["Control", "F"],
            &["Control", "K"],
            &["Control", "Shift", "V"],
            &["Control", "Z"],
            &["Control", "Shift", "Z"],
            &["Control", "\u{F702}"],
            &["Alt", "\u{F700}"],
            &["Control", "\u{F72B}"],
            &["Control", "\u{8}"],
            &["Control", "\u{7f}"],
            &["Control", "Shift", INSERT],
        ] {
            assert_eq!(
                refused(SEND_AND_ARCHIVE, parts),
                Some("writing"),
                "{parts:?}"
            );
            assert_eq!(refused("archive", parts), None, "{parts:?}");
        }
        for parts in [
            &["Control", "E"][..],
            &["Control", "R"],
            &["Control", "Shift", "A"],
            &["Control", "Shift", "K"],
            &["Control", "Return"],
            &["Alt", "S"],
            &["F2"],
        ] {
            assert_eq!(refused(SEND_AND_ARCHIVE, parts), None, "{parts:?}");
        }
        assert_eq!(
            refused(SEND_AND_ARCHIVE, &["Control", "C"]),
            Some("editing")
        );
        if apple() {
            assert_eq!(
                refused(SEND_AND_ARCHIVE, &["Control", "Alt", "Shift?", "1"]),
                Some("writing")
            );
        }
    }

    #[test]
    fn the_zoom_leaves_letters_and_the_keys_of_the_text_alone() {
        let _listed = use_listed_defaults();
        let press = |text: &str, control: bool, alt: bool, shift: bool| Press {
            text: text.into(),
            control,
            alt,
            shift,
            meta: false,
        };
        for (text, shift, action) in [
            ("+", false, "zoom-in"),
            ("+", true, "zoom-in"),
            ("=", false, "zoom-in"),
            ("-", false, "zoom-out"),
            ("0", false, "zoom-reset"),
        ] {
            let zooms =
                |control, alt| runs_while_writing(&press(text, control, alt, shift), action);
            assert!(zooms(true, false), "{text} for {action}");
            assert!(!zooms(false, false), "{text} is text");
            // With 0 it makes a heading normal text.
            assert!(!zooms(true, true), "{text} with Alt");
        }
    }

    /// Those for lists and quotes go by the digit printed on the key.
    #[cfg(desktop)]
    #[test]
    fn send_and_archive_leaves_the_keys_of_lists_alone() {
        use crate::label_keys::{forget_digit, note_printed};

        STATE.set(Some(state(defaults(&[]), Saved::new())));
        let press = Press {
            shift: true,
            ..control("&")
        };
        for (digit, refused) in [
            (Some('6'), false),
            (Some('7'), true),
            (Some('8'), true),
            (Some('9'), true),
            (None, false),
        ] {
            match digit {
                Some(digit) => note_printed(digit),
                None => forget_digit(),
            }
            let expected = if refused {
                Outcome::Refused("writing")
            } else {
                Outcome::Add(record(&press).unwrap())
            };
            assert_eq!(check(SEND_AND_ARCHIVE, &press), expected, "{digit:?}");
            assert!(matches!(check("archive", &press), Outcome::Add(_)));
        }
        note_printed('7');
        assert!(matches!(
            check(SEND_AND_ARCHIVE, &control("&")),
            Outcome::Add(_)
        ));
    }

    /// The Windows key, Control on a Mac, makes it another key.
    #[test]
    fn send_has_return_with_control_alone() {
        for (parts, expected) in [
            (&["Control", "\n"][..], true),
            (&["Control", "Shift", "\n"], true),
            (&["Meta", "\n"], false),
            (&["Control", "Meta", "\n"], false),
            (&["\n"], false),
        ] {
            let chord = Chord::from_parts(parts.iter().copied());
            assert_eq!(sends(&chord), expected, "{parts:?}");
        }
    }

    /// Send's own key can go to Send and archive, and the question names Send.
    #[test]
    fn send_and_archive_can_have_the_key_of_send() {
        STATE.set(Some(state(
            defaults(&[("reply", &[&["Control", "R"]])]),
            Saved::new(),
        )));
        let with_shift = Press {
            shift: true,
            ..control("\n")
        };
        for (press, parts) in [
            (control("\n"), &["Control", "\n"][..]),
            (with_shift, &["Control", "Shift", "\n"][..]),
        ] {
            assert_eq!(
                check(SEND_AND_ARCHIVE, &press),
                Outcome::Taken("send", keys(parts))
            );
            assert_eq!(check("reply", &press), Outcome::Add(keys(parts)));
        }
        assert_eq!(
            check(SEND_AND_ARCHIVE, &control("r")),
            Outcome::Taken("reply", keys(&["Control", "R"]))
        );
        assert_eq!(
            check(SEND_AND_ARCHIVE, &control("e")),
            Outcome::Add(keys(&["Control", "E"]))
        );
    }

    #[test]
    fn keys_back_to_the_defaults_are_not_saved() {
        let defaults = defaults(&[("reply", &[&["Control", "R"]]), ("archive", &[&["A"]])]);
        let changed = state(defaults.clone(), saved(&[("archive", &[&["A"], &["E"]])]));
        assert_eq!(
            changes(&changed, &Edit::Remove("archive".into(), 1)),
            [("archive".to_owned(), None)]
        );
        // Reset takes the defaults back from the action given them.
        let moved = state(
            defaults,
            saved(&[("archive", &[&["A"], &["Control", "r"]]), ("reply", &[])]),
        );
        assert_eq!(
            changes(&moved, &Edit::Reset("reply".into())),
            [("reply".to_owned(), None), ("archive".to_owned(), None)]
        );
        assert_eq!(
            changes(&moved, &Edit::ResetAll),
            [("archive".to_owned(), None), ("reply".to_owned(), None)]
        );
    }

    #[test]
    fn the_editor_says_what_a_key_would_do() {
        STATE.set(Some(state(
            defaults(&[
                ("reply", &[&["Control", "R"]]),
                ("archive", &[&["A"]]),
                ("new-tab", &[&["Control", "T"]]),
            ]),
            Saved::new(),
        )));
        assert_eq!(check("archive", &press("\u{11}")), Outcome::Waiting);
        assert_eq!(check("archive", &press("\t")), Outcome::Refused("tab"));
        assert_eq!(check("archive", &press("a")), Outcome::Same);
        assert_eq!(
            check("archive", &control("r")),
            Outcome::Taken("reply", keys(&["Control", "R"]))
        );
        assert_eq!(check("archive", &press("e")), Outcome::Add(keys(&["E"])));
        assert_eq!(check("new-tab", &press("e")), Outcome::Refused("typing"));
        assert_eq!(
            check(SEND_AND_ARCHIVE, &press("e")),
            Outcome::Refused("typing")
        );

        // The tab keys and Quit match what the editor shows.
        assert_eq!(
            pressed(&control("t"), &["close-tab", "new-tab"]),
            Some("new-tab")
        );
        assert_eq!(pressed(&control("T"), &["new-tab"]), Some("new-tab"));
        let shifted = Press {
            shift: true,
            ..control("t")
        };
        assert_eq!(pressed(&shifted, &["new-tab"]), None);
        STATE.set(None);
    }
    #[test]
    fn an_action_has_four_keys_at_most() {
        let four: &[&[&str]] = &[&["E"], &["Alt", "E"], &["F2"], &["Control", "J"]];
        let defaults = defaults(&[("reply", &[&["Control", "R"]]), ("archive", &[&["A"]])]);
        let full = state(defaults.clone(), saved(&[("archive", four)]));
        assert_eq!(keys_of(&full.keys, "archive").len(), MOST_KEYS);
        // A fifth key is refused, and an edit can't add one either.
        assert!(changes(&full, &Edit::Add("archive".into(), keys(&["Control", "R"]))).is_empty());
        STATE.set(Some(full));
        assert_eq!(check("archive", &press("e")), Outcome::Same);
        assert_eq!(check("archive", &control("r")), Outcome::Refused("full"));
        STATE.set(None);
        // Keys past the fourth, saved some other way, are left out.
        let mut five = four.to_vec();
        five.push(&["F3"]);
        let trimmed = state(defaults, saved(&[("archive", five.as_slice())]));
        assert_eq!(keys_of(&trimmed.keys, "archive").len(), MOST_KEYS);
        assert!(!keys_of(&trimmed.keys, "archive").contains(&keys(&["F3"])));
    }

    #[test]
    fn the_external_editors_key_is_free_until_it_has_a_command() {
        let defaults = defaults(&[
            ("send-and-archive", &[&["Alt", "Return"]]),
            ("external-editor", &[&["Control", "E"]]),
        ]);
        STATE.set(Some(state(defaults, Saved::new())));
        assert_eq!(
            check(SEND_AND_ARCHIVE, &control("e")),
            Outcome::Add(keys(&["Control", "E"]))
        );
        offer_external_editor(true);
        assert_eq!(
            check(SEND_AND_ARCHIVE, &control("e")),
            Outcome::Taken(EXTERNAL_EDITOR, keys(&["Control", "E"]))
        );
    }

    #[test]
    fn external_editor_shares_keys_with_mail_list_actions_but_not_composer_or_global_ones() {
        let defaults = defaults(&[
            ("edit-as-new", &[&["Control", "E"]]),
            ("reply", &[&["Control", "R"]]),
            ("send-and-archive", &[&["Alt", "Return"]]),
            ("external-editor", &[&["Control", "E"]]),
            ("new-tab", &[&["Control", "T"]]),
        ]);
        let current = state(defaults, Saved::new());
        // Both keep Ctrl+E in their own contexts.
        assert_eq!(
            keys_of(&current.keys, "edit-as-new"),
            [keys(&["Control", "E"])]
        );
        assert_eq!(
            keys_of(&current.keys, EXTERNAL_EDITOR),
            [keys(&["Control", "E"])]
        );

        STATE.set(Some(current));
        // Plain letters and composer formatting keys are refused.
        assert_eq!(
            check(EXTERNAL_EDITOR, &press("e")),
            Outcome::Refused("typing")
        );
        assert_eq!(
            check(EXTERNAL_EDITOR, &control("b")),
            Outcome::Refused("writing")
        );
        // Mail-list keys do not conflict, while Send, Send-and-archive and tab keys do.
        assert_eq!(
            check(EXTERNAL_EDITOR, &control("r")),
            Outcome::Add(keys(&["Control", "R"]))
        );
        assert_eq!(
            check(EXTERNAL_EDITOR, &control("\n")),
            Outcome::Taken("send", keys(&["Control", "\n"]))
        );
        assert_eq!(
            check(EXTERNAL_EDITOR, &control("t")),
            Outcome::Taken("new-tab", keys(&["Control", "T"]))
        );
        assert_eq!(
            check(
                EXTERNAL_EDITOR,
                &Press {
                    text: "\n".into(),
                    alt: true,
                    ..Press::default()
                }
            ),
            Outcome::Taken(SEND_AND_ARCHIVE, keys(&["Alt", "\n"]))
        );
        STATE.set(None);
    }
}
