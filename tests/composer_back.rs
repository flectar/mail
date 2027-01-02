//! Back in the composer, Android's or a mouse's, closes what is open over
//! the message first, as Escape or Cancel closes it, and asks about the
//! message only once nothing is (#1007).
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;

#[path = "../src/keyboard_keys.rs"]
mod keyboard_keys;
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
    import { ComposeContact, EmailTemplateRow, RecipientChip, RecipientChips } from "../ui/models.slint";
    import { AccountMailPreferences } from "../ui/components/account-mail-preferences.slint";
    import { FindInText } from "../ui/components/composer-find.slint";
    import { InstalledFonts } from "../ui/components/font-picker.slint";
    export { KeyChord, KeyboardKeys } from "../ui/components/kbd.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { PageTop } from "../ui/components/back-to-top.slint";
    export { AccountMailPreferences, FindInText, InstalledFonts, RecipientChip, RecipientChips }
    export { TemplateForm } from "../ui/template-form.slint";
    export { UnsavedChanges, UnsavedForm } from "../ui/unsaved-changes.slint";

    // The composer as a phone shows it, and the app's Back.
    export component BackComposer inherits Window {
        preferred-width: 400px;
        preferred-height: 760px;
        in-out property <string> to;
        in-out property <string> body;
        in property <int> start;
        in property <int> end;
        in property <[ComposeContact]> found;
        in property <[EmailTemplateRow]> templates;
        in-out property <bool> send-check-open;
        out property <string> send-check-answer;
        in-out property <bool> translate-open;
        out property <int> translate-cancels;
        out property <int> closings;
        in property <int> openings;
        in property <string> mode: "new";
        in property <bool> signature-edited;
        in property <int> discard-asks;

        composer := EmailComposer {
            openings: root.openings;
            mode: root.mode;
            signature-edited: root.signature-edited;
            discard-asks: root.discard-asks;
            width: parent.width;
            height: parent.height;
            open: true;
            compact: true;
            to <=> root.to;
            body <=> root.body;
            selection-start: root.start;
            selection-end: root.end;
            contact-suggestions: root.found;
            templates: root.templates;
            send-check: "subject";
            send-check-open <=> root.send-check-open;
            answer-send-check(answer) => { root.send-check-answer = answer; }
            translate-open <=> root.translate-open;
            translate-cancelled => { root.translate-cancels += 1; }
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
    ui.global::<KeyboardKeys>().on_chord(keyboard_keys::chord);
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

/// A tap in the middle of the item.
fn tap(ui: &BackComposer, item: &ItemRc) {
    let corner = item.map_to_window(item.geometry().origin);
    let size = item.geometry().size;
    tap_at(
        ui,
        corner.x + size.width / 2.0,
        corner.y + size.height / 2.0,
    );
}

/// Taps the shown item with this accessible label.
fn tap_label(ui: &BackComposer, draw: &impl Fn(), label: &str) {
    let item = shown(ui, label).unwrap_or_else(|| panic!("no {label} shown"));
    tap(ui, &item);
    draw();
}

/// Chooses the entry with this label in the open menu, as a screen reader
/// does.
fn choose_in_menu(ui: &BackComposer, draw: &impl Fn(), label: &str) {
    let entry = WindowInner::from_pub(ui.window())
        .active_popups()
        .iter()
        .find_map(|popup| {
            ItemRc::new_root(popup.component.clone()).visit_descendants(|item| {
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
        })
        .unwrap_or_else(|| panic!("no {label} in an open menu"));
    entry.accessible_action(&AccessibilityAction::Default);
    draw();
}

/// Scrolls the toolbar to its end, past what a phone's width shows of it.
fn scroll_toolbar(ui: &BackComposer, draw: &impl Fn()) {
    let bold = shown(ui, "Bold · Ctrl+B").expect("the toolbar");
    let corner = bold.map_to_window(bold.geometry().origin);
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(corner.x, corner.y + 8.0),
        delta_x: -1000.0,
        delta_y: 0.0,
    });
    draw();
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

/// Back on the question about the message keeps the message, as Keep does.
#[test]
fn back_on_the_question_keeps_the_message() {
    let (ui, draw) = composer();
    ui.set_to("ann@example.com".into());
    draw();
    ui.invoke_back();
    draw();
    assert!(shown(&ui, ASKED).is_some());

    ui.invoke_back();
    draw();
    assert!(shown(&ui, ASKED).is_none(), "Back closes the question");
    assert_eq!(ui.get_closings(), 0, "and keeps the message");
    assert_eq!(ui.get_to(), "ann@example.com");
}

/// An email link saves the message that is open and puts another one in its
/// place, with `open` true all along.
#[test]
fn a_question_goes_with_the_message_it_is_about() {
    let (ui, draw) = composer();
    ui.set_to("ann@example.com".into());
    draw();
    ui.invoke_back();
    draw();
    assert!(shown(&ui, ASKED).is_some());

    ui.set_openings(1);
    draw();
    assert!(shown(&ui, ASKED).is_none());
    assert_eq!(ui.get_closings(), 0, "the new message stays");
}

/// Back closes the bar for finding text, and only the next one the message.
#[test]
fn back_closes_the_find_bar() {
    let (ui, draw) = composer();
    ui.set_body("Hello world".into());
    draw();
    let find = ui.global::<FindInText>();
    find.invoke_show();
    draw();
    assert!(shown(&ui, "Find in message").is_some(), "the bar opens");

    ui.invoke_back();
    draw();
    assert!(!find.get_open(), "Back closes the bar");
    assert!(shown(&ui, "Find in message").is_none());
    assert!(shown(&ui, ASKED).is_none(), "Back leaves the message alone");
    assert_eq!(ui.get_closings(), 0);

    ui.invoke_back();
    draw();
    assert!(
        shown(&ui, ASKED).is_some(),
        "the next one is for the message"
    );
}

/// Back closes the link editor and leaves the message as it was.
#[test]
fn back_closes_the_link_editor() {
    let (ui, draw) = composer();
    ui.set_body("Hello world".into());
    ui.set_start(0);
    ui.set_end(5);
    draw();
    scroll_toolbar(&ui, &draw);
    tap_label(&ui, &draw, "Add or edit link · Ctrl+K");
    assert!(shown(&ui, "Add link").is_some(), "the link editor opens");

    ui.invoke_back();
    draw();
    assert!(
        shown(&ui, "Add link").is_none(),
        "Back closes the link editor"
    );
    assert!(shown(&ui, ASKED).is_none(), "Back leaves the message alone");
    assert_eq!(ui.get_closings(), 0);
}

/// Back steps out of the templates as Escape does, from the delete question
/// to the list, from a template being written to the list, and from the list
/// to the message.
#[test]
fn back_steps_out_of_the_templates_one_step_at_a_time() {
    let (ui, draw) = composer();
    ui.set_templates(ModelRc::new(VecModel::from(vec![EmailTemplateRow {
        id: 1,
        name: "Thanks".into(),
        shortcut: "".into(),
        subject: "".into(),
        body_text: "Thank you".into(),
    }])));
    draw();
    scroll_toolbar(&ui, &draw);
    tap_label(&ui, &draw, "Insert");
    choose_in_menu(&ui, &draw, "Email template…");
    assert!(shown(&ui, "New template").is_some(), "the templates open");

    tap_label(&ui, &draw, "Delete template");
    assert!(shown(&ui, "Delete email template?").is_some());
    ui.invoke_back();
    draw();
    assert!(
        shown(&ui, "Delete email template?").is_none(),
        "Back closes the delete question"
    );
    assert!(shown(&ui, "New template").is_some(), "and leaves the list");

    tap_label(&ui, &draw, "New template");
    assert!(shown(&ui, "New email template").is_some());
    ui.invoke_back();
    draw();
    assert!(shown(&ui, "New email template").is_none());
    assert!(
        shown(&ui, "New template").is_some(),
        "Back goes from a template being written to the list"
    );

    ui.invoke_back();
    draw();
    assert!(shown(&ui, "New template").is_none(), "Back closes the list");
    assert_eq!(ui.get_closings(), 0);

    ui.invoke_back();
    draw();
    assert_eq!(ui.get_closings(), 1, "and then the empty message");
}

/// On a phone they are a page over the message, which a tap on an iPhone's
/// status bar takes back to its top. Under a question it stays as it is.
#[test]
fn a_tap_takes_the_templates_back_to_their_top() {
    const FIRST: &str = "Insert template Thanks 0";
    let (ui, draw) = composer();
    let templates = (0..40).map(|id| EmailTemplateRow {
        id,
        name: format!("Thanks {id}").into(),
        ..Default::default()
    });
    ui.set_templates(ModelRc::new(VecModel::from_iter(templates)));
    draw();
    scroll_toolbar(&ui, &draw);
    tap_label(&ui, &draw, "Insert");
    choose_in_menu(&ui, &draw, "Email template…");
    assert!(shown(&ui, FIRST).is_some(), "the templates open");
    let scroll_away = || {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(200.0, 400.0),
            delta_x: 0.0,
            delta_y: -600.0,
        });
        draw();
        assert!(shown(&ui, FIRST).is_none(), "the list scrolls");
    };
    // As the app asks the composer. The list glides there.
    let tap_status_bar = || {
        let top = ui.global::<PageTop>();
        top.set_page("composer".into());
        top.set_requests(top.get_requests() + 1);
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(16));
            draw();
        }
    };

    scroll_away();
    tap_status_bar();
    assert!(shown(&ui, FIRST).is_some(), "the first one shows again");

    scroll_away();
    tap_label(&ui, &draw, "Delete template");
    assert!(shown(&ui, "Delete email template?").is_some());
    tap_status_bar();
    assert!(shown(&ui, FIRST).is_none(), "the page under a question");
}

