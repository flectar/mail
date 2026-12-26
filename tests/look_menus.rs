//! Where the looks open a menu, and how the Windows look opens an entry's own
//! menu beside the first one, as WinUI does: once the pointer has rested on the
//! entry, at once by a click or a key, and on the entry's other side where there
//! is no room for it. A menu opens in its place from within a popup too.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::{PopupWindowLocation, WindowInner};
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

#[path = "../src/popup_place.rs"]
mod popup_place;

/// The window of `look_menus.slint` in one look.
macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt $(, $global:ident from $file:tt)?) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                export { Menus, PopupMenuSpace } from "look_menus.slint";
                $(export { $global } from $file;)?
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows");
look!(apple, "ui/looks/apple", SystemMenus from "@look/system-menu.slint");
look!(material, "ui/looks/material");

const FIRST: [&str; 5] = ["Reply", "Move to", "Archive", "Copy to", "Star"];

struct Headless(Rc<MinimalSoftwareWindow>);

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

/// An element of an open menu, with its place in the window.
#[derive(Clone, Debug)]
struct Shown {
    label: String,
    expanded: bool,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

/// What the open menus show of a role, in the order it is read in.
fn shown(window: &slint::Window, role: AccessibleRole) -> Vec<Shown> {
    // Each menu with its own place in the window.
    let roots: Vec<_> = WindowInner::from_pub(window)
        .active_popups()
        .iter()
        .map(|popup| {
            let PopupWindowLocation::ChildWindow(origin) = popup.location else {
                panic!("a menu is in a window of its own");
            };
            (ItemRc::new_root(popup.component.clone()), origin)
        })
        .collect();
    let mut found = Vec::new();
    for (root, origin) in roots {
        root.visit_descendants(|item| {
            if item.accessible_role() == role && item.is_visible() {
                let text = |property| {
                    item.accessible_string_property(property)
                        .unwrap_or_default()
                        .to_string()
                };
                let size = item.geometry().size;
                let place = item.map_to_window(item.geometry().origin) + origin.to_vector();
                found.push(Shown {
                    label: text(AccessibleStringProperty::Label),
                    expanded: text(AccessibleStringProperty::Expanded) == "true",
                    left: place.x,
                    top: place.y,
                    right: place.x + size.width,
                    bottom: place.y + size.height,
                });
            }
            ControlFlow::<()>::Continue(())
        });
    }
    found
}

fn labels(window: &slint::Window) -> Vec<String> {
    shown(window, AccessibleRole::Button)
        .into_iter()
        .map(|entry| entry.label)
        .collect()
}

fn named(window: &slint::Window, role: AccessibleRole, label: &str) -> Shown {
    shown(window, role)
        .into_iter()
        .find(|shown| shown.label == label)
        .unwrap_or_else(|| panic!("{label} is shown in {:?}", labels(window)))
}

fn entry(window: &slint::Window, label: &str) -> Shown {
    named(window, AccessibleRole::Button, label)
}

/// A menu's card, which is a pixel larger than its list all around.
fn card(window: &slint::Window, label: &str) -> Shown {
    let list = named(window, AccessibleRole::List, label);
    Shown {
        left: list.left - 1.0,
        top: list.top - 1.0,
        right: list.right + 1.0,
        bottom: list.bottom + 1.0,
        ..list
    }
}

fn wait(milliseconds: u64) {
    CLOCK.set(CLOCK.get() + Duration::from_millis(milliseconds));
    // The clock's timers first, then what they changed.
    slint::platform::update_timers_and_animations();
    slint::platform::update_timers_and_animations();
}

fn send(window: &slint::Window, event: WindowEvent) {
    window.dispatch_event(event);
    wait(0);
}

fn press(window: &slint::Window, key: Key) {
    let text: slint::SharedString = key.into();
    send(window, WindowEvent::KeyPressed { text: text.clone() });
    send(window, WindowEvent::KeyReleased { text });
}

/// Moves the pointer to the middle of an entry.
fn point(window: &slint::Window, label: &str) -> slint::LogicalPosition {
    let entry = entry(window, label);
    let position = slint::LogicalPosition::new(
        (entry.left + entry.right) / 2.0,
        (entry.top + entry.bottom) / 2.0,
    );
    send(window, WindowEvent::PointerMoved { position });
    position
}

fn click_at(window: &slint::Window, position: slint::LogicalPosition, button: PointerEventButton) {
    send(window, WindowEvent::PointerMoved { position });
    send(window, WindowEvent::PointerPressed { position, button });
    send(window, WindowEvent::PointerReleased { position, button });
}

fn click(window: &slint::Window, label: &str) {
    click_at(window, point(window, label), PointerEventButton::Left);
}

/// Shows a look's window at a size.
macro_rules! show {
    ($look:ident, $width:expr, $height:expr) => {{
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let ui = $look::Menus::new().unwrap();
        ui.show().unwrap();
        ui.window()
            .set_size(slint::PhysicalSize::new($width, $height));
        ui.invoke_set_space();
        wait(0);
        ui
    }};
}

#[test]
fn the_pointer_rests_on_an_entry_to_open_its_menu() {
    let ui = show!(windows, 800, 600);
    let window = ui.window();
    ui.invoke_open_at(100.0, 100.0, false);
    assert_eq!(labels(window), FIRST);

    point(window, "Move to");
    wait(399);
    assert_eq!(labels(window), FIRST, "it hasn't rested for long enough");
    assert!(!entry(window, "Move to").expanded);
    wait(1);
    assert_eq!(
        labels(window),
        [&FIRST[..], &["Inbox", "Done", "Drafts"]].concat()
    );
    assert!(entry(window, "Move to").expanded);

    // It starts beside its entry, over the first menu's edge.
    let (first, second) = (card(window, "Message"), card(window, "Move to"));
    assert_eq!(second.left, first.right - 5.0);
    assert!((second.top - entry(window, "Move to").top).abs() <= 3.0);

    // On its way there the pointer comes over other entries.
    point(window, "Archive");
    wait(200);
    point(window, "Copy to");
    wait(200);
    point(window, "Done");
    wait(1000);
    assert!(entry(window, "Move to").expanded, "it stays open");
    click(window, "Done");
    assert_eq!(ui.get_chosen(), "done");
    assert!(!ui.get_is_open());
}

#[test]
fn a_second_menu_goes_once_the_pointer_rests_elsewhere() {
    let ui = show!(windows, 800, 600);
    let window = ui.window();
    ui.invoke_open_at(100.0, 100.0, false);

    // A click doesn't wait.
    click(window, "Move to");
    assert_eq!(labels(window).len(), 8);
    assert!(ui.get_is_open() && ui.get_chosen() == "");

    point(window, "Archive");
    wait(399);
    assert_eq!(labels(window).len(), 8);
    wait(1);
    assert_eq!(labels(window), FIRST);

    // To another entry with a menu, which takes its place.
    click(window, "Move to");
    point(window, "Copy to");
    wait(400);
    assert_eq!(labels(window), [&FIRST[..], &["Notes"]].concat());

    // Beside the menus the pointer closes the second one, and a press there
    // closes both.
    let position = slint::LogicalPosition::new(700.0, 500.0);
    send(window, WindowEvent::PointerMoved { position });
    wait(400);
    assert_eq!(labels(window), FIRST);
    let button = PointerEventButton::Left;
    send(window, WindowEvent::PointerPressed { position, button });
    send(window, WindowEvent::PointerReleased { position, button });
    assert!(!ui.get_is_open());
    assert_eq!(ui.get_chosen(), "");
}

#[test]
fn keys_open_a_second_menu_and_come_back_from_it() {
    let ui = show!(windows, 800, 600);
    let window = ui.window();
    ui.invoke_open_at(100.0, 100.0, true);

    // From Reply to Move to, into its menu and back.
    press(window, Key::DownArrow);
    for (open, back) in [
        (Key::RightArrow, Key::LeftArrow),
        (Key::Return, Key::Escape),
        (Key::Space, Key::LeftArrow),
    ] {
        press(window, open);
        assert_eq!(labels(window).len(), 8, "{open:?} opens it");
        press(window, back);
        assert_eq!(labels(window), FIRST, "{back:?} closes it alone");
    }

    // The keys are in the second menu, on its first entry.
    press(window, Key::RightArrow);
    press(window, Key::DownArrow);
    press(window, Key::Return);
    assert_eq!(ui.get_chosen(), "done");
    assert!(!ui.get_is_open());

    // They go to one that the pointer opened too, which closes alone first.
    for back in [Key::LeftArrow, Key::Escape] {
        ui.invoke_open_at(100.0, 100.0, false);
        point(window, "Move to");
        wait(400);
        assert_eq!(labels(window).len(), 8);
        press(window, back);
        assert_eq!(labels(window), FIRST, "{back:?}");
        press(window, Key::Escape);
        assert!(!ui.get_is_open());
    }
    for (key, chosen) in [
        (Key::DownArrow, "inbox"),
        (Key::UpArrow, "drafts"),
        (Key::Home, "inbox"),
        (Key::End, "drafts"),
    ] {
        ui.invoke_open_at(100.0, 100.0, false);
        click(window, "Move to");
        press(window, key);
        assert_eq!(labels(window).len(), 8, "{key:?}");
        press(window, Key::Return);
        assert_eq!(ui.get_chosen(), chosen, "{key:?}");
        assert!(!ui.get_is_open());
    }

    // Back over the first menu, they are its own again and close the second.
    for key in [Key::DownArrow, Key::UpArrow, Key::Home, Key::End] {
        ui.invoke_open_at(100.0, 100.0, false);
        click(window, "Move to");
        point(window, "Archive");
        press(window, key);
        assert_eq!(labels(window), FIRST, "{key:?}");
        press(window, Key::Escape);
        assert!(!ui.get_is_open());
    }

    // Home and End go to the ends of the menu they are in.
    ui.invoke_open_at(100.0, 100.0, true);
    press(window, Key::DownArrow);
    press(window, Key::RightArrow);
    press(window, Key::End);
    press(window, Key::Return);
    assert_eq!(ui.get_chosen(), "drafts");
}

#[test]
fn a_second_menu_finds_room() {
    let ui = show!(windows, 800, 600);
    let window = ui.window();

    // At the window's end it is on the entry's other side.
    ui.invoke_open_at(790.0, 100.0, false);
    click(window, "Move to");
    let (first, second) = (card(window, "Message"), card(window, "Move to"));
    assert_eq!(first.right, 800.0);
    assert_eq!(second.right, first.left + 5.0);
    press(window, Key::Escape);
    press(window, Key::Escape);
    assert!(!ui.get_is_open());

    // At the bottom it goes up from the entry's end.
    ui.invoke_open_at(100.0, 598.0, false);
    click(window, "Move to");
    let (first, second) = (card(window, "Message"), card(window, "Move to"));
    assert!(first.bottom <= 600.0 && first.top >= 0.0, "{first:?}");
    assert!(second.bottom <= 600.0 && second.top >= 0.0, "{second:?}");
}

#[test]
fn a_menu_without_room_beside_it_turns_its_page() {
    let ui = show!(flectar, 800, 600);
    let window = ui.window();
    ui.invoke_open_at(100.0, 100.0, false);
    click(window, "Move to");
    assert_eq!(labels(window), ["Back", "Inbox", "Done", "Drafts"]);
    click(window, "Back");
    assert_eq!(labels(window), FIRST);
}

#[test]
fn a_material_menu_keeps_room_to_the_edges() {
    let ui = show!(material, 390, 844);
    let window = ui.window();

    // From its button's start, and where that has no room to its end.
    ui.invoke_open_below(40.0, 60.0, 48.0, 48.0);
    assert_eq!(card(window, "Message").left, 40.0);
    press(window, Key::Escape);
    ui.invoke_open_below(300.0, 60.0, 48.0, 48.0);
    assert_eq!(card(window, "Message").right, 348.0);
    press(window, Key::Escape);

    // Without room on either side it is as near as the room allows.
    ui.invoke_open_below(2.0, 60.0, 48.0, 48.0);
    assert_eq!(card(window, "Message").left, 8.0);
    press(window, Key::Escape);
    ui.invoke_open_below(340.0, 60.0, 48.0, 48.0);
    assert_eq!(card(window, "Message").right, 382.0);
    press(window, Key::Escape);

    // And never beside the window's top or bottom.
    for y in [2.0, 420.0, 842.0] {
        ui.invoke_open_at(100.0, y, false);
        let card = card(window, "Message");
        assert!(card.top >= 48.0 && card.bottom <= 796.0, "{card:?}");
        press(window, Key::Escape);
    }
}

/// The rows of a phone's menu touch each other, and each is as tall as the
/// system asks for a finger.
fn assert_rows(window: &slint::Window, tall: f32) {
    let rows = shown(window, AccessibleRole::Button);
    assert_eq!(rows.len(), FIRST.len());
    for row in &rows {
        assert!(row.bottom - row.top >= tall, "{row:?} is {tall} tall");
    }
}

// Android asks for 48 dp to press
// (https://developer.android.com/guide/topics/ui/accessibility/apps#large-controls).
#[test]
fn a_material_menu_has_room_for_a_finger() {
    let ui = show!(material, 390, 844);
    ui.set_compact(true);
    ui.invoke_open_at(100.0, 100.0, false);
    assert_rows(ui.window(), 48.0);
}

#[test]
fn a_menu_of_the_default_look_has_room_for_a_finger() {
    let ui = show!(flectar, 390, 844);
    ui.set_compact(true);
    ui.invoke_open_at(100.0, 100.0, false);
    assert_rows(ui.window(), 44.0);
}

#[test]
fn a_menu_moves_into_the_window() {
    let ui = show!(flectar, 390, 844);
    let window = ui.window();
    ui.invoke_open_below(300.0, 60.0, 36.0, 36.0);
    assert_eq!(card(window, "Message").right, 390.0);
}

/// Opens the popup in a look's window, which tells the menus in it where that is.
macro_rules! open_in_popup {
    ($look:ident) => {{
        let ui = show!($look, 800, 600);
        ui.global::<$look::PopupMenuSpace>()
            .on_popup_place(popup_place::on_top(&ui));
        ui.invoke_open_in_popup();
        ui
    }};
}

/// A menu's button in a popup says where it is in that popup.
#[test]
fn a_menu_in_a_popup_opens_under_its_button() {
    macro_rules! opens {
        ($look:ident) => {{
            let ui = open_in_popup!($look);
            let position = slint::LogicalPosition::new(230.0, 190.0);
            click_at(ui.window(), position, PointerEventButton::Left);
            let card = card(ui.window(), "In a popup");
            assert_eq!((card.left, card.top), (220.0, 208.0), stringify!($look));
        }};
    }
    std::thread::spawn(|| opens!(flectar)).join().unwrap();
    std::thread::spawn(|| opens!(windows)).join().unwrap();
    std::thread::spawn(|| opens!(material)).join().unwrap();
}

/// On the popup's text.
const AT_THE_TEXT: slint::LogicalPosition = slint::LogicalPosition::new(270.0, 238.0);

#[test]
fn a_right_click_in_a_popup_opens_a_menu_at_the_pointer() {
    macro_rules! opens {
        ($look:ident) => {{
            let ui = open_in_popup!($look);
            click_at(ui.window(), AT_THE_TEXT, PointerEventButton::Right);
            let copy = entry(ui.window(), "Copy");
            let (right, down) = (copy.left - AT_THE_TEXT.x, copy.top - AT_THE_TEXT.y);
            assert!(
                (0.0..=24.0).contains(&right) && (0.0..=24.0).contains(&down),
                "{}: {copy:?}",
                stringify!($look)
            );
        }};
    }
    std::thread::spawn(|| opens!(flectar)).join().unwrap();
    std::thread::spawn(|| opens!(windows)).join().unwrap();
    std::thread::spawn(|| opens!(material)).join().unwrap();
}

/// The system's own menu goes by the window.
#[test]
fn a_menu_of_the_system_opens_at_the_pointer_in_a_popup() {
    let ui = open_in_popup!(apple);
    let menus = ui.global::<apple::SystemMenus>();
    let asked = Rc::new(Cell::new((0.0, 0.0)));
    menus.set_live(true);
    menus.on_show({
        let asked = asked.clone();
        move |request| {
            asked.set((request.x, request.y));
            slint::ModelRc::default()
        }
    });
    click_at(ui.window(), AT_THE_TEXT, PointerEventButton::Right);
    assert_eq!(asked.get(), (AT_THE_TEXT.x, AT_THE_TEXT.y));
}
