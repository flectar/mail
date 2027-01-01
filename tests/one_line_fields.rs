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
    export { UiDirection } from "../ui/design-system.slint";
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
            // The caret has the color of the text.
            ComposerSubject { subject <=> root.subject; title-color: black; }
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
    let offset = input.cursor_position_byte_offset() as usize;
    caret_at(ui, field, offset, input.cursor_position_affinity())
}

/// The same for a caret at `offset` in the text, on that side of it.
fn caret_at(
    ui: &FieldsHarness,
    field: &ItemRc,
    offset: usize,
    side: TextCursorAffinity,
) -> (f32, f32) {
    let input = field.downcast::<TextInput>().unwrap();
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let rect = adapter.renderer().text_input_cursor_rect_for_byte_offset(
        input.as_pin_ref(),
        field,
        offset,
        side,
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
    compose_with(ui, word, InternalKeyEvent::default());
}

fn compose_with(ui: &FieldsHarness, word: &str, event: InternalKeyEvent) {
    let event = InternalKeyEvent {
        event_type: KeyEventType::UpdateComposition,
        preedit_text: word.into(),
        ..event
    };
    ui.window().dispatch_event(WindowEvent::internal(event));
    slint::platform::update_timers_and_animations();
}

/// Where the caret behind a word that an input method is at is drawn across
/// the part of the field that shows, if it is. Slint tells nobody. `at` is the
/// word's place in the text, which only Android passes on.
fn composing_caret(ui: &FieldsHarness, field: &ItemRc, word: &str, at: Option<i32>) -> Option<f32> {
    let end = word.len() as i32;
    let [with_caret, without] = [Some(end..end), None].map(|preedit_selection| {
        let event = InternalKeyEvent {
            preedit_selection,
            cursor_position: at,
            anchor_position: at,
            ..InternalKeyEvent::default()
        };
        compose_with(ui, word, event);
        ui.window().take_snapshot().unwrap()
    });
    let pixels = with_caret.as_slice().iter().zip(without.as_slice());
    let first = pixels.into_iter().position(|(one, other)| one != other)?;
    let view = field
        .parent_item(ParentItemTraversalMode::StopAtPopups)
        .unwrap();
    let left = view.map_to_window(view.geometry().origin).x;
    Some(first as f32 % with_caret.width() as f32 - left)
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
    // The first words can be longer than the field.
    let empty = focused(&ui, "Name");
    compose(&ui, LONG);
    assert!((text_end(&empty) - caret(&ui, &empty).1).abs() < 1.);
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

/// Turns the interface around, as the app does (src/direction.rs).
fn turn(ui: &FieldsHarness, right_to_left: bool) {
    let direction = ui.global::<UiDirection>();
    i_slint_core::translations::set_text_direction(|text| text.strip_prefix("Re: ").map(is_hebrew));
    direction.on_starts_far(move |text| {
        let words = text.strip_prefix("Re: ").unwrap_or(&text);
        !text.is_empty() && is_hebrew(words) != right_to_left
    });
    direction.on_with_word(|text, at, word| {
        let (before, after) = text.split_at(at as usize);
        slint::format!("{before}{word}{after}")
    });
    direction.set_right_to_left(right_to_left);
    i_slint_core::mirroring::set_right_to_left(right_to_left);
}

fn is_hebrew(text: &str) -> bool {
    text.starts_with(|letter: char| matches!(letter, 'א'..='ת'))
}

/// Whether the letter at `offset` shows. The caret in front of it can be drawn
/// just inside the edge that the text starts at.
#[track_caller]
fn assert_shows(ui: &FieldsHarness, field: &ItemRc, offset: usize, shows: bool) {
    let (caret, view) = caret_at(ui, field, offset, TextCursorAffinity::NextCharacter);
    assert_eq!(
        (-1. ..=view + 1.).contains(&caret),
        shows,
        "from right to left {}, letter {offset} of {:?} is at {caret}px of {view}px",
        i_slint_core::mirroring::is_right_to_left(),
        ui.get_subject()
    );
}

/// A text starts at its own side, whichever way the interface goes. A reply
/// to a Hebrew message starts at the right too.
#[test]
fn a_field_shows_the_start_of_a_text_in_either_direction() {
    let (ui, _) = shown_harness();
    let hebrew = "סיכום הפגישה ".repeat(6);
    let reply = format!("Re: {hebrew}");
    for (right_to_left, text) in [
        (false, LONG),
        (false, hebrew.trim_end()),
        (false, reply.trim_end()),
        (true, LONG),
        (true, hebrew.trim_end()),
        (true, reply.trim_end()),
    ] {
        turn(&ui, right_to_left);
        ui.set_subject("".into());
        let field = focused(&ui, "Subject");
        let end = text.len();
        press(&ui, "a");
        press(&ui, Key::Backspace);
        compose(&ui, text);
        assert_shows(&ui, &field, end, true);
        compose(&ui, "");
        for character in text.chars() {
            press(&ui, character.to_string());
            assert_shows(&ui, &field, ui.get_subject().len(), true);
        }
        assert_shows(&ui, &field, 0, false);
        compose(&ui, "אבג");
        assert_shows(&ui, &field, end, true);
        compose(&ui, "");
        let typed_at = field.geometry().origin.x;

        focused(&ui, "Name");
        slint::platform::update_timers_and_animations();
        assert_shows(&ui, &field, 0, true);
        assert_shows(&ui, &field, end, false);
        // The caret is where it was once the keyboard is back.
        focused(&ui, "Subject");
        slint::platform::update_timers_and_animations();
        assert_shows(&ui, &field, end, true);
        assert!((field.geometry().origin.x - typed_at).abs() < 3.);

        // A word in front of the text can turn the line around.
        press(&ui, Key::Home);
        for word in ["אבג", "abc"] {
            compose(&ui, word);
            assert_shows(&ui, &field, 0, true);
        }
        compose(&ui, "");

        // Nobody has touched this one, whose caret is in front of its text.
        ui.set_subject("".into());
        focused(&ui, "Name");
        ui.set_subject(text.into());
        slint::platform::update_timers_and_animations();
        assert_shows(&ui, &field, 0, true);
    }
    turn(&ui, false);
}

/// The first word after "Re:" can turn the line around while a phone's keyboard
/// is still at it, and a word can run against its line. The caret at its end
/// shows all the same.
#[test]
fn the_caret_of_a_word_being_composed_shows_in_any_line() {
    let (ui, _) = shown_harness();
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let hebrew = &"סיכום הפגישה ".repeat(6);
    let latin = &"summary of the day ".repeat(6);
    for (before, after, word, only_on_android) in [
        ("Re: ", "", hebrew.trim_end(), false),
        ("Re: ", latin, hebrew.trim_end(), false),
        ("ab ", "", hebrew.trim_end(), false),
        ("אב ", "", latin.trim_end(), false),
        // It lands at the far side of the text behind it.
        ("ab ", hebrew, "אבג", true),
        ("אב ", latin, "abc", true),
    ] {
        let at = before.len() as i32;
        for (right_to_left, tells) in [(false, true), (true, true), (false, false), (true, false)] {
            if only_on_android && !tells {
                continue;
            }
            turn(&ui, right_to_left);
            ui.set_subject("".into());
            let field = focused(&ui, "Subject");
            type_keys(&ui, &format!("{before}{after}"));
            let input = field.downcast::<TextInput>().unwrap();
            let input = input.as_pin_ref();
            input.set_selection_offsets(&adapter, &field, at, at);
            let drawn = composing_caret(&ui, &field, word, tells.then_some(at));
            let end = before.len() + word.len();
            let (caret, view) = caret_at(&ui, &field, end, TextCursorAffinity::PreviousCharacter);
            assert!(field.geometry().width() > view);
            assert!(
                drawn.is_some_and(|drawn| (drawn - caret).abs() < 2.),
                "from right to left {right_to_left}, {word:?} in front of {after:?}, \
                 the caret is drawn at {drawn:?} and the word ends at {caret}"
            );
            compose(&ui, "");
        }
    }
    turn(&ui, false);
}

/// The next letter of the text can be at the far side of a word that runs the
/// other way. The caret stays with what is typed.
#[test]
fn the_caret_stays_beside_what_is_typed() {
    let (ui, _) = shown_harness();
    for (text, letter) in [("ab אבג", "c"), ("ab cde", "א")] {
        ui.set_subject("".into());
        let field = focused(&ui, "Subject");
        type_keys(&ui, text);
        press(&ui, Key::Home);
        for _ in 0.."ab ".len() {
            press(&ui, Key::RightArrow);
        }
        let side = |offset, side| caret_at(&ui, &field, offset, side);
        let behind = "ab ".len() + letter.len();
        press(&ui, letter);
        let typed = caret(&ui, &field);
        assert_eq!(typed, side(behind, TextCursorAffinity::PreviousCharacter));
        assert!(typed.0 < side(behind, TextCursorAffinity::NextCharacter).0);
        press(&ui, Key::Backspace);
        let deleted = side("ab ".len(), TextCursorAffinity::PreviousCharacter);
        assert_eq!(caret(&ui, &field), deleted);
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
    let control = SharedString::from(Key::Control);
    let window = ui.window();
    window.dispatch_event(WindowEvent::KeyPressed {
        text: control.clone(),
    });
    press(ui, "v");
    window.dispatch_event(WindowEvent::KeyReleased { text: control });
}
