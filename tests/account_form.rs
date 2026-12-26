//! The mail account form shows what it will submit: values reset or filled in
//! after the user typed reach the fields, and closing Settings closes the form.

use flectar_mail::{AccountDiscovery, AppWindow, LocalMailUi, NewSenderName};
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip};
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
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
    let close = |account| {
        ui.set_edit_account(account);
        slint::platform::update_timers_and_animations();
        let form = shown(
            ui.window(),
            AccessibleStringProperty::Label,
            "Edit mail account",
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
    let right = close(7);
    // The card keeps 12 px to the window's sides.
    assert!(right < 348.0, "the button ends at {right}");
    assert_eq!(close(9), right);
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
