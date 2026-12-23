//! Drives a recipient row without an account or a display: typing, pasting,
//! the keys and clicks that reach its chips, a long list, a long address and
//! large text. The chips' Rust side is the app's own (src/recipient_chips.rs,
//! src/recipient_field.rs), so they split the row as sending does.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::TextInput;
use i_slint_core::lengths::{LogicalPoint, LogicalRect};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::cell::RefCell;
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
    import { RecipientRow } from "../ui/components/composer-controls.slint";
    import { ComposerRecipients } from "../ui/components/composer-fields.slint";
    import { ComposeContact, RecipientChip, RecipientChips } from "../ui/models.slint";
    import { TypeScale } from "../ui/typography.slint";
    export { RecipientChip, RecipientChips }
    export { UiDirection } from "../ui/design-system.slint";

    export component RecipientHarness inherits Window {
        preferred-width: 520px;
        preferred-height: 240px;
        in-out property <string> recipients;
        out property <length> row-height: row.height;
        out property <bool> next-focused: next.has-focus;

        public function focus-row() {
            row.focus();
        }

        row := RecipientRow {
            x: 0px;
            y: 0px;
            width: 520px;
            label: "To";
            text <=> root.recipients;
        }

        // Where Tab goes from the row.
        next := TextInput {
            x: 0px;
            y: 216px;
            width: 520px;
            height: 24px;
        }
    }

    // A row at the largest text size, with a line of body text to compare.
    export component LargeTextHarness inherits Window {
        preferred-width: 520px;
        preferred-height: 240px;
        default-font-size: 24px;
        in-out property <string> recipients;
        out property <length> row-height: row.height;
        out property <length> body-line: body.preferred-height;

        public function focus-row() {
            row.focus();
        }

        body := Text {
            visible: false;
            text: "Ag";
            font-size: TypeScale.body;
        }

        row := RecipientRow {
            x: 0px;
            y: 0px;
            width: 520px;
            label: "To";
            text <=> root.recipients;
        }
    }

    // The composer's recipients, with suggestions from `search` that
    // `complete` writes in, as the composer's controller does.
    export component SuggestionHarness inherits Window {
        preferred-width: 520px;
        preferred-height: 240px;
        in-out property <string> to;
        in property <bool> open;
        in property <int> openings;
        in property <[ComposeContact]> found;
        callback search(string);
        callback complete(int, string) -> string;

        ComposerRecipients {
            x: 0px;
            y: 0px;
            width: 520px;
            open: root.open;
            openings: root.openings;
            to <=> root.to;
            contacts: root.found;
            search-contacts(query) => { root.search(query); }
            contact-selected(index) => { root.to = root.complete(index, root.to); }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn clipboard_text(&self, _clipboard: Clipboard) -> Option<String> {
        Some(self.1.borrow().clone())
    }

    fn set_clipboard_text(&self, text: &str, _clipboard: Clipboard) {
        *self.1.borrow_mut() = text.to_owned();
    }
}

/// A window for one test, and its clipboard.
fn platform() -> (Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Headless(window.clone(), clipboard.clone()))).unwrap();
    (window, clipboard)
}

fn render(window: &MinimalSoftwareWindow) {
    slint::platform::update_timers_and_animations();
    let mut buffer = vec![Rgb8Pixel::default(); 520 * 240];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, 520);
    });
}

fn show<T>(ui: &T, window: &MinimalSoftwareWindow)
where
    T: ComponentHandle,
    for<'a> RecipientChips<'a>: slint::Global<'a, T>,
{
    recipient_chips::install(&ui.global::<RecipientChips>());
    ui.window().set_size(slint::PhysicalSize::new(520, 240));
    ui.show().unwrap();
    render(window);
}

fn key(ui: &impl ComponentHandle, window: &MinimalSoftwareWindow, text: &str) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
    render(window);
}

fn press(ui: &impl ComponentHandle, window: &MinimalSoftwareWindow, pressed: Key) {
    key(ui, window, &SharedString::from(pressed));
}

