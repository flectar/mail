//! Text longer than a one-line field scrolls under the caret, so a long
//! password that is shown, or a long subject, doesn't seem to end at the
//! field's edge (#1893). A pasted password keeps all but its line breaks.

use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::input::{InternalKeyEvent, KeyEventType};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{FocusReason, InputType, TextCursorAffinity, TextInput};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::Clipboard;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, SharedString};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

#[allow(dead_code)]
#[path = "../src/input_method.rs"]
mod input_method;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { LineEdit } from "../ui/components/controls.slint";
    import { ComposerSubject } from "../ui/components/composer-fields.slint";
    export { WindowChrome } from "../ui/window-chrome.slint";

    export component FieldsHarness inherits Window {
        in-out property <string> password;
        in-out property <string> name;
        in-out property <string> subject;

        VerticalLayout {
            LineEdit {
                text <=> root.password;
                input-type: InputType.password;
                placeholder-text: "Password";
            }
            LineEdit {
                text <=> root.name;
                placeholder-text: "Name";
            }
            // Filled from the start, and nobody touches it.
            LineEdit {
                text: "correct-horse battery.staple-winter orchard.lantern-pebble river.son";
                placeholder-text: "Filled";
            }
            ComposerSubject { subject <=> root.subject; }
        }
    }
}

const LONG: &str = "correct-horse battery.staple-winter orchard.lantern-pebble river.son";

#[derive(Default)]
struct Headless(Rc<RefCell<String>>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }

    fn clipboard_text(&self, _: Clipboard) -> Option<String> {
        Some(self.0.borrow().clone())
    }

    fn set_clipboard_text(&self, text: &str, _: Clipboard) {
        *self.0.borrow_mut() = text.into();
    }
}

fn shown_harness() -> (FieldsHarness, Rc<RefCell<String>>) {
    let clipboard = Rc::default();
    slint::platform::set_platform(Box::new(Headless(Rc::clone(&clipboard)))).unwrap();
    let ui = FieldsHarness::new().unwrap();
    ui.global::<WindowChrome>().set_platform("linux".into());
    ui.window().set_size(slint::PhysicalSize::new(300, 200));
    ui.show().unwrap();
    (ui, clipboard)
}

/// The shown element called `label`, a text input or something else.
fn labelled(ui: &FieldsHarness, label: &str, input: bool) -> ItemRc {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let its_label = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.is_visible()
                && its_label.as_deref() == Some(label)
                && item.downcast::<TextInput>().is_some() == input
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("nothing called {label:?} shows"))
}

/// Puts the keyboard in the field called `label`.
fn focused(ui: &FieldsHarness, label: &str) -> ItemRc {
    let item = labelled(ui, label, true);
    WindowInner::from_pub(ui.window()).set_focus_item(&item, true, FocusReason::Programmatic);
    item
}

