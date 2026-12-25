//! The message scrolls with the wheel while the pointer rests on its text,
//! rather than jumping back to the caret (#488). On a phone held sideways the
//! rows above the text scroll to the one with the cursor.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Flickable;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, PlatformError, VecModel};
use std::{cell::Cell, iter, ops::ControlFlow, ops::Range, rc::Rc, time::Duration};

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
    import { ComposeDialog } from "../ui/dialogs/compose-dialog.slint";
    import { ComposerUi } from "../ui/components/composer-ui.slint";
    import { ComposeAttachment, LocalizedMessage, RecipientChip, RecipientChips } from "../ui/models.slint";
    export { ComposeAttachment, ComposerUi, LocalizedMessage, RecipientChip, RecipientChips }
    export { MotionSettings } from "../ui/design-system.slint";
    export { PopupMenuSpace } from "../ui/components/popup-menu.slint";

    export component ComposerHarness inherits Window {
        preferred-width: 900px;
        preferred-height: 640px;
        in-out property <string> body;
        in-out property <int> caret;
        in-out property <float> caret-y;
        // The pointer events the composer handed to the editor.
        in-out property <string> pointer-events;
        out property <length> scroll-y: composer.editor-scroll-y;
        // Where the message was scrolled to when the editor last drew its text.
        in-out property <length> drawn-at;

        composer := EmailComposer {
            width: parent.width;
            height: parent.height;
            body <=> root.body;
            selection-start: root.caret;
            selection-end: root.caret;
            // As the app lays out a long message: the caret sits on its last line.
            editor-content-height: 2000;
            editor-caret-y: root.caret-y;
            editor-caret-height: 20;
            editor-layout-changed => { root.drawn-at = composer.editor-scroll-y; }
            editor-pointer-event(x, y, kind, control, shift, alt, meta) => {
                root.pointer-events += kind + " ";
            }
        }
    }

    // A message on a phone. The page ends where the keyboard starts, and the
    // window stays as it is.
    export component PhoneHarness inherits Window {
        in property <length> keyboard;

        if ComposerUi.open : ComposeDialog {
            compact: true;
            x: 0px;
            y: 0px;
            width: parent.width;
            height: parent.height - root.keyboard;
        }
    }
}

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

struct Harness<T> {
    ui: T,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Harness<ComposerHarness> {
    fn new() -> Self {
        let harness = Self::show(ComposerHarness::new, 900, 640);
        harness.ui.global::<MotionSettings>().set_enabled(false);
        harness.settle();
        harness
    }
}

impl<T: ComponentHandle> Harness<T> {
    fn show(create: fn() -> Result<T, PlatformError>, width: u32, height: u32) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = create().unwrap();
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        ui.show().unwrap();
        let harness = Self { ui, window, clock };
        harness.settle();
        harness
    }

    fn settle(&self) {
        self.clock.set(self.clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        self.ui.window().request_redraw();
        self.window.draw_if_needed(|_| {});
    }

    fn draw(&self, width: u32, height: u32) {
        let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
        self.ui.window().request_redraw();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
    }

    fn move_to(&self, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.settle();
    }

    fn press(&self, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
        self.settle();
    }

    fn release(&self, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        self.settle();
    }

    fn wheel(&self, x: f32, y: f32, delta_y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position,
                delta_x: 0.0,
                delta_y,
            });
        self.settle();
    }
}

impl Harness<PhoneHarness> {
    fn phone(width: u32, height: u32) -> Self {
        let phone = Self::show(PhoneHarness::new, width, height);
        recipient_chips::install(&phone.ui.global::<RecipientChips>());
        phone
            .ui
            .window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        phone
    }

    /// Opens a new message, which has the cursor in To.
    fn write(&self) {
        self.ui.global::<ComposerUi>().set_open(true);
        self.frame();
    }

    fn frame(&self) {
        let size = self.ui.window().size();
        self.draw(size.width, size.height);
    }

    /// The first frame after the keyboard's height changed.
    fn raise_keyboard(&self, height: u32) {
        self.ui.set_keyboard(height as f32);
        self.clock.set(self.clock.get() + Duration::from_millis(16));
        slint::platform::update_timers_and_animations();
        self.frame();
    }