fn paste(ui: &impl ComponentHandle, window: &MinimalSoftwareWindow) {
    let control = SharedString::from(Key::Control);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: control.clone(),
    });
    key(ui, window, "v");
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: control });
    render(window);
}

fn click(ui: &impl ComponentHandle, window: &MinimalSoftwareWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    render(window);
}

/// The first item whose accessible `prop` is `text`, in the window or in its
/// open menu.
fn find(ui: &impl ComponentHandle, prop: AccessibleStringProperty, text: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    let mut roots = vec![ItemRc::new_root(inner.component())];
    roots.extend(
        inner
            .active_popups()
            .iter()
            .map(|popup| ItemRc::new_root(popup.component.clone())),
    );
    roots.into_iter().find_map(|root| {
        root.visit_descendants(|item| {
            if item.accessible_string_property(prop).as_deref() == Some(text) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    })
}

fn menu_open(ui: &impl ComponentHandle) -> bool {
    !WindowInner::from_pub(ui.window())
        .active_popups()
        .is_empty()
}

/// Where an item is in the window. `map_to_window` takes a point in the
/// item's parent, so the item's own position goes in.
fn window_rect(item: &ItemRc) -> LogicalRect {
    let geometry = item.geometry();
    LogicalRect::new(item.map_to_window(geometry.origin), geometry.size)
}

/// Clicks a chip a third of the way in, away from its ×.
fn click_chip(ui: &impl ComponentHandle, window: &MinimalSoftwareWindow, entry: &str) {
    let chip = window_rect(&chip(ui, entry).unwrap_or_else(|| panic!("no chip for {entry}")));
    click(
        ui,
        window,
        chip.min_x() + chip.width() / 3.0,
        chip.center().y,
    );
}

/// Chooses an entry of the open menu, as a screen reader does.
fn choose(ui: &impl ComponentHandle, window: &MinimalSoftwareWindow, title: &str) {
    find(ui, AccessibleStringProperty::Label, title)
        .unwrap_or_else(|| panic!("the menu has no {title}"))
        .accessible_action(&AccessibilityAction::Default);
    render(window);
}

/// A chip, found by the entry it shows.
fn chip(ui: &impl ComponentHandle, entry: &str) -> Option<ItemRc> {
    find(ui, AccessibleStringProperty::Label, entry)
}

/// The row's input, found by what's typed in it.
fn input(ui: &impl ComponentHandle, typed: &str) -> Option<ItemRc> {
    find(ui, AccessibleStringProperty::Value, typed)
}

/// An item's top and bottom in window coordinates.
fn vertical_span(item: &ItemRc) -> (f32, f32) {
    let rect = window_rect(item);
    (rect.min_y(), rect.max_y())
}

/// The entry of the chip chosen from the keyboard.
fn chosen_chip(ui: &impl ComponentHandle) -> Option<String> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::ItemSelected)
            .as_deref()
            == Some("true")
        {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            ControlFlow::Break(label.unwrap_or_default().to_string())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The byte offsets of the typed text at the left and right edges of the
/// part of the input that shows.
fn shown_text(ui: &impl ComponentHandle, typed: &str) -> (usize, usize) {
    let field = input(ui, typed).expect("the row's input");
    let shown = window_rect(
        &field
            .parent_item(ParentItemTraversalMode::StopAtPopups)
            .expect("the input's box"),
    );
    let origin = window_rect(&field).origin;
    let middle = field.geometry().height() / 2.0;
    let text_input = field.downcast::<TextInput>().expect("a TextInput");
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let offset_at = |x: f32| {
        let point = LogicalPoint::new(x - origin.x, middle);
        let (offset, _) = text_input
            .as_pin_ref()
            .byte_offset_for_position(point, &adapter, &field);
        offset
    };
    (
        offset_at(shown.min_x() + 1.0),
        offset_at(shown.max_x() - 1.0),
    )
}

#[test]
fn recipients_wrap_to_five_lines_then_follow_the_caret() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    assert_eq!(ui.get_row_height(), 40.0, "an empty row keeps its height");

    ui.invoke_focus_row();
    key(&ui, &window, "ada@example.com, grace@example.com");
    assert_eq!(ui.get_row_height(), 40.0, "one line stays one row");

    let mut recipients = String::from("ada@example.com, grace@example.com");
    for index in 0..60 {
        let next = format!(", person{index}@example.com");
        key(&ui, &window, &next);
        recipients.push_str(&next);
    }
    // Five 28px lines, 6px apart, inside the row's 6px insets.
    let capped = ui.get_row_height();
    assert_eq!(
        capped,
        5.0 * 28.0 + 4.0 * 6.0 + 12.0,
        "a long list stops growing the row at five lines"
    );

    let (first_top, _) = vertical_span(&chip(&ui, "ada@example.com").expect("the first chip"));
    assert!(
        first_top < 0.0,
        "the start scrolled out of view: {first_top}"
    );
    let (_, input_bottom) = vertical_span(&input(&ui, "person59@example.com").expect("the input"));
    assert!(
        input_bottom <= capped,
        "the caret at the end stays inside the row: {input_bottom} > {capped}"
    );

    press(&ui, &window, Key::Return);
    assert_eq!(
        ui.get_recipients(),
        recipients,
        "Return must commit the draft without inserting a line break"
    );
    assert!(chip(&ui, "person59@example.com").is_some());
}

#[test]
fn a_list_pasted_one_address_per_line_becomes_chips() {
    let (window, clipboard) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    ui.invoke_focus_row();

    *clipboard.borrow_mut() = "ada@example.com\ngrace@example.com\nalan@example.com".into();
    paste(&ui, &window);
    assert_eq!(
        ui.get_recipients(),
        "ada@example.com, grace@example.com, alan@example.com",
        "sending reads three addresses"
    );
    assert!(chip(&ui, "ada@example.com").is_some());
    assert!(chip(&ui, "grace@example.com").is_some());
    assert!(
        input(&ui, "alan@example.com").is_some(),
        "the last line is still being typed"
    );
}

#[test]
fn tab_makes_a_chip_and_moves_on_in_one_press() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    ui.invoke_focus_row();

    key(&ui, &window, "ada@example.com");
    press(&ui, &window, Key::Tab);
    assert!(ui.get_next_focused(), "one Tab leaves the row");
    assert_eq!(ui.get_recipients(), "ada@example.com");
    assert!(
        chip(&ui, "ada@example.com").is_some(),
        "leaving the row made a chip"
    );
}

