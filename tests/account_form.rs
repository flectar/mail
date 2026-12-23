//! The mail account form shows what it will submit: values reset or filled in
//! after the user typed reach the fields, and closing Settings closes the form.

use flectar_mail::{AppWindow, MotionSettings, UiDirection};
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Clip;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { SettingsDialog } from "../ui/dialogs/settings-dialog.slint";
    import { AccountRow } from "../ui/models.slint";

    export component AccountFormHarness inherits Window {
        preferred-width: 1320px;
        preferred-height: 800px;
        in-out property <bool> form-open: true;
        in-out property <string> email;
        in-out property <string> password;
        callback connect(string, string, string);

        SettingsDialog {
            width: parent.width;
            height: parent.height;
            settings_tab: "Accounts";
            account_form_open <=> root.form-open;
            account_email <=> root.email;
            account_password <=> root.password;
            account_protocol: "jmap";
            add_password_account(protocol, email, username, password, jmap-url, incoming-host, incoming-port, smtp-host, smtp-port) => {
                root.connect(protocol, email, password);
            }
        }
    }

    export component ImapFormHarness inherits Window {
        preferred-width: 1320px;
        preferred-height: 800px;
        in-out property <bool> sends-mail: true;
        callback connect(string, string);

        SettingsDialog {
            width: parent.width;
            height: parent.height;
            settings_tab: "Accounts";
            account_form_open: true;
            account_email: "me@example.com";
            account_password: "secret";
            account_protocol: "imap";
            incoming_host: "imap.example.com";
            account_sends_mail <=> root.sends-mail;
            add_password_account(protocol, email, username, password, jmap-url, incoming-host, incoming-port, smtp-host, smtp-port) => {
                root.connect(smtp-host, smtp-port);
            }
        }
    }

    export component EditAccountHarness inherits Window {
        preferred-width: 1320px;
        preferred-height: 800px;
        in-out property <int> edit-account: -1;
        in-out property <string> password;
        in-out property <bool> compact;
        callback connect(string, string);

        SettingsDialog {
            width: parent.width;
            height: parent.height;
            settings_tab: "Accounts";
            compact: root.compact;
            sign-in-account <=> root.edit-account;
            account_password <=> root.password;
            connected_accounts: [{
                id: 7,
                email: "me@example.com",
                provider: "generic",
                mail_protocol: "imap",
                username: "me",
                incoming_security: "tls",
                smtp_security: "tls",
                incoming_host: "imap.example.com",
                incoming_port: "993",
                smtp_host: "smtp.example.com",
                smtp_port: "465",
                incoming_login: "automatic",
                smtp_login: "automatic",
            }, {
                id: 8,
                email: "refused@example.com",
                provider: "generic",
                mail_protocol: "imap",
                username: "refused",
                status: "needs_reauth",
                incoming_security: "tls",
                smtp_security: "tls",
                incoming_host: "imap.example.com",
                incoming_port: "993",
                smtp_host: "smtp.example.com",
                smtp_port: "465",
                incoming_login: "automatic",
                smtp_login: "automatic",
            }];
            add_password_account(protocol, email, username, password, jmap-url, incoming-host, incoming-port, smtp-host, smtp-port) => {
                root.connect(email, password);
            }
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// The shown element whose accessible `property` is `value`.
fn shown(window: &slint::Window, property: AccessibleStringProperty, value: &str) -> ItemRc {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.is_visible()
                && item.accessible_string_property(property).as_deref() == Some(value)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("no shown element with {value:?}"))
}

/// Find the input by its accessible name, even after its hint disappears.
fn field(window: &slint::Window, label: &str) -> ItemRc {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
                && item
                    .accessible_string_property(AccessibleStringProperty::Value)
                    .is_some()
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("no shown field labelled {label:?}"))
}

/// Replaces the field's text the way typing does.
fn type_into(ui: &AccountFormHarness, label: &str, text: &str) {
    field(ui.window(), label).accessible_action(&AccessibilityAction::SetValue(text.into()));
}

fn shows(ui: &AccountFormHarness, label: &str) -> String {
    field(ui.window(), label)
        .accessible_string_property(AccessibleStringProperty::Value)
        .unwrap_or_default()
        .to_string()
}

fn press_connect(ui: &AccountFormHarness) {
    shown(
        ui.window(),
        AccessibleStringProperty::Label,
        "Connect account",
    )
    .accessible_action(&AccessibilityAction::Default);
}

