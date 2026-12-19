//! On a phone a confirmation dialog stacks its buttons. Each is at least a
//! touch target tall, and a long label wraps onto more lines rather than
//! losing its end, which on the link warning is the site the link opens.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::ops::ControlFlow;
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ConfirmationDialog } from "../ui/components/confirmation-dialog.slint";
    import { LayoutMetrics } from "../ui/design-system.slint";

    export component DialogHarness inherits Window {
        in property <bool> link-warning;
        out property <length> touch-target: LayoutMetrics.touch-target;
        preferred-width: 390px;
        preferred-height: 844px;

        // The link warning's buttons, with a long site name.
        if root.link-warning : ConfirmationDialog {
            width: parent.width;
            height: parent.height;
            open: true;
            title: "This link goes to another site";
            alternative-label: "Go to example-bank.com";
            confirm-label: "Go to account-security-check.example-bank-login.example anyway";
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

const WIDTH: usize = 390;
const HEIGHT: usize = 844;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The dialog at phone size, drawn once so that it lays out.
fn phone(link_warning: bool) -> DialogHarness {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = DialogHarness::new().unwrap();
    ui.set_link_warning(link_warning);
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    ui.show().unwrap();
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![slint::Rgb8Pixel::default(); WIDTH * HEIGHT];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, WIDTH);
    });
    ui
}

/// Each shown button, from the top, with its label, top and height.
fn buttons(ui: &DialogHarness) -> Vec<(String, f32, f32)> {
    let inner = WindowInner::from_pub(ui.window());
    let mut found = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::Button
            && item.is_visible()
            && let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
        {
            let top = item.map_to_window(item.geometry().origin).y;
            found.push((label.to_string(), top, item.geometry().height()));
        }
        ControlFlow::<()>::Continue(())
    });
    found.sort_by(|above, below| above.1.total_cmp(&below.1));
    found
}

/// Checks that the buttons are `labels` from the top, each at least a touch
/// target tall and clear of the next one.
fn assert_touch_sized(ui: &DialogHarness, labels: &[&str]) -> Vec<(String, f32, f32)> {
    let found = buttons(ui);
    let read: Vec<&str> = found.iter().map(|(label, ..)| label.as_str()).collect();
    assert_eq!(read, labels, "the stacked buttons from the top");
    let touch_target = ui.get_touch_target();
    for (label, _, height) in &found {
        assert!(
            *height >= touch_target,
            "{label} is {height} px tall, under the {touch_target} px touch target",
        );
    }
    for pair in found.windows(2) {
        assert!(
            pair[0].1 + pair[0].2 <= pair[1].1,
            "the buttons overlap: {found:?}",
        );
    }
    found
}

#[test]
fn the_link_warning_wraps_a_long_site_name_in_touch_sized_buttons() {
    let ui = phone(true);
    let found = assert_touch_sized(
        &ui,
        &[
            "Go to example-bank.com",
            "Go to account-security-check.example-bank-login.example anyway",
            "Cancel",
        ],
    );
    // The long label takes more than one line, and the button grows to fit
    // them, rather than cutting the label at the button's end.
    let touch_target = ui.get_touch_target();
    assert!(
        found[1].2 > touch_target,
        "the long label wraps onto a second line: {found:?}",
    );
    assert_eq!(found[0].2, touch_target, "a short label keeps one line");
}

#[test]
fn a_phone_dialog_stacks_touch_sized_buttons() {
    let ui = phone(false);
    assert_touch_sized(&ui, &["Delete", "Cancel"]);
}