    /// What a finger does, and how long until it does something else.
    fn finger(&self, x: f32, y: f32, phase: TouchPhase, then: u64) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
        self.clock
            .set(self.clock.get() + Duration::from_millis(then));
        slint::platform::update_timers_and_animations();
    }

    /// Taps the middle of what shows of a field.
    fn tap(&self, label: &str) {
        let field = self.item(label);
        let (at, page) = (place(&field), page_around(&field));
        let x = self.ui.window().size().width as f32 / 2.0;
        let y = (at.start.max(page.start) + at.end.min(page.end)) / 2.0;
        self.press(x, y);
        self.release(x, y);
        self.frame();
    }

    fn type_in(&self, text: &str) {
        for key in text.chars() {
            let text = slint::SharedString::from(key);
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        }
        self.frame();
    }

    /// An element has to be whole in what shows of the page it scrolls with.
    #[track_caller]
    fn assert_in_view(&self, label: &str) {
        let item = self.item(label);
        let (at, page) = (place(&item), page_around(&item));
        assert!(
            at.start >= page.start && at.end <= page.end,
            "{label} is at {at:?} and {page:?} shows"
        );
    }

    /// Send has to be whole above the keyboard.
    #[track_caller]
    fn assert_send_above(&self, edge: u32) {
        let send = self.item("Send");
        let at = place(&send);
        assert!(
            send.is_visible() && at.end - at.start >= 32.0 && at.end <= edge as f32,
            "Send is at {at:?} and the keyboard at {edge}"
        );
    }

    #[track_caller]
    fn assert_cursor_in(&self, label: &str) {
        let focused = WindowInner::from_pub(self.ui.window())
            .focus_item
            .borrow()
            .upgrade();
        let around = |item: &ItemRc| item.parent_item(ParentItemTraversalMode::StopAtPopups);
        let names: Vec<_> = iter::successors(focused, around)
            .filter_map(|item| item.accessible_string_property(AccessibleStringProperty::Label))
            .collect();
        assert!(
            names.iter().any(|name| name == label),
            "the cursor is in {names:?}, not in {label}"
        );
    }

    fn item(&self, label: &str) -> ItemRc {
        ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component())
            .visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                if name.is_some_and(|name| name == label) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("no {label}"))
    }
}

/// The text of a message, by what it says while it is empty.
const TEXT: &str = "Write your message…";

/// From where to where an element is in the window.
fn place(item: &ItemRc) -> Range<f32> {
    let geometry = item.geometry();
    let start = item.map_to_window(geometry.origin).y;
    start..start + geometry.height()
}

/// From where to where the page shows that an element scrolls with.
fn page_around(item: &ItemRc) -> Range<f32> {
    iter::successors(Some(item.clone()), |item| {
        item.parent_item(ParentItemTraversalMode::StopAtPopups)
    })
    .find(|item| item.downcast::<Flickable>().is_some())
    .map(|page| place(&page))
    .expect("nothing scrolls it")
}

#[test]
fn the_wheel_scrolls_the_message_under_the_pointer_away_from_the_caret() {
    let harness = Harness::new();
    let body = (1..=90)
        .map(|line| format!("Line {line} of a long reply"))
        .collect::<Vec<_>>()
        .join("\n");
    harness.ui.set_caret(body.len() as i32);
    harness.ui.set_body(body.into());
    harness.settle();
    // Typing put the caret on the last line, so the message shows its end.
    harness.ui.set_caret_y(1960.0);
    harness.settle();
    let end = harness.ui.get_scroll_y();
    assert!(end > 0.0, "the message didn't scroll to the caret");

    // The pointer rests on the text while the wheel turns.
    let (x, y) = (450.0, 560.0);
    harness.move_to(x, y);
    assert_eq!(harness.ui.get_scroll_y(), end);
    harness.wheel(x, y, 300.0);
    let scrolled = harness.ui.get_scroll_y();
    assert!(
        scrolled < end - 100.0,
        "the wheel didn't scroll up: {scrolled} of {end}"
    );
    // A hand on the mouse moves it a little.
    harness.move_to(x + 4.0, y + 2.0);
    harness.move_to(x + 9.0, y + 5.0);
    assert_eq!(
        harness.ui.get_scroll_y(),
        scrolled,
        "moving the pointer over the text took the message back to the caret"
    );
}

