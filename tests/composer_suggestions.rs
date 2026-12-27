//! Suggestions follow the active recipient row, including those populated
//! by a local search when changing the sender (#867).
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
    import { ComposeContact } from "../ui/models.slint";
    export { RecipientChip, RecipientChips } from "../ui/models.slint";
    export { MotionSettings } from "../ui/design-system.slint";

    // The composer made as the app makes it, once its window has a size.
    export component SuggestionComposer inherits Window {
        preferred-width: 900px;
        preferred-height: 640px;
        in property <bool> composing;
        in-out property <string> to;
        in-out property <string> cc;
        in-out property <string> bcc;
        in property <[ComposeContact]> found;
        callback lookup(string, bool);
        callback complete(int, string) -> string;

        if root.composing : EmailComposer {
            width: parent.width;
            height: parent.height;
            open: true;
            to <=> root.to;
            cc <=> root.cc;
            bcc <=> root.bcc;
            contact-suggestions: root.found;
            search-contacts(value, account, typed) => { root.lookup(value, typed); }
            select-contact(index, current) => { return root.complete(index, current); }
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
        directory: false,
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

#[test]
fn directory_suggestions_complete_only_the_row_that_was_edited() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = SuggestionComposer::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 640));
    ui.global::<MotionSettings>().set_enabled(false);
    recipient_chips::install(&ui.global::<RecipientChips>());
    ui.set_to("john@example.com".into());
    ui.set_cc("cc@example.com".into());
    ui.set_bcc("private@example.com".into());
    ui.set_composing(true);
    ui.show().unwrap();
    draw(&ui, &window);
    let weak = ui.as_weak();
    ui.on_lookup(move |value, typed| {
        let matches = typed && value.ends_with("ma");
        let mut row = contact("Maya", "maya@example.com");
        row.directory = true;
        weak.unwrap().set_found(if matches {
            ModelRc::new(VecModel::from(vec![row]))
        } else {
            ModelRc::default()
        });
    });
    ui.on_complete(|index, current| {
        assert_eq!(index, 0);
        let prefix = current.strip_suffix("ma").unwrap();
        format!("{prefix}Maya <maya@example.com>, ").into()
    });
    let click = |x, y| {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            ui.window().dispatch_event(event);
        }
        draw(&ui, &window);
    };
    let key = |text: slint::SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        draw(&ui, &window);
    };
    for label in ["Cc", "Bcc"] {
        let row = shown(&ui, label).unwrap();
        let top = row.map_to_window(row.geometry().origin).y;
        click(400., top + row.geometry().height() / 2.);
        key("ma".into());
        let hit = shown(
            &ui,
            "Select Maya, maya@example.com from the company directory",
        )
        .unwrap();
        let at = hit.map_to_window(hit.geometry().origin);
        assert!(at.y > top, "results open below {label}");
        if label == "Cc" {
            key(slint::platform::Key::Return.into());
            assert_eq!(ui.get_cc(), "cc@example.com, Maya <maya@example.com>, ");
            assert_eq!(ui.get_bcc(), "private@example.com");
        } else {
            click(at.x + 80., at.y + 12.);
            assert_eq!(
                ui.get_bcc(),
                "private@example.com, Maya <maya@example.com>, "
            );
            assert_eq!(ui.get_cc(), "cc@example.com, Maya <maya@example.com>, ");
        }
        assert_eq!(ui.get_to(), "john@example.com");
    }
}
