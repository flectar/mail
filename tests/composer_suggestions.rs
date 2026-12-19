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

    // The composer made as the app makes it, once its window has a size.
    export component SuggestionComposer inherits Window {
        preferred-width: 900px;
        preferred-height: 640px;
        in property <bool> composing;
        in-out property <string> to;
        in-out property <string> cc;
        in-out property <string> bcc;
        in property <[ComposeContact]> found;
        callback search-contacts(string, int);
        callback select-contact(int, string) -> string;

        if root.composing : EmailComposer {
            width: parent.width;
            height: parent.height;
            open: true;
            to <=> root.to;
            cc <=> root.cc;
            bcc <=> root.bcc;
            contact-suggestions: root.found;
            search-contacts(value, account) => { root.search-contacts(value, account); }
            select-contact(index, recipients) => { return root.select-contact(index, recipients); }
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
    recipient_chips::install(&ui.global::<RecipientChips>());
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

    // Dismiss the To suggestion menu before interacting with Cc and Bcc,
    // since the inline suggestion overlay sits over the rows below To.
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: slint::platform::Key::Escape.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: slint::platform::Key::Escape.into(),
    });
    draw(&ui, &window);
    assert!(
        shown(&ui, "Select John").is_none(),
        "Escape should dismiss the To suggestions menu"
    );

    // Wire search/select handlers and verify Cc and Bcc suggestions behave the same way.
    let searched = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let searched_for_cb = searched.clone();
    ui.on_search_contacts(move |value, _| {
        searched_for_cb.borrow_mut().push(value.to_string());
    });
    ui.on_select_contact(|index, _| {
        if index == 0 {
            "john@example.com".into()
        } else {
            "joan@example.com".into()
        }
    });

    let tap = |position: slint::LogicalPosition| {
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
    };
    let type_text = |text: &str| {
        for ch in text.chars() {
            let s: slint::SharedString = ch.to_string().into();
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text: s });
        }
        draw(&ui, &window);
    };
    let shown_row = |label: &str| -> Option<ItemRc> {
        let inner = WindowInner::from_pub(ui.window());
        ItemRc::new_root(inner.component()).visit_descendants(|item| {
            if item.is_visible()
                && item.map_to_window(LogicalPoint::default()).x < 100.0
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
    };

    // Open Cc and Bcc rows.
    ui.set_to("alice@example.com".into());
    ui.set_cc(" ".into());
    ui.set_bcc(" ".into());
    draw(&ui, &window);
    ui.set_cc("".into());
    ui.set_bcc("".into());
    draw(&ui, &window);

    // Focus Cc, type "jo", verify suggestions open under Cc and select into Cc.
    let cc = shown_row("Cc").expect("the Cc row");
    let cc_top = cc.map_to_window(LogicalPoint::default()).y;
    let cc_height = cc.geometry().height();
    tap(slint::LogicalPosition::new(300.0, cc_top + cc_height / 2.0));
    type_text("jo");
    assert!(
        searched.borrow().iter().any(|q| q == "jo"),
        "typing in Cc should trigger search-contacts (got {:?})",
        searched.borrow()
    );
    let cc_suggestion = shown(&ui, "Select John").expect("suggestions open under Cc");
    let cc_suggestion_top = cc_suggestion.map_to_window(LogicalPoint::default()).y;
    assert!(
        cc_suggestion_top > cc_top + cc_height / 2.0,
        "suggestions should open under Cc ({cc_top}), got {cc_suggestion_top}"
    );
    let cc_pick_pos = cc_suggestion.map_to_window(LogicalPoint::default());
    tap(slint::LogicalPosition::new(
        cc_pick_pos.x + 20.0,
        cc_pick_pos.y + 10.0,
    ));
    assert_eq!(ui.get_cc().as_str(), "john@example.com");
    assert_eq!(ui.get_to().as_str(), "alice@example.com");

    // Focus Bcc, type "jo", verify suggestions open under Bcc and select into Bcc.
    searched.borrow_mut().clear();
    let bcc = shown_row("Bcc").expect("the Bcc row");
    let bcc_top = bcc.map_to_window(LogicalPoint::default()).y;
    let bcc_height = bcc.geometry().height();
    tap(slint::LogicalPosition::new(
        300.0,
        bcc_top + bcc_height / 2.0,
    ));
    type_text("jo");
    assert!(
        searched.borrow().iter().any(|q| q == "jo"),
        "typing in Bcc should trigger search-contacts (got {:?})",
        searched.borrow()
    );
    let bcc_suggestion = shown(&ui, "Select Joan").expect("suggestions open under Bcc");
    let bcc_suggestion_top = bcc_suggestion.map_to_window(LogicalPoint::default()).y;
    assert!(
        bcc_suggestion_top > bcc_top + bcc_height / 2.0,
        "suggestions should open under Bcc ({bcc_top}), got {bcc_suggestion_top}"
    );
    let bcc_pick_pos = bcc_suggestion.map_to_window(LogicalPoint::default());
    tap(slint::LogicalPosition::new(
        bcc_pick_pos.x + 20.0,
        bcc_pick_pos.y + 10.0,
    ));
    assert_eq!(ui.get_bcc().as_str(), "joan@example.com");
    assert_eq!(ui.get_cc().as_str(), "john@example.com");
    assert_eq!(ui.get_to().as_str(), "alice@example.com");
}