#[test]
fn only_a_held_button_drags_in_the_message() {
    let harness = Harness::new();
    harness.ui.set_body("Hello world".into());
    harness.settle();
    let (x, y) = (300.0, 420.0);
    harness.move_to(x, y);
    harness.move_to(x + 20.0, y + 4.0);
    assert_eq!(
        harness.ui.get_pointer_events(),
        "",
        "a hover reached the editor"
    );
    harness.press(x, y);
    harness.move_to(x + 40.0, y);
    harness.release(x + 40.0, y);
    assert_eq!(harness.ui.get_pointer_events(), "down move up ");
}

/// A jump to the end of a long message, as Ctrl+End makes, goes past all the text
/// that is drawn. The frame that shows the end has to come with its text.
#[test]
fn the_frame_after_a_jump_has_the_text_scrolled_to() {
    let harness = Harness::new();
    harness.ui.set_body("A long message".into());
    harness.settle();
    harness.ui.set_caret_y(1960.0);
    harness.draw(900, 640);
    let end = harness.ui.get_scroll_y();
    assert!(end > 1000.0, "the message didn't scroll to the caret");
    assert_eq!(harness.ui.get_drawn_at(), end);
}

/// The text starts a little below the top of its page, and the page ends a little below
/// the text. The line that a tap or a key takes the cursor to shows whole, with some room
/// above and below it.
#[test]
fn the_line_with_the_cursor_shows_whole() {
    let phone = Harness::phone(411, 860);
    let composer = phone.ui.global::<ComposerUi>();
    composer.set_editor_content_height(2000.0);
    composer.set_editor_caret_height(20.0);
    phone.write();
    phone.tap(TEXT);
    phone.raise_keyboard(300);
    for caret in [1980.0, 1000.0, 1300.0, 0.0] {
        composer.set_editor_caret_y(caret);
        phone.settle();
        let shown = page_around(&phone.item(TEXT));
        let line = shown.start + 14.0 + caret - composer.get_editor_scroll_y();
        assert!(
            line >= shown.start + 8.0 && line + 20.0 <= shown.end - 8.0,
            "the line at {caret} starts at {line} and {shown:?} shows"
        );
    }
}

/// With its keyboard open, a phone on its side has room for one or two of the
/// rows above the text. They scroll to the one with the cursor, or to the last
/// one while the cursor is in the text. Send is right above the keyboard in
/// every frame.
#[test]
fn a_phones_keyboard_leaves_the_row_with_the_cursor_in_view() {
    // Higher than a phone on its side, so that without the keyboard every row
    // is there to tap.
    let phone = Harness::phone(844, 600);
    let composer = phone.ui.global::<ComposerUi>();
    composer.set_cc("ana@example.com".into());
    phone.write();
    for (tapped, shown) in [
        (None, "To"),
        (Some("Cc"), "Cc"),
        (Some("Subject"), "Subject"),
        (Some("To"), "To"),
        (Some(TEXT), "Subject"),
    ] {
        if let Some(field) = tapped {
            phone.tap(field);
        }
        for keyboard in [250, 320, 390] {
            phone.raise_keyboard(keyboard);
            phone.assert_in_view(shown);
            phone.assert_send_above(600 - keyboard);
        }
        let above = phone.item("From");
        assert!(
            place(&above).start < page_around(&above).start,
            "there was room for every row"
        );
        phone.raise_keyboard(0);
    }

    // A row that is in view already stays under the finger.
    phone.tap("Cc");
    phone.raise_keyboard(320);
    let before = place(&phone.item("To"));
    phone.tap("To");
    assert_eq!(place(&phone.item("To")), before);
}

