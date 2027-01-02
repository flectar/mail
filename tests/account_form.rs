//! The mail account form shows what it will submit: values reset or filled in
//! after the user typed reach the fields, and closing Settings closes the form.

use flectar_mail::{
    AccountDiscovery, AccountFormStatus, AppWindow, LocalMailUi, LocalizedMessage, NewSenderName,
};
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip, TextInput};
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { SettingsDialog } from "../ui/dialogs/settings-dialog.slint";
    import { AccountRow } from "../ui/models.slint";
    export { FormFocus } from "../ui/form-focus.slint";
    export { WindowChrome } from "../ui/window-chrome.slint";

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
        in-out property <int> open-account: -1;
        in-out property <bool> form-open;
        in-out property <string> username;
        in-out property <string> password;
        in-out property <string> caldav-password;
        in-out property <string> carddav-password;
        in property <bool> connecting;
        in-out property <bool> compact;
        callback connect(string, string);

        SettingsDialog {
            width: parent.width;
            height: parent.height;
            settings_tab: "Accounts";
            compact: root.compact;
            sign-in-account <=> root.edit-account;
            open-account <=> root.open-account;
            account_form_open <=> root.form-open;
            account_username <=> root.username;
            account_password <=> root.password;
            caldav_password <=> root.caldav-password;
            carddav_password <=> root.carddav-password;
            account_setup_in_progress: root.connecting;
            caldav_connecting: root.connecting;
            carddav_connecting: root.connecting;
            connect_caldav(account, connection, url, username, password) => { root.connect(url, password); }
            connect_carddav(account, url, username, password) => { root.connect(url, password); }
            connected_accounts: [{
                id: 7,
                email: "me@example.com",
                provider: "generic",
                mail_protocol: "imap",
                username: "me",
                calendar_connections: [{
                    id: 2,
                    kind: "generic",
                    base_url: "https://calendar.example.com/",
                    host: "calendar.example.com",
                    username: "me",
                    calendar_count: 1,
                    enabled: true,
                }],
                carddav_connected: true,
                carddav_url: "https://contacts.example.com/",
                carddav_username: "me",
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
                calendar_connections: [{
                    id: 3,
                    kind: "generic",
                    base_url: "https://calendar.example.com/",
                    host: "calendar.example.com",
                    username: "refused",
                    calendar_count: 1,
                    enabled: true,
                    error: "needs_reauth",
                }],
                carddav_connected: true,
                carddav_url: "https://contacts.example.com/",
                carddav_username: "refused",
                carddav_status: "needs_reauth",
                incoming_security: "tls",
                smtp_security: "tls",
                incoming_host: "imap.example.com",
                incoming_port: "993",
                smtp_host: "smtp.example.com",
                smtp_port: "465",
                incoming_login: "automatic",
                smtp_login: "automatic",
            }, {
                id: 9,
                email: "someone.with.a.long.name@example.com",
                provider: "generic",
                mail_protocol: "imap",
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

/// The shown text input whose placeholder reads `placeholder`. The
/// placeholder is its own element, just ahead of the input in the tree.
fn field(window: &slint::Window, placeholder: &str) -> ItemRc {
    let inner = WindowInner::from_pub(window);
    let mut after_placeholder = false;
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            if label.as_deref() == Some(placeholder) {
                after_placeholder = true;
            } else if after_placeholder
                && item
                    .accessible_string_property(AccessibleStringProperty::Value)
                    .is_some()
            {
                if item.is_visible() {
                    return ControlFlow::Break(item.clone());
                }
                after_placeholder = false;
            }
            ControlFlow::Continue(())
        })
        .unwrap_or_else(|| panic!("no shown field with placeholder {placeholder:?}"))
}

/// Replaces the field's text the way typing does.
fn type_into(ui: &AccountFormHarness, placeholder: &str, text: &str) {
    field(ui.window(), placeholder).accessible_action(&AccessibilityAction::SetValue(text.into()));
}

fn shows(ui: &AccountFormHarness, placeholder: &str) -> String {
    field(ui.window(), placeholder)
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

const EMAIL: &str = "name@example.com";
const PASSWORD: &str = "Stored securely in your system keyring";
const KEEP_PASSWORD: &str = "Leave blank to keep the current one";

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
    type_into(&ui, PASSWORD, "first-secret");
    assert_eq!(ui.get_email(), "first@example.com");
    assert_eq!(ui.get_password(), "first-secret");

    // A connected account clears the form, and opening it again starts
    // empty: fields the user typed in must show that too.
    ui.set_email("".into());
    ui.set_password("".into());
    assert_eq!(shows(&ui, EMAIL), "");
    assert_eq!(shows(&ui, PASSWORD), "");

    // With nothing shown, Connect stays off, as the form looks.
    type_into(&ui, EMAIL, "second@example.com");
    press_connect(&ui);
    assert!(submitted.borrow().is_empty());

    // Filled in again, it connects with exactly what is shown.
    type_into(&ui, PASSWORD, "second-secret");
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
    assert!(shows_label(ui.window(), PASSWORD));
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
    assert!(shows_label(ui.window(), PASSWORD));
    assert!(!shows_label(ui.window(), KEEP_PASSWORD));
}

/// Types with the keys, which go to where the focus is.
fn type_keys(ui: &EditAccountHarness, text: &str) {
    for key in text.chars() {
        press_key(ui, key.into());
    }
}

fn press_key(ui: &EditAccountHarness, text: slint::SharedString) {
    let window = ui.window();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

/// The settings with the focus in their window, and each account they save.
#[expect(clippy::type_complexity, reason = "an address and a password")]
fn edit_with_keys() -> (EditAccountHarness, Rc<RefCell<Vec<(String, String)>>>) {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = EditAccountHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.show().unwrap();
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let saved = Rc::new(RefCell::new(Vec::new()));
    let recorded = saved.clone();
    ui.on_connect(move |email, password| {
        recorded
            .borrow_mut()
            .push((email.to_string(), password.to_string()));
    });
    (ui, saved)
}

/// An account that has to sign in again starts in its password, and Return
/// saves it. Any other edit starts in the first field (#2157).
#[test]
fn signing_in_again_starts_in_the_password() {
    let (ui, saved) = edit_with_keys();
    let open = |account| {
        ui.set_form_open(false);
        slint::platform::update_timers_and_animations();
        ui.set_edit_account(account);
        slint::platform::update_timers_and_animations();
        slint::platform::update_timers_and_animations();
    };
    for _ in 0..2 {
        open(8);
        press_key(&ui, Key::Return.into());
        assert!(saved.borrow().is_empty(), "without a password");
        type_keys(&ui, "new-secret");
        assert_eq!(ui.get_username(), "refused");
        assert_eq!(ui.get_password(), "new-secret");
        press_key(&ui, Key::Return.into());
        assert_eq!(
            saved.take(),
            [("refused@example.com".to_owned(), "new-secret".to_owned())]
        );

        open(7);
        type_keys(&ui, "x");
        assert_ne!(ui.get_username(), "me");
        assert_eq!(ui.get_password(), "");
    }
}

/// So do the calendars whose server refused the password, and contacts, which
/// connect again only with it.
#[test]
fn calendars_and_contacts_that_sign_in_again_start_in_the_password() {
    let (ui, _) = edit_with_keys();
    ui.set_open_account(8);
    slint::platform::update_timers_and_animations();
    for (button, name, password) in [
        (
            "Edit calendar",
            "CalDAV settings",
            EditAccountHarness::get_caldav_password as fn(&EditAccountHarness) -> _,
        ),
        (
            "Fix CardDAV",
            "CardDAV settings",
            EditAccountHarness::get_carddav_password,
        ),
    ] {
        press(ui.window(), button);
        slint::platform::update_timers_and_animations();
        assert!(shows_label(ui.window(), name));
        type_keys(&ui, "new-secret");
        assert_eq!(password(&ui), "new-secret", "{name}");
        press_key(&ui, Key::Escape.into());
        assert!(!shows_label(ui.window(), name));
    }
}

/// A server is asked and refuses, with what the person does in between.
fn refuse(ui: &EditAccountHarness, meanwhile: impl Fn()) {
    for connecting in [true, false] {
        ui.set_connecting(connecting);
        slint::platform::update_timers_and_animations();
        if connecting {
            meanwhile();
            slint::platform::update_timers_and_animations();
        }
    }
}

/// After a refused password the next one replaces it, unless the cursor was
/// moved in between (#2164).
#[test]
fn the_next_password_replaces_a_refused_one() {
    let (ui, saved) = edit_with_keys();
    ui.set_edit_account(8);
    slint::platform::update_timers_and_animations();
    slint::platform::update_timers_and_animations();
    type_keys(&ui, "wrong");
    press_key(&ui, Key::Return.into());
    refuse(&ui, || type_keys(&ui, "lost"));
    assert_eq!(ui.get_password(), "wrong");
    type_keys(&ui, "right");
    assert_eq!(ui.get_password(), "right");
    // Undo takes back what was typed over it (#2213).
    let control = slint::SharedString::from(Key::Control);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: control.clone(),
    });
    press_key(&ui, "z".into());
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: control });
    assert_eq!(ui.get_password(), "");
    type_keys(&ui, "right");
    press_key(&ui, Key::Return.into());
    assert_eq!(saved.borrow().len(), 2);

    // The person looks the password up in another window, and comes back
    // before the answer or after it.
    let activate = |active| {
        ui.global::<WindowChrome>().set_active(active);
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(active));
        slint::platform::update_timers_and_animations();
    };
    for back_before in [true, false] {
        refuse(&ui, || {
            activate(false);
            if back_before {
                activate(true);
            }
        });
        if !back_before {
            activate(true);
        }
        type_keys(&ui, "again");
        assert_eq!(ui.get_password(), "again", "back before: {back_before}");
    }

    // A cursor that has moved since stays where it is.
    refuse(&ui, || {});
    press_key(&ui, Key::End.into());
    type_keys(&ui, "+");
    assert_eq!(ui.get_password(), "again+");

    // Another control has the focus.
    refuse(&ui, || press_key(&ui, Key::Tab.into()));
    let password = field(ui.window(), PASSWORD);
    let password = password.downcast::<TextInput>().unwrap();
    let password = password.as_pin_ref();
    assert!(!password.has_focus());
    assert_eq!(
        password.anchor_position_byte_offset(),
        password.cursor_position_byte_offset()
    );
}

