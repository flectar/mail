//! Settings → Accounts: a Gmail account has the "Instant updates" switch, as
//! IMAP and JMAP accounts have (#677). The switch saves the account's push
//! setting. A POP3 account has no switch, because POP3 servers do not push.

use flectar_mail::{AccountRow, AppWindow, MotionSettings};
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

/// The visible switch whose accessible label is exactly `label`, scrolled
/// into view. The title of a row has the same label, thus the role must be a
/// switch.
fn switch(app: &AppWindow, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    let item = ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::Switch
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(label)
            && item.is_visible()
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })?;
    item.try_scroll_into_visible(ScrollBehavior::Instant);
    Some(item)
}

fn checked(item: &ItemRc) -> bool {
    item.accessible_string_property(AccessibleStringProperty::Checked)
        .as_deref()
        == Some("true")
}

fn account(mail_protocol: &str, email: &str) -> AccountRow {
    AccountRow {
        id: 1,
        email: email.into(),
        name: email.into(),
        default_name: email.into(),
        provider: mail_protocol.into(),
        mail_protocol: mail_protocol.into(),
        check_interval: "app".into(),
        push: true,
        incoming_security: "tls".into(),
        smtp_security: "tls".into(),
        server_timeout: "60".into(),
        download: "headers".into(),
        server_keeps_mail_days: -1,
        ..Default::default()
    }
}

#[test]
fn a_gmail_account_has_the_instant_updates_switch() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window().set_size(slint::PhysicalSize::new(1320, 1700));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = saved.clone();
    app.on_save_account_push(move |account, push| log.borrow_mut().push((account, push)));
    let show = |row: AccountRow| {
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![row])));
    };
    show(account("gmail", "me@gmail.example"));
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
    app.set_settings_tab("Accounts".into());
    draw();

    // The only account's card is open, and it shows the switch, on.
    let push = switch(&app, "Instant updates").expect("no Instant updates switch for Gmail");
    draw();
    assert!(push.is_visible(), "the switch is not on the page");
    assert!(checked(&push));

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
            let name = format!("gmail-instant-updates-{theme}.png");
            image::RgbImage::from_raw(size.width, size.height, bytes)
                .unwrap()
                .save(std::path::Path::new(&folder).join(name))
                .unwrap();
        }
    }

    // The user turns it off: the account saves push off.
    push.accessible_action(&AccessibilityAction::Default);
    draw();
    assert_eq!(*saved.borrow(), [(1, false)]);

    // An account that checks only when asked shows the switch off and closed.
    show(AccountRow {
        check_interval: "manual".into(),
        ..account("gmail", "me@gmail.example")
    });
    draw();
    let push = switch(&app, "Instant updates").expect("no Instant updates switch for Gmail");
    assert!(!checked(&push));
    assert_eq!(
        push.accessible_string_property(AccessibleStringProperty::Enabled)
            .as_deref(),
        Some("false")
    );

    // A POP3 account has no switch.
    show(account("pop3", "me@pop.example"));
    draw();
    assert!(switch(&app, "Instant updates").is_none());
    app.hide().unwrap();
}