/// A finger that scrolls leaves the cursor and the keyboard as they are, also if it rested
/// for a moment first. One that taps places the cursor as it lifts. One that holds still
/// places it before it lifts, and selects from there once it moves on.
#[test]
fn a_finger_on_the_text_scrolls_it_or_places_the_cursor_or_selects() {
    let phone = Harness::phone(411, 860);
    phone.ui.global::<PopupMenuSpace>().set_touch(true);
    let composer = phone.ui.global::<ComposerUi>();
    composer.set_editor_content_height(2000.0);
    composer.set_editor_caret_height(20.0);
    let heard = Rc::new(Cell::new(Vec::new()));
    let (told, weak) = (heard.clone(), phone.ui.as_weak());
    composer.on_editor_pointer_event(move |x, y, kind, _, _, _, _, _, _, _| {
        // The cursor goes to the line under the finger.
        if kind == "down" {
            let composer = weak.unwrap();
            let composer = composer.global::<ComposerUi>();
            composer.set_editor_caret_y((y / 20.0).floor() * 20.0);
        }
        let mut events = told.take();
        events.push((kind.to_string(), x, y));
        told.set(events);
    });
    let taken = || heard.take();
    phone.write();

    phone.finger(200.0, 600.0, TouchPhase::Started, 200);
    for y in (400..600).rev().step_by(20) {
        phone.finger(200.0, y as f32, TouchPhase::Moved, 16);
    }
    phone.finger(200.0, 400.0, TouchPhase::Ended, 16);
    phone.settle();
    let scrolled = composer.get_editor_scroll_y();
    assert!(scrolled > 100.0, "the message didn't scroll: {scrolled}");
    let kinds: Vec<_> = taken().into_iter().map(|(kind, ..)| kind).collect();
    assert_eq!(kinds, ["cancel"]);
    phone.assert_cursor_in("To");

    // Where the finger is in the text. The text goes on at the top of the message.
    let (x, y) = (
        182.0,
        500.0 - page_around(&phone.item(TEXT)).start + scrolled - 14.0,
    );
    let told = |kind: &str, right: f32, down: f32| (kind.to_owned(), x + right, y + down);
    for held in [60, 300] {
        phone.finger(200.0, 500.0, TouchPhase::Started, held);
        assert!(taken().is_empty(), "after {held} ms");
        phone.assert_cursor_in("To");
        phone.finger(203.0, 498.0, TouchPhase::Ended, 16);
        phone.assert_cursor_in(TEXT);
        assert_eq!(taken(), [told("down", 0.0, 0.0), told("up", 3.0, -2.0)]);
        phone.settle();
        assert_eq!(composer.get_editor_scroll_y(), scrolled);
        phone.tap("To");
    }

    // Sideways nothing scrolls, and nothing is selected either. A quick finger can lift
    // before the app hears that it moved.
    phone.finger(200.0, 500.0, TouchPhase::Started, 200);
    phone.finger(260.0, 500.0, TouchPhase::Moved, 700);
    phone.finger(260.0, 500.0, TouchPhase::Ended, 16);
    assert_eq!(taken(), [told("cancel", 60.0, 0.0)]);
    phone.finger(200.0, 500.0, TouchPhase::Started, 60);
    phone.finger(260.0, 500.0, TouchPhase::Ended, 16);
    assert_eq!(taken(), [told("cancel", 60.0, 0.0)]);
    phone.assert_cursor_in("To");

    phone.finger(200.0, 500.0, TouchPhase::Started, 100);
    phone.finger(203.0, 498.0, TouchPhase::Moved, 500);
    assert_eq!(taken(), [told("down", 0.0, 0.0)]);
    phone.assert_cursor_in(TEXT);
    // The word that Android's long press selects by now stays whole as the finger moves a
    // little, and as the text moves under it for the keyboard.
    phone.finger(206.0, 503.0, TouchPhase::Moved, 16);
    phone.raise_keyboard(440);
    phone.settle();
    let up = composer.get_editor_scroll_y() - scrolled;
    assert!(up > 10.0, "the text didn't move for the keyboard: {up}");
    phone.finger(204.0, 499.0, TouchPhase::Moved, 16);
    assert!(taken().is_empty());
    phone.finger(260.0, 300.0, TouchPhase::Moved, 16);
    phone.finger(260.0, 300.0, TouchPhase::Moved, 16);
    phone.finger(260.0, 280.0, TouchPhase::Ended, 16);
    assert_eq!(
        taken(),
        [
            told("move", 60.0, up - 200.0),
            told("move", 60.0, up - 200.0),
            told("up", 60.0, up - 220.0)
        ]
    );
}

