//! On a phone a confirmation dialog stacks its buttons. Each is at least a
//! touch target tall, and a long label wraps onto more lines and stays inside
//! its button, even a site's name with no place to break, which on the link
//! warning is the part the warning is about. A dialog too tall for its window
//! scrolls, so its buttons stay in reach, and Tab brings the one it chooses
//! into view.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::ops::ControlFlow;
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ConfirmationDialog } from "../ui/components/confirmation-dialog.slint";
    import { LayoutMetrics } from "../ui/design-system.slint";
    import { Typeface } from "../ui/typeface.slint";

    export component DialogHarness inherits Window {
        in property <bool> link-warning;
        in property <length> text-size: 14px;
        out property <length> touch-target: LayoutMetrics.touch-target;
        // The look's own font, so the lines fall as in the app.
        default-font-family: Typeface.family;
        default-font-size: root.text-size;

        // The link warning's buttons, with a site's name of 60 letters and
        // no place to break.
        if root.link-warning : ConfirmationDialog {
            width: parent.width;
            height: parent.height;
            open: true;
            title: "This link goes to another site";
            description: "The link shows example-bank.com but opens accountverificationsecuritychecksigninportalexamplebankingab.com.";
            detail: "Some senders do this to see who clicks, and scams do it to pass for a site you trust.";
            alternative-label: "Go to example-bank.com";
            confirm-label: "Go to accountverificationsecuritychecksigninportalexamplebankingab.com anyway";
            alternative-first: true;
            stacked-buttons: true;
        }
        // An ordinary question, which a phone's narrow panel stacks.
        if !root.link-warning : ConfirmationDialog {
            width: parent.width;
            height: parent.height;
            open: true;
            title: "Delete the message?";
            confirm-label: "Delete";
        }
    }
}

const LONG_LABEL: &str =
    "Go to accountverificationsecuritychecksigninportalexamplebankingab.com anyway";
const LINK_WARNING: [&str; 3] = ["Go to example-bank.com", LONG_LABEL, "Cancel"];

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// A shown element: its label, left, top, width and height in the window.
#[derive(Debug)]
struct Shown {
    label: String,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// The dialog in a window of `width` by `height` with `text_size` text,
/// and a function that draws a frame of it, which lays it out.
fn phone(
    link_warning: bool,
    width: u32,
    height: u32,
    text_size: f32,
) -> (DialogHarness, impl Fn()) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = DialogHarness::new().unwrap();
    ui.set_link_warning(link_warning);
    ui.set_text_size(text_size);
    ui.window()
        .set_size(slint::PhysicalSize::new(width, height));
    ui.show().unwrap();
    let draw = move || {
        slint::platform::update_timers_and_animations();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
    };
    draw();
    (ui, draw)
}

/// Each shown element with the accessibility `role`, from the top.
fn shown(ui: &DialogHarness, role: AccessibleRole) -> Vec<Shown> {
    let inner = WindowInner::from_pub(ui.window());
    let mut found = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == role
            && item.is_visible()
            && let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
        {
            let origin = item.map_to_window(item.geometry().origin);
            found.push(Shown {
                label: label.to_string(),
                left: origin.x,
                top: origin.y,
                width: item.geometry().width(),
                height: item.geometry().height(),
            });
        }
        ControlFlow::<()>::Continue(())
    });
    found.sort_by(|above, below| above.top.total_cmp(&below.top));
    found
}

fn buttons(ui: &DialogHarness) -> Vec<Shown> {
    shown(ui, AccessibleRole::Button)
}

/// Checks that the buttons are `labels` from the top, each at least a touch
/// target tall and clear of the next one.
fn assert_touch_sized(ui: &DialogHarness, labels: &[&str]) -> Vec<Shown> {
    let found = buttons(ui);
    let read: Vec<&str> = found.iter().map(|button| button.label.as_str()).collect();
    assert_eq!(read, labels, "the stacked buttons from the top");
    let touch_target = ui.get_touch_target();
    for button in &found {
        assert!(
            button.height >= touch_target,
            "{} is {} px tall, under the {touch_target} px touch target",
            button.label,
            button.height,
        );
    }
    for pair in found.windows(2) {
        assert!(
            pair[0].top + pair[0].height <= pair[1].top,
            "the buttons overlap: {found:?}",
        );
    }
    found
}

#[test]
fn the_link_warning_keeps_a_long_site_name_inside_touch_sized_buttons() {
    let (ui, _draw) = phone(true, 390, 844, 14.0);
    let found = assert_touch_sized(&ui, &LINK_WARNING);
    // The long label takes more lines than the short one, and the button
    // grows to fit them.
    assert!(
        found[1].height > found[0].height,
        "the long label wraps onto more lines: {found:?}",
    );
    // Its text breaks inside the name rather than running out of the button.
    let button = &found[1];
    let texts = shown(&ui, AccessibleRole::Text);
    let label = texts
        .iter()
        .find(|text| text.label == LONG_LABEL)
        .expect("the long label is shown");
    assert!(
        label.left >= button.left - 0.5
            && label.left + label.width <= button.left + button.width + 0.5,
        "the label stays inside its button: {label:?} in {button:?}",
    );
}

#[test]
fn a_phone_dialog_stacks_touch_sized_buttons() {
    let (ui, _draw) = phone(false, 390, 844, 14.0);
    assert_touch_sized(&ui, &["Delete", "Cancel"]);
}

#[test]
fn large_text_keeps_the_link_warning_s_buttons_in_the_window() {
    // The largest text on a small phone: the texts scroll, and the buttons
    // stay in place.
    let (ui, _draw) = phone(true, 360, 640, 21.0);
    let found = assert_touch_sized(&ui, &LINK_WARNING);
    let cancel = found.last().unwrap();
    assert!(
        cancel.top + cancel.height <= 640.0,
        "Cancel ends inside the window: {cancel:?}",
    );
}

fn press(ui: &DialogHarness, key: slint::platform::Key) {
    let text: slint::SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn tab_scrolls_a_dialog_too_tall_for_its_window_to_the_button_it_chooses() {
    // A phone on its side at the largest text: even with its texts scrolled,
    // the dialog is taller than the window, so it scrolls as a whole.
    let (ui, draw) = phone(true, 640, 360, 21.0);
    let cancel_bottom = |ui: &DialogHarness| {
        let inner = WindowInner::from_pub(ui.window());
        ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                if item.accessible_role() == AccessibleRole::Button
                    && item
                        .accessible_string_property(AccessibleStringProperty::Label)
                        .as_deref()
                        == Some("Cancel")
                {
                    let top = item.map_to_window(item.geometry().origin).y;
                    ControlFlow::Break(top + item.geometry().height())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .expect("the dialog has Cancel")
    };
    assert!(
        cancel_bottom(&ui) > 360.0,
        "Cancel starts out of view, below the window",
    );

    // Tab goes down the stack from the top, and its third press chooses
    // Cancel at the bottom.
    for _ in 0..3 {
        press(&ui, slint::platform::Key::Tab);
        draw();
    }
    draw();
    let bottom = cancel_bottom(&ui);
    assert!(
        bottom <= 360.0 && bottom > 0.0,
        "Tab scrolls Cancel into view: its bottom is at {bottom}",
    );
}
