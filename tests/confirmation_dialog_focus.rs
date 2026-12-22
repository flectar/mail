//! A confirmation dialog takes the keyboard focus when it opens, also when
//! `if` creates it already open, as the app's dialogs are. Escape and Return
//! then reach the dialog rather than whatever opened it behind the scrim, and
//! Tab shows which button Return presses.
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ConfirmationDialog } from "../ui/components/confirmation-dialog.slint";
    export { MotionSettings } from "../ui/design-system.slint";

    export component DialogHarness inherits Window {
        in-out property <bool> open;
        in-out property <int> cancelled;
        in-out property <int> confirmed;
        preferred-width: 400px;
        preferred-height: 300px;

        if root.open : ConfirmationDialog {
            width: parent.width;
            height: parent.height;
            open <=> root.open;
            title: "Delete the message?";
            cancelled => { root.cancelled += 1; }
            confirmed => { root.confirmed += 1; }
        }
    }
}

const WIDTH: usize = 400;
const HEIGHT: usize = 300;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The dialog, just opened in a window of its own.
fn opened() -> (DialogHarness, Rc<MinimalSoftwareWindow>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = DialogHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    ui.show().unwrap();

    // The window creates the dialog, already open, when it next draws.
    ui.set_open(true);
    drawn(&window);
    (ui, window)
}

/// The window's pixels.
fn drawn(window: &MinimalSoftwareWindow) -> Vec<slint::Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![slint::Rgb8Pixel::default(); WIDTH * HEIGHT];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, WIDTH);
    });
    pixels
}

fn press(ui: &DialogHarness, key: Key) {
    let text: slint::SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

#[test]
fn a_dialog_created_open_takes_the_focus() {
    let (ui, _window) = opened();
    press(&ui, Key::Escape);
    assert_eq!(ui.get_cancelled(), 1, "Escape reaches the dialog");
    assert!(!ui.get_open(), "and closes it");
}

#[test]
fn tab_shows_the_button_that_return_presses() {
    let (ui, window) = opened();
    // Cancel is in the left half of the window and Confirm in the right.
    let halves = |pixels: Vec<slint::Rgb8Pixel>| {
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for row in pixels.chunks(WIDTH) {
            left.extend_from_slice(&row[..WIDTH / 2]);
            right.extend_from_slice(&row[WIDTH / 2..]);
        }
        (left, right)
    };
    let (cancel, confirm) = halves(drawn(&window));

    press(&ui, Key::Tab);
    let (_, confirm_now) = halves(drawn(&window));
    assert!(confirm_now != confirm, "Confirm shows the focus");

    press(&ui, Key::Tab);
    let (cancel_now, confirm_now) = halves(drawn(&window));
    assert!(cancel_now != cancel, "Cancel shows the focus");
    assert!(confirm_now == confirm, "and Confirm no longer does");

    press(&ui, Key::Tab);
    press(&ui, Key::Return);
    assert_eq!((ui.get_confirmed(), ui.get_cancelled()), (1, 0));
}