/// The forms with a Gmail app password do the same, in Settings and on the
/// welcome screen (#2164).
#[test]
fn the_next_app_password_replaces_a_refused_one() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for (settings, open) in [(true, "Add Gmail"), (false, "Use a Gmail app password")] {
        let app = gmail_form(settings, open, 1320, 800);
        app.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        let input = labelled(app.window(), "Google app password")
            .into_iter()
            .find(|item| item.downcast::<TextInput>().is_some())
            .unwrap();
        WindowInner::from_pub(app.window()).set_focus_item(
            &input,
            true,
            i_slint_core::input::FocusReason::Programmatic,
        );
        for connecting in [true, false] {
            app.set_account_setup_in_progress(connecting);
            settle(&app);
        }
        for key in "right".chars() {
            let text = slint::SharedString::from(key);
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        }
        assert_eq!(app.get_account_password(), "right", "{open}");
        app.hide().unwrap();
    }
}

/// Return in the password of calendars and contacts does what the form's
/// button does, and only when that can be pressed. A calendar whose saved
/// password was refused asks for one (#2164).
#[test]
fn return_connects_calendars_and_contacts() {
    let (ui, connected) = edit_with_keys();
    let passwords = || {
        let connected = connected.take();
        connected
            .into_iter()
            .map(|(_, password)| password)
            .collect::<Vec<_>>()
    };
    for (account, contacts) in [(8, "Fix CardDAV"), (7, "Manage")] {
        ui.set_open_account(account);
        slint::platform::update_timers_and_animations();
        for (button, name) in [
            ("Edit calendar", "CalDAV settings"),
            (contacts, "CardDAV settings"),
        ] {
            let case = format!("{name} of account {account}");
            press(ui.window(), button);
            slint::platform::update_timers_and_animations();
            assert!(shows_label(ui.window(), name), "{case}");
            // Only a calendar that works keeps its password.
            let keeps = account == 7 && button == "Edit calendar";
            for text in [
                "New app password · Optional",
                "Leave blank to keep the current password",
            ] {
                assert_eq!(shows_label(ui.window(), text), keeps, "{case}");
            }
            let input = labelled(
                ui.window(),
                if keeps {
                    "New app password · Optional"
                } else {
                    "App password"
                },
            )
            .into_iter()
            .find(|item| item.downcast::<TextInput>().is_some())
            .unwrap();
            WindowInner::from_pub(ui.window()).set_focus_item(
                &input,
                true,
                i_slint_core::input::FocusReason::Programmatic,
            );
            press_key(&ui, Key::Return.into());
            let blank: &[&str] = if keeps { &[""] } else { &[] };
            assert_eq!(passwords(), blank, "{case}");
            type_keys(&ui, "wrong");
            press_key(&ui, Key::Return.into());
            assert_eq!(passwords(), ["wrong"], "{case}");
            refuse(&ui, || press_key(&ui, Key::Return.into()));
            assert!(connected.borrow().is_empty(), "{case}");
            type_keys(&ui, "right");
            press_key(&ui, Key::Return.into());
            assert_eq!(passwords(), ["right"], "{case}");
            press_key(&ui, Key::Escape.into());
            assert!(!shows_label(ui.window(), name), "{case}");
        }
    }
}

