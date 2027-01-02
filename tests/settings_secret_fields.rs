//! Settings → Network and Translation: the field of a password or a key stays
//! while something is typed in it, also when the keyring says only then that
//! one is saved. While that is unknown, Save doesn't ask for a new one.

use flectar_mail::{AccountRow, AppWindow, MotionSettings, Network, Translation};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{ops::ControlFlow, rc::Rc};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn find(app: &AppWindow, role: AccessibleRole, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let name = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.accessible_role() == role && name.as_deref() == Some(label) {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

#[test]
fn a_secret_being_typed_stays_when_the_keyring_answers() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window().set_size(slint::PhysicalSize::new(1320, 1080));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    // Without an account, the app shows its first screen, not Settings.
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        ..Default::default()
    }])));
    app.show().unwrap();
    let draw = || {
        let size = app.window().size();
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
    };
    app.invoke_open_settings();
    let write = |label: &str, text: &str| {
        let field = find(&app, AccessibleRole::TextInput, label).expect("the field");
        field.accessible_action(&AccessibilityAction::SetValue(text.into()));
        draw();
    };
    let value = |label: &str| {
        let field = find(&app, AccessibleRole::TextInput, label)?;
        let value = field.accessible_string_property(AccessibleStringProperty::Value);
        value.map(|value| value.to_string())
    };
    let button = |label: &str| find(&app, AccessibleRole::Button, label);

    app.global::<Network>().set_mode_index(2);
    app.set_settings_tab("Network".into());
    draw();
    write("Password", "half a p");
    app.global::<Network>().set_password_saved(true);
    draw();
    assert_eq!(value("Password").as_deref(), Some("half a p"));
    assert!(button("Remove password").is_none());
    write("Password", "");
    assert!(value("Password").is_none());
    assert!(button("Remove password").is_some());

    app.set_settings_tab("Translation".into());
    let translation = app.global::<Translation>();
    // DeepL, which needs a key.
    translation.set_service_index(1);
    let can_save = || {
        let save = button("Save").expect("Save");
        let enabled = save.accessible_string_property(AccessibleStringProperty::Enabled);
        enabled.as_deref() != Some("false")
    };
    for (unknown, can) in [(false, false), (true, true)] {
        translation.set_key_unknown(unknown);
        draw();
        assert_eq!(can_save(), can, "unknown: {unknown}");
    }
    write("API key", "half a k");
    translation.set_key_unknown(false);
    translation.set_key_saved(true);
    draw();
    assert_eq!(value("API key").as_deref(), Some("half a k"));
    assert!(button("Remove key").is_none());
    write("API key", "");
    assert!(value("API key").is_none());
    assert!(button("Remove key").is_some());
}