#[test]
fn the_keyboard_reaches_the_chips() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    ui.set_recipients("ada@example.com, bob@example.com, carol@example.com".into());
    render(&window);
    ui.invoke_focus_row();
    let chosen = || chosen_chip(&ui);

    press(&ui, &window, Key::LeftArrow);
    assert_eq!(chosen().as_deref(), Some("carol@example.com"));
    press(&ui, &window, Key::LeftArrow);
    press(&ui, &window, Key::LeftArrow);
    press(&ui, &window, Key::LeftArrow);
    assert_eq!(
        chosen().as_deref(),
        Some("ada@example.com"),
        "Left stops at the first chip"
    );
    press(&ui, &window, Key::RightArrow);
    press(&ui, &window, Key::RightArrow);
    assert_eq!(chosen().as_deref(), Some("carol@example.com"));
    press(&ui, &window, Key::RightArrow);
    assert_eq!(
        chosen(),
        None,
        "Right after the last chip goes back to typing"
    );

    press(&ui, &window, Key::Backspace);
    assert_eq!(
        chosen().as_deref(),
        Some("carol@example.com"),
        "Backspace chooses the last chip"
    );
    press(&ui, &window, Key::Backspace);
    assert_eq!(ui.get_recipients(), "ada@example.com, bob@example.com");
    assert_eq!(chosen(), None);

    press(&ui, &window, Key::LeftArrow);
    press(&ui, &window, Key::Delete);
    assert_eq!(ui.get_recipients(), "ada@example.com");

    press(&ui, &window, Key::LeftArrow);
    press(&ui, &window, Key::Escape);
    assert_eq!(chosen(), None, "Escape lets go of the chip");
    assert_eq!(ui.get_recipients(), "ada@example.com");

    press(&ui, &window, Key::LeftArrow);
    press(&ui, &window, Key::Return);
    assert!(
        chip(&ui, "ada@example.com").is_none(),
        "Return edits the chip"
    );
    assert!(input(&ui, "ada@example.com").is_some());
    press(&ui, &window, Key::Backspace);
    assert_eq!(
        ui.get_recipients(),
        "ada@example.co",
        "editing goes on at the end of the address"
    );
}