/// A template with something written asks before Back closes it, and one
/// left as it opened doesn't.
#[test]
fn a_changed_template_asks_before_it_closes() {
    const ASKED: &str = "Discard changes to this template?";
    let (ui, draw) = composer();
    scroll_toolbar(&ui, &draw);
    tap_label(&ui, &draw, "Insert");
    choose_in_menu(&ui, &draw, "Email template…");
    tap_label(&ui, &draw, "New template");
    ui.global::<TemplateForm>().set_name("Thanks".into());

    ui.invoke_back();
    draw();
    assert!(shown(&ui, ASKED).is_some());
    ui.invoke_back();
    draw();
    assert!(shown(&ui, ASKED).is_none(), "Back keeps the template");
    assert_eq!(ui.global::<TemplateForm>().get_name(), "Thanks");

    tap_label(&ui, &draw, "Cancel");
    assert!(shown(&ui, ASKED).is_some());
    tap_label(&ui, &draw, "Discard changes");
    assert!(shown(&ui, "New email template").is_none());
    assert!(shown(&ui, "New template").is_some(), "the list is back");
    assert_eq!(ui.get_closings(), 0);
}

/// The app asks about a signature with changes before it ends, and hears the
/// answer.
#[test]
fn a_signature_answers_the_app_that_ends() {
    const ASKED: &str = "Discard changes to this signature?";
    let (ui, draw) = composer();
    let answers = Rc::new(RefCell::new(Vec::new()));
    let log = answers.clone();
    ui.global::<UnsavedChanges>()
        .on_answered(move |form, discarded| log.borrow_mut().push((form, discarded)));
    ui.set_mode("signature".into());
    ui.set_signature_edited(true);
    draw();
    for ask in 1..=2 {
        ui.set_discard_asks(ask);
        draw();
        draw();
        assert!(shown(&ui, ASKED).is_some());
        assert!(answers.borrow().is_empty());
        tap_label(
            &ui,
            &draw,
            ["Keep editing", "Discard changes"][ask as usize - 1],
        );
        assert_eq!(
            answers.borrow_mut().pop(),
            Some((UnsavedForm::Signature, ask == 2))
        );
        assert_eq!(ui.get_closings(), ask - 1);
    }
}

