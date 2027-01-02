//! A key that is held comes again and again. It presses a control once, and neither presses nor
//! types in what gets the focus while it is down. The arrows, and a list's letters, do go on.

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PlatformError, SharedString};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { DateTimeFields, Keys } from "one_press.slint";
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn keys() -> Keys {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let ui = Keys::new().unwrap();
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(600, 700));
    ui.invoke_set_space();
    ui
}

/// Presses a key, which comes some times more while it is held.
fn repeat(ui: &Keys, key: impl Into<SharedString>, times: usize) {
    let text = key.into();
    let send = |event| {
        ui.window().dispatch_event(event);
        slint::platform::update_timers_and_animations();
    };
    send(WindowEvent::KeyPressed { text: text.clone() });
    for _ in 0..times {
        send(WindowEvent::KeyPressRepeated { text: text.clone() });
    }
    send(WindowEvent::KeyReleased { text });
}

fn press(ui: &Keys, key: Key) {
    repeat(ui, key, 0);
}

/// Holds a key until it has come four times.
fn hold(ui: &Keys, key: impl Into<SharedString>) {
    repeat(ui, key, 3);
}

#[test]
fn a_held_key_presses_a_control_once() {
    let ui = keys();
    for (name, once) in [
        ("button", "b"),
        ("switch", "s"),
        ("check", "c"),
        ("link", "l"),
    ] {
        for key in [Key::Return, Key::Space] {
            ui.set_pressed("".into());
            if name == "switch" {
                ui.invoke_focus_on("button".into());
                press(&ui, Key::Tab);
            } else {
                ui.invoke_focus_on(name.into());
            }
            hold(&ui, key);
            // Some take only one of the two keys.
            let pressed = ui.get_pressed();
            assert!(pressed == once || pressed.is_empty(), "{name}: {pressed}");
            if key == Key::Space {
                assert_eq!(pressed, once, "Space presses {name}");
            }
        }
    }

    // A text pages on for as long as Space is held.
    ui.set_pressed("".into());
    ui.invoke_focus_on("text".into());
    hold(&ui, Key::Space);
    assert_eq!(ui.get_pressed(), "pppp");
}

#[test]
fn a_held_key_does_nothing_where_the_focus_goes() {
    let ui = keys();
    ui.invoke_focus_on("to-field".into());
    hold(&ui, "n");
    assert_eq!(ui.get_text(), "", "the shortcut's letter isn't typed");
    hold(&ui, "n");
    assert_eq!(ui.get_text(), "nnnn", "a letter pressed in the field is");
    hold(&ui, Key::Backspace);
    assert_eq!(ui.get_text(), "");

    for key in [Key::Return, Key::Space] {
        ui.invoke_focus_on("to-button".into());
        hold(&ui, key);
        assert_eq!(ui.get_pressed(), "", "the next button isn't pressed");
    }

    ui.invoke_focus_on("list".into());
    hold(&ui, "j");
    assert_eq!(ui.get_pressed(), "1212", "a list's letter goes on");
}

#[test]
fn a_held_key_opens_a_menu_and_chooses_nothing() {
    let ui = keys();
    ui.invoke_focus_on("to-menu".into());
    hold(&ui, Key::Return);
    assert!(ui.get_menu_open());
    assert_eq!(ui.get_chosen(), "");

    // Nor on the page an entry opens.
    hold(&ui, Key::Return);
    assert!(ui.get_menu_open());
    assert_eq!(ui.get_chosen(), "");
    hold(&ui, Key::Return);
    assert_eq!(ui.get_chosen(), "inbox");
}

#[test]
fn a_held_key_chooses_a_month_and_no_day() {
    let ui = keys();
    let dates = ui.global::<DateTimeFields>();
    dates.on_date_in_range(|_, _, _| true);
    ui.invoke_focus_on("dates".into());
    hold(&ui, Key::Return);
    assert!(!ui.get_months());
    assert_eq!(ui.get_chosen(), "");
    hold(&ui, Key::Return);
    assert_eq!(ui.get_chosen(), "a day");
}