fn press(ui: &FieldsHarness, key: impl Into<SharedString>) {
    let text = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

fn type_keys(ui: &FieldsHarness, text: &str) {
    for character in text.chars() {
        press(ui, character.to_string());
    }
}

/// Where the caret is across the part of the field that shows, and how wide
/// that part is.
fn caret(ui: &FieldsHarness, field: &ItemRc) -> (f32, f32) {
    let input = field.downcast::<TextInput>().unwrap();
    let input = input.as_pin_ref();
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let rect = adapter.renderer().text_input_cursor_rect_for_byte_offset(
        input,
        field,
        input.cursor_position_byte_offset() as usize,
        TextCursorAffinity::NextCharacter,
    );
    let view = field
        .parent_item(ParentItemTraversalMode::StopAtPopups)
        .unwrap();
    (
        field.geometry().origin.x + rect.origin.x,
        view.geometry().width(),
    )
}

#[track_caller]
fn caret_shows(ui: &FieldsHarness, field: &ItemRc) {
    let (caret, view) = caret(ui, field);
    assert!(
        caret >= 0. && caret < view,
        "the caret is at {caret}px of {view}px"
    );
}

/// Where the end of the text is across the part of the field that shows.
fn text_end(field: &ItemRc) -> f32 {
    let geometry = field.geometry();
    geometry.origin.x + geometry.width()
}

#[test]
fn long_text_scrolls_under_the_caret() {
    let (ui, _) = shown_harness();
    for label in ["Password", "Name", "Subject"] {
        let field = focused(&ui, label);
        type_keys(&ui, LONG);
        let (at_end, view) = caret(&ui, &field);
        caret_shows(&ui, &field);
        assert!(at_end > view / 2., "{label}: the text ends at {at_end}px");
        assert!(field.geometry().origin.x < 0., "{label} doesn't scroll");

        press(&ui, Key::Home);
        caret_shows(&ui, &field);
        assert_eq!(field.geometry().origin.x, 0., "{label} starts out of view");
        for _ in 0..LONG.len() {
            press(&ui, Key::RightArrow);
            caret_shows(&ui, &field);
        }
        // Less text takes the room it leaves.
        for _ in 0..LONG.len() {
            press(&ui, Key::Backspace);
            caret_shows(&ui, &field);
        }
        assert_eq!(field.geometry().origin.x, 0.);
    }
    assert_eq!(ui.get_password(), "");
}

#[test]
fn a_long_password_is_shown_to_its_end() {
    let (ui, _) = shown_harness();
    let field = focused(&ui, "Password");
    type_keys(&ui, LONG);
    for (button, input_type) in [
        ("Show password", InputType::Text),
        ("Hide password", InputType::Password),
    ] {
        labelled(&ui, button, false).accessible_action(&AccessibilityAction::Default);
        focused(&ui, "Password");
        slint::platform::update_timers_and_animations();
        let input = field.downcast::<TextInput>().unwrap();
        assert_eq!(input.as_pin_ref().input_type(), input_type);
        caret_shows(&ui, &field);
        assert!((text_end(&field) - caret(&ui, &field).1).abs() < 1.);
    }
    assert_eq!(ui.get_password(), LONG);

    // The next password starts at its start.
    ui.set_password("".into());
    slint::platform::update_timers_and_animations();
    ui.set_password(LONG.into());
    slint::platform::update_timers_and_animations();
    assert_eq!(field.geometry().origin.x, 0.);
}

/// Shows a word that an input method is still at, as it does.
fn compose(ui: &FieldsHarness, word: &str) {
    let event = InternalKeyEvent {
        event_type: KeyEventType::UpdateComposition,
        preedit_text: word.into(),
        ..InternalKeyEvent::default()
    };
    ui.window().dispatch_event(WindowEvent::internal(event));
    slint::platform::update_timers_and_animations();
}

/// Phones compose each word, which the text has only once the word ends.
#[test]
fn a_word_being_composed_stays_in_view() {
    let (ui, _) = shown_harness();
    let field = focused(&ui, "Subject");
    type_keys(&ui, LONG);
    let before = field.geometry().origin.x;
    compose(&ui, "lighthouse");
    let (_, view) = caret(&ui, &field);
    assert!(field.geometry().origin.x < before);
    assert!((text_end(&field) - view).abs() < 1.);
    // In front of all the text, the word shows from its start.
    compose(&ui, "");
    press(&ui, Key::Home);
    compose(&ui, "lighthouse");
    assert_eq!(field.geometry().origin.x, 0.);
    // Nor does a text that nobody has touched move, whose caret is in front.
    let untouched = focused(&ui, "Filled");
    slint::platform::update_timers_and_animations();
    compose(&ui, "lighthouse");
    assert_eq!(untouched.geometry().origin.x, 0.);
}

/// With the button that shows it used from the keyboard, the focus stays on
/// the button.
#[test]
fn a_password_shown_from_the_keyboard_starts_at_its_start() {
    let (ui, _) = shown_harness();
    let field = focused(&ui, "Password");
    type_keys(&ui, LONG);
    press(&ui, Key::Tab);
    let input = field.downcast::<TextInput>().unwrap();
    for input_type in [InputType::Text, InputType::Password] {
        press(&ui, Key::Space);
        assert_eq!(input.as_pin_ref().input_type(), input_type);
        assert!(!input.as_pin_ref().has_focus());
        assert_eq!(field.geometry().origin.x, 0.);
    }
    press(&ui, Key::Space);
    focused(&ui, "Password");
    slint::platform::update_timers_and_animations();
    caret_shows(&ui, &field);
    assert!((text_end(&field) - caret(&ui, &field).1).abs() < 1.);
}

#[test]
fn a_field_without_the_keyboard_shows_the_start_of_its_text() {
    let (ui, _) = shown_harness();
    for (label, other) in [
        ("Password", "Name"),
        ("Name", "Subject"),
        ("Subject", "Name"),
    ] {
        let field = focused(&ui, label);
        type_keys(&ui, LONG);
        let typed_at = field.geometry().origin.x;
        assert!(typed_at < 0.);
        focused(&ui, other);
        slint::platform::update_timers_and_animations();
        assert_eq!(field.geometry().origin.x, 0., "{label} hides its start");
        // The caret is where it was once the keyboard is back.
        focused(&ui, label);
        slint::platform::update_timers_and_animations();
        caret_shows(&ui, &field);
        assert!((field.geometry().origin.x - typed_at).abs() < 1., "{label}");
    }
}

/// Another window comes to the front, or this one returns.
fn window_is_active(ui: &FieldsHarness, active: bool) {
    // The app tells the page before Slint hears of it.
    ui.global::<WindowChrome>().set_active(active);
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(active));
    slint::platform::update_timers_and_animations();
}

