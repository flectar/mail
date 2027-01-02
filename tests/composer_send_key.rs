//! Ctrl+Return, Cmd+Return on a Mac, does what the Send button does from every
//! field and button of a message, not only from its text (#2098). Menus,
//! questions, input methods and suggestions keep their own Return.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::{InternalKeyEvent, KeyEventType};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, TextInput};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

#[path = "../src/recipient_chips.rs"]
#[allow(dead_code)]
mod recipient_chips;
#[path = "../src/recipient_field.rs"]
#[allow(dead_code)]
mod recipient_field;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ComposeDialog } from "../ui/dialogs/compose-dialog.slint";
    import { QuickReply, QuickReplyCard } from "../ui/quick-reply.slint";
    export { QuickReply }
    export { ComposerUi } from "../ui/components/composer-ui.slint";
    export { FindInText } from "../ui/components/composer-find.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { AccountMailPreferences } from "../ui/components/account-mail-preferences.slint";
    export { SendAndArchive } from "../ui/send-and-archive.slint";
    export { AccountRow, ComposeAttachment, ComposeContact, RecipientChip, RecipientChips } from "../ui/models.slint";

    export component Message inherits Window {
        in property <bool> compact;
        in property <bool> covered;
        in property <bool> replying;
        ComposeDialog {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            covered: root.covered;
        }
        if root.replying : QuickReplyCard { width: parent.width; }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

const TEXT: &str = "Write your message…";

struct Writing {
    ui: Message,
    window: Rc<MinimalSoftwareWindow>,
    /// Who each message went to, in To, Cc and Bcc.
    sent: Rc<RefCell<Vec<[String; 3]>>>,
}

impl Writing {
    /// A message to Ann, with Cc, Bcc, a subject and a file.
    fn new(mode: &str, compact: bool) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = Message::new().unwrap();
        recipient_chips::install(&ui.global::<RecipientChips>());
        ui.global::<MotionSettings>().set_enabled(false);
        ui.global::<AccountMailPreferences>()
            .set_composer_preferences_ready(true);
        ui.set_compact(compact);
        let width = if compact { 420 } else { 1000 };
        ui.window().set_size(slint::PhysicalSize::new(width, 800));
        ui.show().unwrap();
        let composer = ui.global::<ComposerUi>();
        let sent: Rc<RefCell<Vec<[String; 3]>>> = Rc::default();
        composer.on_save({
            let sent = sent.clone();
            move |_, to, cc, bcc, _, _, send| {
                assert!(send, "a draft was saved instead");
                sent.borrow_mut().push([to.into(), cc.into(), bcc.into()]);
            }
        });
        composer.set_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "me@example.com".into(),
            ..Default::default()
        }])));
        composer.set_account_id(1);
        composer.set_mode(mode.into());
        composer.set_to("ann@example.com".into());
        composer.set_cc("bob@example.com".into());
        composer.set_bcc("cleo@example.com".into());
        composer.set_subject("Plan".into());
        composer.set_attachments(ModelRc::new(VecModel::from(vec![ComposeAttachment {
            name: "plan.pdf".into(),
            format: "PDF".into(),
            size: "1 MB".into(),
        }])));
        composer.set_openings(1);
        composer.set_open(true);
        let writing = Self { ui, window, sent };
        writing.settle();
        writing
    }

    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            self.window.draw_if_needed(|_| {});
        }
    }

    fn press(&self, held: &[Key], key: impl Into<SharedString>) {
        let window = self.ui.window();
        let text = key.into();
        let held = held.iter().map(|key| SharedString::from(*key));
        for text in held.clone() {
            window.dispatch_event(WindowEvent::KeyPressed { text });
        }
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        for text in held {
            window.dispatch_event(WindowEvent::KeyReleased { text });
        }
        self.settle();
    }

    fn key(&self, key: impl Into<SharedString>) {
        self.press(&[], key);
    }

    fn type_in(&self, text: &str) {
        for letter in text.chars() {
            self.key(letter);
        }
    }

    /// Presses Send's key, and tells how many messages went.
    fn send(&self) -> usize {
        let before = self.sent.borrow().len();
        self.press(&[Key::Control], Key::Return);
        self.sent.borrow().len() - before
    }

    /// Holds Send's key down until it has come four times.
    fn hold_send(&self) {
        let window = self.ui.window();
        let held = SharedString::from(Key::Control);
        window.dispatch_event(WindowEvent::KeyPressed { text: held.clone() });
        self.hold(Key::Return);
        window.dispatch_event(WindowEvent::KeyReleased { text: held });
        self.settle();
    }

    /// Holds a key down until it has come four times.
    fn hold(&self, key: Key) {
        let window = self.ui.window();
        let text = SharedString::from(key);
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        for _ in 0..3 {
            self.settle();
            window.dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    /// What is typed in the field that has the keyboard, without its chips.
    fn typed(&self) -> String {
        let inner = WindowInner::from_pub(self.ui.window());
        let item = inner.focus_item.borrow().upgrade().unwrap();
        let field = item.downcast::<TextInput>().expect("a text field");
        field.as_pin_ref().text().into()
    }

    fn compose(&self, word: &str) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(InternalKeyEvent {
                event_type: KeyEventType::UpdateComposition,
                preedit_text: word.into(),
                ..InternalKeyEvent::default()
            }));
        self.settle();
    }

    /// What screen readers call the control with the focus.
    fn focused(&self) -> String {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut item = inner.focus_item.borrow().upgrade();
        while let Some(current) = item {
            if current.accessible_role() != AccessibleRole::None {
                return label(&current);
            }
            item = current.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        String::new()
    }

    /// Goes there with Tab, from the subject on or back from it.
    fn go(&self, name: &str) {
        for key in [Key::Backtab, Key::Tab] {
            self.click(if self.find("Subject").is_some() {
                "Subject"
            } else {
                "Name"
            });
            for _ in 0..30 {
                if self.focused() == name {
                    return;
                }
                self.key(key);
            }
        }
        panic!("Tab doesn't come to {name:?}");
    }

    /// The last of the controls that show with this name.
    fn find(&self, name: &str) -> Option<ItemRc> {
        let last = RefCell::new(None);
        let root = WindowInner::from_pub(self.ui.window()).component();
        let _ = ItemRc::new_root(root).visit_descendants(|item| -> ControlFlow<()> {
            if item.is_visible() && label(item) == name {
                last.replace(Some(item.clone()));
            }
            ControlFlow::Continue(())
        });
        last.into_inner()
    }

    fn click(&self, name: &str) {
        let item = self.find(name).unwrap_or_else(|| panic!("no {name:?}"));
        let place = item.map_to_window(item.geometry().center());
        let position = LogicalPosition::new(place.x, place.y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        self.settle();
    }

    fn menu_is_open(&self) -> bool {
        !WindowInner::from_pub(self.ui.window())
            .active_popups()
            .is_empty()
    }

    fn composer(&self) -> ComposerUi<'_> {
        self.ui.global()
    }
}

