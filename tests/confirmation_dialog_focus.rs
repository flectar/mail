//! A confirmation dialog takes the keyboard focus when it opens, also when
//! `if` creates it already open, as the app's dialogs are. Escape and Return
//! then reach the dialog rather than whatever opened it behind the scrim.
//! Stacked, its buttons go from the one that confirms down to Cancel, on
//! screen, for screen readers and for Tab alike. Tab shows which button
//! Return presses.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ConfirmationDialog } from "../ui/components/confirmation-dialog.slint";
    export { MotionSettings } from "../ui/design-system.slint";

    export component DialogHarness inherits Window {
        in-out property <bool> open;
        in-out property <int> cancelled;
        in-out property <int> confirmed;
        in-out property <int> alternative-confirmed;
        in property <string> alternative;
        in property <bool> alternative-first;
        preferred-width: 400px;
        preferred-height: 480px;

        if root.open : ConfirmationDialog {
            width: parent.width;
            height: parent.height;
            open <=> root.open;
            title: "Delete the message?";
            confirm-label: "Delete this event";
            alternative-label: root.alternative;
            alternative-first: root.alternative-first;
            cancel-label: "Keep event";
            cancelled => { root.cancelled += 1; }
            confirmed => { root.confirmed += 1; }
            alternative-confirmed => { root.alternative-confirmed += 1; }
        }
    }
}

const WIDTH: usize = 400;
// Tall enough for the whole stack of three, which a shorter window scrolls.
const HEIGHT: usize = 480;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

const LABELS: [&str; 3] = ["Delete this event", "Delete all events", "Keep event"];

/// The window and the harness in it, which one test shares, since Slint's
/// platform is set once per thread.
fn harness() -> (Rc<MinimalSoftwareWindow>, DialogHarness) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = DialogHarness::new().unwrap();
    ui.show().unwrap();
    (window, ui)
}

/// Opens the dialog in a window `width` wide and draws it, which creates it.
fn open(window: &MinimalSoftwareWindow, ui: &DialogHarness, width: usize) {
    ui.window()
        .set_size(slint::PhysicalSize::new(width as u32, HEIGHT as u32));
    ui.set_open(true);
    drawn(window, width);
}

/// The pixels of the window, which is `width` wide.
fn drawn(window: &MinimalSoftwareWindow, width: usize) -> Vec<slint::Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![slint::Rgb8Pixel::default(); width * HEIGHT];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width);
    });
    pixels
}

fn press(ui: &DialogHarness, key: slint::platform::Key) {
    let text: slint::SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

/// The dialog's buttons as screen readers meet them, each with its top.
fn buttons(ui: &DialogHarness) -> Vec<(String, f32)> {
    let inner = WindowInner::from_pub(ui.window());
    let mut found: Vec<(String, f32)> = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
            && LABELS.contains(&label.as_str())
            && item.is_visible()
            && found.last().is_none_or(|(last, _)| last != label.as_str())
        {
            let top = item.map_to_window(item.geometry().origin).y;
            found.push((label.to_string(), top));
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

#[test]
fn a_dialog_created_open_takes_the_focus_and_stacks_its_buttons_in_order() {
    let (window, ui) = harness();

    // The window creates the dialog, already open, when it next draws.
    open(&window, &ui, WIDTH);
    press(&ui, slint::platform::Key::Escape);
    assert_eq!(ui.get_cancelled(), 1, "Escape reaches the dialog");
    assert!(!ui.get_open(), "and closes it");

    // Three buttons stack in a panel narrower than 420 px, the one that
    // confirms on top and Cancel at the bottom, and screen readers read them
    // in that order.
    ui.set_alternative(LABELS[1].into());
    open(&window, &ui, WIDTH);
    let stacked = buttons(&ui);
    let labels: Vec<&str> = stacked.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(labels, LABELS, "stacked buttons in reading order");
    assert!(
        stacked.is_sorted_by(|above, below| above.1 < below.1),
        "the stack goes top to bottom in that order: {stacked:?}",
    );
    // Cancel is chosen first, and Tab goes on to the top of the stack.
    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(
        ui.get_confirmed(),
        1,
        "Tab from Cancel goes to the top button"
    );
    open(&window, &ui, WIDTH);
    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(ui.get_alternative_confirmed(), 1, "and then down the stack");
    // Shift+Tab goes back up, from Cancel to the one above it.
    open(&window, &ui, WIDTH);
    press(&ui, slint::platform::Key::Backtab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(
        ui.get_alternative_confirmed(),
        2,
        "Shift+Tab goes up the stack"
    );

    // A wide panel puts them in a row that ends with the one that confirms,
    // and Tab goes along it.
    open(&window, &ui, 800);
    let row = buttons(&ui);
    let labels: Vec<&str> = row.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(
        labels,
        [LABELS[2], LABELS[1], LABELS[0]],
        "a row in reading order"
    );
    assert!(
        row.iter().all(|(_, top)| (top - row[0].1).abs() < 0.5),
        "the row is one line: {row:?}",
    );
    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(
        ui.get_alternative_confirmed(),
        3,
        "Tab from Cancel goes along the row"
    );

    // A warning puts the alternative, its safe way on, on top and the risky
    // confirming button just above Cancel. Cancel is still chosen first, Tab
    // goes to the top and Shift+Tab to the risky one.
    ui.set_alternative_first(true);
    open(&window, &ui, WIDTH);
    let warning = buttons(&ui);
    let labels: Vec<&str> = warning.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(
        labels,
        [LABELS[1], LABELS[0], LABELS[2]],
        "the warning's stack in reading order"
    );
    assert!(
        warning.is_sorted_by(|above, below| above.1 < below.1),
        "the warning's stack goes top to bottom in that order: {warning:?}",
    );
    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(
        ui.get_alternative_confirmed(),
        4,
        "Tab from Cancel goes to the safe choice on top"
    );
    open(&window, &ui, WIDTH);
    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(ui.get_confirmed(), 2, "and then down to the risky one");
    open(&window, &ui, WIDTH);
    press(&ui, slint::platform::Key::Backtab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(
        ui.get_confirmed(),
        3,
        "Shift+Tab from Cancel goes up to the risky one"
    );
    open(&window, &ui, WIDTH);
    press(&ui, slint::platform::Key::Return);
    assert_eq!(ui.get_cancelled(), 2, "Return alone still cancels");
}

#[test]
fn tab_shows_the_button_that_return_presses() {
    let (window, ui) = harness();
    ui.global::<MotionSettings>().set_enabled(false);
    open(&window, &ui, WIDTH);
    // Two buttons share a row at this width, Cancel in the left half of the
    // window and the one that confirms in the right.
    let halves = || {
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for row in drawn(&window, WIDTH).chunks(WIDTH) {
            left.extend_from_slice(&row[..WIDTH / 2]);
            right.extend_from_slice(&row[WIDTH / 2..]);
        }
        (left, right)
    };
    let (cancel, confirm) = halves();

    press(&ui, slint::platform::Key::Tab);
    let (_, confirm_now) = halves();
    assert!(
        confirm_now != confirm,
        "the button that confirms shows the focus"
    );

    press(&ui, slint::platform::Key::Tab);
    let (cancel_now, confirm_now) = halves();
    assert!(cancel_now != cancel, "Cancel shows the focus");
    assert!(confirm_now == confirm, "and the other no longer does");

    press(&ui, slint::platform::Key::Tab);
    press(&ui, slint::platform::Key::Return);
    assert_eq!((ui.get_confirmed(), ui.get_cancelled()), (1, 0));
}
