//! Where the keyboard goes in a message: from the subject to the text with Tab
//! (#1807), through the toolbar, which is one stop with arrow keys inside, and
//! back to where it was as the email templates, the addresses to send from or
//! the times for sending and reminding (#1847) close.
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

#[path = "../src/form_focus.rs"]
mod form_focus;
#[path = "../src/input_method.rs"]
#[allow(dead_code)]
mod input_method;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { BoundComposer, ComposerUi } from "../ui/components/composer-ui.slint";
    import { WhenChoice, WhenDialog, WhenUi } from "../ui/dialogs/when-dialog.slint";
    export { WhenChoice, WhenUi }
    export { FindInText } from "../ui/components/composer-find.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { AccountRow, EmailTemplateRow } from "../ui/models.slint";
    export { FormFocus } from "../ui/form-focus.slint";
    export { AccountMailPreferences } from "../ui/components/account-mail-preferences.slint";
    export { SearchChoice } from "../ui/components/search-picker.slint";
    export { ComposerUi }
    export { ComposeAttachment, ComposeLink, SendCheckFiles } from "../ui/models.slint";

    export component Message inherits Window {
        in property <bool> compact;
        preferred-width: 820px;
        preferred-height: 700px;

        BoundComposer {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            windowed: true;
        }

        if WhenUi.open : WhenDialog {
            width: parent.width;
            height: parent.height;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

struct Writing {
    ui: Message,
    window: Rc<MinimalSoftwareWindow>,
}

impl Writing {
    /// A message with a recipient, whose text has the cursor.
    fn new(mode: &str) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = Message::new().unwrap();
        form_focus::connect(&ui);
        ui.global::<MotionSettings>().set_enabled(false);
        ui.window().set_size(slint::PhysicalSize::new(1000, 700));
        ui.show().unwrap();
        let composer = ui.global::<ComposerUi>();
        composer.set_mode(mode.into());
        composer.set_to("Ann <ann@example.com>".into());
        composer.set_templates(ModelRc::new(VecModel::from(vec![EmailTemplateRow {
            id: 1,
            name: "Weekly report".into(),
            ..Default::default()
        }])));
        composer.set_openings(1);
        composer.set_open(true);
        let writing = Self { ui, window };
        writing.settle();
        writing
    }

    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            let size = self.window.size();
            self.window.draw_if_needed(|renderer| {
                let width = size.width as usize;
                let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
                renderer.render(&mut pixels, width);
            });
        }
    }

    /// Until the text has stopped scrolling.
    fn rest(&self) {
        let composer = self.ui.global::<ComposerUi>();
        let mut last = f32::MAX;
        while composer.get_editor_scroll_y() != last {
            last = composer.get_editor_scroll_y();
            std::thread::sleep(std::time::Duration::from_millis(50));
            self.settle();
        }
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    /// Presses the key until this control has the focus.
    fn go(&self, key: Key, name: &str) {
        for _ in 0..40 {
            if self.focused() == name {
                return;
            }
            self.key(key);
        }
        panic!("{key:?} doesn't come to {name:?}");
    }

    /// What screen readers call the control with the focus. The part of a
    /// button that has it says nothing itself.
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

    /// The last of the controls that show with this name, in a menu first.
    fn find(&self, name: &str) -> ItemRc {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut roots: Vec<_> = inner
            .active_popups()
            .iter()
            .map(|popup| popup.component.clone())
            .collect();
        roots.push(inner.component());
        for root in roots {
            let last = RefCell::new(None);
            let _ = ItemRc::new_root(root).visit_descendants(|item| -> ControlFlow<()> {
                if item.is_visible() && label(item) == name {
                    last.replace(Some(item.clone()));
                }
                ControlFlow::Continue(())
            });
            if let Some(item) = last.into_inner() {
                return item;
            }
        }
        panic!("nothing is called {name:?}");
    }

    fn click(&self, name: &str) {
        let item = self.find(name);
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

    /// Chooses an entry of the open menu or picker. Its text has the same name
    /// and can't be pressed itself.
    fn choose(&self, name: &str) {
        let mut entry = self.find(name);
        while !entry
            .supported_accessibility_actions()
            .contains(SupportedAccessibilityAction::Default)
        {
            entry = entry
                .parent_item(ParentItemTraversalMode::StopAtPopups)
                .unwrap_or_else(|| panic!("{name:?} can't be chosen"));
        }
        entry.accessible_action(&AccessibilityAction::Default);
        self.settle();
    }
}

fn label(item: &ItemRc) -> String {
    item.accessible_string_property(AccessibleStringProperty::Label)
        .unwrap_or_default()
        .into()
}

const TEXT: &str = "Write your message…";

#[test]
fn tab_goes_from_the_subject_to_the_text() {
    for (mode, field, plain, compact) in [
        ("new", "Subject", false, false),
        ("new", "Subject", true, false),
        ("new", "Subject", false, true),
        ("signature", "Name", false, false),
    ] {
        // A window for each, as a thread has one platform.
        std::thread::spawn(move || {
            let writing = Writing::new(mode);
            writing.ui.set_compact(compact);
            let composer = writing.ui.global::<ComposerUi>();
            composer.set_plain_text(plain);
            writing.settle();
            let at = format!("{mode}, plain text {plain}, phone {compact}");
            writing.click(field);
            assert_eq!(writing.focused(), field, "{at}");
            writing.key(Key::Tab);
            assert_eq!(writing.focused(), TEXT, "{at}");
            writing.key("H");
            assert_eq!(composer.get_body(), "H", "{at}");
            // Back past the toolbar.
            writing.key(Key::Backtab);
            assert_ne!(writing.focused(), field, "{at} leaves the toolbar out");
            writing.key(Key::Backtab);
            assert_eq!(writing.focused(), field, "{at}");
        })
        .join()
        .unwrap();
    }
}

#[test]
fn the_toolbar_is_one_stop_with_arrow_keys_inside() {
    let writing = Writing::new("new");
    assert_eq!(writing.focused(), TEXT);
    writing.key(Key::Backtab);
    assert_eq!(writing.focused(), "Font");
    // Tab leaves it from any tool, both ways.
    for steps in [0, 5] {
        for _ in 0..steps {
            writing.key(Key::RightArrow);
        }
        writing.key(Key::Tab);
        assert_eq!(writing.focused(), TEXT, "after {steps}");
        writing.key(Key::Backtab);
    }
    // Round to the right and back, over every tool.
    let mut tools = vec![writing.focused()];
    loop {
        writing.key(Key::RightArrow);
        let tool = writing.focused();
        if tool == "Font" {
            break;
        }
        assert!(
            !tools.contains(&tool) && tool != TEXT,
            "{tool} after {tools:?}"
        );
        tools.push(tool);
    }
    assert!(tools.len() > 15, "{tools:?}");
    assert!(tools.last().unwrap().starts_with("Redo"), "{tools:?}");
    for tool in tools.iter().rev() {
        writing.key(Key::LeftArrow);
        assert_eq!(writing.focused(), *tool);
    }
    writing.key(Key::Backtab);
    assert_eq!(writing.focused(), "Subject");
    assert_eq!(writing.ui.global::<ComposerUi>().get_body(), "");
}

/// The bar that finds words stands between the toolbar and the text.
#[test]
fn the_find_bar_is_not_passed_over() {
    let writing = Writing::new("new");
    writing.ui.global::<FindInText>().set_open(true);
    writing.settle();
    writing.click("Subject");
    writing.key(Key::Tab);
    assert_eq!(writing.focused(), TEXT);
    let mut back = Vec::new();
    while back.last().is_none_or(|name| name != "Font") {
        assert!(back.len() < 20, "{back:?}");
        writing.key(Key::Backtab);
        back.push(writing.focused());
    }
    assert!(back.len() > 1, "the bar is on the way back");
    writing.key(Key::Tab);
    assert_eq!(writing.focused(), back[back.len() - 2]);
}

#[test]
fn the_cursor_is_back_as_the_templates_close() {
    let writing = Writing::new("new");
    let composer = writing.ui.global::<ComposerUi>();
    composer.on_use_template(|_| true);
    for inserts in [false, true] {
        for (field, typed) in [(TEXT, "a"), ("Subject", "b")] {
            composer.set_subject("".into());
            composer.set_body("".into());
            writing.settle();
            if field == "Subject" {
                writing.click(field);
            }
            // A click leaves the cursor in its field.
            writing.click("Insert");
            writing.choose("Email template…");
            assert_eq!(writing.focused(), "Email templates");
            if inserts {
                writing.click("Insert");
            } else {
                writing.key(Key::Escape);
            }
            let at = format!("{field}, a template inserted {inserts}");
            assert_eq!(writing.focused(), field, "{at}");
            writing.key(typed);
            let written = if field == TEXT {
                composer.get_body()
            } else {
                composer.get_subject()
            };
            assert_eq!(written, typed, "{at}");
            // Back in the text for the next one.
            writing.go(Key::Tab, TEXT);
        }
    }
    // From the keyboard the toolbar had the focus, and the text gets it.
    writing.key(Key::Backtab);
    writing.go(Key::RightArrow, "Insert");
    writing.key(Key::Return);
    writing.choose("Email template…");
    assert_eq!(writing.focused(), "Email templates");
    writing.key(Key::Escape);
    assert_eq!(writing.focused(), TEXT);
}

/// The text gets a cursor back on a phone too, but no keyboard comes up where
/// none was.
#[test]
fn closing_the_templates_brings_up_no_keyboard() {
    let writing = Writing::new("new");
    writing
        .ui
        .global::<FormFocus>()
        .set_on_screen_keyboard(true);
    writing.click("Insert");
    writing.choose("Email template…");
    assert_eq!(writing.focused(), "Email templates");
    writing.key(Key::Escape);
    assert_eq!(writing.focused(), TEXT);
    writing.key(Key::Backtab);
    writing.go(Key::RightArrow, "Insert");
    writing.key(Key::Return);
    writing.choose("Email template…");
    assert_eq!(writing.focused(), "Email templates");
    writing.key(Key::Escape);
    assert_eq!(writing.focused(), "Insert");
}

/// The picker of an account with many addresses gives the focus back to the
/// menu it opened from, after a choice and without one.
#[test]
fn the_focus_is_back_as_the_addresses_close() {
    let writing = Writing::new("new");
    let composer = writing.ui.global::<ComposerUi>();
    composer.set_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        name: "Alex Morgan".into(),
        email: "alex@example.com".into(),
        ..Default::default()
    }])));
    composer.set_account_id(1);
    let names: Vec<SharedString> = (0..12)
        .map(|index| slint::format!("alias{index}@example.com"))
        .collect();
    let rows: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| SearchChoice {
            index: index as i32,
            label: name.clone(),
        })
        .collect();
    let preferences = writing.ui.global::<AccountMailPreferences>();
    preferences.set_composer_sender_names(ModelRc::new(VecModel::from(names)));
    preferences.set_composer_sender_matches(ModelRc::new(VecModel::from(rows)));
    preferences.set_composer_sender_match_count(12);
    preferences.set_composer_preferences_ready(true);
    let chosen = Rc::new(RefCell::new(Vec::new()));
    preferences.on_composer_sender({
        let chosen = chosen.clone();
        move |index| chosen.borrow_mut().push(index)
    });
    writing.settle();
    for phone in [false, true] {
        writing
            .ui
            .global::<FormFocus>()
            .set_on_screen_keyboard(phone);
        for chooses in [false, true] {
            let at = format!("phone {phone}, an address chosen {chooses}");
            writing.click("From");
            writing.choose("Choose another address…");
            assert!(preferences.get_composer_sender_picker_open(), "{at}");
            assert_ne!(writing.focused(), "From", "{at}");
            if chooses {
                writing.choose("alias3@example.com");
            } else {
                writing.key(Key::Escape);
            }
            assert!(!preferences.get_composer_sender_picker_open(), "{at}");
            assert_eq!(writing.focused(), "From", "{at}");
        }
    }
    assert_eq!(*chosen.borrow(), [3, 3]);
}

