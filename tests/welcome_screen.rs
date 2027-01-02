//! The welcome screen shows until there is mail. Back closes what opens over
//! the welcome page, as its own Back or Cancel button does, and lets the app
//! go only from the welcome page itself.

use flectar_mail::{AccountDiscovery, AppIcon, AppWindow, MotionSettings, SyncUi, WindowChrome};
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{ClippedImage, ImageItem};
use i_slint_core::layout::Orientation;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, SharedString};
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
    let draw = move || {
        let size = window.size();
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

/// Activates the shown control labelled `label`, passing over texts with the
/// same words.
fn press(app: &AppWindow, label: &str) {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.is_visible()
                && item
                    .supported_accessibility_actions()
                    .contains(SupportedAccessibilityAction::Default)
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
        .unwrap_or_else(|| panic!("no shown control labelled {label:?}"))
        .accessible_action(&AccessibilityAction::Default);
}

const FORM: &str = "Connect a mail account";
const OTHER_PROVIDER: &str = "Connect another provider";
const SYNC: &str = "Sync with another device";
const JOIN: &str = "Connect this device";
const MICROSOFT: &str = "Continue with Outlook or Microsoft\u{a0}365";

// Click the actual artwork so a layout change can't silently move the
// pointer test off the marks and onto the button's background.
fn mark_centres(app: &AppWindow, label: &str) -> Vec<LogicalPosition> {
    let mut centres = Vec::new();
    let _ = shown(app, label).unwrap().visit_descendants::<()>(|item| {
        if item.is_visible()
            && (item.downcast::<ImageItem>().is_some() || item.downcast::<ClippedImage>().is_some())
        {
            let rect = item.geometry();
            let centre = item.map_to_window(rect.center());
            centres.push(LogicalPosition::new(centre.x, centre.y));
        }
        ControlFlow::Continue(())
    });
    centres
}

#[test]
fn provider_marks_share_their_rows_click_target() {
    let (app, draw) = welcome(1320, 800);
    app.global::<AppIcon>().set_platform("linux".into());
    app.set_microsoft_oauth_available(true);
    let calls = Rc::new(Cell::new(0));
    let received = calls.clone();
    app.on_start_oauth(move |provider| {
        assert_eq!(provider, "microsoft");
        received.set(received.get() + 1);
    });
    draw();
    let click = |position| {
        let button = PointerEventButton::Left;
        app.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        app.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        app.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        draw();
    };
    let microsoft = mark_centres(&app, MICROSOFT);
    assert_eq!(microsoft.len(), 2);
    for (index, position) in microsoft.into_iter().enumerate() {
        click(position);
        assert_eq!(calls.get(), index + 1);
    }
    let other = mark_centres(&app, OTHER_PROVIDER);
    assert_eq!(other.len(), 5);
    for position in other {
        click(position);
        assert!(shown(&app, FORM).is_some());
        assert!(app.invoke_navigate_back());
        draw();
    }
    assert_eq!(calls.get(), 2);
    app.hide().unwrap();
}

#[test]
fn provider_descriptions_identify_exchange_and_desktop_only_bridge() {
    let (app, draw) = welcome(390, 844);
    let description = |label| {
        shown(&app, label)
            .unwrap()
            .accessible_string_property(AccessibleStringProperty::Description)
            .unwrap()
    };
    app.set_microsoft_oauth_available(true);
    app.global::<AppIcon>().set_platform("linux".into());
    draw();
    assert_eq!(description(MICROSOFT), "Includes Exchange Online");
    let examples = description(OTHER_PROVIDER);
    assert!(examples.contains("Fastmail"));
    assert!(examples.contains("Proton via Bridge"));
    app.global::<AppIcon>().set_platform("android".into());
    draw();
    let mobile = description(OTHER_PROVIDER);
    assert!(mobile.contains("Fastmail"));
    assert!(!mobile.contains("Proton"));
    app.hide().unwrap();
}

#[test]
fn provider_buttons_route_once_and_wait_during_sign_in() {
    let (app, draw) = welcome(320, 640);
    let selected = Rc::new(std::cell::RefCell::new(Vec::new()));
    let record = selected.clone();
    app.on_start_oauth(move |provider| record.borrow_mut().push(provider.to_string()));
    app.set_google_oauth_available(true);
    app.set_microsoft_oauth_available(true);
    draw();
    press(&app, "Continue with Gmail");
    press(&app, MICROSOFT);
    assert_eq!(*selected.borrow(), ["gmail", "microsoft"]);
    app.set_oauth_in_progress(true);
    draw();
    assert!(shown(&app, MICROSOFT).is_none());
    assert!(shown(&app, OTHER_PROVIDER).is_none());
    assert!(shown(&app, "Cancel sign-in").is_some());
    app.set_oauth_in_progress(false);
    draw();
    press(&app, "Sign-in settings");
    draw();
    assert!(app.get_oauth_setup_open());
    app.hide().unwrap();
}

#[test]
fn missing_keys_open_gmail_app_password_or_microsoft_setup() {
    let (app, draw) = welcome(390, 844);
    let gmail = Rc::new(Cell::new(0));
    let count = gmail.clone();
    app.global::<AccountDiscovery>()
        .on_use_gmail_servers(move || count.set(count.get() + 1));
    press(&app, "Use a Gmail app password");
    draw();
    assert_eq!(gmail.get(), 1);
    assert!(shown(&app, "Connect Gmail").is_some());
    assert!(shown(&app, "IMAP").is_none());
    app.set_account_password("test-only".into());
    assert!(app.invoke_navigate_back());
    draw();
    assert!(app.get_account_password().is_empty());

    press(&app, "Set up Outlook or Microsoft\u{a0}365");
    draw();
    assert!(app.get_oauth_setup_open());
    assert!(shown(&app, "Microsoft sign-in needs an app key").is_some());
    assert!(app.invoke_navigate_back());
    draw();
    press(&app, OTHER_PROVIDER);
    draw();
    assert!(shown(&app, FORM).is_some());
    assert!(shown(&app, "IMAP").is_some());
    assert_eq!(gmail.get(), 1);
    app.hide().unwrap();
}

/// The window's own buttons are drawn over the page's top corners. The gear
/// stays clear of them on every system and at every width, also while the
/// page scrolls (#1276).
#[test]
fn the_settings_gear_stays_clear_of_the_window_buttons() {
    const GEAR: &str = "Sign-in settings";
    let (app, draw) = welcome(1024, 720);
    let chrome = app.global::<WindowChrome>();
    let names = |names: &[&str]| {
        ModelRc::from(
            names
                .iter()
                .map(|name| SharedString::from(*name))
                .collect::<Vec<_>>()
                .as_slice(),
        )
    };
    let none: &[&str] = &[];
    let all: &[&str] = &["close", "minimize", "maximize"];
    let bounds = |label: &str| {
        let item = shown(&app, label).unwrap_or_else(|| panic!("{label} isn't shown"));
        let mut bounds = item.geometry();
        bounds.origin = item.map_to_window(bounds.origin);
        bounds
    };
    let click = |x: f32, y: f32| {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            app.window().dispatch_event(event);
        }
        draw();
    };
    chrome.set_integrated(true);
    for (platform, leading, trailing) in [
        ("windows", none, none),
        ("linux", none, all),
        ("linux", all, none),
    ] {
        chrome.set_platform(platform.into());
        chrome.set_leading_controls(names(leading));
        chrome.set_trailing_controls(names(trailing));
        for (width, height) in [(1024, 720), (390, 844), (320, 480)] {
            app.window()
                .set_size(slint::PhysicalSize::new(width, height));
            // The page opens anew, scrolled to its top.
            app.set_startup_ready(false);
            draw();
            app.set_startup_ready(true);
            draw();
            draw();
            let case = format!("{platform}, buttons {leading:?} {trailing:?}, {width}x{height}");
            let gear = bounds(GEAR);
            let buttons = ["Minimize", "Maximize", "Close"].map(bounds);
            for button in &buttons {
                assert!(!gear.intersects(button), "{case}: {gear:?} {button:?}");
            }
            click(gear.center().x, gear.center().y);
            assert!(app.get_oauth_setup_open(), "{case}: the gear opens");
            app.set_oauth_setup_open(false);
            draw();

            // On its way out of view, the gear never lies under a button.
            for _ in 0..5 {
                app.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: LogicalPosition::new(width as f32 / 2.0, height as f32 - 40.0),
                    delta_x: 0.0,
                    delta_y: -20.0,
                });
                // The wheel's scroll is animated on the real clock.
                for _ in 0..200 {
                    draw();
                    if !app.window().has_active_animations() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                for button in &buttons {
                    // Windows takes these clicks itself, so what the page
                    // has there would get them only here.
                    if platform == "windows" {
                        click(button.center().x, button.center().y);
                        assert!(!app.get_oauth_setup_open(), "{case}: scrolled");
                    }
                }
            }
            if height == 480 {
                assert!(shown(&app, GEAR).is_none(), "{case}: the page scrolled");
            }
        }
    }
    app.hide().unwrap();
}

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