/// On a phone the same forms bring up its keyboard, and those of connections
/// that work don't.
#[test]
fn only_a_refused_password_brings_up_a_phones_keyboard() {
    let (ui, _) = edit_with_keys();
    ui.global::<FormFocus>().set_on_screen_keyboard(true);
    let keyboard_up = || {
        let focused = WindowInner::from_pub(ui.window())
            .focus_item
            .borrow()
            .upgrade();
        focused.is_some_and(|item| item.downcast::<TextInput>().is_some())
    };
    for (account, contacts, asked) in [(8, "Fix CardDAV", true), (7, "Manage", false)] {
        ui.set_open_account(account);
        slint::platform::update_timers_and_animations();
        for (button, name) in [
            ("Edit calendar", "CalDAV settings"),
            (contacts, "CardDAV settings"),
        ] {
            press(ui.window(), button);
            slint::platform::update_timers_and_animations();
            assert!(shows_label(ui.window(), name));
            assert_eq!(keyboard_up(), asked, "{name} of account {account}");
            type_keys(&ui, "secret");
            let passwords = [ui.get_caldav_password(), ui.get_carddav_password()];
            let typed = passwords.iter().any(|password| password == "secret");
            assert_eq!(typed, asked, "{name} of account {account}");
            press_key(&ui, Key::Escape.into());
            assert!(!shows_label(ui.window(), name));
        }
    }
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

/// On a phone an address too long for the form's title leaves the button that
/// closes the form where it is.
#[test]
fn a_long_address_leaves_the_close_button_in_the_card() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = EditAccountHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(360, 780));
    ui.set_compact(true);
    ui.show().unwrap();
    let close = |account, address| {
        ui.set_edit_account(account);
        slint::platform::update_timers_and_animations();
        let form = shown(
            ui.window(),
            AccessibleStringProperty::Label,
            &format!("Edit {address}"),
        );
        let button = form
            .visit_descendants(|item| {
                if item.accessible_role() == AccessibleRole::Button
                    && item
                        .accessible_string_property(AccessibleStringProperty::Label)
                        .as_deref()
                        == Some("Close")
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .expect("the form has a button that closes it");
        button.map_to_window(button.geometry().origin).x + button.geometry().size.width
    };
    let right = close(7, "me@example.com");
    // The card keeps 12 px to the window's sides.
    assert!(right < 348.0, "the button ends at {right}");
    assert_eq!(close(9, "someone.with.a.long.name@example.com"), right);
}

/// Add Gmail starts Google's sign-in where the app has one, and opens the form
/// for a Google app password where it hasn't (#1719).
#[test]
fn add_gmail_works_with_and_without_googles_sign_in() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for (width, height) in [(1320, 800), (390, 844), (320, 480)] {
        let app = AppWindow::new().unwrap();
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.set_startup_ready(true);
        // With mail there is no welcome screen.
        app.global::<LocalMailUi>().set_account_id(1);
        app.set_settings_tab("Accounts".into());
        app.invoke_open_settings();
        app.show().unwrap();
        let settle = slint::platform::update_timers_and_animations;
        settle();
        let signed_in = Rc::new(RefCell::new(Vec::new()));
        let record = signed_in.clone();
        app.on_start_oauth(move |provider| record.borrow_mut().push(provider.to_string()));
        let servers = Rc::new(Cell::new(0));
        let asked = servers.clone();
        app.global::<AccountDiscovery>()
            .on_use_gmail_servers(move || asked.set(asked.get() + 1));

        app.set_google_oauth_available(true);
        settle();
        press(app.window(), "Add Gmail");
        settle();
        assert_eq!(*signed_in.borrow(), ["gmail"], "{width}");
        assert!(!app.get_account_form_open(), "{width}");

        app.set_google_oauth_available(false);
        settle();
        press(app.window(), "Add Gmail");
        settle();
        assert_eq!(signed_in.borrow().len(), 1, "{width}");
        assert_eq!(servers.get(), 1, "{width}");
        for part in [
            "Connect Gmail",
            "How to get an app password",
            "Email address",
            "Google app password",
            "Sender name",
        ] {
            assert!(shows_label(app.window(), part), "{width}: {part}");
        }
        for part in ["Username", "IMAP", "IMAP server", "Port", "SMTP server"] {
            assert!(!shows_label(app.window(), part), "{width}: {part}");
        }

        // Left, it forgets the password, and the other form is whole again.
        app.set_account_password("typed".into());
        press(app.window(), "Cancel");
        settle();
        assert_eq!(app.get_account_password(), "", "{width}");
        press(app.window(), "Add mail account");
        settle();
        assert!(shows_label(app.window(), "Connect a mail account"));
        assert!(shows_label(app.window(), "SMTP server"), "{width}");
        assert!(!shows_label(app.window(), "Google app password"));
        assert_eq!(servers.get(), 1, "{width}");
        app.hide().unwrap();
    }
}

