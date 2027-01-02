//! Settings → AI: the field of the key stays while something is typed in it,
//! also when the keyring says only then that a key is saved.

use flectar_mail::{AccountRow, Ai, AppWindow, MotionSettings};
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
fn the_key_field_stays_while_a_key_is_typed() {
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
    app.set_settings_tab("AI".into());
    draw();
    let field = || {
        find(
            &app,
            AccessibleRole::TextInput,
            "API key, if the server asks for one",
        )
    };
    let remove = || find(&app, AccessibleRole::Button, "Remove key");
    let write = |key: &str| {
        let field = field().expect("the field of the key");
        field.accessible_action(&AccessibilityAction::SetValue(key.into()));
        draw();
    };

    write("half a k");
    app.global::<Ai>().set_key_saved(true);
    draw();
    let value = field().expect("the field stays");
    let value = value.accessible_string_property(AccessibleStringProperty::Value);
    assert_eq!(value.as_deref(), Some("half a k"));
    assert!(remove().is_none());

    write("");
    assert!(field().is_none());
    assert!(remove().is_some());
}