/// The cursor is back after Schedule send and Remind me if no reply, and a
/// button that brings them up on a phone leaves its keyboard down.
#[test]
fn the_cursor_is_back_as_the_times_close() {
    let writing = Writing::new("new");
    let composer = writing.ui.global::<ComposerUi>();
    let open = {
        let ui = writing.ui.as_weak();
        move || ui.unwrap().global::<WhenUi>().set_open(true)
    };
    // A message that can go out.
    composer.set_account_id(1);
    writing
        .ui
        .global::<AccountMailPreferences>()
        .set_composer_preferences_ready(true);
    composer.on_schedule_send(open.clone());
    composer.on_remind(open);
    for name in ["Schedule send", "Remind me if no reply"] {
        composer.set_body("".into());
        writing.settle();
        writing.click(name);
        assert!(writing.ui.global::<WhenUi>().get_open(), "{name}");
        assert_ne!(writing.focused(), TEXT, "{name}");
        writing.key(Key::Escape);
        assert!(!writing.ui.global::<WhenUi>().get_open(), "{name}");
        writing.key("a");
        assert_eq!(composer.get_body(), "a", "{name}");
    }
    writing
        .ui
        .global::<FormFocus>()
        .set_on_screen_keyboard(true);
    writing.click("Schedule send");
    writing.key(Key::Escape);
    assert_ne!(writing.focused(), TEXT);
    // Times for other mail leave the message alone.
    writing
        .ui
        .global::<FormFocus>()
        .set_on_screen_keyboard(false);
    writing.click("Subject");
    writing.ui.global::<WhenUi>().set_open(true);
    writing.settle();
    writing.key(Key::Escape);
    assert_ne!(writing.focused(), TEXT);
}