/// Whether nothing hides `item` with `visible: false`. Scrolling the form
/// brings it into view, so lying past the scroll view's edge doesn't count.
fn reachable(item: &ItemRc) -> bool {
    let mut current = Some(item.clone());
    while let Some(ancestor) = current {
        if let Some(clip) = ancestor.downcast::<Clip>() {
            let clip = clip.as_pin_ref();
            if clip.is_visibility_clip() && clip.clip() {
                return false;
            }
        }
        current = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    true
}

/// Activates the reachable control labelled `label`, as assistive
/// technology does, passing over texts with the same words.
fn press(window: &slint::Window, label: &str) {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if reachable(item)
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
        .unwrap_or_else(|| panic!("no reachable control labelled {label:?}"))
        .accessible_action(&AccessibilityAction::Default);
}

/// Whether any reachable element reads `label`.
fn shows_label(window: &slint::Window, label: &str) -> bool {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if reachable(item)
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
}

const EMAIL: &str = "Email address";
const JMAP_PASSWORD: &str = "Password, app password, or API token";
const PASSWORD_HINT: &str = "Stored securely in your system keyring";
const KEEP_PASSWORD: &str = "Leave blank to keep the current one";

#[test]
fn onboarding_keeps_the_corrected_servers_and_ports_when_direction_changes() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window().set_size(slint::PhysicalSize::new(1240, 1100));
    app.set_startup_hydrated(true);
    app.set_startup_ready(true);
    app.set_account_form_open(true);
    app.set_account_email("ada@example.org".into());
    app.set_account_password("test".into());
    app.set_incoming_host("imap.example.org".into());
    app.set_incoming_port("993".into());
    app.set_smtp_host("".into());
    app.set_smtp_port("465".into());
    let calls = Rc::new(RefCell::new(Vec::new()));
    let submitted = calls.clone();
    app.on_add_password_account(move |protocol, _, _, _, _, imap, port, smtp, smtp_port| {
        submitted
            .borrow_mut()
            .push([protocol, imap, port, smtp, smtp_port].map(|s| s.to_string()));
    });
    app.show().unwrap();
    slint::platform::update_timers_and_animations();
    let window = app.window();
    let x = |item: &ItemRc| item.map_to_window(item.geometry().origin).x;
    for rtl in [false, true] {
        app.global::<UiDirection>().set_rtl(rtl);
        slint::platform::update_timers_and_animations();
        let host = field(window, "IMAP server");
        let port = field(window, "Port");
        assert_eq!(x(&host) > x(&port), rtl);
        assert_eq!(
            host.accessible_string_property(AccessibleStringProperty::Value)
                .as_deref(),
            Some("imap.example.org")
        );
        assert_eq!(
            port.accessible_string_property(AccessibleStringProperty::Value)
                .as_deref(),
            Some("993")
        );
    }

    press(window, "Connect account");
    assert!(calls.borrow().is_empty(), "the SMTP server is required");
    field(window, "SMTP server")
        .accessible_action(&AccessibilityAction::SetValue("smtp.example.org".into()));
    app.global::<UiDirection>().set_rtl(false);
    slint::platform::update_timers_and_animations();
    press(window, "Connect account");
    assert_eq!(
        calls.take(),
        [["imap", "imap.example.org", "993", "smtp.example.org", "465"]]
    );
    app.hide().unwrap();
}

#[test]
fn account_form_fields_follow_their_values() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = AccountFormHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.show().unwrap();
    let submitted = Rc::new(RefCell::new(Vec::new()));
    let recorded = submitted.clone();
    ui.on_connect(move |protocol, email, password| {
        recorded.borrow_mut().push((
            protocol.to_string(),
            email.to_string(),
            password.to_string(),
        ));
    });

    type_into(&ui, EMAIL, "first@example.com");
    type_into(&ui, JMAP_PASSWORD, "first-secret");
    assert_eq!(ui.get_email(), "first@example.com");
    assert_eq!(ui.get_password(), "first-secret");

    // A connected account clears the form, and opening it again starts
    // empty: fields the user typed in must show that too.
    ui.set_email("".into());
    ui.set_password("".into());
    assert_eq!(shows(&ui, EMAIL), "");
    assert_eq!(shows(&ui, JMAP_PASSWORD), "");

    // With nothing shown, Connect stays off, as the form looks.
    type_into(&ui, EMAIL, "second@example.com");
    press_connect(&ui);
    assert!(submitted.borrow().is_empty());

    // Filled in again, it connects with exactly what is shown.
    type_into(&ui, JMAP_PASSWORD, "second-secret");
    press_connect(&ui);
    assert_eq!(
        submitted.borrow().as_slice(),
        [(
            "jmap".to_owned(),
            "second@example.com".to_owned(),
            "second-secret".to_owned()
        )]
    );

    // Editing an account fills the form in, also over typed text.
    ui.set_email("admin@example.com".into());
    assert_eq!(shows(&ui, EMAIL), "admin@example.com");
    ui.hide().unwrap();

    // Hiding Settings destroys its dialog before the dialog's own handlers
    // run, so the window closes the forms and forgets typed passwords.
    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    app.invoke_open_settings();
    slint::platform::update_timers_and_animations();
    app.set_account_form_open(true);
    app.set_account_password("typed".into());
    app.set_smtp_password("relay".into());
    app.set_caldav_account_id(3);
    app.set_caldav_connection_id(5);
    app.set_caldav_password("calendar".into());
    app.set_carddav_account_id(4);
    app.set_carddav_password("contacts".into());
    app.set_carddav_manage_existing(true);
    app.invoke_close_settings();
    slint::platform::update_timers_and_animations();
    assert!(!app.get_account_form_open());
    assert_eq!(app.get_account_password(), "");
    assert_eq!(app.get_smtp_password(), "");
    assert_eq!(app.get_caldav_account_id(), -1);
    assert_eq!(app.get_caldav_connection_id(), -1);
    assert_eq!(app.get_caldav_password(), "");
    assert_eq!(app.get_carddav_account_id(), -1);
    assert_eq!(app.get_carddav_password(), "");
    assert!(!app.get_carddav_manage_existing());
}

