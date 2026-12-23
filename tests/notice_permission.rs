//! The notice that asks the user to let the app send a Microsoft account's
//! mail (src/undo/permission.rs), on a computer and on a phone.
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::RefCell, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { NoticeToast } from "../ui/components/notice-toast.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { Notice } from "../ui/notice.slint";

    export component NoticeHarness inherits Window {
        in property <bool> dark;
        in property <string> text;
        out property <length> toast-height: toast.height;
        background: AppTheme.surface;
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }

        // As the main window places it.
        toast := NoticeToast {
            text: root.text;
            width: min(parent.width - 32px, min(560px, max(320px, self.preferred-width)));
            x: (parent.width - self.width) / 2;
            y: parent.height - self.height - 20px;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Renders the window; writes a PNG when `FLECTAR_NOTICE_SNAPSHOTS` names a
/// directory, for reviewing layout changes.
fn render(window: &MinimalSoftwareWindow, width: u32, height: u32, name: &str) {
    let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
    }
    if let Some(directory) = std::env::var_os("FLECTAR_NOTICE_SNAPSHOTS") {
        let bytes = pixels
            .iter()
            .flat_map(|pixel| [pixel.r, pixel.g, pixel.b])
            .collect::<Vec<_>>();
        image::RgbImage::from_raw(width, height, bytes)
            .unwrap()
            .save(std::path::Path::new(&directory).join(format!("{name}.png")))
            .unwrap();
    }
}

fn click(ui: &NoticeHarness, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        },
        WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        },
    ] {
        ui.window().dispatch_event(event);
    }
}

#[test]
fn the_permission_notice_fits_and_its_buttons_answer() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = NoticeHarness::new().unwrap();
    let notice = ui.global::<Notice>();
    let pressed = Rc::new(RefCell::new(Vec::new()));
    let acted = Rc::clone(&pressed);
    notice.on_act(move || acted.borrow_mut().push("act"));
    let closed = Rc::clone(&pressed);
    notice.on_dismiss(move || closed.borrow_mut().push("close"));
    ui.show().unwrap();

    for (name, action, text) in [
        (
            "send",
            "allow-send",
            "Microsoft blocked SMTP for megan.bowen@\u{200b}contoso.example. Allow Flectar Mail to send queued messages through Microsoft Graph?",
        ),
        (
            "upload",
            "allow-send",
            "Large attachments from megan.bowen@\u{200b}contoso.example need a draft in Microsoft 365. Allow Flectar Mail to read, write and send mail?",
        ),
        (
            "browser",
            "cancel-allow",
            "Finish signing in to megan.bowen@\u{200b}contoso.example in your browser to send your queued mail.",
        ),
        (
            "denied",
            "allow-send",
            "Microsoft did not grant permission for megan.bowen@\u{200b}contoso.example. Try again or contact your administrator.",
        ),
    ] {
        notice.set_action(action.into());
        ui.set_text(text.into());
        for (width, height, size) in [(1000_u32, 240_u32, "desktop"), (360, 260, "phone")] {
            ui.window()
                .set_size(slint::PhysicalSize::new(width, height));
            for dark in [false, true] {
                ui.set_dark(dark);
                let theme = if dark { "dark" } else { "light" };
                render(&window, width, height, &format!("{name}-{size}-{theme}"));
            }
            let toast = ui.get_toast_height();
            assert!(toast < 180.0, "{action} on a {size} is {toast} high");
            // Close is at the notice's right end, and the button beside it.
            let right = (width as f32 + (width as f32 - 32.0).min(560.0)) / 2.0;
            // Both stay level with the first line of a long text.
            let level = height as f32 - 20.0 - toast + 24.0;
            click(&ui, right - 22.0, level);
            click(&ui, right - 72.0, level);
            assert_eq!(pressed.take(), ["close", "act"], "{action} on a {size}");
        }
    }
}
