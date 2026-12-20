//! "Don't trust" takes the focus when the certificate panel appears, also
//! while the form behind it is still disabled. Return then declines the
//! certificate rather than reaching the next field.
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { CertificateTrust, CertificateTrustPanel } from "../ui/certificate-trust.slint";

    export component TrustHarness inherits Window {
        in-out property <bool> form-enabled;
        in-out property <bool> pending <=> CertificateTrust.pending;
        out property <bool> next-field-focused: next-field.has-focus;
        preferred-width: 600px;
        preferred-height: 700px;

        VerticalLayout {
            if CertificateTrust.pending : CertificateTrustPanel {
                enabled: root.form-enabled;
            }
            next-field := FocusScope {
                height: 32px;
            }
        }
    }
}

const WIDTH: usize = 600;
const HEIGHT: usize = 700;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn draw(ui: &TrustHarness, window: &MinimalSoftwareWindow) {
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![slint::Rgb8Pixel::default(); WIDTH * HEIGHT];
    ui.window().request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, WIDTH);
    });
}

fn press_return(ui: &TrustHarness) {
    let key: slint::SharedString = slint::platform::Key::Return.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key });
    slint::platform::update_timers_and_animations();
}

#[test]
fn dont_trust_takes_the_focus_while_the_form_is_disabled() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = TrustHarness::new().unwrap();
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    ui.show().unwrap();
    draw(&ui, &window);

    // The certificate arrives before the account setup has finished, so
    // the panel is created while the form is still disabled.
    ui.set_form_enabled(false);
    ui.set_pending(true);
    draw(&ui, &window);
    ui.set_form_enabled(true);
    draw(&ui, &window);

    assert!(!ui.get_next_field_focused(), "the focus stays in the panel");
    press_return(&ui);
    assert!(!ui.get_pending(), "Return declines the certificate");
}