/// The forms for a new account, in Settings and on the welcome screen, ask for
/// the name its mail goes out with, and look up the one to start with (#1483).
/// A JMAP server gives the name itself.
#[test]
fn a_new_account_asks_for_its_sender_name() {
    const TOO_LONG: &str = "This name is too long.";
    // The field, also while it's scrolled out of view.
    fn name_field(window: &slint::Window) -> Option<ItemRc> {
        let inner = WindowInner::from_pub(window);
        ItemRc::new_root(inner.component()).visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.accessible_role() == AccessibleRole::TextInput
                && label.as_deref() == Some("Sender name")
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    }
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for (settings, open) in [
        (true, "Add mail account"),
        (false, "Connect another provider"),
    ] {
        let app = AppWindow::new().unwrap();
        // Too low for the whole form, which scrolls to the name then.
        app.window().set_size(slint::PhysicalSize::new(1320, 420));
        app.set_startup_ready(true);
        if settings {
            // With mail there is no welcome screen.
            app.global::<LocalMailUi>().set_account_id(1);
            app.set_settings_tab("Accounts".into());
            app.invoke_open_settings();
        }
        app.show().unwrap();
        slint::platform::update_timers_and_animations();
        let form = app.global::<NewSenderName>();
        let asked = Rc::new(Cell::new(0));
        let ask = asked.clone();
        form.on_look_up(move || ask.set(ask.get() + 1));
        form.set_name("left over".into());
        form.set_edited(true);

        press(app.window(), open);
        slint::platform::update_timers_and_animations();
        assert_eq!(asked.get(), 1, "{open}");
        assert_eq!((form.get_name().as_str(), form.get_edited()), ("", false));
        form.set_name("Alex Rivera".into());
        let name = name_field(app.window()).unwrap();
        let shown = name.accessible_string_property(AccessibleStringProperty::Value);
        assert_eq!(shown.as_deref(), Some("Alex Rivera"), "{open}");

        form.set_error(TOO_LONG.into());
        form.set_refusals(1);
        slint::platform::update_timers_and_animations();
        assert!(shows_label(app.window(), TOO_LONG), "{open}");
        let middle = name.map_to_window(name.geometry().center()).y;
        assert!((20.0..400.0).contains(&middle), "{open}: {middle}");
        name.accessible_action(&AccessibilityAction::SetValue("Alex".into()));
        assert_eq!(
            (form.get_name().as_str(), form.get_edited()),
            ("Alex", true)
        );
        assert!(!shows_label(app.window(), TOO_LONG), "{open}");

        press(app.window(), "JMAP");
        slint::platform::update_timers_and_animations();
        assert!(name_field(app.window()).is_none(), "{open}");
        press(app.window(), "POP3");
        slint::platform::update_timers_and_animations();
        assert!(name_field(app.window()).is_some(), "{open}");
    }

    // An account that is there already keeps its name, which Settings edits.
    let ui = EditAccountHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.show().unwrap();
    ui.set_edit_account(7);
    slint::platform::update_timers_and_animations();
    assert!(shows_label(ui.window(), "SMTP server"));
    assert!(name_field(ui.window()).is_none());
}