#[test]
fn a_field_keeps_its_place_while_the_person_is_in_another_window() {
    let (ui, _) = shown_harness();
    window_is_active(&ui, true);
    let field = focused(&ui, "Password");
    let input = field.downcast::<TextInput>().unwrap();
    type_keys(&ui, LONG);
    // The cursor is at the left edge, which isn't the start of the text.
    for _ in 0..40 {
        press(&ui, Key::LeftArrow);
    }
    let place = field.geometry().origin.x;
    assert!(place < 0.);
    window_is_active(&ui, false);
    assert!(!input.as_pin_ref().has_focus());
    assert_eq!(field.geometry().origin.x, place, "the text moved");

    // The click that comes back meets the letter that was seen there.
    let view = field
        .parent_item(ParentItemTraversalMode::StopAtPopups)
        .unwrap();
    let left = view.map_to_window(view.geometry().origin);
    let position = LogicalPosition::new(
        left.x + view.geometry().width() * 0.6,
        left.y + view.geometry().height() / 2.,
    );
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let in_text = LogicalPoint::new(
        view.geometry().width() * 0.6 - place,
        view.geometry().height() / 2.,
    );
    let (letter, _) =
        adapter
            .renderer()
            .text_input_byte_offset_for_position(input.as_pin_ref(), &field, in_text);
    window_is_active(&ui, true);
    assert_eq!(field.geometry().origin.x, place, "the text moved back");
    let button = PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    assert_eq!(
        input.as_pin_ref().cursor_position_byte_offset(),
        letter as i32
    );

    // Another field took the keyboard while the window was away.
    window_is_active(&ui, false);
    focused(&ui, "Name");
    window_is_active(&ui, true);
    assert_eq!(field.geometry().origin.x, 0.);
}

/// A menu command and a save finish the word without leaving the field.
#[test]
fn the_caret_stays_in_view_as_a_word_is_finished() {
    let (ui, _) = shown_harness();
    let field = focused(&ui, "Subject");
    type_keys(&ui, LONG);
    compose(&ui, "lighthouse");
    assert!(input_method::finish_word(ui.window()));
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_subject(), format!("{LONG}lighthouse"));
    caret_shows(&ui, &field);
    assert!((text_end(&field) - caret(&ui, &field).1).abs() < 1.);
}

#[test]
fn the_caret_stays_in_view_as_the_field_gets_narrower() {
    let (ui, _) = shown_harness();
    for label in ["Password", "Name", "Subject"] {
        ui.window().set_size(slint::PhysicalSize::new(400, 200));
        let field = focused(&ui, label);
        type_keys(&ui, LONG);
        ui.window().set_size(slint::PhysicalSize::new(250, 200));
        slint::platform::update_timers_and_animations();
        caret_shows(&ui, &field);
    }
}