#[test]
fn rtl_reverses_the_chip_row_and_keys_without_reordering_the_addresses() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    let addresses = "ada@example.com, bob@example.com";
    ui.set_recipients(addresses.into());
    ui.global::<UiDirection>().set_rtl(true);
    render(&window);
    let first = chip(&ui, "ada@example.com").unwrap();
    assert_eq!(
        first
            .accessible_string_property(AccessibleStringProperty::ItemSelectable)
            .as_deref(),
        Some("true"),
        "the accessibility backend exposes selection for selectable items"
    );
    let ada = window_rect(&first);
    let bob = window_rect(&chip(&ui, "bob@example.com").unwrap());
    assert!(ada.center().x > bob.center().x);
    ui.invoke_focus_row();
    press(&ui, &window, Key::RightArrow);
    assert_eq!(chosen_chip(&ui).as_deref(), Some("bob@example.com"));
    press(&ui, &window, Key::RightArrow);
    assert_eq!(chosen_chip(&ui).as_deref(), Some("ada@example.com"));
    press(&ui, &window, Key::LeftArrow);
    assert_eq!(chosen_chip(&ui).as_deref(), Some("bob@example.com"));
    assert_eq!(ui.get_recipients(), addresses);
}

#[test]
fn editing_a_mixed_chip_restores_the_original_mailbox() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    ui.global::<UiDirection>().set_rtl(true);
    let mailbox = "ليلى (Ada) <ada@مثال.مصر>";
    ui.set_recipients(mailbox.into());
    render(&window);
    let header = flectar_mail_core::display::mailbox("ليلى (Ada)", "ada@مثال.مصر");
    click_chip(&ui, &window, &header);
    choose(&ui, &window, "Edit address");
    assert!(input(&ui, mailbox).is_some());
    assert_eq!(ui.get_recipients(), mailbox);
    press(&ui, &window, Key::Tab);
    assert!(chip(&ui, &header).is_some());
    assert_eq!(ui.get_recipients(), mailbox);
}

#[test]
fn one_click_on_the_cross_removes_a_chip() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    ui.set_recipients("Ada Lovelace <ada@example.com>, bob@example.com".into());
    render(&window);

    let cross = window_rect(
        &find(&ui, AccessibleStringProperty::Label, "Remove Ada Lovelace").expect("the chip's ×"),
    );
    assert!(
        cross.width() >= 24.0 && cross.height() >= 24.0,
        "the × is easy to hit: {cross:?}"
    );
    click(&ui, &window, cross.center().x, cross.center().y);
    assert_eq!(ui.get_recipients(), "bob@example.com");
}

#[test]
fn a_chip_menu_edits_or_removes_the_chip_while_an_address_is_typed() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    ui.set_recipients("ada@example.com, bob@example.com".into());
    render(&window);
    ui.invoke_focus_row();
    key(&ui, &window, "carol@example.com");

    click_chip(&ui, &window, "ada@example.com");
    assert!(menu_open(&ui), "clicking a chip opens its menu");
    assert_eq!(
        ui.get_recipients(),
        "ada@example.com, bob@example.com, carol@example.com",
        "leaving the input for the menu made a chip of what was typed"
    );
    assert!(menu_open(&ui), "making that chip kept the menu open");
    choose(&ui, &window, "Remove");
    assert!(!menu_open(&ui));
    assert_eq!(
        ui.get_recipients(),
        "bob@example.com, carol@example.com",
        "Remove takes out the chip whose menu it was"
    );

    click_chip(&ui, &window, "bob@example.com");
    choose(&ui, &window, "Edit address");
    assert!(chip(&ui, "bob@example.com").is_none());
    assert!(
        input(&ui, "bob@example.com").is_some(),
        "Edit address puts the address back in the input"
    );
    assert_eq!(ui.get_recipients(), "carol@example.com, bob@example.com");
}