const APP_PASSWORD: &str = "Use an app password created in your Google Account. Keep your regular Google password private.";
const HOW_TO_GET_ONE: &str = "How to get an app password";

fn labelled(window: &slint::Window, label: &str) -> Vec<ItemRc> {
    let inner = WindowInner::from_pub(window);
    let mut found = Vec::new();
    let _ = ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let named = item.accessible_string_property(AccessibleStringProperty::Label);
        if reachable(item) && named.as_deref() == Some(label) {
            found.push(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// Those that a screen reader tells by themselves.
fn read_out(window: &slint::Window, label: &str) -> Vec<ItemRc> {
    let mut found = labelled(window, label);
    found.retain(|item| {
        item.accessible_string_property(AccessibleStringProperty::LiveRegion)
            .is_some_and(|live| live != "off")
    });
    found
}

/// Where it starts and ends in the window, from the top.
fn place(item: &ItemRc) -> (f32, f32) {
    let geometry = item.geometry();
    let top = item.map_to_window(geometry.origin).y;
    (top, top + geometry.height())
}

fn settle(app: &AppWindow) {
    for _ in 0..4 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        slint::platform::update_timers_and_animations();
        labelled(app.window(), "");
    }
}

/// The form that `open` opens, in Settings or on the welcome screen, filled in
/// for a Gmail account.
fn gmail_form(settings: bool, open: &str, width: u32, height: u32) -> AppWindow {
    let app = AppWindow::new().unwrap();
    app.window()
        .set_size(slint::PhysicalSize::new(width, height));
    app.set_startup_ready(true);
    if settings {
        // With mail there is no welcome screen.
        app.global::<LocalMailUi>().set_account_id(1);
        app.set_settings_tab("Accounts".into());
        app.invoke_open_settings();
    }
    app.show().unwrap();
    settle(&app);
    press(app.window(), open);
    settle(&app);
    app.set_account_protocol("imap".into());
    app.set_account_email("ana@gmail.com".into());
    app.set_account_password("password".into());
    app.set_incoming_host("imap.gmail.com".into());
    app.set_smtp_host("smtp.gmail.com".into());
    settle(&app);
    app
}

/// As AppWindowMessages::set_sync_status says it, with an empty `answer` for
/// any other status.
fn say(app: &AppWindow, key: &str, answer: &str, for_smtp: bool) {
    app.set_sync_message(LocalizedMessage {
        key: key.into(),
        ..Default::default()
    });
    let form = app.global::<AccountFormStatus>();
    form.set_app_password_for_smtp(for_smtp);
    form.set_app_password_answer(answer.into());
    settle(app);
}

/// When Google's server asks for an app password, both forms say so in the
/// app's words, once to a screen reader, with the way to one, and keep what the
/// server said below that. In Settings it is in view above the password (#2104).
#[test]
fn the_form_says_when_google_asks_for_an_app_password() {
    const ANSWER: &str = "imap.gmail.com rejected the username ana@gmail.com or its password (Application-specific password required: https://support.google.com/accounts/answer/185833 (Failure))";
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for (settings, open, width, height) in [
        (true, "Add mail account", 1320, 800),
        (true, "Add mail account", 390, 844),
        (true, "Add mail account", 740, 360),
        (true, "Add Gmail", 390, 844),
        (false, "Connect another provider", 1320, 800),
        (false, "Connect another provider", 390, 844),
        (false, "Use a Gmail app password", 390, 844),
    ] {
        let case = format!("{open} at {width}");
        let gmail = open.contains("Gmail");
        let app = gmail_form(settings, open, width, height);
        let opened = Rc::new(RefCell::new(Vec::new()));
        let record = opened.clone();
        app.on_open_email_link(move |url| record.borrow_mut().push(url.to_string()));
        let links = usize::from(gmail);
        assert_eq!(
            labelled(app.window(), HOW_TO_GET_ONE).len(),
            links,
            "{case}"
        );
        press(app.window(), "Connect account");

        say(&app, APP_PASSWORD, ANSWER, false);
        assert_eq!(read_out(app.window(), APP_PASSWORD).len(), 1, "{case}");
        assert_eq!(read_out(app.window(), ANSWER).len(), 0, "{case}");
        assert_eq!(labelled(app.window(), ANSWER).len(), 1, "{case}");
        // The Gmail form has the link above its fields already.
        assert_eq!(labelled(app.window(), HOW_TO_GET_ONE).len(), 1, "{case}");
        press(app.window(), HOW_TO_GET_ONE);
        assert_eq!(
            *opened.borrow(),
            ["https://support.google.com/accounts/answer/185833"],
            "{case}"
        );
        if settings {
            let words = place(&read_out(app.window(), APP_PASSWORD)[0]);
            let connect = place(&labelled(app.window(), "Connect account")[0]);
            let title = place(labelled(app.window(), "Close").last().unwrap());
            assert!(
                words.0 >= title.0 && words.1 <= connect.0,
                "{case}: {words:?} between {title:?} and {connect:?}"
            );
            assert!(connect.1 <= height as f32, "{case}: {connect:?}");
            let password = if gmail {
                "Google app password"
            } else {
                "Password or app password"
            };
            let password = place(&labelled(app.window(), password)[0]);
            assert!(password.0 >= words.1, "{case}: {password:?} {words:?}");
            // A turned phone is too low for both.
            if height > 400 {
                assert!(password.1 <= connect.0, "{case}: {password:?} {connect:?}");
            }
        }

        // The next try takes it away.
        say(&app, "Testing the IMAP connection…", "", false);
        assert_eq!(read_out(app.window(), APP_PASSWORD).len(), 0, "{case}");
        assert_eq!(labelled(app.window(), ANSWER).len(), 0, "{case}");
        app.hide().unwrap();
    }
}

/// An account can send through Gmail with a password of its own. The message
/// is with that one, which the advanced settings open for (#2104).
#[test]
fn an_app_password_for_smtp_is_asked_for_at_the_smtp_password() {
    const ANSWER: &str = "smtp.gmail.com rejected the username ana@gmail.com or its password (permanent error (534): 5.7.9 Application-specific password required.)";
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for (settings, open, width, height) in [
        (true, "Add mail account", 1320, 800),
        (true, "Add mail account", 390, 844),
        (true, "Add mail account", 740, 360),
        (false, "Connect another provider", 1320, 800),
        (false, "Connect another provider", 390, 844),
    ] {
        let case = format!("{open} at {width}");
        let app = gmail_form(settings, open, width, height);
        app.set_incoming_host("imap.example.com".into());
        app.set_smtp_username("ana@gmail.com".into());
        app.set_smtp_password("password".into());
        settle(&app);
        assert_eq!(labelled(app.window(), "SMTP password").len(), 0, "{case}");
        press(app.window(), "Connect account");

        say(&app, APP_PASSWORD, ANSWER, true);
        assert_eq!(read_out(app.window(), APP_PASSWORD).len(), 1, "{case}");
        assert_eq!(labelled(app.window(), ANSWER).len(), 1, "{case}");
        assert_eq!(labelled(app.window(), HOW_TO_GET_ONE).len(), 1, "{case}");
        let words = place(&read_out(app.window(), APP_PASSWORD)[0]);
        let username = place(&labelled(app.window(), "SMTP username")[0]);
        let password = place(&labelled(app.window(), "SMTP password")[0]);
        assert!(
            username.1 <= words.0 && words.1 <= password.0,
            "{case}: {username:?} {words:?} {password:?}"
        );
        // In Settings the button stays below the fields, which scroll.
        let end = if settings {
            place(&labelled(app.window(), "Connect account")[0]).0
        } else {
            height as f32
        };
        assert!(words.0 >= 0.0 && words.1 <= end, "{case}: {words:?} {end}");
        // A turned phone is too low for both.
        if height > 400 {
            assert!(password.1 <= end, "{case}: {password:?} {end}");
        }
        app.hide().unwrap();
    }
}

/// Google asked for an app password for one account on its own servers. It
/// goes with another account or server, and stays while the password is typed.
/// After the form is closed, the status says that setting up failed (#2104).
#[test]
fn googles_request_goes_with_the_servers_it_was_for() {
    const ANSWER: &str = "imap.gmail.com (Application-specific password required)";
    const FAILED: &str = "Account setup failed: Use an app password created in your Google Account. Keep your regular Google password private.";
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    type Change = fn(&AppWindow);
    let changes: [(&str, Change); 4] = [
        ("protocol", |app| app.set_account_protocol("jmap".into())),
        ("address", |app| {
            app.set_account_email("ana@example.com".into())
        }),
        ("incoming server", |app| {
            app.set_incoming_host("imap.example.com".into())
        }),
        ("SMTP server", |app| {
            app.set_smtp_host("smtp.example.com".into())
        }),
    ];
    for (settings, open) in [
        (true, "Add mail account"),
        (false, "Connect another provider"),
    ] {
        let app = gmail_form(settings, open, 1320, 800);
        for (what, change) in changes {
            app.set_account_protocol("imap".into());
            app.set_account_email("ana@gmail.com".into());
            app.set_incoming_host("imap.gmail.com".into());
            app.set_smtp_host("smtp.gmail.com".into());
            app.set_account_password("password".into());
            settle(&app);
            press(app.window(), "Connect account");
            say(&app, APP_PASSWORD, ANSWER, false);
            app.set_account_password("abcdefghijklmnop".into());
            settle(&app);
            assert_eq!(read_out(app.window(), APP_PASSWORD).len(), 1, "{what}");
            change(&app);
            settle(&app);
            assert_eq!(read_out(app.window(), APP_PASSWORD).len(), 0, "{what}");
            assert_eq!(labelled(app.window(), ANSWER).len(), 0, "{what}");
            assert_eq!(labelled(app.window(), FAILED).len(), 0, "{what}");
        }
        app.set_smtp_host("smtp.gmail.com".into());
        settle(&app);
        say(&app, APP_PASSWORD, ANSWER, false);
        assert_eq!(labelled(app.window(), FAILED).len(), 0, "{open}");
        app.set_account_form_open(false);
        settle(&app);
        assert_eq!(labelled(app.window(), FAILED).len(), 1, "{open}");
        app.hide().unwrap();
    }
}