#[test]
fn a_text_from_outside_shows_from_its_start() {
    let (ui, _) = shown_harness();
    let field = focused(&ui, "Name");
    type_keys(&ui, LONG);
    focused(&ui, "Password");
    slint::platform::update_timers_and_animations();
    ui.set_name(format!("another {LONG}").into());
    slint::platform::update_timers_and_animations();
    assert_eq!(field.geometry().origin.x, 0.);
    // With the keyboard in the field, its caret stays in view.
    focused(&ui, "Name");
    slint::platform::update_timers_and_animations();
    caret_shows(&ui, &field);
    ui.set_name(format!("one more {LONG}").into());
    slint::platform::update_timers_and_animations();
    caret_shows(&ui, &field);
}

/// Password managers and terminals copy a password with a line break at its
/// end, and one that wraps can have them in the middle. They aren't part of
/// it, as in a web page's password field.
#[test]
fn a_pasted_password_keeps_all_but_its_line_breaks() {
    let (ui, clipboard) = shown_harness();
    let (start, end) = LONG.split_at(46);
    focused(&ui, "Password");
    for text in [
        LONG.to_owned(),
        format!("{LONG}\n"),
        format!("{LONG}\r\n"),
        format!("{start}\n{end}"),
        format!("{start}\r\n{end}\r\n"),
    ] {
        *clipboard.borrow_mut() = text.clone();
        ui.set_password("".into());
        slint::platform::update_timers_and_animations();
        paste(&ui);
        assert_eq!(ui.get_password(), LONG, "from {text:?}");
        // The same while the password shows.
        ui.set_password("".into());
        slint::platform::update_timers_and_animations();
        labelled(&ui, "Show password", false).accessible_action(&AccessibilityAction::Default);
        focused(&ui, "Password");
        slint::platform::update_timers_and_animations();
        paste(&ui);
        assert_eq!(ui.get_password(), LONG, "shown, from {text:?}");
    }
    // Spaces, tabs and letters of any script are part of a password.
    let odd = " a\tb\u{a0}ä€😀e\u{301} ";
    *clipboard.borrow_mut() = odd.into();
    ui.set_password("".into());
    paste(&ui);
    assert_eq!(ui.get_password(), odd);

    // Lines pasted in another field stay apart.
    *clipboard.borrow_mut() = "Ada\nLovelace\n".into();
    focused(&ui, "Name");
    paste(&ui);
    assert_eq!(ui.get_name(), "Ada Lovelace");
}

fn paste(ui: &FieldsHarness) {
    press_with(ui, &[Key::Control], "v");
}

fn press_with(ui: &FieldsHarness, modifiers: &[Key], key: impl Into<SharedString>) {
    let window = ui.window();
    for modifier in modifiers {
        window.dispatch_event(WindowEvent::KeyPressed {
            text: (*modifier).into(),
        });
    }
    press(ui, key);
    for modifier in modifiers {
        window.dispatch_event(WindowEvent::KeyReleased {
            text: (*modifier).into(),
        });
    }
}

fn undo(ui: &FieldsHarness) {
    press_with(ui, &[Key::Control], "z");
}

fn redo(ui: &FieldsHarness) {
    if cfg!(windows) {
        press_with(ui, &[Key::Control], "y");
    } else {
        press_with(ui, &[Key::Control, Key::Shift], "z");
    }
}

/// Selects the letters from `start` to `end`, with the cursor at `end`.
fn select(ui: &FieldsHarness, start: usize, end: usize) {
    press(ui, Key::Home);
    for _ in 0..start {
        press(ui, Key::RightArrow);
    }
    for _ in start..end {
        press_with(ui, &[Key::Shift], Key::RightArrow);
    }
}

/// The password has this text, its cursor is at `cursor` and the selection's
/// other end at `anchor`.
#[track_caller]
fn password_is(ui: &FieldsHarness, field: &ItemRc, text: &str, anchor: usize, cursor: usize) {
    let input = field.downcast::<TextInput>().unwrap();
    let input = input.as_pin_ref();
    assert_eq!(ui.get_password(), text);
    assert_eq!(
        (
            input.anchor_position_byte_offset(),
            input.cursor_position_byte_offset()
        ),
        (anchor as i32, cursor as i32),
        "in {text:?}"
    );
}

