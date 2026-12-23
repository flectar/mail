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

#[path = "../src/popup_back.rs"]
mod popup_back;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { PopupMenu, PopupMenuSpace } from "../ui/components/popup-menu.slint";
    import { Select } from "../ui/components/select.slint";
    export { UiDirection } from "../ui/design-system.slint";

    // A screen that counts the Escapes it gets, under a menu with a page, a
    // select, and two popups without keys of their own, one of which only
    // the app closes.
    export component BackHarness inherits Window {
        width: 400px;
        height: 400px;
        forward-focus: screen;
        in property <length> anchor: 200px;
        in property <bool> align-end;
        init => { PopupMenuSpace.window-width = root.width; }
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
            x: 37px;
            align-end: root.align-end;
            min-menu-width: 160px;
            max-menu-width: 160px;
            entries: [
                { id: "reply", title: "Reply" },
                { title: "Move to", submenu: "move" },
                { id: "archive", title: "Archive", parent: "move" },
            ];
            activated(id) => { root.chosen = id; }
        }

        select := Select {
            x: root.anchor;
            y: 100px;
            width: 128px;
            height: 32px;
            accessible-label: "Display language";
            model: ["English", "العربية"];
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
            menu.open-below(root.anchor, 40px, 128px, 32px, true);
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

fn popup_x(window: &slint::Window) -> f32 {
    let popups = WindowInner::from_pub(window).active_popups();
    assert_eq!(popups.len(), 1);
    let PopupWindowLocation::ChildWindow(point) = &popups[0].location else {
        panic!("the software window embeds its popups")
    };
    point.x
}

#[test]
fn menus_and_selects_align_to_the_trigger_and_fit_both_window_edges() {
    let ui = harness();
    ui.window().set_size(slint::LogicalSize::new(400.0, 400.0));
    for rtl in [false, true] {
        ui.global::<UiDirection>().set_rtl(rtl);
        // A 160 px popup on a 128 px trigger, with an 8 px window inset.
        for (anchor, left, right) in [(0.0, 8.0, 8.0), (120.0, 120.0, 88.0), (272.0, 232.0, 232.0)]
        {
            ui.set_anchor(anchor);
            for end in [false, true] {
                ui.set_align_end(end);
                ui.invoke_open_below();
                let expected = if rtl != end { right } else { left };
                assert!((popup_x(ui.window()) - expected).abs() < 0.5);
                assert!(back(&ui));
            }
            tap(ui.window(), anchor + 64.0, 116.0);
            let expected = if rtl { right } else { left };
            assert!((popup_x(ui.window()) - expected).abs() < 0.5);
            assert!(back(&ui));
        }
    }
}

#[test]
fn submenu_arrows_follow_direction_and_return_to_the_same_entry() {
    let ui = harness();
    for (rtl, enter, leave) in [
        (false, Key::RightArrow, Key::LeftArrow),
        (true, Key::LeftArrow, Key::RightArrow),
    ] {
        ui.global::<UiDirection>().set_rtl(rtl);
        ui.invoke_open_menu();
        press(ui.window(), Key::DownArrow);
        press(ui.window(), enter);
        assert!(popup_shows(ui.window(), "Archive"));
        press(ui.window(), leave);
        assert!(popup_shows(ui.window(), "Reply"));
        press(ui.window(), Key::Return);
        assert!(popup_shows(ui.window(), "Archive"));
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

#[test]
fn language_picker_exposes_the_highlight_without_changing_the_selection() {
    use i_slint_core::accessibility::{
        accessible_descendents, accessible_focus_delegate_position, nearest_accessible_item,
    };

    let ui = harness();
    let check_focus = |label: &str, selected: &str| {
        let window = WindowInner::from_pub(ui.window());
        let list = nearest_accessible_item(window.focus_item.borrow().upgrade().unwrap());
        assert_eq!(
            list.accessible_string_property(AccessibleStringProperty::Label)
                .as_deref(),
            Some("Display language")
        );
        let position = accessible_focus_delegate_position(&list).unwrap();
        let item = accessible_descendents(&list).nth(position).unwrap();
        assert_eq!(
            item.accessible_string_property(AccessibleStringProperty::Label)
                .as_deref(),
            Some(label)
        );
        assert_eq!(
            item.accessible_string_property(AccessibleStringProperty::ItemSelected)
                .as_deref(),
            Some(selected)
        );
    };
    for rtl in [false, true] {
        ui.global::<UiDirection>().set_rtl(rtl);
        tap(ui.window(), 280.0, 116.0);
        check_focus("English", "true");
        press(ui.window(), Key::DownArrow);
        check_focus("العربية", "false");
        assert!(back(&ui));
        assert_eq!(ui.get_chosen(), "");
        assert!(ui.get_select_focused());
    }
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
