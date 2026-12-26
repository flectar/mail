//! The dialogs of Flectar Mail Sync take the focus as they open, and again when
//! a step removes the control that had it, so keys reach the dialog and not
//! the button that opened it behind the scrim.

use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::RefCell, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Button } from "../ui/components/button.slint";
    import { InviteDeviceDialog, JoinDeviceDialog, SyncUi } from "../ui/device-sync.slint";
    export { SyncUi } from "../ui/device-sync.slint";
    export { FormFocus } from "../ui/form-focus.slint";

    export component SyncFocusHarness inherits Window {
        preferred-width: 600px;
        preferred-height: 700px;
        in-out property <int> opener-presses;
        in-out property <int> closes;
        out property <bool> opener-ring: opener.focus-visible;

        // The button that opens the dialog, as Enter code does on the
        // welcome screen. The dialog covers it.
        opener := Button {
            x: 20px;
            y: 20px;
            width: 160px;
            text: "Enter code";
            clicked => {
                root.opener-presses += 1;
                SyncUi.join-method = "code";
                SyncUi.dialog = "join";
            }
        }

        if SyncUi.dialog == "join" : JoinDeviceDialog {
            width: parent.width;
            height: parent.height;
            closed => {
                root.closes += 1;
                SyncUi.dialog = "";
            }
        }

        if SyncUi.dialog == "invite" : InviteDeviceDialog {
            width: parent.width;
            height: parent.height;
            closed => {
                root.closes += 1;
                SyncUi.dialog = "";
            }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn harness() -> (SyncFocusHarness, Rc<MinimalSoftwareWindow>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = SyncFocusHarness::new().unwrap();
    let weak = ui.as_weak();
    ui.global::<FormFocus>().on_step_back(move || {
        WindowInner::from_pub(weak.unwrap().window()).focus_previous_item();
    });
    ui.window().set_size(slint::PhysicalSize::new(600, 700));
    ui.show().unwrap();
    (ui, window)
}

/// Runs the change handlers and draws a frame, as the event loop does.
fn settle(window: &MinimalSoftwareWindow) {
    let mut pixels = vec![slint::Rgb8Pixel::default(); 600 * 700];
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, 600);
    });
}

fn key(ui: &SyncFocusHarness, key: Key) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn type_text(ui: &SyncFocusHarness, text: &str) {
    for c in text.chars() {
        let text: slint::SharedString = c.to_string().into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }
}

fn tap_opener(ui: &SyncFocusHarness) {
    let position = slint::LogicalPosition::new(60.0, 36.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

#[test]
fn keys_reach_the_dialog_as_it_opens() {
    let (ui, window) = harness();
    tap_opener(&ui);
    settle(&window);
    assert_eq!(ui.get_opener_presses(), 1);

    key(&ui, Key::Return);
    key(&ui, Key::Space);
    assert_eq!(
        ui.get_opener_presses(),
        1,
        "keys pressed the button behind the dialog"
    );
    assert!(
        !ui.get_opener_ring(),
        "the button behind the dialog showed a focus ring"
    );

    key(&ui, Key::Escape);
    assert_eq!(ui.get_closes(), 1, "Escape closes the dialog as it opens");
    assert!(ui.global::<SyncUi>().get_dialog().is_empty());
}

#[test]
fn tab_stays_in_the_dialog() {
    let (ui, window) = harness();
    tap_opener(&ui);
    settle(&window);

    for (tab, name) in [(Key::Tab, "Tab"), (Key::Backtab, "Shift+Tab")] {
        for _ in 0..8 {
            key(&ui, tab);
            assert!(!ui.get_opener_ring(), "{name} left the dialog");
        }
    }
    key(&ui, Key::Escape);
    assert_eq!(ui.get_closes(), 1, "Escape closes after cycling with Tab");
}

// Connecting removes the code field that had the focus.
#[test]
fn connecting_returns_the_focus_to_the_dialog() {
    let (ui, window) = harness();
    let sync = ui.global::<SyncUi>();
    let codes = Rc::new(RefCell::new(Vec::new()));
    let sent = codes.clone();
    sync.on_join_with_code(move |code| sent.borrow_mut().push(code.to_string()));
    tap_opener(&ui);
    settle(&window);

    key(&ui, Key::Tab);
    type_text(&ui, "12345678");
    key(&ui, Key::Return);
    assert_eq!(
        *codes.borrow(),
        ["12345678"],
        "the code field had the focus"
    );

    sync.set_pairing_stage("starting".into());
    settle(&window);
    key(&ui, Key::Escape);
    assert_eq!(
        ui.get_closes(),
        1,
        "Escape closes the dialog once the field is gone"
    );
}

// Answering a request replaces the buttons, the one with the focus too.
#[test]
fn a_new_step_returns_the_focus_to_the_dialog() {
    let (ui, window) = harness();
    let sync = ui.global::<SyncUi>();
    let accepted = Rc::new(RefCell::new(0));
    let count = accepted.clone();
    sync.on_accept(move || *count.borrow_mut() += 1);
    sync.set_pairing_stage("request".into());
    sync.set_dialog("invite".into());
    settle(&window);

    key(&ui, Key::Tab);
    key(&ui, Key::Tab);
    key(&ui, Key::Return);
    assert_eq!(*accepted.borrow(), 1, "the Add device button had the focus");

    sync.set_pairing_stage("added".into());
    settle(&window);
    key(&ui, Key::Escape);
    assert_eq!(
        ui.get_closes(),
        1,
        "Escape closes the dialog once its buttons changed"
    );
}

// A scan that found nothing can be tried again, which removes its button.
#[test]
fn scanning_again_returns_the_focus_to_the_dialog() {
    let (ui, window) = harness();
    let sync = ui.global::<SyncUi>();
    let scans = Rc::new(RefCell::new(0));
    let count = scans.clone();
    sync.on_scan(move || *count.borrow_mut() += 1);
    sync.set_can_scan(true);
    sync.set_join_method("scan".into());
    let steps = [
        ("join", "no-code", ""),
        ("join", "scanner", ""),
        ("invite", "no-code", "scanning"),
        ("invite", "scanner", "scanning"),
    ];
    for (at, (dialog, ended, again)) in (1..).zip(steps) {
        sync.set_pairing_stage(ended.into());
        sync.set_dialog(dialog.into());
        settle(&window);
        key(&ui, Key::Tab);
        key(&ui, Key::Tab);
        key(&ui, Key::Return);
        assert_eq!(*scans.borrow(), at, "{dialog} scans again after {ended}");

        sync.set_pairing_stage(again.into());
        settle(&window);
        key(&ui, Key::Escape);
        assert_eq!(ui.get_closes(), at, "Escape closes {dialog}");
        settle(&window);
    }
}