/// A question that a chosen time brings up has the keyboard, and typing goes on
/// in the text once it is called off.
#[test]
fn a_question_after_a_chosen_time_has_the_keyboard() {
    let writing = Writing::new("new");
    let composer = writing.ui.global::<ComposerUi>();
    let times = writing.ui.global::<WhenUi>();
    composer.set_account_id(1);
    writing
        .ui
        .global::<AccountMailPreferences>()
        .set_composer_preferences_ready(true);
    times.set_choices(ModelRc::new(VecModel::from(vec![WhenChoice {
        kind: "tomorrow-morning".into(),
        when: "Mon, 8:00".into(),
    }])));
    let ui = writing.ui.as_weak();
    composer.on_schedule_send(move || ui.unwrap().global::<WhenUi>().set_open(true));
    let ui = writing.ui.as_weak();
    times.on_choose(move |_| {
        let ui = ui.unwrap();
        ui.global::<ComposerUi>().set_send_check_open(true);
    });
    for (asks, goes_on) in [("attachment", "body"), ("subject", "subject")] {
        composer.set_send_check(asks.into());
        composer.set_body("".into());
        composer.set_subject("".into());
        writing.settle();
        writing.click("Schedule send");
        writing.key(Key::Return);
        assert!(!times.get_open(), "{asks}");
        assert!(composer.get_send_check_open(), "{asks}");
        writing.key("x");
        assert_eq!(composer.get_body(), "", "{asks}: typed behind the question");
        writing.key(Key::Escape);
        assert!(!composer.get_send_check_open(), "{asks}");
        writing.key("a");
        let typed = match goes_on {
            "body" => composer.get_body(),
            _ => composer.get_subject(),
        };
        assert_eq!(typed, "a", "{asks}");
    }
}