#[test]
fn a_long_address_keeps_the_caret_in_view() {
    let (window, _) = platform();
    let ui = RecipientHarness::new().unwrap();
    show(&ui, &window);
    ui.invoke_focus_row();

    let address = "a.very.long.mailbox.name.for.the.weekly.planning.notes@departments.long-example-domain.example.com";
    key(&ui, &window, address);
    let (left, right) = shown_text(&ui, address);
    assert!(left > 0, "the start scrolled out of view");
    assert_eq!(right, address.len(), "the end, where the caret is, shows");

    press(&ui, &window, Key::Home);
    let (left, right) = shown_text(&ui, address);
    assert_eq!(left, 0, "Home brings the start back");
    assert!(right < address.len());
}

#[test]
fn large_text_makes_the_lines_taller() {
    let (window, _) = platform();
    let ui = LargeTextHarness::new().unwrap();
    show(&ui, &window);
    ui.set_recipients("ada@example.com".into());
    render(&window);
    ui.invoke_focus_row();
    key(&ui, &window, "bob");

    let body_line = ui.get_body_line();
    let line = input(&ui, "bob").expect("the input").geometry().height();
    assert!(
        line >= body_line,
        "the input fits its text: {line} < {body_line}"
    );
    let chip_height = chip(&ui, "ada@example.com")
        .expect("the chip")
        .geometry()
        .height();
    assert_eq!(chip_height, line, "chips and the input share the line");
    assert_eq!(
        ui.get_row_height(),
        line + 12.0,
        "one line is still one row"
    );
}

#[test]
fn typing_goes_on_after_a_chosen_suggestion() {
    let (window, _) = platform();
    let ui = SuggestionHarness::new().unwrap();
    show(&ui, &window);

    // People whose name starts with what follows the last comma.
    let weak = ui.as_weak();
    ui.on_search(move |text| {
        let query = text
            .rsplit(',')
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let found = [("John", "john@example.com"), ("Filip", "filip@example.com")]
            .into_iter()
            .filter(|(name, _)| !query.is_empty() && name.to_lowercase().starts_with(&query))
            .map(|(name, email)| ComposeContact {
                name: name.into(),
                email: email.into(),
                initials: name[..1].into(),
                avatar_tone: 0,
                directory: false,
            })
            .collect::<Vec<_>>();
        weak.unwrap().set_found(ModelRc::new(VecModel::from(found)));
    });
    // The chosen contact takes the place of what was typed after the last comma.
    let weak = ui.as_weak();
    ui.on_complete(move |index, text| {
        let contact = weak.unwrap().get_found().row_data(index as usize).unwrap();
        let kept = text.rfind(',').map_or("", |comma| &text[..=comma]);
        let recipient = format!("{} <{}>, ", contact.name, contact.email);
        if kept.is_empty() {
            recipient.into()
        } else {
            format!("{kept} {recipient}").into()
        }
    });

    // Opening the composer puts the caret in To.
    ui.set_openings(1);
    ui.set_open(true);
    render(&window);
    key(&ui, &window, "jo");
    press(&ui, &window, Key::Return);
    assert_eq!(ui.get_to(), "John <john@example.com>, ");
    key(&ui, &window, "fi");
    assert_eq!(
        ui.get_to(),
        "John <john@example.com>, fi",
        "what is typed next goes after the chosen address"
    );
    press(&ui, &window, Key::Return);
    assert_eq!(
        ui.get_to(),
        "John <john@example.com>, Filip <filip@example.com>, "
    );
}