/// The second tap of a double tap selects as it goes down, not once it lifts.
#[test]
fn a_double_tap_on_the_text_counts_as_the_finger_goes_down() {
    let phone = Harness::phone(411, 860);
    let composer = phone.ui.global::<ComposerUi>();
    let heard = Rc::new(Cell::new(String::new()));
    let told = heard.clone();
    composer.on_editor_pointer_event(move |_, _, kind, _, _, _, _, _, _, _| {
        told.set(format!("{}{kind} ", told.take()));
    });
    phone.write();
    phone.tap(TEXT);
    phone.settle();
    heard.take();

    let tap = |until_next| {
        phone.finger(200.0, 500.0, TouchPhase::Started, 60);
        phone.finger(200.0, 500.0, TouchPhase::Ended, until_next);
    };
    tap(100);
    assert_eq!(heard.take(), "down up ");
    phone.finger(203.0, 502.0, TouchPhase::Started, 150);
    assert_eq!(heard.take(), "down ");
    phone.finger(203.0, 502.0, TouchPhase::Ended, 1000);
    assert_eq!(heard.take(), "up ");

    // Two taps with time between them, and two at different places.
    tap(600);
    heard.take();
    phone.finger(200.0, 500.0, TouchPhase::Started, 150);
    assert_eq!(heard.take(), "");
    phone.finger(200.0, 500.0, TouchPhase::Ended, 1000);
    tap(100);
    heard.take();
    phone.finger(260.0, 500.0, TouchPhase::Started, 150);
    assert_eq!(heard.take(), "");
    phone.finger(260.0, 500.0, TouchPhase::Ended, 1000);
}

/// Someone scrolls up in a long message and puts the keyboard away to read on.
#[test]
fn a_message_stays_where_it_was_scrolled_to_as_a_phones_keyboard_goes() {
    let phone = Harness::phone(411, 860);
    phone.ui.global::<PopupMenuSpace>().set_touch(true);
    let composer = phone.ui.global::<ComposerUi>();
    composer.set_editor_content_height(2000.0);
    composer.set_editor_caret_height(20.0);
    phone.write();
    phone.tap(TEXT);
    composer.set_editor_caret_y(1500.0);
    phone.settle();
    let before = composer.get_editor_scroll_y();
    phone.raise_keyboard(300);
    let beside = composer.get_editor_scroll_y();
    assert!(beside > before, "the cursor is behind the keyboard");

    phone.wheel(200.0, 400.0, 800.0);
    let scrolled = composer.get_editor_scroll_y();
    assert!(scrolled < before, "the message didn't scroll");
    phone.raise_keyboard(0);
    assert_eq!(composer.get_editor_scroll_y(), scrolled);
}

/// Beside its keyboard, a phone held sideways has a page as low as a row, a line of
/// the text and Send, and a small one has less. The place with the cursor is whole
/// then too. While that is a row, enough of the text shows for a finger, and on the
/// lowest pages the bar with Send goes for it. While it is in the text, Send is there.
#[test]
fn a_low_page_keeps_send_and_the_place_with_the_cursor() {
    let phone = Harness::phone(844, 600);
    phone.write();
    for field in ["To", "Subject", TEXT] {
        phone.tap(field);
        for page in [124, 111, 101, 88] {
            phone.raise_keyboard(600 - page);
            if field == TEXT || page >= 111 {
                phone.assert_send_above(page);
            } else {
                assert!(!phone.item("Send").is_visible(), "{field} on {page}");
            }
            if field != TEXT {
                phone.assert_in_view(field);
            }
            let shown = page_around(&phone.item(TEXT));
            let least = if field == TEXT { 36.0 } else { 24.0 };
            assert!(
                shown.end - shown.start >= least && shown.end <= page as f32,
                "{field} on {page}: {shown:?} is left for the text"
            );
        }
        phone.raise_keyboard(0);
        phone.assert_in_view("New message");
    }
}

/// On a low page the text moves up as it gets the cursor, away from the finger. So a
/// tap there is not one on the place in the text under it, which would select what the
/// finger seems to pass, and a finger that is still down moves nothing.
#[test]
fn a_tap_on_a_low_page_goes_on_writing() {
    let phone = Harness::phone(844, 600);
    let composer = phone.ui.global::<ComposerUi>();
    let heard = Rc::new(Cell::new(0));
    let count = heard.clone();
    composer.on_editor_pointer_event(move |_, _, _, _, _, _, _, _, _, _| {
        count.set(count.get() + 1);
    });
    phone.write();
    for page in [122, 111, 101, 88] {
        phone.tap("Subject");
        phone.raise_keyboard(600 - page);
        let shown = page_around(&phone.item(TEXT));
        let (x, y) = (400.0, (shown.start + shown.end) / 2.0);
        phone.press(x, y);
        phone.frame();
        phone.assert_cursor_in("Subject");
        assert_eq!(page_around(&phone.item(TEXT)), shown, "on {page}");
        phone.release(x, y);
        phone.frame();
        phone.assert_cursor_in(TEXT);
        phone.assert_send_above(page);
        assert_eq!(heard.get(), 0, "on {page}");
        phone.raise_keyboard(0);
    }
}