/// An undone step leaves the cursor where the text changed, which a field
/// that counts its dots up to there depends on (#2213).
#[test]
fn a_replaced_password_comes_back() {
    let (ui, clipboard) = shown_harness();
    let field = focused(&ui, "Password");
    for (password, start, end) in [
        ("secret", 0, 6),
        ("secret", 2, 4),
        ("secret", 3, 6),
        ("ä€😀", 0, 3),
        ("aä€😀z", 1, 4),
        ("ä€😀ä", 2, 3),
    ] {
        for new in ["x", "€", "a longer one, ä"] {
            for pasted in [false, true] {
                let at = |letter| {
                    let mut letters = password.char_indices().map(|(at, _)| at);
                    letters.nth(letter).unwrap_or(password.len())
                };
                let (from, to) = (at(start), at(end));
                let without = format!("{}{}", &password[..from], &password[to..]);
                let replaced = format!("{}{new}{}", &password[..from], &password[to..]);
                let behind = from + new.len();

                ui.set_password("".into());
                slint::platform::update_timers_and_animations();
                type_keys(&ui, password);
                select(&ui, start, end);
                password_is(&ui, &field, password, from, to);
                if pasted {
                    *clipboard.borrow_mut() = new.into();
                    paste(&ui);
                } else {
                    type_keys(&ui, new);
                }
                password_is(&ui, &field, &replaced, behind, behind);
                for _ in 0..2 {
                    undo(&ui);
                    password_is(&ui, &field, &without, from, from);
                    undo(&ui);
                    password_is(&ui, &field, password, from, to);
                    undo(&ui);
                    password_is(&ui, &field, "", 0, 0);
                    redo(&ui);
                    password_is(&ui, &field, password, password.len(), password.len());
                    redo(&ui);
                    password_is(&ui, &field, &without, from, from);
                    redo(&ui);
                    password_is(&ui, &field, &replaced, behind, behind);
                }
            }
        }
    }
}

#[test]
fn a_password_shown_or_hidden_in_between_comes_back() {
    let (ui, clipboard) = shown_harness();
    let field = focused(&ui, "Password");
    let switch = |button| {
        labelled(&ui, button, false).accessible_action(&AccessibilityAction::Default);
        focused(&ui, "Password");
        slint::platform::update_timers_and_animations();
    };
    type_keys(&ui, "sä€ret");
    press_with(&ui, &[Key::Control], "a");
    type_keys(&ui, "x");
    switch("Show password");
    undo(&ui);
    password_is(&ui, &field, "", 0, 0);
    // An empty field hides the next password.
    undo(&ui);
    password_is(&ui, &field, "sä€ret", 0, 9);
    switch("Show password");

    // Only a password that shows can be cut.
    select(&ui, 1, 3);
    press_with(&ui, &[Key::Control], "x");
    password_is(&ui, &field, "sret", 1, 1);
    assert_eq!(*clipboard.borrow(), "ä€");
    switch("Hide password");
    undo(&ui);
    password_is(&ui, &field, "sä€ret", 1, 6);
    redo(&ui);
    password_is(&ui, &field, "sret", 1, 1);
}

/// What was undone can't be redone in a text that was edited since. Its place
/// may be gone.
#[test]
fn a_new_edit_ends_what_can_be_redone() {
    let (ui, _) = shown_harness();
    for (label, text) in [
        ("Name", FieldsHarness::get_name as fn(&_) -> _),
        ("Password", FieldsHarness::get_password),
    ] {
        focused(&ui, label);
        type_keys(&ui, "ab");
        press(&ui, Key::LeftArrow);
        type_keys(&ui, "X");
        undo(&ui);
        assert_eq!(text(&ui), "ab");
        press_with(&ui, &[Key::Control], "a");
        press(&ui, Key::Backspace);
        redo(&ui);
        assert_eq!(text(&ui), "");
        undo(&ui);
        assert_eq!(text(&ui), "ab");
        redo(&ui);
        assert_eq!(text(&ui), "");
        type_keys(&ui, "c");
        redo(&ui);
        assert_eq!(text(&ui), "c");
    }
}

/// The app empties a field and takes the keyboard out of it in one go, which
/// puts the unfinished word into the empty text.
#[test]
fn undo_forgets_a_text_the_app_replaced_as_the_field_was_left() {
    let (ui, _) = shown_harness();
    focused(&ui, "Name");
    type_keys(&ui, "ab");
    press(&ui, Key::LeftArrow);
    type_keys(&ui, "X");
    compose(&ui, "ㅎ");
    ui.set_name("".into());
    focused(&ui, "Subject");
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_name(), "ㅎ");

    focused(&ui, "Name");
    for _ in 0..4 {
        undo(&ui);
        assert_eq!(ui.get_name(), "");
    }
    redo(&ui);
    assert_eq!(ui.get_name(), "ㅎ");
}

