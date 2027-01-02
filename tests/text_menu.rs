//! The menu that a right click, the Menu key and Shift+F10 open in a text field,
//! with what the field can do now. The field keeps the focus for all that
//! happens when it loses it, though the menu has the keys meanwhile.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{AccessibleRole, TextInput};
use i_slint_core::window::{PopupWindowLocation, WindowInner};
use slint::platform::{
    Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, SharedString};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

#[path = "../src/popup_place.rs"]
mod popup_place;
#[path = "../src/recipient_chips.rs"]
#[allow(dead_code)]
mod recipient_chips;
#[path = "../src/recipient_field.rs"]
#[allow(dead_code)]
mod recipient_field;

macro_rules! looks {
    ($($look:ident: $folder:tt $(, $global:ident from $file:tt)?);*) => {$(
        mod $look {
            use super::*;

            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                export { Fields, PopupMenuSpace, RecipientChip, RecipientChips } from "text_menu.slint";
                $(export { $global } from $file;)?
            }

            /// The fields in a window that tells its menus of its size and its popups, as the
            /// app's windows do.
            pub fn fields() -> Fields {
                let ui = Fields::new().unwrap();
                let space = ui.global::<PopupMenuSpace>();
                space.set_window_width(520.0);
                space.set_window_height(700.0);
                space.on_popup_place(popup_place::on_top(&ui));
                ui.show().unwrap();
                ui.window().set_size(PhysicalSize::new(520, 700));
                slint::platform::update_timers_and_animations();
                ui
            }

            #[test]
            fn a_right_click_opens_the_menu_at_the_pointer() {
                let clipboard = platform();
                let ui = fields();
                *clipboard.borrow_mut() = "Countess".into();
                right_click(&ui, 250.0);
                assert_menu_at(&ui, "Cut", 200.0, 250.0);
                assert_eq!(
                    offers(&ui)[..3],
                    menu(&[("Cut", false), ("Copy", false), ("Paste", true)])
                );
                choose(&ui, "Paste");
                assert_eq!(ui.get_note(), "Countess");

                // A popup is a place of its own.
                ui.invoke_open_list();
                for (first, y) in [("Cut", 150.0), ("Copy", 188.0)] {
                    click(&ui, PointerEventButton::Right, 300.0, y);
                    assert_menu_at(&ui, first, 300.0, y);
                    key(&ui, Key::Escape);
                }
            }

            #[test]
            fn a_key_opens_the_menu_at_the_text() {
                platform();
                let ui = fields();
                // An empty field that the app gave the focus to.
                ui.invoke_open_list();
                key(&ui, Key::Menu);
                assert_menu_at(&ui, "Cut", 250.0, 157.0);
                key(&ui, Key::Escape);
                key(&ui, Key::Escape);

                // A text that is longer than its field, and one that was scrolled.
                click(&ui, PointerEventButton::Left, 100.0, 440.0);
                click(&ui, PointerEventButton::Left, 60.0, 440.0);
                key(&ui, Key::End);
                key(&ui, Key::Menu);
                let narrow = place_of(&ui, "Cut");
                assert!((60.0..140.0).contains(&narrow.x), "{narrow:?}");
                key(&ui, Key::Escape);

                ui.set_note("A line\n".repeat(40).into());
                click(&ui, PointerEventButton::Left, 100.0, 220.0);
                let position = LogicalPosition::new(100.0, 250.0);
                send(
                    &ui,
                    WindowEvent::PointerScrolled {
                        position,
                        delta_x: 0.0,
                        delta_y: -300.0,
                    },
                );
                key(&ui, Key::Menu);
                let scrolled = place_of(&ui, "Cut");
                assert!((200.0..330.0).contains(&scrolled.y), "{scrolled:?}");
            }
        }
    )*};
}

looks!(
    flectar: "ui/looks/flectar";
    windows: "ui/looks/windows";
    apple: "ui/looks/apple", SystemMenus from "@look/system-menu.slint";
    material: "ui/looks/material"
);

use flectar::{RecipientChip, RecipientChips};

/// The text of an event below another field.
mod event {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/flectar"]
        import { CalendarDescription, CalendarDescriptionEditor } from "../ui/components/calendar-description.slint";
        import { LineEdit } from "../ui/components/controls.slint";
        import { PopupMenuSpace } from "../ui/components/popup-menu.slint";
        export { CalendarDescription, PopupMenuSpace }