/// What the app says about a message, and its files, take their room from the rows and
/// the text, not from Send.
#[test]
fn send_is_whole_beside_a_notice_and_files() {
    let phone = Harness::phone(844, 600);
    let composer = phone.ui.global::<ComposerUi>();
    phone.write();
    phone.tap(TEXT);
    let notice = LocalizedMessage {
        key: "The message couldn't be sent. It is in Drafts.".into(),
        ..Default::default()
    };
    composer.set_message(notice.clone());
    for page in (124..=300).step_by(8) {
        phone.raise_keyboard(600 - page);
        phone.assert_send_above(page);
    }

    composer.set_attachments(ModelRc::new(VecModel::from(vec![ComposeAttachment {
        name: "Plan.pdf".into(),
        format: "PDF".into(),
        size: "88 KB".into(),
    }])));
    composer.set_photo_count(2);
    for with in [notice, LocalizedMessage::default()] {
        composer.set_message(with);
        for page in (300..=400).step_by(10) {
            phone.raise_keyboard(600 - page);
            phone.assert_send_above(page);
        }
    }
}

/// Return goes on from a field to the next one that shows, and from Subject to the text.
/// In a field with an address typed it takes that one first.
#[test]
fn return_goes_on_to_the_text() {
    let phone = Harness::phone(390, 844);
    let composer = phone.ui.global::<ComposerUi>();
    phone.write();
    phone.type_in("ana@example.com\n");
    phone.assert_cursor_in("To");
    phone.type_in("\n");
    phone.assert_cursor_in("Subject");
    phone.type_in("\n");
    phone.assert_cursor_in(TEXT);

    composer.set_open(false);
    phone.frame();
    composer.set_cc("bob@example.com".into());
    composer.set_bcc("eva@example.com".into());
    phone.write();
    phone.tap("To");
    for field in ["Cc", "Bcc", "Subject", TEXT] {
        phone.type_in("\n");
        phone.assert_cursor_in(field);
    }
}

/// The line being written shows whole, however low the page is.
#[test]
fn a_low_page_shows_the_line_being_written() {
    let phone = Harness::phone(844, 600);
    phone.write();
    phone.tap(TEXT);
    let composer = phone.ui.global::<ComposerUi>();
    let height = composer.get_editor_caret_height();
    for page in [124, 100, 88] {
        phone.raise_keyboard(600 - page);
        for lines in [1, 4, 40] {
            composer.set_body("\n".repeat(lines - 1).into());
            composer.set_editor_content_height(lines as f32 * height);
            composer.set_editor_caret_y((lines - 1) as f32 * height);
            phone.settle();
            let shown = page_around(&phone.item(TEXT));
            let start =
                shown.start + 14.0 + composer.get_editor_caret_y() - composer.get_editor_scroll_y();
            assert!(
                start >= shown.start - 0.5 && start + height <= shown.end.min(page as f32) + 0.5,
                "line {lines} starts at {start} and {shown:?} shows on a page of {page}"
            );
        }
    }
}

/// The keyboard goes and leaves the cursor in To. The page's head, which has the
/// button that closes it, is back as soon as there is room.
#[test]
fn the_head_of_a_message_returns_as_a_phones_keyboard_goes() {
    let phone = Harness::phone(844, 600);
    phone.ui.set_keyboard(390.0);
    phone.write();
    phone.settle();
    phone.assert_in_view("To");
    // It goes in steps, as it does on a phone.
    for keyboard in [320, 260] {
        phone.raise_keyboard(keyboard);
        phone.assert_in_view("To");
    }
    phone.assert_in_view("New message");
}

/// An address that is still being typed becomes a chip as the cursor leaves To,
/// which can make that row a line higher and push the next ones down.
#[test]
fn a_tapped_subject_stays_in_view_as_to_grows() {
    let phone = Harness::phone(375, 667);
    phone.write();
    phone.raise_keyboard(260);
    phone.type_in("ana.garcia.fernandez@example.com, bob.martin.dupont@example.com");
    let below_to = || place(&phone.item("Subject")).start - place(&phone.item("To")).start;
    let typed = below_to();
    phone.tap("Subject");
    let chosen = below_to();
    assert!(
        chosen > typed,
        "Subject went from {typed} to {chosen} below To"
    );
    phone.assert_in_view("Subject");
}
