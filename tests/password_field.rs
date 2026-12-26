//! Password fields can be shown while typing on desktop and hide again once
//! cleared. Phones get no show button: there a shown password would be plain
//! text to the keyboard, which learns what is typed.

use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{InputType, TextInput};
use i_slint_core::window::InputMethodRequest::{Disable, Enable, Update};
use i_slint_core::window::{InputMethodProperties, WindowInner};
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{ops::ControlFlow, rc::Rc};

#[path = "../crates/i-slint-backend-winit/macos_ime.rs"]
mod macos_ime;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { LineEdit } from "../ui/components/controls.slint";
    export { WindowChrome } from "../ui/window-chrome.slint";

    export component PasswordFieldHarness inherits Window {
        preferred-width: 400px;
        preferred-height: 60px;
        in-out property <string> password;
        in property <bool> secret: true;

        LineEdit {
            text <=> root.password;
            input-type: root.secret ? InputType.password : InputType.text;
            placeholder-text: "Password";
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// The shown element labelled `label`, if there is one.
fn labelled(ui: &PasswordFieldHarness, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

#[test]
fn showing_a_password_keeps_dictation_off() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = PasswordFieldHarness::new().unwrap();
    ui.global::<WindowChrome>().set_platform("macos".into());
    ui.set_password("Secret123".into());
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(400, 60));
    let editor = ItemRc::new_root(WindowInner::from_pub(ui.window()).component())
        .visit_descendants(|item| match item.downcast::<TextInput>() {
            Some(input) => ControlFlow::Break(input),
            None => ControlFlow::Continue(()),
        })
        .unwrap();
    let editor = editor.as_pin_ref();
    let ime = macos_ime::InputMethod::default();
    let check = |input_type, allowed| {
        slint::platform::update_timers_and_animations();
        assert_eq!(editor.input_type(), input_type);
        let mut props = InputMethodProperties::default();
        props.input_type = editor.input_type();
        props.input_method_hints = editor.input_method_hints();
        props.single_line = editor.single_line();
        props.text = editor.text();
        let focus = ime.filter(Enable(props.clone()));
        let edit = ime.filter(Update(props));
        if allowed {
            assert!(matches!(focus, Enable(_)));
            assert!(matches!(edit, Update(_)));
        } else {
            assert!(matches!(focus, Disable));
            assert!(matches!(edit, Disable));
        }
        assert_eq!(ime.allowed(), allowed);
    };

    check(InputType::Password, false);
    labelled(&ui, "Show password")
        .unwrap()
        .accessible_action(&AccessibilityAction::Default);
    check(InputType::Text, false);
    labelled(&ui, "Hide password")
        .unwrap()
        .accessible_action(&AccessibilityAction::Default);
    check(InputType::Password, false);
    ui.set_secret(false);
    check(InputType::Text, true);
}

#[test]
fn password_updates_block_queued_input_until_the_next_editable_field() {
    let ime = macos_ime::InputMethod::default();
    let mut props = InputMethodProperties::default();
    props.input_type = InputType::Search;
    assert!(matches!(ime.filter(Enable(props.clone())), Enable(_)));
    assert!(ime.allowed());

    props.input_type = InputType::Password;
    assert!(matches!(ime.filter(Update(props.clone())), Disable));
    assert!(!ime.allowed());

    props.input_type = InputType::Search;
    assert!(matches!(ime.filter(Update(props.clone())), Disable));
    assert!(matches!(ime.filter(Enable(props)), Enable(_)));
    assert!(ime.allowed());
    assert!(matches!(ime.filter(Disable), Disable));
    assert!(!ime.allowed());
}

#[test]
fn passwords_can_be_shown_on_desktop_only() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = PasswordFieldHarness::new().unwrap();
    ui.set_password("Secret123".into());
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(400, 60));

    // Phones own the window frame, so the platform is empty there.
    ui.global::<WindowChrome>().set_platform("".into());
    slint::platform::update_timers_and_animations();
    assert!(labelled(&ui, "Show password").is_none());

    ui.global::<WindowChrome>().set_platform("linux".into());
    slint::platform::update_timers_and_animations();
    labelled(&ui, "Show password")
        .expect("desktop password fields have a show button")
        .accessible_action(&AccessibilityAction::Default);
    slint::platform::update_timers_and_animations();
    assert!(labelled(&ui, "Hide password").is_some());

    // A cleared field, as when the form resets, hides the next password.
    ui.set_password("".into());
    slint::platform::update_timers_and_animations();
    assert!(labelled(&ui, "Show password").is_some());
}