        export component Event inherits Window {
            preferred-width: 520px;
            preferred-height: 700px;

            LineEdit {
                y: 0px;
                height: 40px;
            }

            CalendarDescriptionEditor {
                y: 60px;
                width: 520px;
            }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn clipboard_text(&self, _clipboard: Clipboard) -> Option<String> {
        Some(self.1.borrow().clone())
    }

    fn set_clipboard_text(&self, text: &str, _clipboard: Clipboard) {
        *self.1.borrow_mut() = text.to_owned();
    }
}

/// Sets up a test's window and its clipboard.
fn platform() -> Rc<RefCell<String>> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Headless(window, clipboard.clone()))).unwrap();
    clipboard
}

fn fields() -> flectar::Fields {
    let ui = flectar::fields();
    recipient_chips::install(&ui.global::<RecipientChips>());
    ui
}

fn send(ui: &impl ComponentHandle, event: WindowEvent) {
    ui.window().dispatch_event(event);
    slint::platform::update_timers_and_animations();
}

fn key(ui: &impl ComponentHandle, text: impl Into<SharedString>) {
    let text = text.into();
    send(ui, WindowEvent::KeyPressed { text: text.clone() });
    send(ui, WindowEvent::KeyReleased { text });
}

fn click(ui: &impl ComponentHandle, button: PointerEventButton, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    send(ui, WindowEvent::PointerMoved { position });
    send(ui, WindowEvent::PointerPressed { position, button });
    send(ui, WindowEvent::PointerReleased { position, button });
}

/// Lets what glides come to rest.
fn rest() {
    std::thread::sleep(Duration::from_millis(300));
    slint::platform::update_timers_and_animations();
}

/// Right-clicks the field at a height in the window.
fn right_click(ui: &impl ComponentHandle, y: f32) {
    click(ui, PointerEventButton::Right, 200.0, y);
}

/// The entries of the open menu with their places in the window, and whether
/// they can be chosen.
fn entries(ui: &impl ComponentHandle) -> Vec<(String, bool, LogicalPosition)> {
    let mut found = Vec::new();
    for popup in WindowInner::from_pub(ui.window()).active_popups().iter() {
        let PopupWindowLocation::ChildWindow(origin) = popup.location else {
            panic!("the menu is in a window of its own");
        };
        ItemRc::new_root(popup.component.clone()).visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::Button && item.is_visible() {
                let text = |property| {
                    item.accessible_string_property(property)
                        .unwrap_or_default()
                };
                let at = item.map_to_window(item.geometry().origin) + origin.to_vector();
                found.push((
                    text(AccessibleStringProperty::Label).to_string(),
                    text(AccessibleStringProperty::Enabled) == "true",
                    LogicalPosition::new(at.x, at.y),
                ));
            }
            ControlFlow::<()>::Continue(())
        });
    }
    found
}

fn offers(ui: &impl ComponentHandle) -> Vec<(String, bool)> {
    let entries = entries(ui).into_iter();
    entries
        .map(|(label, enabled, _)| (label, enabled))
        .collect()
}

fn place_of(ui: &impl ComponentHandle, label: &str) -> LogicalPosition {
    let entries = entries(ui);
    let entry = entries.iter().find(|entry| entry.0 == label);
    entry
        .unwrap_or_else(|| panic!("no {label} in {entries:?}"))
        .2
}

/// The menu's first entry is beside the corner that is at the point.
fn assert_menu_at(ui: &impl ComponentHandle, first: &str, x: f32, y: f32) {
    let place = place_of(ui, first);
    assert!(
        (x..x + 24.0).contains(&place.x) && (y..y + 24.0).contains(&place.y),
        "{first} is at {place:?}, and the menu should be at {x}, {y}"
    );
}

fn choose(ui: &impl ComponentHandle, label: &str) {
    let entries = entries(ui);
    let entry = entries.iter().find(|entry| entry.0 == label);
    let (_, enabled, at) = entry.unwrap_or_else(|| panic!("no {label} in {entries:?}"));
    assert!(enabled, "{label} can be chosen");
    click(ui, PointerEventButton::Left, at.x + 10.0, at.y + 10.0);
    assert!(self::entries(ui).is_empty(), "the menu closes");
}

/// The entries of a menu, each with whether it can be chosen.
fn menu(entries: &[(&str, bool)]) -> Vec<(String, bool)> {
    let entries = entries.iter();
    entries
        .map(|(label, enabled)| (label.to_string(), *enabled))
        .collect()
}

