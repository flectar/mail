//! Back, Android's or a mouse's, closes an open menu or another popup first,
//! as a tap outside it does, and steps back through the app only once
//! nothing is open (#1055).
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::{PopupWindowLocation, WindowInner};
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{ops::ControlFlow, rc::Rc};

// The app also asks whether a popup is open, before it lets go of its views.
#[allow(dead_code)]
#[path = "../src/popup_back.rs"]
mod popup_back;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { PopupMenu } from "../ui/components/popup-menu.slint";
    import { Select } from "../ui/components/select.slint";
    export { UiDirection } from "../ui/design-system.slint";

    // A screen that counts the Escapes it gets, under a menu with a page, a
    // select, and two popups without keys of their own, one of which only
    // the app closes.
    export component BackHarness inherits Window {
        preferred-width: 400px;
        preferred-height: 400px;
        forward-focus: screen;
        // Where the select starts, and the button of a menu that opens below.
        in property <length> anchor: 200px;
        in property <bool> align-end;
        out property <int> escapes;
        out property <string> chosen;
        out property <bool> menu-open: menu.is-open;
        out property <bool> note-open: note.is-open;
        out property <bool> pinned-open: pinned.is-open;
        out property <bool> select-focused: select.has-focus;

        screen := FocusScope {
            key-pressed(event) => {
                if event.text == Key.Escape {
                    root.escapes += 1;
                    return accept;
                }
                reject
            }
        }

        menu := PopupMenu {
            align-end: root.align-end;
            min-menu-width: 200px;
            entries: [
                { id: "reply", title: "Reply" },
                { title: "Move to", submenu: "move" },
                { id: "archive", title: "Archive", parent: "move" },
                { id: "project", title: "A project with quite a long name", parent: "move" },
            ];
            activated(id) => { root.chosen = id; }
        }

        select := Select {
            x: root.anchor;
            y: 100px;
            width: 160px;
            height: 32px;
            model: ["SSL/TLS", "STARTTLS"];
            selected(value) => { root.chosen = value; }
        }

        note := PopupWindow {
            width: 120px;
            height: 40px;
            close-policy: close-on-click-outside;
            Text { text: "Note"; }
        }

        pinned := PopupWindow {
            width: 120px;
            height: 40px;
            close-policy: no-auto-close;
            Text { text: "Pinned"; }
        }

        public function open-menu() {
            menu.open-at(20px, 20px, true);
        }

        public function open-below() {
            menu.open-below(root.anchor, 100px, 160px, 32px, true);
        }

        public function open-note() {
            note.show();
        }

        public function open-pinned() {
            pinned.show();
        }

        // The screen takes the focus back while a popup stays open over it.
        public function focus-screen() {
            screen.focus();
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn harness() -> BackHarness {
    // Each test runs on a thread of its own, which takes its own platform.
    let _ = slint::platform::set_platform(Box::new(Headless));
    let ui = BackHarness::new().unwrap();
    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(400.0, 400.0));
    ui
}

/// Whether an open popup shows an element labelled `label`.
fn popup_shows(window: &slint::Window, label: &str) -> bool {
    let inner = WindowInner::from_pub(window);
    let popups = inner.active_popups();
    popups.iter().any(|popup| {
        ItemRc::new_root(popup.component.clone())
            .visit_descendants(|item| {
                if item.is_visible()
                    && item
                        .accessible_string_property(AccessibleStringProperty::Label)
                        .as_deref()
                        == Some(label)
                {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .is_some()
    })
}

/// How far the open popup is from the left and from the right of the window.
fn popup_sides(window: &slint::Window) -> (f32, f32) {
    let popups = WindowInner::from_pub(window).active_popups();
    let [popup] = &popups[..] else {
        panic!("one popup is open, not {}", popups.len());
    };
    let PopupWindowLocation::ChildWindow(place) = &popup.location else {
        panic!("a software window draws its popups itself");
    };
    let width = ItemRc::new_root(popup.component.clone()).geometry().width();
    let window = window.size().to_logical(window.scale_factor());
    (place.x, window.width - place.x - width)
}

/// Turns the interface around, as the app does (src/direction.rs).
fn turn(ui: &BackHarness, right_to_left: bool) {
    i_slint_core::mirroring::set_right_to_left(right_to_left);
    ui.global::<UiDirection>().set_right_to_left(right_to_left);
}

fn open_popups(window: &slint::Window) -> usize {
    WindowInner::from_pub(window).active_popups().len()
}

fn press(window: &slint::Window, key: Key) {
    let text = slint::SharedString::from(key);
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

fn tap(window: &slint::Window, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
}

fn back(ui: &BackHarness) -> bool {
    let closed = popup_back::close_top_popup(ui.window());
    slint::platform::update_timers_and_animations();
    closed
}

/// A menu and a select's list line up with their button at the side the
/// interface starts at, and open the other way at the window's edge.
#[test]
fn menus_open_from_either_side() {
    let ui = harness();
    for right_to_left in [false, true] {
        turn(&ui, right_to_left);
        // From the side the interface starts at.
        let start = || {
            let (left, right) = popup_sides(ui.window());
            if right_to_left { right } else { left }
        };
        for (anchor, menu, end_menu) in
            [(0.0, 0.0, 0.0), (120.0, 120.0, 80.0), (240.0, 200.0, 200.0)]
        {
            ui.set_anchor(anchor);
            for (align_end, place) in [(false, menu), (true, end_menu)] {
                ui.set_align_end(align_end);
                ui.invoke_open_below();
                assert_eq!(start(), place, "a menu at {anchor}, {right_to_left}");
                assert!(back(&ui));
            }
            let middle = anchor + 80.0;
            let x = if right_to_left {
                400.0 - middle
            } else {
                middle
            };
            tap(ui.window(), x, 116.0);
            assert_eq!(start(), anchor, "a list at {anchor}, {right_to_left}");
            assert!(back(&ui));
        }
    }
}

/// A menu whose page is wider and a list in a window that gets wider stay at
/// their button's side.
#[test]
fn open_popups_keep_to_their_side() {
    let ui = harness();
    ui.set_anchor(40.0);
    for right_to_left in [false, true] {
        turn(&ui, right_to_left);
        ui.window().set_size(slint::LogicalSize::new(400.0, 400.0));
        // From the side the interface starts at, and how wide it is.
        let place = || {
            slint::platform::update_timers_and_animations();
            let (left, right) = popup_sides(ui.window());
            let window = ui.window().size().to_logical(ui.window().scale_factor());
            let start = if right_to_left { right } else { left };
            (start, window.width - left - right)
        };
        ui.invoke_open_below();
        let (start, narrow) = place();
        assert_eq!(start, 40.0, "the menu, {right_to_left}");
        press(ui.window(), Key::DownArrow);
        press(ui.window(), Key::Return);
        let (start, wide) = place();
        assert!(wide > narrow, "the page is {wide} wide, the menu {narrow}");
        assert_eq!(start, 40.0, "its page, {right_to_left}");
        assert!(back(&ui));

        tap(
            ui.window(),
            if right_to_left { 280.0 } else { 120.0 },
            116.0,
        );
        assert_eq!(place(), (40.0, 160.0), "the list, {right_to_left}");
        ui.window().set_size(slint::LogicalSize::new(500.0, 400.0));
        assert_eq!(place(), (40.0, 160.0), "in a wider window, {right_to_left}");
        assert!(back(&ui));
    }
}

/// The arrow key that points at an entry's own page opens it, and the other
/// one goes back.
#[test]
fn arrow_keys_open_and_leave_a_page_from_either_side() {
    let ui = harness();
    for (right_to_left, enter, leave) in [
        (false, Key::RightArrow, Key::LeftArrow),
        (true, Key::LeftArrow, Key::RightArrow),
    ] {
        turn(&ui, right_to_left);
        ui.invoke_open_menu();
        press(ui.window(), Key::DownArrow);
        press(ui.window(), leave);
        assert!(popup_shows(ui.window(), "Reply"));
        press(ui.window(), enter);
        assert!(popup_shows(ui.window(), "Archive"));
        press(ui.window(), leave);
        assert!(popup_shows(ui.window(), "Reply"));
        assert!(back(&ui));
    }
}

/// Back closes an open menu and leaves the screen under it alone. The next
/// Back finds nothing open, so the app takes its own step back.
#[test]
fn back_closes_an_open_menu() {
    let ui = harness();
    ui.invoke_open_menu();
    assert!(ui.get_menu_open());
    assert!(popup_shows(ui.window(), "Reply"));

    assert!(back(&ui), "Back closes the menu");
    assert!(!ui.get_menu_open());
    assert_eq!(ui.get_escapes(), 0, "the screen gets no Escape");
    assert_eq!(ui.get_chosen(), "", "nothing is chosen");

    assert!(!back(&ui), "nothing is left open");
    assert_eq!(ui.get_escapes(), 0);

    // The focus is back on the screen, which takes the next Escape.
    press(ui.window(), Key::Escape);
    assert_eq!(ui.get_escapes(), 1);
}

/// On one of a menu's pages, Back closes the whole menu, as a tap outside
/// it does and as Android closes a submenu.
#[test]
fn back_closes_a_menu_from_one_of_its_pages() {
    let ui = harness();
    ui.invoke_open_menu();
    press(ui.window(), Key::DownArrow);
    press(ui.window(), Key::Return);
    assert!(popup_shows(ui.window(), "Archive"), "the Move to page");
    assert!(!popup_shows(ui.window(), "Reply"));

    assert!(back(&ui));
    assert!(!ui.get_menu_open());
    assert_eq!(ui.get_escapes(), 0);
    assert_eq!(ui.get_chosen(), "");
}

/// A select opened with a tap closes on Back, and the focus goes back to it
/// with its value as it was.
#[test]
fn back_closes_a_select_list() {
    let ui = harness();
    tap(ui.window(), 280.0, 116.0);
    assert_eq!(open_popups(ui.window()), 1, "the tap opens the list");

    assert!(back(&ui));
    assert_eq!(open_popups(ui.window()), 0);
    assert!(ui.get_select_focused(), "the focus goes back to the select");
    assert_eq!(ui.get_chosen(), "", "the value stays");
    assert_eq!(ui.get_escapes(), 0);
}

/// With one popup over another, Back closes the one on top, and the next
/// Back the one under it.
#[test]
fn back_closes_the_top_popup_first() {
    let ui = harness();
    ui.invoke_open_menu();
    ui.invoke_open_note();
    assert!(ui.get_menu_open() && ui.get_note_open());

    assert!(back(&ui));
    assert!(!ui.get_note_open());
    assert!(ui.get_menu_open(), "the menu under it stays");

    assert!(back(&ui));
    assert!(!ui.get_menu_open());
    assert!(!back(&ui));
}

/// A popup with no keys of its own closes too.
#[test]
fn back_closes_a_popup_without_keys() {
    let ui = harness();
    ui.invoke_open_note();
    assert!(ui.get_note_open());

    assert!(back(&ui));
    assert!(!ui.get_note_open());
    assert_eq!(ui.get_escapes(), 0);
    assert!(!back(&ui));
}

/// With the focus outside the popup, under it, Back still closes the popup
/// and sends nothing to what has the focus.
#[test]
fn back_closes_a_popup_without_the_focus() {
    let ui = harness();
    ui.invoke_open_note();
    ui.invoke_focus_screen();
    assert!(ui.get_note_open());

    assert!(back(&ui));
    assert!(!ui.get_note_open());
    assert_eq!(ui.get_escapes(), 0, "the screen gets no Escape");
}

/// A popup that only the app closes stays, and Back goes on to the app.
#[test]
fn back_leaves_a_popup_only_the_app_closes() {
    let ui = harness();
    ui.invoke_open_pinned();
    assert!(ui.get_pinned_open());

    assert!(!back(&ui));
    assert!(ui.get_pinned_open());
    assert_eq!(ui.get_escapes(), 0);
}

/// With nothing open, Back is the app's, and the screen gets no Escape.
#[test]
fn back_with_nothing_open_is_the_apps() {
    let ui = harness();
    assert!(!back(&ui));
    assert_eq!(ui.get_escapes(), 0);
}