/// Asking for a file or for the original again in the question before sending
/// leaves the message open, and typing goes on in the text.
#[test]
fn the_text_has_the_cursor_once_a_file_is_asked_for_again() {
    let writing = Writing::new("forward");
    let composer = writing.ui.global::<ComposerUi>();
    composer.set_send_check_files(SendCheckFiles {
        count: 1,
        names: "plan.pdf".into(),
        retry: true,
        ..Default::default()
    });
    for asks in ["files", "original"] {
        composer.set_body("".into());
        composer.set_send_check(asks.into());
        composer.set_send_check_open(true);
        writing.settle();
        writing.click("Try again");
        assert!(!composer.get_send_check_open(), "{asks}");
        writing.key("a");
        assert_eq!(composer.get_body(), "a", "{asks}");
    }
}

/// The button that takes a file or a link out of the message goes away with it,
/// and typing goes on in the text, also when others stay.
#[test]
fn the_text_has_the_cursor_once_a_file_is_removed() {
    let writing = Writing::new("new");
    let composer = writing.ui.global::<ComposerUi>();
    let files = |count| {
        ModelRc::new(VecModel::from(vec![
            ComposeAttachment {
                stem: "plan".into(),
                extension: ".pdf".into(),
                ..Default::default()
            };
            count
        ]))
    };
    let links = |count| {
        ModelRc::new(VecModel::from(vec![
            ComposeLink {
                stem: "film".into(),
                extension: ".mp4".into(),
                ..Default::default()
            };
            count
        ]))
    };
    let ui = writing.ui.as_weak();
    composer.on_remove_attachment(move |_| {
        let ui = ui.unwrap();
        let composer = ui.global::<ComposerUi>();
        let left = composer.get_attachments().row_count() - 1;
        composer.set_attachments(files(left));
    });
    let ui = writing.ui.as_weak();
    composer.on_remove_link(move |_| {
        let ui = ui.unwrap();
        let composer = ui.global::<ComposerUi>();
        let left = composer.get_links().row_count() - 1;
        composer.set_links(links(left));
    });
    composer.set_attachments(files(2));
    composer.set_links(links(2));
    writing.settle();
    for name in ["Remove attachment", "Remove link"] {
        for left in [1, 0] {
            composer.set_body("".into());
            writing.settle();
            writing.click(name);
            let shown = if name == "Remove link" {
                composer.get_links().row_count()
            } else {
                composer.get_attachments().row_count()
            };
            assert_eq!(shown, left, "{name}");
            writing.key("a");
            assert_eq!(composer.get_body(), "a", "{name}, {left} left");
        }
    }
}