#[test]
fn a_right_click_offers_what_a_field_can_do() {
    platform();
    let ui = fields();
    let writes = |selected, filled| {
        menu(&[
            ("Cut", selected),
            ("Copy", selected),
            ("Paste", true),
            ("Select all", filled),
        ])
    };
    let reads = |selected| menu(&[("Copy", selected), ("Select all", true)]);
    for (field, y, before, after) in [
        ("name", 20.0, writes(false, true), writes(true, true)),
        ("password", 60.0, writes(false, true), writes(false, true)),
        ("fixed", 100.0, reads(false), reads(true)),
    ] {
        right_click(&ui, y);
        assert_eq!(offers(&ui), before, "{field}");
        choose(&ui, "Select all");
        right_click(&ui, y);
        assert_eq!(offers(&ui), after, "{field}, all of it selected");
        key(&ui, Key::Escape);
        assert!(offers(&ui).is_empty());
    }
    for (field, y) in [("note", 250.0), ("guests", 318.0), ("recipients", 380.0)] {
        right_click(&ui, y);
        assert_eq!(offers(&ui), writes(false, false), "{field}, empty");
        key(&ui, Key::Escape);
    }
    for (field, y) in [("nothing", 140.0), ("off", 180.0)] {
        right_click(&ui, y);
        assert!(offers(&ui).is_empty(), "{field} has nothing to offer");
    }
}

/// A line that is longer than its field scrolls sideways, and shows its start
/// once something else has the keyboard. Its menu isn't something else.
#[test]
fn a_long_line_stays_in_place_under_its_menu() {
    platform();
    let ui = fields();
    let name = "Ada Lovelace, ".repeat(12);
    ui.set_name(name.as_str().into());
    let start = || {
        let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
        let line = root.visit_descendants(|item| match item.downcast::<TextInput>() {
            Some(input) if input.as_pin_ref().text() == name.as_str() => {
                ControlFlow::Break(item.map_to_window(item.geometry().origin).x)
            }
            _ => ControlFlow::Continue(()),
        });
        line.expect("the name shows")
    };
    let unscrolled = start();
    click(&ui, PointerEventButton::Left, 100.0, 20.0);
    key(&ui, Key::End);
    let scrolled = start();
    assert!(scrolled < unscrolled, "{scrolled} of {unscrolled}");

    right_click(&ui, 20.0);
    assert!(!offers(&ui).is_empty());
    assert_eq!(start(), scrolled, "with the menu open");
    key(&ui, Key::Escape);
    assert_eq!(start(), scrolled, "after it closed");
}

#[test]
fn the_menu_cuts_copies_and_pastes() {
    let clipboard = platform();
    let ui = fields();
    right_click(&ui, 20.0);
    choose(&ui, "Select all");
    right_click(&ui, 20.0);
    choose(&ui, "Cut");
    assert_eq!((ui.get_name().as_str(), ui.get_edits()), ("", 1));
    assert_eq!(*clipboard.borrow(), "Ada Lovelace");

    // The keys are the field's again.
    key(&ui, "Countess ");
    right_click(&ui, 20.0);
    choose(&ui, "Paste");
    assert_eq!(ui.get_name(), "Countess Ada Lovelace");
    assert_eq!(
        ui.get_saved(),
        "",
        "the field has had the focus all the time"
    );
    key(&ui, Key::Tab);
    assert_eq!(ui.get_saved(), "Countess Ada Lovelace");

    // In a text of several lines and in a list of addresses.
    for (y, text) in [(250.0, "one\ntwo"), (318.0, "ada@example.com")] {
        *clipboard.borrow_mut() = text.into();
        right_click(&ui, y);
        choose(&ui, "Paste");
        clipboard.borrow_mut().clear();
        right_click(&ui, y);
        choose(&ui, "Select all");
        right_click(&ui, y);
        choose(&ui, "Copy");
        assert_eq!(*clipboard.borrow(), text);
    }
    assert_eq!(ui.get_note(), "one\ntwo");
    assert_eq!(ui.get_guests(), "ada@example.com");
}

/// The text of an event shows what is selected in it while the cursor is elsewhere too. A
/// right click has a menu for that, and leaves the text where it is scrolled to.
#[test]
fn the_menu_is_for_what_an_event_shows_as_selected() {
    let clipboard = platform();
    let ui = event::Event::new().unwrap();
    let space = ui.global::<event::PopupMenuSpace>();
    space.set_window_width(520.0);
    space.set_window_height(700.0);
    ui.show().unwrap();
    ui.window().set_size(PhysicalSize::new(520, 700));
    let text = ui.global::<event::CalendarDescription>();
    text.set_text("A line of an event\n".repeat(40).into());
    text.set_content_height(800.0);
    text.set_anchor(0);
    text.set_cursor("A line".len() as i32);
    slint::platform::update_timers_and_animations();

    click(&ui, PointerEventButton::Left, 200.0, 200.0);
    send(
        &ui,
        WindowEvent::PointerScrolled {
            position: LogicalPosition::new(200.0, 200.0),
            delta_x: 0.0,
            delta_y: -300.0,
        },
    );
    rest();
    let there = text.get_scroll_y();
    assert!(there > 100.0, "it scrolled to {there}");

    for (choice, copied) in [("Copy", "A line"), ("Paste", "Each")] {
        click(&ui, PointerEventButton::Left, 200.0, 20.0);
        right_click(&ui, 200.0);
        rest();
        assert_eq!(text.get_scroll_y(), there);
        assert_eq!(offers(&ui)[..2], menu(&[("Cut", true), ("Copy", true)]));
        choose(&ui, choice);
        assert_eq!(*clipboard.borrow(), copied);
        *clipboard.borrow_mut() = "Each".into();
    }
    assert!(text.get_text().starts_with("Each of an event\n"));
}

