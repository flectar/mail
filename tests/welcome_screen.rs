//! The welcome screen shows until there is mail. Back closes what opens over
//! the welcome page, as its own Back or Cancel button does, and lets the app
//! go only from the welcome page itself.

use flectar_mail::{AppWindow, MotionSettings, SyncUi};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The welcome screen of a first run, at `width` by `height`, and a function
/// that draws a frame of it.
fn welcome(width: u32, height: u32) -> (AppWindow, impl Fn()) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window()
        .set_size(slint::PhysicalSize::new(width, height));
    app.set_startup_ready(true);
    app.show().unwrap();
    let size = app.window().size();
    let draw = move || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            let width = size.width as usize;
            let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
            renderer.render(&mut pixels, width);
        });
    };
    draw();
    (app, draw)
}

/// The shown element whose accessible label is exactly `label`.
fn shown(app: &AppWindow, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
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
}

fn press(app: &AppWindow, label: &str) {
    shown(app, label)
        .unwrap_or_else(|| panic!("no shown element labelled {label:?}"))
        .accessible_action(&AccessibilityAction::Default);
}

const FORM: &str = "Connect a mail account";
const OTHER_PROVIDER: &str = "Connect another provider";
const JOIN: &str = "Connect this device";

/// On a phone, Back closes the account form, which keeps its place while the
/// account connects, and then lets the app go (#956).
#[test]
fn phone_back_closes_the_account_form_then_lets_the_app_go() {
    let (app, draw) = welcome(390, 844);
    press(&app, OTHER_PROVIDER);
    draw();
    assert!(shown(&app, FORM).is_some());

    app.set_account_setup_in_progress(true);
    assert!(app.invoke_navigate_back());
    draw();
    assert!(
        shown(&app, FORM).is_some(),
        "the form waits for its account, as its Back button does"
    );

    app.set_account_setup_in_progress(false);
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, FORM).is_none());
    assert!(shown(&app, OTHER_PROVIDER).is_some());
    assert!(
        !app.invoke_navigate_back(),
        "the welcome page lets the app go"
    );
    app.hide().unwrap();
}

/// On a desktop, a mouse's back button closes the account form too. The
/// window's own close button leaves it, as it leaves Settings.
#[test]
fn desktop_back_closes_the_account_form_but_the_close_button_does_not() {
    let (app, draw) = welcome(1320, 800);
    press(&app, OTHER_PROVIDER);
    draw();
    assert!(!app.invoke_system_back_requested());
    assert!(app.get_account_form_open());
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, FORM).is_none());
    assert!(shown(&app, OTHER_PROVIDER).is_some());
    app.hide().unwrap();
}

/// On a phone, Back closes Sign-in settings, which stay open while the keys
/// save, as they do for Escape, and the dialog that joins a sync, which stops
/// the pairing as its Cancel button does.
#[test]
fn phone_back_closes_the_welcome_screens_dialogs() {
    let (app, draw) = welcome(390, 844);
    press(&app, "Sign-in settings");
    draw();
    assert!(app.get_oauth_setup_open());
    app.set_oauth_settings_saving(true);
    assert!(app.invoke_navigate_back());
    assert!(
        app.get_oauth_setup_open(),
        "the keys being saved keep it open"
    );
    app.set_oauth_settings_saving(false);
    assert!(app.invoke_navigate_back());
    assert!(!app.get_oauth_setup_open());
    draw();

    let sync = app.global::<SyncUi>();
    let cancelled = Rc::new(Cell::new(0));
    let count = cancelled.clone();
    sync.on_cancel_pairing(move || count.set(count.get() + 1));
    press(&app, "Enter code");
    draw();
    assert!(shown(&app, JOIN).is_some());
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, JOIN).is_none());
    assert!(sync.get_dialog().is_empty());
    assert_eq!(cancelled.get(), 1, "closing stops the pairing");
    assert!(
        !app.invoke_navigate_back(),
        "the welcome page lets the app go"
    );
    app.hide().unwrap();
}

/// On a desktop, the window's own close button closes those dialogs first,
/// as it closes the import dialog.
#[test]
fn desktop_close_button_closes_the_welcome_screens_dialogs_first() {
    let (app, draw) = welcome(1320, 800);
    press(&app, "Sign-in settings");
    draw();
    assert!(app.invoke_system_back_requested());
    assert!(!app.get_oauth_setup_open());
    draw();
    press(&app, "Enter code");
    draw();
    assert!(app.invoke_system_back_requested());
    draw();
    assert!(shown(&app, JOIN).is_none());
    assert!(!app.invoke_system_back_requested());
    app.hide().unwrap();
}