/// Two selectors share a row of the account form, so a long label wraps over
/// its own, and both selectors stay level.
#[test]
fn large_labels_show_whole_over_the_account_forms_selectors() {
    // High enough for the whole form, as what is scrolled away counts as hidden.
    let (app, draw) = welcome(360, 4000);
    app.set_interface_text_size(24.0);
    press(&app, OTHER_PROVIDER);
    draw();
    press(&app, "Advanced settings");
    draw();
    let adapter = WindowInner::from_pub(app.window()).window_adapter();
    for label in [
        "IMAP encryption",
        "SMTP encryption",
        "IMAP sign-in",
        "SMTP sign-in",
    ] {
        let text = shown(&app, label).expect(label);
        let size = text.geometry().size;
        let needs = |orientation, across| {
            let item = text.borrow();
            item.as_ref()
                .layout_info(orientation, across, &adapter, &text)
                .min
        };
        let (width, height) = (
            needs(Orientation::Horizontal, -1.0),
            needs(Orientation::Vertical, size.width),
        );
        assert!(size.width + 0.5 >= width, "{label} is {width} px wide");
        assert!(size.height + 0.5 >= height, "{label} is {height} px high");
    }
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
    press(&app, SYNC);
    draw();
    assert!(shown(&app, "Recovery code").is_some());
    press(&app, "Enter code");
    draw();
    assert_eq!(sync.get_join_method(), "code");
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
    press(&app, SYNC);
    draw();
    press(&app, "Recovery code");
    draw();
    assert!(shown(&app, "Use your recovery code").is_some());
    assert!(app.invoke_system_back_requested());
    draw();
    assert!(shown(&app, JOIN).is_none());
    assert!(!app.invoke_system_back_requested());
    app.hide().unwrap();
}