/// An account that only receives mail needs no SMTP server, and connects
/// without one (#252).
#[test]
fn an_account_that_only_receives_needs_no_smtp_server() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = ImapFormHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.show().unwrap();
    let submitted = Rc::new(RefCell::new(Vec::new()));
    let recorded = submitted.clone();
    ui.on_connect(move |host, port| {
        recorded
            .borrow_mut()
            .push((host.to_string(), port.to_string()));
    });

    // Sending needs an SMTP server first.
    assert!(shows_label(ui.window(), "smtp.example.com"));
    press(ui.window(), "Connect account");
    assert!(submitted.borrow().is_empty());

    press(ui.window(), "Advanced settings");
    slint::platform::update_timers_and_animations();
    press(ui.window(), "Send mail");
    assert!(!ui.get_sends_mail());
    assert!(!shows_label(ui.window(), "smtp.example.com"));
    assert!(!shows_label(ui.window(), "SMTP sign-in"));
    press(ui.window(), "Connect account");
    assert_eq!(submitted.borrow().len(), 1);
}

/// Editing an account keeps its saved password when the field is left
/// blank, so Save works without typing it again (#584).
#[test]
fn an_edit_saves_without_the_password_again() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = EditAccountHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.show().unwrap();
    let submitted = Rc::new(RefCell::new(Vec::new()));
    let recorded = submitted.clone();
    ui.on_connect(move |email, password| {
        recorded
            .borrow_mut()
            .push((email.to_string(), password.to_string()));
    });

    ui.set_edit_account(7);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_password(), "");
    assert!(shows_label(ui.window(), KEEP_PASSWORD));
    press(ui.window(), "Save account");
    assert_eq!(
        submitted.borrow().as_slice(),
        [("me@example.com".to_owned(), String::new())]
    );
}

/// An account that has to sign in again, because its server refused the
/// saved password or this device has none, asks for the password, as a new
/// account does (#584).
#[test]
fn an_account_that_has_to_sign_in_again_asks_for_its_password() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = EditAccountHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.show().unwrap();
    let submitted = Rc::new(RefCell::new(Vec::new()));
    let recorded = submitted.clone();
    ui.on_connect(move |email, password| {
        recorded
            .borrow_mut()
            .push((email.to_string(), password.to_string()));
    });

    ui.set_edit_account(8);
    slint::platform::update_timers_and_animations();
    assert!(shows_label(ui.window(), PASSWORD_HINT));
    assert!(!shows_label(ui.window(), KEEP_PASSWORD));
    press(ui.window(), "Save account");
    assert!(submitted.borrow().is_empty());

    ui.set_password("new-secret".into());
    press(ui.window(), "Save account");
    assert_eq!(
        submitted.borrow().as_slice(),
        [("refused@example.com".to_owned(), "new-secret".to_owned())]
    );

    // Each edit decides for its own account, and a new account always
    // needs a password.
    ui.set_edit_account(7);
    slint::platform::update_timers_and_animations();
    assert!(shows_label(ui.window(), KEEP_PASSWORD));
    press(ui.window(), "Add mail account");
    assert!(shows_label(ui.window(), PASSWORD_HINT));
    assert!(!shows_label(ui.window(), KEEP_PASSWORD));
}

/// An edit keeps the account's address. Edits find the account by it, so
/// another address would add another account.
#[test]
fn an_edit_keeps_the_accounts_address() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = EditAccountHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.show().unwrap();
    let address = |window: &slint::Window, property| {
        field(window, EMAIL)
            .accessible_string_property(property)
            .unwrap_or_default()
            .to_string()
    };

    ui.set_edit_account(7);
    slint::platform::update_timers_and_animations();
    assert_eq!(
        address(ui.window(), AccessibleStringProperty::Value),
        "me@example.com"
    );
    assert_eq!(
        address(ui.window(), AccessibleStringProperty::Enabled),
        "false"
    );

    // A new account's address is typed in.
    press(ui.window(), "Add mail account");
    assert_eq!(address(ui.window(), AccessibleStringProperty::Value), "");
    assert_eq!(
        address(ui.window(), AccessibleStringProperty::Enabled),
        "true"
    );

    // The phone layout has a field of its own.
    ui.set_compact(true);
    ui.set_edit_account(7);
    slint::platform::update_timers_and_animations();
    assert_eq!(
        address(ui.window(), AccessibleStringProperty::Value),
        "me@example.com"
    );
    assert_eq!(
        address(ui.window(), AccessibleStringProperty::Enabled),
        "false"
    );
}