/// The button to edit the quoted message goes away with it, and typing goes
/// on in the text.
#[test]
fn the_text_has_the_cursor_once_the_quote_is_text() {
    for name in [
        "Edit the quoted message as text",
        "Remove the quoted message",
    ] {
        // A window for each, as a thread has one platform.
        std::thread::spawn(move || {
            let writing = Writing::new("reply");
            let composer = writing.ui.global::<ComposerUi>();
            composer.set_quote("reply".into());
            let gone = {
                let ui = writing.ui.as_weak();
                move || ui.unwrap().global::<ComposerUi>().set_quote("".into())
            };
            composer.on_edit_quote(gone.clone());
            composer.on_remove_quote(gone);
            writing.settle();
            writing.click(name);
            assert_eq!(composer.get_quote(), "", "{name}");
            writing.key("a");
            assert_eq!(composer.get_body(), "a", "{name}");
        })
        .join()
        .unwrap();
    }
}

/// The row over the quoted text is a button that opens it, and stays where it
/// is while the keys scroll through what it opened.
#[test]
fn the_quoted_text_opens_from_the_keyboard() {
    for (quote, name, compact) in [
        ("reply", "Quoted text", false),
        ("forward", "Forwarded message", false),
        ("reply", "Quoted text", true),
    ] {
        // A window for each, as a thread has one platform.
        std::thread::spawn(move || {
            let writing = Writing::new("reply");
            writing.ui.set_compact(compact);
            let composer = writing.ui.global::<ComposerUi>();
            composer.set_quote(quote.into());
            composer.set_quote_height(2000.0);
            writing.settle();
            let at = format!("{name}, phone {compact}");
            assert_eq!(writing.focused(), TEXT, "{at}");
            writing.key(Key::Tab);
            assert_eq!(writing.focused(), name, "{at}");
            for (key, open) in [(Key::Return, true), (Key::Space, false), (Key::Space, true)] {
                writing.key(key);
                assert_eq!(composer.get_quote_expanded(), open, "{at}");
                assert_eq!(writing.focused(), name, "{at}");
                let row = writing.find(name);
                let said = |what| row.accessible_string_property(what).unwrap();
                assert_eq!(said(AccessibleStringProperty::Expanded), open.to_string());
                let next = if open {
                    "Hide the quoted message"
                } else {
                    "Show the quoted message"
                };
                assert_eq!(said(AccessibleStringProperty::Description), next, "{at}");
            }
            let start = composer.get_editor_scroll_y();
            writing.key(Key::PageDown);
            let page = composer.get_editor_scroll_y();
            assert!(page > start + 100.0, "{at}: {start} to {page}");
            writing.key(Key::DownArrow);
            assert!(composer.get_editor_scroll_y() > page, "{at}");
            writing.key(Key::UpArrow);
            assert_eq!(composer.get_editor_scroll_y(), page, "{at}");
            writing.key(Key::PageUp);
            assert_eq!(composer.get_editor_scroll_y(), start, "{at}");
            assert_eq!(writing.focused(), name, "{at}");
            assert_eq!(composer.get_body(), "", "{at}");

            // A screen reader's command to open or to close it.
            for open in [false, true] {
                writing
                    .find(name)
                    .accessible_action(&AccessibilityAction::Expand);
                writing.settle();
                assert_eq!(composer.get_quote_expanded(), open, "{at}");
            }

            // A click leaves the cursor in the text.
            writing.key(Key::Backtab);
            assert_eq!(writing.focused(), TEXT, "{at}");
            writing.click(name);
            assert!(!composer.get_quote_expanded(), "{at}");
            assert_eq!(writing.focused(), TEXT, "{at}");
        })
        .join()
        .unwrap();
    }
}