#[test]
fn a_menu_left_for_another_field_leaves_the_field() {
    platform();
    let ui = fields();
    right_click(&ui, 20.0);
    // A press beside the menu closes it, and the next one is another field's.
    for _ in 0..2 {
        click(&ui, PointerEventButton::Left, 200.0, 220.0);
    }
    assert!(offers(&ui).is_empty());
    key(&ui, "x");
    assert_eq!(
        (ui.get_name(), ui.get_note()),
        ("Ada Lovelace".into(), "x".into())
    );
    assert_eq!(ui.get_saved(), "Ada Lovelace");
}

#[test]
fn a_typed_recipient_makes_no_chip_while_the_menu_is_open() {
    let clipboard = platform();
    let ui = fields();
    click(&ui, PointerEventButton::Left, 200.0, 380.0);
    key(&ui, "ada");
    right_click(&ui, 380.0);
    choose(&ui, "Select all");
    right_click(&ui, 380.0);
    choose(&ui, "Cut");
    assert_eq!(*clipboard.borrow(), "ada");
    assert_eq!(ui.get_recipients(), "");

    // Pasted addresses make chips, as with a key.
    *clipboard.borrow_mut() = "ada@example.com\ngrace@example.com".into();
    right_click(&ui, 380.0);
    choose(&ui, "Paste");
    assert_eq!(ui.get_recipients(), "ada@example.com, grace@example.com");
}

#[test]
fn a_key_opens_the_menu_below_the_cursor() {
    platform();
    let ui = fields();
    click(&ui, PointerEventButton::Left, 200.0, 20.0);
    let place = |ui: &flectar::Fields| {
        let first = entries(ui).remove(0);
        assert_eq!(first.0, "Cut");
        (first.2.x, first.2.y)
    };
    key(&ui, Key::Home);
    key(&ui, Key::Menu);
    let (start, below) = place(&ui);
    assert!((0.0..40.0).contains(&start), "{start}");
    assert!((20.0..50.0).contains(&below), "{below}");
    key(&ui, Key::Escape);

    key(&ui, Key::End);
    send(
        &ui,
        WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        },
    );
    key(&ui, Key::F10);
    send(
        &ui,
        WindowEvent::KeyReleased {
            text: Key::Shift.into(),
        },
    );
    let (end, same) = place(&ui);
    assert!(end > start + 40.0 && same == below, "{end}, {same}");
}

#[test]
fn a_look_that_leaves_out_what_it_cannot_do_keeps_the_text_commands() {
    platform();
    let ui = windows::fields();
    let dimmed = |label: &str| (label.to_owned(), false);
    let ready = |label: &str| (label.to_owned(), true);
    right_click(&ui, 20.0);
    assert_eq!(
        offers(&ui),
        [
            dimmed("Cut"),
            dimmed("Copy"),
            ready("Paste"),
            ready("Select all")
        ]
    );
    key(&ui, Key::Escape);
    // An empty text has nothing to select.
    right_click(&ui, 250.0);
    assert_eq!(offers(&ui), [dimmed("Cut"), dimmed("Copy"), ready("Paste")]);
}

/// The system's own menus go by the window as well.
#[test]
fn a_menu_of_the_system_gets_its_place_in_the_window() {
    platform();
    let ui = apple::fields();
    let menus = ui.global::<apple::SystemMenus>();
    let asked = Rc::new(Cell::new((0.0, 0.0)));
    menus.set_live(true);
    menus.on_show({
        let asked = asked.clone();
        move |request| {
            asked.set((request.x, request.y));
            ModelRc::default()
        }
    });
    right_click(&ui, 20.0);
    assert_eq!(asked.get(), (200.0, 20.0));
    ui.invoke_open_list();
    for y in [150.0, 188.0] {
        click(&ui, PointerEventButton::Right, 300.0, y);
        assert_eq!(asked.get(), (300.0, y));
    }
}
