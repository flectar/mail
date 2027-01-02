//! The certificate panel's buttons sit side by side on a desktop and stack
//! on a phone, Don't trust first, each as wide as the panel and at least a
//! touch target tall, with labels that wrap and keep off the button's edges.
//! Its path names a root only where the path reaches one, whatever an issuer
//! reads as. Tab and screen readers reach Don't trust before Trust.

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{ComplexText, Orientation};
use i_slint_core::lengths::{LogicalLength, LogicalRect};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { CertificatePathEnd, CertificatePathRow, CertificateTrust, CertificateTrustPanel, UntrustedCertificate } from "../ui/certificate-trust.slint";
    import { Button } from "../ui/components/button.slint";
    export { CertificatePathEnd, CertificatePathRow, CertificateTrust, UntrustedCertificate }

    export component TrustLayoutHarness inherits Window {
        in property <bool> compact;

        VerticalLayout {
            alignment: start;
            padding: 12px;
            if CertificateTrust.pending : CertificateTrustPanel {
                compact: root.compact;
            }
            // Something to Tab on to after the panel, so the order of its
            // buttons shows: with only those two, Tab cycles between them
            // whichever comes first.
            Button {
                text: "After";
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

/// The element whose accessible label is exactly `label`.
fn labelled(ui: &TrustLayoutHarness, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Where the element labelled `label` is in the window.
fn bounds(ui: &TrustLayoutHarness, label: &str) -> LogicalRect {
    let item = labelled(ui, label).unwrap_or_else(|| panic!("{label} is shown"));
    let geometry = item.geometry();
    LogicalRect::new(item.map_to_window(geometry.origin), geometry.size)
}

/// How tall the lines are that the label of the button `label` takes.
fn lines_height(ui: &TrustLayoutHarness, label: &str) -> f32 {
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let button = labelled(ui, label).unwrap_or_else(|| panic!("{label} is shown"));
    button
        .visit_descendants(|item| {
            let is_label = item
                .downcast::<ComplexText>()
                .is_some_and(|text| text.as_pin_ref().text() == label);
            if !is_label {
                return ControlFlow::Continue(());
            }
            let width = item.geometry().width();
            let tree = item.borrow();
            let needs = tree
                .as_ref()
                .layout_info(Orientation::Vertical, width, &adapter, item);
            ControlFlow::Break(needs.preferred)
        })
        .unwrap_or_else(|| panic!("the button {label} has its label"))
}

/// The accessible label of the element that holds the keyboard focus.
fn focused(ui: &TrustLayoutHarness) -> Option<String> {
    let mut current = WindowInner::from_pub(ui.window())
        .focus_item
        .borrow()
        .upgrade();
    while let Some(item) = current {
        if let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
            && !label.is_empty()
        {
            return Some(label.to_string());
        }
        current = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    None
}

fn press(ui: &TrustLayoutHarness, key: Key) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn row(subject: &str, issuer: &str, is_root: bool) -> CertificatePathRow {
    CertificatePathRow {
        subject: subject.into(),
        issuer: issuer.into(),
        is_root,
    }
}

fn certificate(
    path: Vec<CertificatePathRow>,
    path_end: CertificatePathEnd,
) -> UntrustedCertificate {
    UntrustedCertificate {
        protocol: "IMAP".into(),
        host: "mail.school.example".into(),
        port: 993,
        names: "*.provider.example".into(),
        issuer: "Example TLS CA".into(),
        fingerprint: "AB:CD".into(),
        path: ModelRc::new(VecModel::from(path)),
        path_end,
        ..Default::default()
    }
}

const TRUST: &str = "Trust this certificate";
const DONT_TRUST: &str = "Don't trust";
const AFTER: &str = "After";

#[test]
fn the_buttons_stack_on_a_phone_and_the_path_names_only_real_roots() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = TrustLayoutHarness::new().unwrap();
    ui.show().unwrap();
    let draw = |width: u32, height: u32| {
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        slint::platform::update_timers_and_animations();
        let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
        ui.window().request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
    };
    let trust = ui.global::<CertificateTrust>();
    // The panel opens on Don't trust, Tab goes on to Trust and then past
    // the panel, and Shift+Tab comes back the same way, in the order they
    // are drawn.
    let assert_focus_order = |ui: &TrustLayoutHarness, case: &str| {
        let size = ui.window().size();
        trust.set_pending(false);
        draw(size.width, size.height);
        trust.set_pending(true);
        draw(size.width, size.height);
        assert_eq!(focused(ui).as_deref(), Some(DONT_TRUST), "{case}");
        press(ui, Key::Tab);
        assert_eq!(focused(ui).as_deref(), Some(TRUST), "{case}");
        press(ui, Key::Tab);
        assert_eq!(focused(ui).as_deref(), Some(AFTER), "{case}");
        press(ui, Key::Backtab);
        assert_eq!(focused(ui).as_deref(), Some(TRUST), "{case}");
        press(ui, Key::Backtab);
        assert_eq!(focused(ui).as_deref(), Some(DONT_TRUST), "{case}");
    };
    trust.set_certificate(certificate(
        vec![row("server", "Example TLS CA", false)],
        CertificatePathEnd::NotFound,
    ));
    trust.set_pending(true);

    // A desktop: one row at the panel's end, Don't trust on the left.
    ui.set_compact(false);
    draw(640, 700);
    let (yes, no) = (bounds(&ui, TRUST), bounds(&ui, DONT_TRUST));
    assert_eq!(yes.origin.y, no.origin.y, "side by side on a desktop");
    assert!(no.max_x() <= yes.origin.x, "Don't trust comes first");
    assert_focus_order(&ui, "640 px wide");

    // Phones, the smallest included, and one with large text whose labels
    // need more than a line.
    for (width, font_size) in [(390, None), (320, None), (320, Some(30.0))] {
        WindowInner::from_pub(ui.window())
            .context()
            .set_platform_default_font_size(font_size.map(LogicalLength::new));
        ui.set_compact(true);
        draw(width, 1400);
        let case = format!("{width} px wide, font {font_size:?}");
        let (yes, no) = (bounds(&ui, TRUST), bounds(&ui, DONT_TRUST));
        assert!(no.max_y() <= yes.origin.y, "Don't trust is first at {case}");
        assert_eq!(
            yes.size.width, no.size.width,
            "as wide as each other at {case}"
        );
        // The panel's padding and the harness's on either side.
        let inner = width as f32 - 2.0 * 12.0 - 2.0 * 12.0 - 2.0;
        assert!(
            no.size.width >= inner - 1.0 && no.max_x() <= width as f32,
            "as wide as the panel at {case}: {no:?} for {inner}"
        );
        for button in [yes, no] {
            assert!(
                button.size.height >= 44.0,
                "a touch target at {case}: {button:?}"
            );
        }
        if font_size.is_none() {
            assert_focus_order(&ui, &case);
        }
        if font_size.is_some() {
            assert!(
                yes.size.height > 44.0,
                "the long label wraps onto more lines at {case}: {yes:?}"
            );
            let lines = lines_height(&ui, TRUST);
            assert!(
                yes.size.height >= lines + 7.5,
                "the lines have room at {case}: {lines} in {yes:?}"
            );
        }
    }
    WindowInner::from_pub(ui.window())
        .context()
        .set_platform_default_font_size(None);

    // An issuer that reads as empty makes no root: with no path, the
    // server's certificate is shown by its name alone.
    trust.set_certificate(certificate(
        vec![row("server", "", false)],
        CertificatePathEnd::NotFound,
    ));
    draw(640, 900);
    assert!(
        labelled(&ui, "server").is_some(),
        "the certificate is shown"
    );
    assert!(labelled(&ui, "server, a certificate imported for this account").is_none());
    assert!(labelled(&ui, "The rest of the path couldn't be shown.").is_some());
    // On a path to a root, the root alone is named so, not an intermediate
    // whose issuer reads as empty.
    for (path_end, root) in [
        (
            CertificatePathEnd::Bundled,
            "Root, a root built into the app",
        ),
        (
            CertificatePathEnd::Imported,
            "Root, a certificate imported for this account",
        ),
    ] {
        trust.set_certificate(certificate(
            vec![
                row("server", "CA", false),
                row("CA", "", false),
                row("Root", "", true),
            ],
            path_end,
        ));
        draw(640, 900);
        assert!(
            labelled(&ui, "server, issued by CA").is_some(),
            "{path_end:?}"
        );
        assert!(labelled(&ui, "CA").is_some(), "{path_end:?}");
        assert!(labelled(&ui, root).is_some(), "{path_end:?}");
        assert!(labelled(&ui, "CA, a root built into the app").is_none());
        assert!(labelled(&ui, "CA, a certificate imported for this account").is_none());
        assert!(labelled(&ui, "The rest of the path couldn't be shown.").is_none());
    }
}