fn label(item: &ItemRc) -> String {
    item.accessible_string_property(AccessibleStringProperty::Label)
        .unwrap_or_default()
        .into()
}

/// Runs each case on a thread of its own, as a thread has one platform.
fn on_its_own(case: impl FnOnce() + Send + 'static) {
    std::thread::spawn(case).join().unwrap();
}

const PLACES: [&str; 8] = [
    "From",
    "To",
    "Cc",
    "Bcc",
    "Subject",
    TEXT,
    "Remove attachment",
    "Attach files",
];

#[test]
fn the_key_sends_once_from_every_field_and_button() {
    for compact in [false, true] {
        on_its_own(move || {
            let writing = Writing::new("new", compact);
            for name in PLACES {
                writing.go(name);
                writing.send();
                let sent = writing.sent.take();
                let to = ["ann@example.com", "bob@example.com", "cleo@example.com"];
                assert_eq!(sent, [to], "{name}, phone {compact}");
                assert!(!writing.menu_is_open(), "{name}, phone {compact}");
            }
        });
    }
}

/// The Windows key, Control on a Mac, has other uses with Return there.
const OTHERS: [&[Key]; 3] = [&[], &[Key::Meta], &[Key::Control, Key::Meta]];

#[test]
fn return_sends_with_ctrl_alone() {
    let writing = Writing::new("new", false);
    for name in ["To", "Cc", "Bcc", "Subject", TEXT] {
        for held in OTHERS {
            writing.go(name);
            writing.press(held, Key::Return);
            assert!(writing.sent.borrow().is_empty(), "{held:?} in {name}");
        }
    }
}

