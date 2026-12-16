//! The recipient suggestions open under the To row, also when they come
//! without a search from To (#867).
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::ops::ControlFlow;
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailComposer } from "../ui/components/email-composer.slint";
    import { ComposeContact } from "../ui/models.slint";
    export { MotionSettings } from "../ui/design-system.slint";

    // The composer made as the app makes it, once its window has a size.
    export component SuggestionComposer inherits Window {
        preferred-width: 900px;
        preferred-height: 640px;
        in property <bool> composing;
        in-out property <string> to;
        in property <[ComposeContact]> found;

        if root.composing : EmailComposer {
            width: parent.width;
            height: parent.height;
            open: true;
            to <=> root.to;
            contact-suggestions: root.found;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn draw(ui: &SuggestionComposer, window: &MinimalSoftwareWindow) {
    slint::platform::update_timers_and_animations();
    ui.window().request_redraw();
    window.draw_if_needed(|_| {});
}

/// The shown item with this accessible label.
fn shown(ui: &SuggestionComposer, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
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

fn contact(name: &str, email: &str) -> ComposeContact {
    ComposeContact {
        name: name.into(),
        email: email.into(),
        initials: name[..1].into(),
        avatar_tone: 0,
    }
}

/// A new From account searches again for what To holds, so suggestions can
/// come before anything is typed in To. Once To has the focus they open
/// under it, where typing would have put them, not at the composer's top.
#[test]
fn suggestions_found_for_a_new_sender_open_under_to() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = SuggestionComposer::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 640));
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    draw(&ui, &window);

    // A draft whose To ends in a name not yet completed.
    ui.set_to("jo".into());
    ui.set_composing(true);
    draw(&ui, &window);
    ui.set_found(ModelRc::new(VecModel::from(vec![
        contact("John", "john@example.com"),
        contact("Joan", "joan@example.com"),
    ])));
    draw(&ui, &window);
    assert!(
        shown(&ui, "Select John").is_none(),
        "suggestions wait for To to have the focus"
    );

    let to = shown(&ui, "To").expect("the To row");
    let to_top = to.map_to_window(LogicalPoint::default()).y;
    let to_height = to.geometry().height();
    // A tap in To, past its label.
    let position = slint::LogicalPosition::new(300.0, to_top + to_height / 2.0);
    for event in [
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
    draw(&ui, &window);

    let first = shown(&ui, "Select John").expect("the suggestions open once To has the focus");
    let first_top = first.map_to_window(LogicalPoint::default()).y;
    assert!(
        first_top > to_top + to_height / 2.0,
        "the suggestions open under To, which starts at {to_top}, not at {first_top}"
    );
}