slint::slint! {
    #[edition = "1.19"]
    export component Emptying inherits Window {
        out property <string> content: field.text;
        forward-focus: field;

        field := TextInput {
            key-pressed(event) => {
                if event.text == "q" { self.text = ""; }
                reject
            }
        }
    }
}

/// A field empties itself as it is told of a key, and still takes the key.
#[test]
fn undo_forgets_a_text_replaced_as_a_key_comes() {
    slint::platform::set_platform(Box::new(Headless::default())).unwrap();
    let ui = Emptying::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(300, 200));
    ui.show().unwrap();
    let key = |text: SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    };
    key("a".into());
    key("b".into());
    key(Key::LeftArrow.into());
    key("X".into());
    key("q".into());
    assert_eq!(ui.get_content(), "q");
    for _ in 0..3 {
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        key("z".into());
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
        assert_eq!(ui.get_content(), "");
    }
}

/// The mouse button is held in front of "abcd" as a letter is composed there,
/// and the mouse goes on to behind the b.
#[track_caller]
fn drag_past_a_composed_letter(label: &str) {
    let (ui, _) = shown_harness();
    let field = focused(&ui, label);
    type_keys(&ui, "abcd");
    let place = |letters: &str| {
        let input = field.downcast::<TextInput>().unwrap();
        let adapter = WindowInner::from_pub(ui.window()).window_adapter();
        let rect = adapter.renderer().text_input_cursor_rect_for_byte_offset(
            input.as_pin_ref(),
            &field,
            letters.len(),
            TextCursorAffinity::NextCharacter,
        );
        let origin = field.map_to_window(field.geometry().origin);
        LogicalPosition::new(origin.x + rect.origin.x, origin.y + rect.center().y)
    };
    let button = PointerEventButton::Left;
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: place(""),
        button,
    });
    compose(&ui, "ㅎ");
    let position = place("ㅎab");
    for _ in 0..2 {
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        slint::platform::update_timers_and_animations();
        let input = field.downcast::<TextInput>().unwrap();
        let input = input.as_pin_ref();
        assert_eq!(input.preedit_text(), "ㅎ");
        assert_eq!(input.anchor_position_byte_offset(), 0);
        // From then on the letter shows behind the cursor.
        assert_eq!(input.cursor_position_byte_offset(), 2);
    }
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

#[test]
fn a_drag_past_a_composed_letter_in_a_password() {
    drag_past_a_composed_letter("Password");
}

#[test]
fn a_drag_past_a_composed_letter_in_a_text_that_shows() {
    drag_past_a_composed_letter("Name");
}

#[test]
fn a_place_within_a_letter_of_a_password_is_behind_it() {
    let (ui, _) = shown_harness();
    let field = focused(&ui, "Password");
    type_keys(&ui, "aä€");
    let input = field.downcast::<TextInput>().unwrap();
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let at = |place| {
        let rect = adapter.renderer().text_input_cursor_rect_for_byte_offset(
            input.as_pin_ref(),
            &field,
            place,
            TextCursorAffinity::NextCharacter,
        );
        rect.origin.x
    };
    assert!(at(1) < at(3) && at(3) < at(6));
    assert_eq!(at(2), at(3));
    assert_eq!((at(4), at(5)), (at(6), at(6)));
    assert_eq!(at(20), at(6));

    // Nor does a selection that an input method gives within its own word.
    for selected in [1..2, 1..20] {
        let event = InternalKeyEvent {
            event_type: KeyEventType::UpdateComposition,
            preedit_text: "ㅎ".into(),
            preedit_selection: Some(selected),
            ..InternalKeyEvent::default()
        };
        ui.window().dispatch_event(WindowEvent::internal(event));
        slint::platform::update_timers_and_animations();
        let shown = input.as_pin_ref().visual_representation();
        let end = shown.text.len();
        assert_eq!(shown.text.chars().count(), 4);
        assert_eq!(shown.selection_range, end..end);
        assert_eq!(shown.cursor_position, Some(end));
    }
}
