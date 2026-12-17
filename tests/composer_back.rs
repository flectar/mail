//! Back in the composer, Android's or a mouse's, closes the suggestions
//! under To first, as Escape closes them, and asks about the message only
//! once they're closed (#1007).
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::ops::ControlFlow;
use std::rc::Rc;

#[path = "../src/recipient_chips.rs"]
#[allow(dead_code)]
mod recipient_chips;
#[path = "../src/recipient_field.rs"]
#[allow(dead_code)]
mod recipient_field;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailComposer } from "../ui/components/email-composer.slint";
    import { ComposeContact, RecipientChip, RecipientChips } from "../ui/models.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { RecipientChip, RecipientChips }

    // The composer as a phone shows it, and the app's Back.
    export component BackComposer inherits Window {
        preferred-width: 400px;
        preferred-height: 760px;
        in-out property <string> to;
        in property <[ComposeContact]> found;
        out property <int> closings;

        composer := EmailComposer {
            width: parent.width;
            height: parent.height;
            open: true;
            compact: true;
            to <=> root.to;
            contact-suggestions: root.found;
            close => { root.closings += 1; }
        }

        public function back() {
            composer.step-back();
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// A phone-sized composer on screen, and a function that draws a frame of
/// it, which runs what the last event set off.
fn composer() -> (BackComposer, impl Fn()) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = BackComposer::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(400, 760));
    ui.global::<MotionSettings>().set_enabled(false);
    // The chips' Rust side is the app's own, so To splits as sending does.
    recipient_chips::install(&ui.global::<RecipientChips>());
    ui.show().unwrap();
    let draw = {
        let ui = ui.as_weak();
        move || {
            slint::platform::update_timers_and_animations();
            if let Some(ui) = ui.upgrade() {
                ui.window().request_redraw();
            }
            window.draw_if_needed(|_| {});
        }
    };
    draw();
    (ui, draw)
}

/// The shown item with this accessible label.
fn shown(ui: &BackComposer, label: &str) -> Option<ItemRc> {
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

fn tap_at(ui: &BackComposer, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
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
}

fn contact(name: &str, email: &str) -> ComposeContact {
    ComposeContact {
        name: name.into(),
        email: email.into(),
        initials: name[..1].into(),
        avatar_tone: 0,
    }
}

/// Keys typed where the focus is.
fn type_text(ui: &BackComposer, draw: &impl Fn(), text: &str) {
    for character in text.chars() {
        let key = slint::SharedString::from(character.to_string());
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key });
    }
    draw();
}

/// To has the focus and a name partly typed in it, with what the search
/// found for it open under it.
fn open_suggestions(ui: &BackComposer, draw: &impl Fn()) {
    ui.set_found(ModelRc::new(VecModel::from(vec![
        contact("John", "john@example.com"),
        contact("Joan", "joan@example.com"),
    ])));
    draw();
    // A tap in To, past its label.
    let label = shown(ui, "To").expect("the To row's label");
    let corner = label.map_to_window(label.geometry().origin);
    tap_at(ui, 240.0, corner.y + label.geometry().height() / 2.0);
    type_text(ui, draw, "jo");
    assert_eq!(ui.get_to(), "jo");
    assert!(
        shown(ui, "Select John").is_some(),
        "the suggestions open under To"
    );
}

const ASKED: &str = "Discard this draft?";

/// With suggestions open, Back closes them and leaves the message as it
/// was, as Escape does. Only the next Back asks about the message.
#[test]
fn back_closes_the_suggestions_before_it_asks_about_the_message() {
    let (ui, draw) = composer();
    open_suggestions(&ui, &draw);

    ui.invoke_back();
    draw();
    assert!(
        shown(&ui, "Select John").is_none(),
        "Back closes the suggestions"
    );
    assert!(shown(&ui, ASKED).is_none(), "Back leaves the message alone");
    assert_eq!(ui.get_to(), "jo", "what To holds stays");

    ui.invoke_back();
    draw();
    assert!(
        shown(&ui, ASKED).is_some(),
        "the next Back asks about the message"
    );
    assert_eq!(ui.get_closings(), 0);
}

/// A composer with nothing in it closes on Back at once.
#[test]
fn back_closes_an_empty_composer() {
    let (ui, draw) = composer();
    ui.invoke_back();
    draw();
    assert!(shown(&ui, ASKED).is_none());
    assert_eq!(ui.get_closings(), 1);
}

/// The focus stays in To after Back, so typing on brings suggestions back,
/// as it does after Escape.
#[test]
fn typing_after_back_brings_the_suggestions_back() {
    let (ui, draw) = composer();
    open_suggestions(&ui, &draw);
    ui.invoke_back();
    draw();
    assert!(shown(&ui, "Select John").is_none());

    type_text(&ui, &draw, "h");
    assert_eq!(ui.get_to(), "joh", "typing goes on in To");
    assert!(
        shown(&ui, "Select John").is_some(),
        "the suggestions come back with typing"
    );
}
