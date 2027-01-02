//! Ctrl+Return sends from the fields too, in the main window and in a window of the
//! message's own (#2098). tests/composer_send_key.rs has every field and button.

use super::kept_drafts_tests::setup_with_core;
use super::tests::{Setup, click_button, find_item, on_screen, press_key, settle};
use super::*;
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::FocusReason;
use i_slint_core::items::TextInput;
use i_slint_core::window::WindowInner;
use slint::platform::{Key, WindowEvent};

/// A message to Ben, in the main window or in a window of its own.
struct Writing {
    setup: Setup,
    core: CoreMailSource,
    session: Rc<ComposeSession>,
}

impl Writing {
    fn new(own_window: bool) -> Self {
        let (setup, core) = setup_with_core();
        on_screen(&setup.app);
        setup.app.set_compose_in_window(own_window);
        setup.app.invoke_open_compose("ben@example.test".into());
        let session = setup.composers.sessions.borrow()[0].clone();
        assert_eq!(setup.composers.in_app().is_none(), own_window);
        let host = session.host().unwrap();
        let preferences = host.preferences();
        preferences.set_composer_preferences_ready(true);
        preferences.set_composer_sender_email("me@example.test".into());
        host.ui().set_account_id(1);
        host.ui().set_subject("Plan".into());
        if own_window {
            host.window().set_size(slint::PhysicalSize::new(900, 700));
        }
        settle(host.window());
        drop(host);
        Self {
            setup,
            core,
            session,
        }
    }

    fn type_in(&self, field: &str, typed: &str) {
        let host = self.session.host().unwrap();
        let window = host.window();
        let input = find_item(window, |item| {
            item.is_visible()
                && item.downcast::<TextInput>().is_some()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(field)
        })
        .expect("the field");
        WindowInner::from_pub(window).set_focus_item(&input, true, FocusReason::PointerClick);
        for letter in typed.chars() {
            press_key(window, letter);
        }
        settle(window);
    }

    /// Presses Send's key, which comes `repeats` times more while it is held.
    fn send(&self, repeats: usize) {
        let host = self.session.host().unwrap();
        let window = host.window();
        let held: slint::SharedString = Key::Control.into();
        let text: slint::SharedString = Key::Return.into();
        window.dispatch_event(WindowEvent::KeyPressed { text: held.clone() });
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        for _ in 0..repeats {
            settle(window);
            window.dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
        window.dispatch_event(WindowEvent::KeyReleased { text });
        window.dispatch_event(WindowEvent::KeyReleased { text: held });
        slint::platform::update_timers_and_animations();
    }

    /// Who the messages that wait to be sent go to.
    fn waiting(&self) -> Vec<String> {
        let sends = self.core.file_core();
        let waiting = self.setup._runtime.block_on(sends.db.read(|conn| {
            let mut rows = conn.prepare(
                "SELECT m.to_json FROM pending_actions a JOIN messages m ON m.id = a.message_id
                 WHERE a.kind = 'send'",
            )?;
            let rows = rows.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        }));
        waiting.unwrap()
    }

    /// What the message says above its buttons.
    fn notice(&self) -> String {
        let host = self.session.host().unwrap();
        host.ui().get_message().key.into()
    }
}

fn sends_from(own_window: bool, field: &str, typed: &str) {
    let writing = Writing::new(own_window);
    writing.type_in(field, typed);
    writing.send(0);
    let waiting = writing.waiting();
    let place = format!("{field}, own window {own_window}");
    assert_eq!(waiting.len(), 1, "{place}");
    for address in ["ben@example.test", typed] {
        assert!(waiting[0].contains(address), "{place}: {}", waiting[0]);
    }
}

#[test]
fn the_key_sends_from_the_subject() {
    sends_from(false, "Subject", "");
}

#[test]
fn the_key_sends_from_the_subject_in_a_window_of_its_own() {
    sends_from(true, "Subject", "");
}

/// A click on a button above the message takes the cursor from the field, which
/// makes the address typed there a recipient.
#[test]
fn a_click_above_the_message_finishes_a_typed_address() {
    let writing = Writing::new(false);
    crate::form_focus::connect(&writing.setup.app);
    let typed = "dora@example.test";
    writing.type_in("To", typed);
    let host = writing.session.host().unwrap();
    let chip = || {
        find_item(host.window(), |item| {
            item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(typed)
        })
        .is_some()
    };
    assert!(!chip(), "still typed");
    click_button(host.window(), "Maximize");
    settle(host.window());
    assert!(host.ui().get_maximized());
    assert!(chip(), "a recipient");
}

#[test]
fn an_address_being_typed_is_sent_to() {
    sends_from(false, "To", "dora@example.test");
}

#[test]
fn an_address_being_typed_is_sent_to_in_a_window_of_its_own() {
    sends_from(true, "To", "dora@example.test");
}

#[test]
fn what_is_no_address_stays_with_its_error() {
    let writing = Writing::new(false);
    writing.type_in("To", "dor");
    writing.send(0);
    assert_eq!(writing.waiting(), [""; 0]);
    assert_eq!(writing.notice(), "Compose failed: {}");
    let host = writing.session.host().unwrap();
    assert!(host.view().ui.get_open());
    assert_eq!(host.ui().get_to(), "ben@example.test, dor");
}

/// The next press sends a template's message with its gaps, and a key held down is none.
#[test]
fn a_held_key_stops_at_a_gap_of_a_template() {
    let writing = Writing::new(false);
    writing
        .setup
        .composers
        .templates
        .borrow_mut()
        .push(Snippet {
            id: 7,
            name: "Offer".into(),
            shortcut: None,
            subject: None,
            body_text: "About {{company}}.".into(),
            usage_count: 0,
        });
    assert!(writing.session.use_template(7));
    writing.type_in("Subject", "");
    writing.send(3);
    assert_eq!(writing.notice(), "Fill in {} or send again.");
    assert_eq!(writing.waiting(), [""; 0]);
    writing.send(0);
    assert_eq!(writing.waiting().len(), 1);
}