/// The text grows and moves the row out of view, until Tab comes to it.
#[test]
fn the_buttons_of_the_quoted_text_come_into_view() {
    let writing = Writing::new("reply");
    let composer = writing.ui.global::<ComposerUi>();
    composer.set_quote("reply".into());
    composer.set_quote_height(2000.0);
    // The text begins 14 px below the top of its view.
    let text = writing.find(TEXT);
    let view = text.map_to_window(text.geometry().origin).y - 14.0;
    let bottom = writing.find("Send").map_to_window(Default::default()).y - view;
    let mut long = 0.0;
    for open in [false, true] {
        composer.set_quote_expanded(open);
        for name in [
            "Quoted text",
            "Edit the quoted message as text",
            "Remove the quoted message",
        ] {
            long += 3000.0;
            composer.set_editor_content_height(long);
            writing.settle();
            let top = || composer.get_quote_top() - 40.0 - composer.get_editor_scroll_y();
            assert!(top() > bottom, "{name}, open {open}");
            writing.key(Key::Tab);
            assert_eq!(writing.focused(), name, "open {open}");
            writing.rest();
            let top = top();
            assert!(
                top >= 0.0 && top + 32.0 <= bottom,
                "{name} at {top} of {bottom}, open {open}"
            );
        }
        for _ in 0..3 {
            writing.key(Key::Backtab);
        }
        assert_eq!(writing.focused(), TEXT);
        writing.rest();
    }
}

/// The row to add the original back goes away with its focus.
#[test]
fn the_quoted_text_comes_back_from_the_keyboard() {
    for (quote, name) in [
        ("reply", "Add the quoted text back"),
        ("forward", "Add the forwarded message back"),
    ] {
        std::thread::spawn(move || {
            let writing = Writing::new("reply");
            let composer = writing.ui.global::<ComposerUi>();
            composer.set_quote_left_out(quote.into());
            let ui = writing.ui.as_weak();
            composer.on_restore_quote(move || {
                let ui = ui.unwrap();
                let composer = ui.global::<ComposerUi>();
                composer.set_quote(composer.get_quote_left_out());
                composer.set_quote_left_out("".into());
            });
            writing.settle();
            writing.key(Key::Tab);
            assert_eq!(writing.focused(), name);
            writing.key(Key::Return);
            assert_eq!(composer.get_quote(), quote);
            assert_eq!(writing.focused(), TEXT, "{name}");
            writing.key("a");
            assert_eq!(composer.get_body(), "a", "{name}");
        })
        .join()
        .unwrap();
    }
}