#[test]
fn a_quick_reply_goes_with_the_same_key() {
    let writing = Writing::new("new", false);
    writing.composer().set_open(false);
    writing.ui.set_replying(true);
    let reply = writing.ui.global::<QuickReply>();
    let sent = Rc::new(RefCell::new(0));
    reply.on_send({
        let sent = sent.clone();
        move || *sent.borrow_mut() += 1
    });
    reply.set_ready(true);
    reply.set_written("Yes".into());
    writing.settle();
    writing.click("Your reply");
    for held in OTHERS {
        writing.press(held, Key::Return);
        assert_eq!(sent.take(), 0, "{held:?}");
    }
    writing.press(&[Key::Control], Key::Return);
    assert_eq!(sent.take(), 1);
}

/// A key held down would go past what the first press was told.
#[test]
fn a_held_key_sends_once() {
    let writing = Writing::new("new", false);
    for name in ["Subject", TEXT] {
        writing.go(name);
        writing.hold_send();
        assert_eq!(writing.sent.take().len(), 1, "{name}");
    }
    assert_eq!(writing.composer().get_body(), "", "the key is no new line");
}

/// The key that opens a chip would make a chip of it again.
#[test]
fn a_held_return_edits_a_recipient_once() {
    let writing = Writing::new("new", false);
    writing.go("To");
    writing.key(Key::LeftArrow);
    writing.hold(Key::Return);
    assert_eq!(writing.typed(), "ann@example.com", "the chip is edited");

    writing.hold(Key::Return);
    assert_eq!(writing.typed(), "", "the address is a chip again");
    assert_eq!(writing.focused(), "To", "the key goes no further");
    assert_eq!(writing.composer().get_to(), "ann@example.com");
}

#[test]
fn nothing_goes_while_the_message_cannot_be_sent() {
    let writing = Writing::new("new", false);
    let composer = writing.composer();
    for name in PLACES {
        writing.go(name);
        composer.set_attaching_files(true);
        writing.settle();
        assert_eq!(writing.send(), 0, "{name} while files come");
        assert!(!writing.menu_is_open(), "{name}");
        composer.set_attaching_files(false);
        writing.settle();
    }
    for clear in [ComposerUi::set_to, ComposerUi::set_cc, ComposerUi::set_bcc] {
        clear(&composer, "".into());
    }
    writing.settle();
    for name in ["To", "Subject", TEXT] {
        writing.go(name);
        assert_eq!(writing.send(), 0, "{name} without anyone to go to");
    }
    assert_eq!(composer.get_body(), "", "the key is no new line");
}

#[test]
fn an_address_being_typed_goes_along() {
    for (name, place) in [("To", 0), ("Cc", 1), ("Bcc", 2)] {
        on_its_own(move || {
            let writing = Writing::new("new", false);
            writing.go(name);
            writing.type_in("dora@example.com");
            assert_eq!(writing.send(), 1, "{name}");
            let to = writing.sent.borrow()[0][place].clone();
            assert!(to.ends_with("@example.com, dora@example.com"), "{to}");
            // Return makes it a chip. Typed again it is there already, as when the
            // field loses the cursor to the button.
            writing.key(Key::Return);
            writing.type_in("dora@example.com");
            assert_eq!(writing.send(), 1, "{name}");
            assert_eq!(writing.sent.borrow()[1][place], to);
        });
    }
}

