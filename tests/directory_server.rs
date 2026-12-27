//! The form for the LDAP server that is an account's company directory
//! (ui/components/directory-server-fields.slint).
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, SharedString};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { CompanyDirectory, DirectoryServerForm } from "../ui/company-directory.slint";
    import { CompanyDirectoryDialog } from "../ui/dialogs/company-directory-dialog.slint";
    export { CompanyDirectory, DirectoryServerForm }

    export component DirectoryHarness inherits Window {
        width: 700px;
        height: 760px;
        CompanyDirectoryDialog { settings: true; }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn harness() -> DirectoryHarness {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = DirectoryHarness::new().unwrap();
    ui.global::<CompanyDirectory>().set_ldap(true);
    ui.show().unwrap();
    ui
}

fn directory(ui: &DirectoryHarness, server: DirectoryServerForm) {
    ui.global::<CompanyDirectory>().set_server(server);
    slint::platform::update_timers_and_animations();
}

fn item(ui: &DirectoryHarness, role: AccessibleRole, label: &str) -> ItemRc {
    ItemRc::new_root(WindowInner::from_pub(ui.window()).component())
        .visit_descendants(|item| {
            if item.is_visible()
                && item.accessible_role() == role
                && says(item, AccessibleStringProperty::Label) == label
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("no {label}"))
}

fn says(item: &ItemRc, property: AccessibleStringProperty) -> SharedString {
    item.accessible_string_property(property)
        .unwrap_or_default()
}

/// Opens the choice of the encryption and takes the one next to the chosen
/// one.
fn choose_encryption(ui: &DirectoryHarness, towards: Key) {
    item(ui, AccessibleRole::Combobox, "Encryption")
        .accessible_action(&AccessibilityAction::Expand);
    for key in [towards, Key::Return] {
        let text = SharedString::from(key);
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }
}

#[test]
fn the_usual_port_follows_the_encryption() {
    let ui = harness();
    let server = || ui.global::<CompanyDirectory>().get_server();
    directory(
        &ui,
        DirectoryServerForm {
            port: "636".into(),
            ..Default::default()
        },
    );
    choose_encryption(&ui, Key::DownArrow);
    assert_eq!((server().starttls, &*server().port), (true, "389"));
    choose_encryption(&ui, Key::UpArrow);
    assert_eq!((server().starttls, &*server().port), (false, "636"));

    // One that someone typed stays, and the choice shows the next server's.
    directory(
        &ui,
        DirectoryServerForm {
            port: "3269".into(),
            starttls: true,
            ..Default::default()
        },
    );
    let choice = item(&ui, AccessibleRole::Combobox, "Encryption");
    assert_eq!(says(&choice, AccessibleStringProperty::Value), "STARTTLS");
    choose_encryption(&ui, Key::UpArrow);
    assert_eq!((server().starttls, &*server().port), (false, "3269"));
}

#[test]
fn a_username_needs_its_password() {
    let ui = harness();
    for (host, user, password, complete) in [
        ("", "", "", false),
        ("ldap.example.com", "", "", true),
        ("ldap.example.com", "uid=ann", "", false),
        ("ldap.example.com", "uid=ann", "secret", true),
    ] {
        directory(
            &ui,
            DirectoryServerForm {
                host: host.into(),
                port: "636".into(),
                user: user.into(),
                password: password.into(),
                ..Default::default()
            },
        );
        let enable = item(&ui, AccessibleRole::Button, "Enable directory search");
        let enabled = says(&enable, AccessibleStringProperty::Enabled) == "true";
        assert_eq!(enabled, complete, "{host} {user} {password}");
    }
}
