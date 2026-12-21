//! The older encryption offer on a phone stacks its buttons at full width,
//! the choice first and Cancel last, each at least a touch target tall. On a
//! wider form they stay in one row at the end.

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::LogicalRect;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { OlderEncryption, OlderEncryptionPanel } from "../ui/older-encryption.slint";
    import { AppTheme } from "../ui/design-system.slint";

    export component PanelHarness inherits Window {
        in-out property <bool> compact;
        in-out property <bool> pending <=> OlderEncryption.pending;
        background: AppTheme.page-bg;

        VerticalLayout {
            padding: 16px;
            alignment: start;
            if OlderEncryption.pending : OlderEncryptionPanel {
                compact: root.compact;
            }
        }

        init => {
            OlderEncryption.server = { host: "mail.example.com", port: 993 };
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn show(
    window: &Rc<MinimalSoftwareWindow>,
    compact: bool,
    width: u32,
    height: u32,
) -> PanelHarness {
    let ui = PanelHarness::new().unwrap();
    ui.set_compact(compact);
    ui.window()
        .set_size(slint::PhysicalSize::new(width, height));
    ui.set_pending(true);
    ui.show().unwrap();
    render(
        window,
        if compact {
            "older-encryption-phone"
        } else {
            "older-encryption-desktop"
        },
    );
    ui
}

/// Draws the window, and saves it when FLECTAR_OLDER_ENCRYPTION_SCREENSHOT_DIR
/// names a folder.
fn render(window: &Rc<MinimalSoftwareWindow>, name: &str) {
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        let size = window.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        renderer.render(&mut pixels, size.width as usize);
        if let Some(directory) = std::env::var_os("FLECTAR_OLDER_ENCRYPTION_SCREENSHOT_DIR") {
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory).unwrap();
            let bytes: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            image::save_buffer(
                directory.join(format!("{name}.png")),
                &bytes,
                size.width,
                size.height,
                image::ColorType::Rgb8,
            )
            .unwrap();
        }
    });
}

/// Where the shown element labelled `label` sits in the window.
fn place(window: &slint::Window, label: &str) -> LogicalRect {
    let inner = WindowInner::from_pub(window);
    let item: ItemRc = ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.is_visible()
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
        .unwrap_or_else(|| panic!("no shown element labelled {label:?}"));
    let geometry = item.geometry();
    LogicalRect::new(item.map_to_window(geometry.origin), geometry.size)
}

#[test]
fn buttons_stack_on_a_phone_and_share_a_row_on_a_desktop() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();

    let ui = show(&window, true, 360, 720);
    let allow = place(ui.window(), "Allow for this server");
    let cancel = place(ui.window(), "Cancel");
    assert!(
        allow.max_y() <= cancel.min_y(),
        "the choice comes first: {allow:?} {cancel:?}"
    );
    for button in [allow, cancel] {
        assert!(button.height() >= 44.0, "a touch target tall: {button:?}");
        // The window's padding and the panel's leave 28 px on each side.
        assert!(
            (button.width() - (360.0 - 2.0 * 28.0)).abs() < 1.0,
            "full width: {button:?}"
        );
    }
    ui.hide().unwrap();
    drop(ui);

    // Narrower than the label: it wraps onto a second line, and the button
    // grows to fit it rather than cutting it.
    let ui = show(&window, true, 160, 720);
    let allow = place(ui.window(), "Allow for this server");
    assert!(
        allow.height() > 44.0,
        "the label wraps inside the button: {allow:?}"
    );
    ui.hide().unwrap();
    drop(ui);

    let ui = show(&window, false, 760, 400);
    let allow = place(ui.window(), "Allow for this server");
    let cancel = place(ui.window(), "Cancel");
    assert_eq!(allow.min_y(), cancel.min_y(), "one row");
    assert!(allow.max_x() < cancel.min_x(), "Cancel last");
    assert!(
        (cancel.max_x() - (760.0 - 28.0)).abs() < 1.0,
        "at the end: {cancel:?}"
    );
}