#[test]
fn an_open_suggestion_is_taken_by_return_and_not_by_sending() {
    let writing = Writing::new("new", false);
    let composer = writing.composer();
    let weak = writing.ui.as_weak();
    composer.on_search_contacts(move |value, _, typed| {
        let dora = ComposeContact {
            name: "Dora".into(),
            email: "dora@example.com".into(),
            initials: "D".into(),
            ..Default::default()
        };
        let found = if typed && value.ends_with("dor") {
            vec![dora]
        } else {
            Vec::new()
        };
        let ui = weak.unwrap();
        ui.global::<ComposerUi>()
            .set_contact_suggestions(ModelRc::new(VecModel::from(found)));
    });
    composer.on_select_contact(|_, _| "ann@example.com, dora@example.com".into());
    writing.go("To");
    writing.type_in("dor");
    assert!(writing.find("Select Dora").is_some());
    assert_eq!(writing.send(), 1);
    assert_eq!(writing.sent.borrow()[0][0], "ann@example.com, dor");
    assert!(writing.find("Select Dora").is_none(), "the list closes");

    composer.set_to("ann@example.com".into());
    writing.go("To");
    writing.type_in("dor");
    assert!(writing.find("Select Dora").is_some());
    writing.key(Key::Return);
    assert_eq!(composer.get_to(), "ann@example.com, dora@example.com");
    assert_eq!(writing.sent.borrow().len(), 1);
}

#[test]
fn an_input_method_finishes_its_word_first() {
    let writing = Writing::new("new", false);
    for name in ["To", "Cc", "Bcc", "Subject", TEXT] {
        writing.go(name);
        writing.compose("안녕");
        assert_eq!(writing.send(), 0, "{name}");
        writing.compose("");
        assert_eq!(writing.send(), 1, "{name}");
    }
}

#[test]
fn menus_questions_and_the_find_bar_keep_their_keys() {
    let writing = Writing::new("new", false);
    let composer = writing.composer();
    writing.go("From");
    writing.key(Key::Return);
    assert!(writing.menu_is_open());
    assert_eq!(writing.send(), 0, "a menu");
    writing.key(Key::Escape);
    if writing.menu_is_open() {
        writing.key(Key::Escape);
    }

    writing.go("Subject");
    composer.set_send_check("subject".into());
    composer.set_send_check_open(true);
    writing.settle();
    assert_eq!(writing.send(), 0, "a question");
    composer.set_send_check_open(false);
    writing.settle();

    writing.ui.set_covered(true);
    writing.settle();
    assert_eq!(writing.send(), 0, "something over the message");
    writing.ui.set_covered(false);
    writing.settle();

    writing.ui.global::<FindInText>().set_open(true);
    writing.settle();
    assert_eq!(writing.send(), 0, "the find bar");
    let replaced = Rc::new(RefCell::new(0));
    writing.ui.global::<FindInText>().on_replace_all({
        let replaced = replaced.clone();
        move |_, _| *replaced.borrow_mut() += 1
    });
    for name in [
        "Replace with",
        "Previous match",
        "Next match",
        "Replace all",
    ] {
        writing.go(name);
        assert_eq!(writing.send(), 0, "{name}");
    }
    assert_eq!(replaced.take(), 1, "the button keeps the key");
    writing.go("Subject");
    assert_eq!(writing.send(), 1, "beside the find bar");
}

/// The key people gave Send and archive comes before Send, in every field.
#[test]
fn send_and_archive_has_its_key_in_every_field() {
    let writing = Writing::new("new", false);
    let archived = Rc::new(RefCell::new(0));
    writing.composer().on_send_and_archive({
        let archived = archived.clone();
        move || *archived.borrow_mut() += 1
    });
    writing
        .ui
        .global::<SendAndArchive>()
        .on_has_key(|text, control, _, _, _| control && text == SharedString::from(Key::Return));
    for name in PLACES {
        writing.go(name);
        writing.hold_send();
        assert!(writing.sent.borrow().is_empty(), "{name}");
        assert_eq!(archived.take(), 1, "{name}");
    }
}

#[test]
fn a_signature_is_saved_with_the_key() {
    let writing = Writing::new("signature", false);
    let saved = Rc::new(RefCell::new(0));
    writing.composer().on_save_signature({
        let saved = saved.clone();
        move || *saved.borrow_mut() += 1
    });
    for name in ["Name", TEXT] {
        writing.go(name);
        writing.hold_send();
        assert!(writing.sent.borrow().is_empty(), "{name}");
        assert_eq!(saved.take(), 1, "{name}");
    }
}