/// Back answers the check before sending as its Cancel does.
#[test]
fn back_cancels_the_check_before_sending() {
    let (ui, draw) = composer();
    ui.set_send_check_open(true);
    draw();
    assert!(shown(&ui, "Send without a subject?").is_some());

    ui.invoke_back();
    draw();
    assert!(
        shown(&ui, "Send without a subject?").is_none(),
        "Back closes the check"
    );
    assert!(!ui.get_send_check_open());
    assert_eq!(ui.get_send_check_answer(), "cancel", "as its Cancel does");
    assert_eq!(ui.get_closings(), 0);
}

/// Back closes the translate editor, the sender picker and the installed
/// fonts, each as its own Cancel or Escape does.
#[test]
fn back_closes_the_translate_editor_and_the_pickers() {
    let (ui, draw) = composer();
    ui.set_translate_open(true);
    draw();
    assert!(shown(&ui, "Translate the message").is_some());
    ui.invoke_back();
    draw();
    assert!(!ui.get_translate_open(), "Back closes the translate editor");
    assert_eq!(ui.get_translate_cancels(), 1, "which ends its work");

    ui.set_translate_open(true);
    draw();
    let key = slint::SharedString::from(Key::Escape);
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key });
    draw();
    assert!(!ui.get_translate_open(), "Escape closes it as well");
    assert_eq!(ui.get_translate_cancels(), 2);

    let preferences = ui.global::<AccountMailPreferences>();
    preferences.set_composer_sender_picker_open(true);
    draw();
    assert!(shown(&ui, "Send from").is_some());
    ui.invoke_back();
    draw();
    assert!(
        !preferences.get_composer_sender_picker_open(),
        "Back closes the sender picker"
    );

    // A desktop lists its fonts, and a window as narrow as a phone shows
    // this composer.
    ui.global::<InstalledFonts>().set_offered(true);
    draw();
    tap_label(&ui, &draw, "Font");
    for key in [Key::End, Key::Return] {
        let key = slint::SharedString::from(key);
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key });
    }
    draw();
    assert!(shown(&ui, "Installed fonts").is_some());
    ui.invoke_back();
    draw();
    assert!(
        shown(&ui, "Installed fonts").is_none(),
        "Back closes the installed fonts"
    );
    assert_eq!(ui.get_closings(), 0);
}
