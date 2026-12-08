//! Settings → AI agents: "Attach files" is a switch of its own, under "Write
//! drafts", and it works only while agents can write drafts.

use flectar_mail::{AccountRow, AgentAccess, AppWindow, MotionSettings};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{AccessibleRole, ScrollBehavior};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The switch whose accessible label is exactly `label`, scrolled into view.
/// The settings page scrolls, and the switches of agents are low on it. The
/// title of a row has the same label, thus the role must be a switch.
fn switch(app: &AppWindow, label: &str) -> ItemRc {
    let inner = WindowInner::from_pub(app.window());
    let item = ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::Switch
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("no switch labelled {label:?}"));
    item.try_scroll_into_visible(ScrollBehavior::Instant);
    item
}

fn enabled(item: &ItemRc) -> bool {
    item.accessible_string_property(AccessibleStringProperty::Enabled)
        .as_deref()
        != Some("false")
}

#[test]
fn attach_files_is_a_switch_that_follows_write_drafts() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window().set_size(slint::PhysicalSize::new(1320, 1700));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    // Without an account, the app shows its first screen, not Settings.
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        ..Default::default()
    }])));
    let access = app.global::<AgentAccess>();
    access.set_available(true);
    access.set_enabled(true);
    let changes = Rc::new(RefCell::new(Vec::new()));
    let log = changes.clone();
    access.on_set_can_attach_files(move |allowed| log.borrow_mut().push(allowed));
    app.show().unwrap();
    let size = app.window().size();
    let draw = || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    };
    app.invoke_open_settings();
    app.set_settings_tab("Agents".into());
    draw();

    // The switch starts off in the page, and is closed while agents cannot
    // write drafts.
    let attach = switch(&app, "Attach files");
    draw();
    assert!(attach.is_visible(), "the switch is not on the page");
    assert!(!access.get_can_attach_files());
    assert!(!enabled(&attach));
    attach.accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(changes.borrow().is_empty(), "a closed switch changed");

    access.set_can_write_drafts(true);
    draw();
    let attach = switch(&app, "Attach files");
    draw();
    assert!(attach.is_visible(), "the switch is not on the page");
    assert!(enabled(&attach));
    attach.accessible_action(&AccessibilityAction::Default);
    draw();
    assert_eq!(*changes.borrow(), [true]);
    assert!(access.get_can_attach_files());

    // For a look at the page: FLECTAR_SCREENSHOT_DIR=<folder>.
    if let Some(folder) = std::env::var_os("FLECTAR_SCREENSHOT_DIR") {
        for theme in ["light", "dark"] {
            app.set_theme_mode(theme.into());
            draw();
            let pixels = draw();
            let bytes = pixels
                .iter()
                .flat_map(|pixel| [pixel.r, pixel.g, pixel.b])
                .collect::<Vec<_>>();
            image::RgbImage::from_raw(size.width, size.height, bytes)
                .unwrap()
                .save(std::path::Path::new(&folder).join(format!("agent-access-{theme}.png")))
                .unwrap();
        }
    }
    app.hide().unwrap();
}
