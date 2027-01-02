//! The message scrolls with the wheel while the pointer rests on its text,
//! rather than jumping back to the caret (#488). On a phone held sideways the
//! rows above the text scroll to the one with the cursor, and the text scrolls
//! until the line with the cursor is above the keyboard (#1553).
use i_slint_core::OPERATING_SYSTEM_OVERRIDE;
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{Flickable, OperatingSystemType, TextInput};
use i_slint_core::lengths::{LogicalLength, LogicalPoint};
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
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
    import { FindInText } from "../ui/components/composer-find.slint";
    export { ComposeAttachment, ComposerUi, FindInText, LocalizedMessage, RecipientChip, RecipientChips }
    export { MotionSettings } from "../ui/design-system.slint";
    export { PopupMenuSpace } from "../ui/components/popup-menu.slint";
    export { TouchFeedback } from "../ui/touch-feedback.slint";

    export component ComposerHarness inherits Window {
        preferred-width: 900px;
        preferred-height: 640px;
        in-out property <string> body;
        in-out property <int> caret;
        // How many letters before the caret are selected.
        in property <int> selected;
        in-out property <float> caret-y;
        // The pointer events the composer handed to the editor.
        in-out property <string> pointer-events;
        // From where to where the text was that the composer copied last.
        out property <string> copied;
        out property <length> scroll-y: composer.editor-scroll-y;
        // Where the message was scrolled to when the editor last drew its text.
        in-out property <length> drawn-at;
        in property <bool> windowed;
        // Who else gets the message, which opens Cc and Bcc.
        in property <string> copies;

        composer := EmailComposer {
            width: parent.width;
            height: parent.height;
            windowed: root.windowed;
            cc: root.copies;
            bcc: root.copies;
            body <=> root.body;
            selection-start: root.caret - root.selected;
            selection-end: root.caret;
            // As the app lays out a long message: the caret sits on its last line.
            editor-content-height: 2000;
            editor-caret-y: root.caret-y;
            editor-caret-height: 20;
            editor-layout-changed => { root.drawn-at = composer.editor-scroll-y; }
            editor-pointer-event(x, y, kind, control, shift, alt, meta) => {
                root.pointer-events += kind + " ";
            }
            // The app has put the text on the clipboard with its formatting.
            copy-requested(cut, text, anchor, cursor) => {
                root.copied = anchor + " to " + cursor;
                true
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
        self.press_with(PointerEventButton::Left, x, y);
    }

    fn press_with(&self, button: PointerEventButton, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.settle();
    }

    fn release(&self, x: f32, y: f32) {
        self.release_with(PointerEventButton::Left, x, y);
    }

    fn release_with(&self, button: PointerEventButton, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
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

    fn set_text_size(&self, size: f32) {
        WindowInner::from_pub(self.ui.window())
            .context()
            .set_platform_default_font_size(Some(LogicalLength::new(size)));
        self.settle();
    }

    fn item(&self, label: &str) -> ItemRc {
        self.item_where(label, |_| true)
    }

    /// The field itself, as its hint has the same name and isn't there beside a text.
    fn field(&self, label: &str) -> ItemRc {
        self.item_where(label, |item| item.downcast::<TextInput>().is_some())
    }

    fn item_where(&self, label: &str, fits: fn(&ItemRc) -> bool) -> ItemRc {
        ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component())
            .visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                if name.is_some_and(|name| name == label) && fits(item) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("no {label}"))
    }
}

impl Harness<PhoneHarness> {
    fn phone(width: u32, height: u32) -> Self {
        let phone = Self::show(PhoneHarness::new, width, height);
        recipient_chips::install(&phone.ui.global::<RecipientChips>());
        let weak = phone.ui.as_weak();
        phone.ui.global::<TouchFeedback>().on_press_time(move || {
            let ui = weak.unwrap();
            let time = WindowInner::from_pub(ui.window()).time_of_press();
            time.map_or(0, |time| Duration::from(time).as_millis() as i64)
        });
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
        self.tap_at((at.start.max(page.start) + at.end.min(page.end)) / 2.0);
    }

    fn tap_at(&self, y: f32) {
        let x = self.ui.window().size().width as f32 / 2.0;
        self.press(x, y);
        self.release(x, y);
        self.frame();
    }

    /// Taps the middle of what no page scrolls, as the find bar.
    fn tap_middle(&self, label: &str) {
        let item = self.item(label);
        let geometry = item.geometry();
        let at = item.map_to_window(geometry.origin) + geometry.size / 2.0;
        self.press(at.x, at.y);
        self.release(at.x, at.y);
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

    /// Whether a button with this label is whole within the window's width.
    fn shown(&self, label: &str) -> bool {
        let width = self.ui.window().size().width as f32;
        ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component())
            .visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                let geometry = item.geometry();
                let start = item.map_to_window(geometry.origin).x;
                if name.is_some_and(|name| name == label)
                    && item.is_visible()
                    && geometry.width() >= 44.0
                    && geometry.height() >= 44.0
                    && start >= 0.0
                    && start + geometry.width() <= width
                {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .is_some()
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
}

impl<T: ComponentHandle> Harness<T> {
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
}

/// The height of a line of text, and the room above the first one.
const LINE: f32 = 18.0;
const MARGIN: f32 = 14.0;
const TEXT: &str = "Write your message…";
const BADGE: &str = "Powered by Google Translate";

/// A message of a hundred lines. A press chooses the line under it, as in the app.
impl Harness<PhoneHarness> {
    fn write_a_long_message(&self) {
        let composer = self.ui.global::<ComposerUi>();
        composer.set_editor_content_height(100.0 * LINE);
        let ui = self.ui.as_weak();
        composer.on_editor_pointer_event(move |_, y, kind, _, _, _, _, _, _, _| {
            if kind == "down" {
                ui.unwrap()
                    .global::<ComposerUi>()
                    .set_editor_caret_y((y / LINE).floor() * LINE);
            }
        });
        self.write();
    }

    /// Scrolls until the view starts this far down the message.
    fn scroll_to(&self, y: f32) {
        let view = self.view();
        let shown = self.ui.global::<ComposerUi>().get_editor_scroll_y();
        self.wheel(180.0, (view.start + view.end) / 2.0, shown - y);
    }

    /// What shows of the message.
    fn view(&self) -> Range<f32> {
        page_around(&self.item(TEXT))
    }

    /// The line with the cursor. The input has no text here and starts there.
    fn line(&self) -> Range<f32> {
        let top = place(&self.item(TEXT)).start;
        top..top + LINE
    }

    /// The line with the cursor has the page's margin above and below it.
    #[track_caller]
    fn assert_line_in_view(&self) {
        let (line, view) = (self.line(), self.view());
        assert!(
            line.start >= view.start + MARGIN && line.end <= view.end - MARGIN,
            "the line is at {line:?} and {view:?} shows"
        );
    }
}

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

/// Neither copying nor a right click moves the cursor, so a message that is scrolled away
/// from it stays where it is, also when the cursor was in another field.
#[test]
fn copying_or_a_right_click_does_not_scroll_the_message() {
    let harness = Harness::new();
    harness
        .ui
        .window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let body = "A line of a long message\n".repeat(90);
    let end = body.len() as i32;
    harness.ui.set_caret(end);
    harness.ui.set_body(body.into());
    harness.ui.set_caret_y(1960.0);
    harness.settle();
    let (x, y) = (450.0, 560.0);
    harness.move_to(x, y);
    harness.press(x, y);
    harness.release(x, y);
    let bottom = harness.ui.get_scroll_y();
    harness.wheel(x, y, 300.0);
    let there = harness.ui.get_scroll_y();
    assert!(
        there < bottom - 100.0,
        "it scrolled from {bottom} to {there}"
    );

    let right_click = || {
        harness.press_with(PointerEventButton::Right, x, y);
        harness.release_with(PointerEventButton::Right, x, y);
        harness.assert_cursor_in(TEXT);
        harness.ui.get_scroll_y()
    };
    assert_eq!(right_click(), there, "after a right click");
    // The text shows what is selected in it while the cursor is elsewhere too.
    for selected in [0, 4] {
        harness.ui.set_selected(selected);
        let subject = place(&harness.item("Subject"));
        let middle = (subject.start + subject.end) / 2.0;
        harness.press(x, middle);
        harness.release(x, middle);
        harness.assert_cursor_in("Subject");
        assert_eq!(right_click(), there, "with {selected} letters selected");
    }

    for key in ["c", "x"] {
        let key = slint::SharedString::from(key);
        let control = slint::SharedString::from(slint::platform::Key::Control);
        for event in [
            WindowEvent::KeyPressed {
                text: control.clone(),
            },
            WindowEvent::KeyPressed { text: key.clone() },
            WindowEvent::KeyReleased { text: key.clone() },
            WindowEvent::KeyReleased { text: control },
        ] {
            harness.ui.window().dispatch_event(event);
        }
        harness.settle();
        let copied = format!("{} to {end}", end - 4);
        assert_eq!(harness.ui.get_copied(), copied);
        let now = harness.ui.get_scroll_y();
        if key == "c" {
            assert_eq!(now, there, "after copying");
        } else {
            // Cutting takes the text away at the cursor, which has to show then.
            assert!(
                now > bottom - 30.0,
                "after cutting it is at {now} of {bottom}"
            );
        }
    }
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
    // It glides to its end, where a frame shows it, and stands there for a while.
    phone.settle();
    phone.frame();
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

/// Beside its keyboard, a phone held sideways has a page as low as a row, a line of
/// the text and Send, and a small one has less. The place with the cursor is whole
/// then too. While that is a row, enough of the text shows for a finger, and on the
/// lowest pages the bar with Send goes for it. While it is in the text, Send is there.
#[test]
fn a_low_page_keeps_send_and_the_place_with_the_cursor() {
    keeps_send_and_the_place_with_the_cursor(&Harness::phone(844, 600));
}

/// Google's badge under a text it translated takes nothing from them there. It scrolls with the
/// text, right under it.
#[test]
fn a_low_page_scrolls_google_s_badge_with_the_text() {
    let phone = Harness::phone(844, 600);
    let composer = phone.ui.global::<ComposerUi>();
    composer.on_google_translation_stands(|_| true);
    composer.set_google_translations(1);
    keeps_send_and_the_place_with_the_cursor(&phone);

    phone.tap(TEXT);
    composer.set_editor_content_height(10.0 * LINE);
    for page in [124, 88] {
        phone.raise_keyboard(600 - page);
        phone.settle();
        let shown = page_around(&phone.item(TEXT));
        phone.wheel(400.0, (shown.start + shown.end) / 2.0, -1000.0);
        phone.assert_in_view(BADGE);
        let badge = phone.item(BADGE);
        assert_eq!(page_around(&badge), shown);
        let end = shown.start + MARGIN + 10.0 * LINE - composer.get_editor_scroll_y();
        let under = place(&badge).start - end;
        assert!((0.0..=12.0).contains(&under), "{under} under the text");
    }
}

fn keeps_send_and_the_place_with_the_cursor(phone: &Harness<PhoneHarness>) {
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

/// The find bar leaves the lowest pages to the text while the cursor is there, and is as
/// it was once it is asked for again. Its buttons leave it there.
#[test]
fn the_lowest_pages_have_the_find_bar_or_the_text() {
    let phone = Harness::phone(844, 600);
    phone.write();
    let find = phone.ui.global::<FindInText>();
    for page in [111, 101, 88] {
        phone.raise_keyboard(0);
        find.invoke_show();
        find.set_query("cat".into());
        find.set_place(3);
        find.set_places(12);
        phone.frame();
        phone.raise_keyboard(600 - page);
        phone.assert_cursor_in("Find in message");

        phone.tap(TEXT);
        phone.settle();
        phone.frame();
        phone.assert_cursor_in(TEXT);
        phone.assert_send_above(page);
        assert!(!phone.item("Find and replace").is_visible(), "on {page}");
        let (line, view) = (phone.line(), phone.view());
        assert!(
            line.start >= view.start && line.end <= view.end,
            "on {page}: the line is at {line:?} and {view:?} shows"
        );

        find.invoke_show();
        phone.settle();
        phone.frame();
        phone.assert_cursor_in("Find in message");
        assert!(phone.field("Find in message").is_visible(), "on {page}");
        assert_eq!(find.get_query(), "cat");

        phone.tap_middle("Next match");
        assert!(
            phone.item("Next match").is_visible(),
            "on {page}: Next went"
        );
    }
}

/// On a low page the text moves up as it gets the cursor, away from the finger. So a
/// tap there is not one on the place in the text under it, which would select what the
/// finger seems to pass, and a finger that is still down moves nothing. What was selected
/// isn't any more, as after every tap.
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

    phone.tap("Subject");
    composer.set_body("one two three".into());
    composer.set_selection_start(4);
    composer.set_selection_end(7);
    let ui = phone.ui.as_weak();
    composer.on_update_selection(move |_, anchor, cursor| {
        let ui = ui.unwrap();
        let composer = ui.global::<ComposerUi>();
        composer.set_selection_start(anchor);
        composer.set_selection_end(cursor);
    });
    phone.raise_keyboard(500);
    phone.tap(TEXT);
    phone.settle();
    phone.assert_cursor_in(TEXT);
    phone.type_in("x");
    assert_eq!(composer.get_body(), "one twox three");
}

/// The margin around the text belongs to it, as in the system's own text fields.
#[test]
fn a_press_in_the_margin_is_for_the_line_beside_it() {
    let phone = Harness::phone(390, 844);
    let pressed = Rc::new(Cell::new(None));
    let places = pressed.clone();
    phone.ui.global::<ComposerUi>().on_editor_pointer_event(
        move |x, y, kind, _, _, _, _, _, window_x, window_y| {
            if kind == "down" {
                places.set(Some([x, y, window_x, window_y]));
            }
        },
    );
    phone.write();
    let page = page_around(&phone.item(TEXT));
    let middle = (page.start + page.end) / 2.0;
    for (x, y) in [
        (2.0, middle),
        (388.0, middle),
        (195.0, page.start + 2.0),
        (195.0, page.end - 2.0),
    ] {
        for by_finger in [true, false] {
            phone.tap("Subject");
            phone.settle();
            phone.assert_cursor_in("Subject");
            if by_finger {
                phone.finger(x, y, TouchPhase::Started, 60);
                phone.finger(x, y, TouchPhase::Ended, 1000);
            } else {
                phone.press(x, y);
                phone.release(x, y);
            }
            phone.settle();
            phone.assert_cursor_in(TEXT);
            let place = [x - 18.0, y - page.start - MARGIN, x, y];
            assert_eq!(pressed.take(), Some(place), "a finger: {by_finger}");
        }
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

/// A message goes on showing what is selected in it while the cursor is in another
/// field. As it returns, the next key takes the place of that. The app hears of it each
/// time, as only a field with the cursor can be told which text shows in its place.
#[test]
fn what_is_selected_stays_so_until_the_cursor_returns() {
    let phone = Harness::phone(390, 844);
    let composer = phone.ui.global::<ComposerUi>();
    let focused = Rc::new(Cell::new(0));
    let times = focused.clone();
    composer.on_text_focused(move || times.set(times.get() + 1));
    composer.set_to("ana@example.com".into());
    composer.set_body("one two three".into());
    composer.set_selection_start(4);
    composer.set_selection_end(7);
    // With someone to go to, it opens with the cursor in the text.
    phone.write();
    phone.settle();
    phone.assert_cursor_in(TEXT);
    assert!(focused.take() > 0, "nobody heard of the cursor at first");

    phone.tap("Subject");
    phone.settle();
    phone.assert_cursor_in("Subject");
    phone.type_in("\n");
    phone.settle();
    phone.assert_cursor_in(TEXT);
    assert!(focused.take() > 0, "nobody heard that the cursor returned");
    phone.type_in("x");
    assert_eq!(composer.get_body(), "one x three");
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

/// The bar for finding text has two rows, or on a phone on its side the one with the cursor.
#[test]
fn the_find_bar_leaves_send_above_a_phones_keyboard() {
    let phone = Harness::phone(844, 600);
    phone.write();
    let find = phone.ui.global::<FindInText>();
    find.invoke_show();
    phone.frame();
    let has_rows = |rows: [bool; 2]| {
        let shown = ["Find in message", "Replace with"].map(|row| phone.item(row).is_visible());
        assert_eq!(shown, rows);
    };
    has_rows([true, true]);
    for (field, rows) in [
        ("Replace with", [false, true]),
        ("Find in message", [true, false]),
    ] {
        // No page scrolls the bar.
        let at = place(&phone.item(field));
        phone.tap_at((at.start + at.end) / 2.0);
        phone.assert_cursor_in(field);
        for keyboard in [0, 200, 250, 290, 310, 350, 390, 430] {
            phone.raise_keyboard(keyboard);
            phone.frame();
            let edge = 600.0 - keyboard as f32;
            let (send, view) = (place(&phone.item("Send")), phone.view());
            let field = place(&phone.item(field));
            assert!(
                field.end <= view.start && view.end - view.start >= 40.0,
                "at {edge}: the field is at {field:?} and the text at {view:?}"
            );
            assert!(
                view.end <= send.start && send.end <= edge,
                "at {edge}: the text is at {view:?} and Send at {send:?}"
            );
        }
        has_rows(rows);
        // On the lowest pages the bar with Send goes, as for a row.
        for page in [124, 111, 101, 88] {
            phone.raise_keyboard(600 - page);
            phone.frame();
            let (field, view) = (place(&phone.item(field)), phone.view());
            assert!(
                field.end <= view.start && view.end - view.start >= 24.0 && view.end <= page as f32,
                "on {page}: the field is at {field:?} and the text at {view:?}"
            );
        }
        phone.raise_keyboard(0);
        phone.frame();
        has_rows([true, true]);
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

/// A tap low in a long message chooses a line that the keyboard then covers. The
/// message scrolls until the line is above it, however high the keyboard is.
#[test]
fn a_tapped_line_stays_above_a_phones_keyboard() {
    OPERATING_SYSTEM_OVERRIDE.set(Some(OperatingSystemType::Android));
    let phone = Harness::phone(375, 667);
    phone.write_a_long_message();
    // In the middle of the message and at its end.
    for down in [700.0, 2000.0] {
        phone.scroll_to(down);
        phone.tap_at(phone.view().end - 1.5 * LINE);
        // It opens in small steps, and then its height changes with another keyboard.
        for keyboard in (10..=300).step_by(10).chain([260, 340]) {
            phone.raise_keyboard(keyboard);
            phone.assert_line_in_view();
        }
        phone.raise_keyboard(0);
    }
}

/// The match that the find bar shows does as well, as the keyboard opens for the bar.
#[test]
fn a_match_stays_above_the_keyboard_of_the_find_bar() {
    OPERATING_SYSTEM_OVERRIDE.set(Some(OperatingSystemType::Android));
    let phone = Harness::phone(375, 667);
    phone.write_a_long_message();
    phone.scroll_to(700.0);
    phone.tap_at(phone.view().end - 1.5 * LINE);
    let find = phone.ui.global::<FindInText>();
    find.invoke_show();
    phone.frame();
    phone.assert_cursor_in("Find in message");
    phone.frame();
    for keyboard in (10..=300).step_by(10) {
        phone.raise_keyboard(keyboard);
        phone.assert_line_in_view();
        phone.assert_send_above(667 - keyboard);
    }
    // What the bar says in words has a line of its own.
    let height = || {
        let bar = place(&phone.item("Find and replace"));
        bar.end - bar.start
    };
    let before = height();
    find.set_query("cat".into());
    phone.settle();
    phone.frame();
    let grown = height() - before;
    assert!(grown > 10.0, "the bar grew by {grown}");
    phone.assert_line_in_view();
    phone.assert_send_above(367);
}

/// In a narrow window what the bar says in words has a line of its own as well. The
/// text gives it the room, so that the match at its end and Send stay in view.
#[test]
fn a_match_stays_in_view_as_the_find_bar_grows_in_a_narrow_window() {
    let harness = Harness::new();
    harness.set_text_size(18.0);
    harness.ui.set_windowed(true);
    harness
        .ui
        .window()
        .set_size(slint::PhysicalSize::new(420, 480));
    // The bar gets its rows, and the text its room, as a frame is drawn.
    let frame = || {
        harness.settle();
        harness.draw(420, 480);
    };
    let find = harness.ui.global::<FindInText>();
    find.set_query("cat".into());
    find.set_places(12);
    find.invoke_show();
    frame();
    harness.ui.set_caret_y(1000.0);
    frame();
    let height = || {
        let bar = place(&harness.item("Find and replace"));
        bar.end - bar.start
    };
    // The input starts at the cursor's line, which is 20px high here.
    let assert_line_in_view = || {
        let input = harness.item(TEXT);
        let (line, view) = (place(&input).start, page_around(&input));
        assert!(
            line >= view.start && line + 20.0 <= view.end,
            "the line is at {line} and {view:?} shows"
        );
    };
    assert_line_in_view();
    let before = height();
    find.set_replaced(5_000);
    frame();
    let grown = height() - before;
    assert!(grown > 15.0, "the bar grew by {grown}");
    assert_line_in_view();
    harness.ui.set_copies("bob@example.com".into());
    frame();
    harness.item("Bcc");
    let send = place(&harness.item("Send"));
    assert!(send.end <= 480.0, "Send is at {send:?}");
    assert_line_in_view();
}

/// Someone who has scrolled away from the cursor stays there as the bar opens.
#[test]
fn the_find_bar_leaves_a_message_scrolled_away_from_the_cursor() {
    let harness = Harness::new();
    harness.ui.set_caret_y(1960.0);
    harness.settle();
    harness.wheel(450.0, 560.0, 600.0);
    let there = harness.ui.get_scroll_y();
    assert!(there > 0.0);
    harness.ui.global::<FindInText>().invoke_show();
    harness.settle();
    assert_eq!(harness.ui.get_scroll_y(), there);
}

/// A narrow phone's page beside its keyboard, at the usual text sizes and the largest.
/// Send is always there, and so is the line that is written, or the field with the cursor
/// and buttons for it.
#[test]
fn the_find_bar_fits_a_low_and_narrow_page() {
    let phone = Harness::phone(320, 844);
    let composer = phone.ui.global::<ComposerUi>();
    phone.write_a_long_message();
    let find = phone.ui.global::<FindInText>();
    find.set_query("cat".into());
    let mut wrong = Vec::new();
    for size in [12.0, 14.0, 18.0, 21.0, 25.5] {
        phone.set_text_size(size);
        let line = 1.5 * size;
        composer.set_editor_caret_height(line);
        for (width, field) in [320, 360]
            .into_iter()
            .flat_map(|width| ["Find in message", "Replace with", TEXT].map(|field| (width, field)))
        {
            phone.raise_keyboard(0);
            phone
                .ui
                .window()
                .set_size(slint::PhysicalSize::new(width, 844));
            find.invoke_show();
            phone.frame();
            if field == TEXT {
                phone.tap(field);
            } else {
                phone.tap_middle(field);
            }
            phone.assert_cursor_in(field);
            for page in (240..=400).step_by(10) {
                phone.raise_keyboard(844 - page);
                for (place_now, places, replaced) in [(3, 12, 0), (0, 0, 0), (0, 0, 5_000)] {
                    find.set_place(place_now);
                    find.set_places(places);
                    find.set_replaced(replaced);
                    phone.settle();
                    phone.frame();
                    let (send, view) = (phone.item("Send"), phone.view());
                    let input = phone.field(field);
                    let (sent, at) = (place(&send), place(&input));
                    let shown = if field == TEXT {
                        at.start >= view.start - 0.5 && at.start + line <= view.end + 0.5
                    } else {
                        let buttons = phone.shown("Close find")
                            || (field == "Replace with" && phone.shown("Replace"));
                        input.is_visible()
                            && buttons
                            && at.end <= view.start
                            && view.end - view.start >= 24.0
                    };
                    if !(shown
                        && send.is_visible()
                        && view.end <= sent.start
                        && sent.end <= page as f32)
                    {
                        wrong.push(format!(
                            "{size}px on {width}x{page}, {places} places, {replaced} replaced: \
                             {field} is at {at:?}, the text at {view:?} and Send at {sent:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Tab gets to the row that isn't there, as in a small window no keyboard closes for it.
#[test]
fn tab_goes_to_the_other_row_of_a_low_find_bar() {
    let phone = Harness::phone(320, 340);
    phone.set_text_size(18.0);
    phone.write();
    phone.ui.global::<FindInText>().invoke_show();
    phone.settle();
    phone.frame();
    for (key, field, other) in [
        (None, "Find in message", "Replace with"),
        (Some(Key::Tab), "Replace with", "Find in message"),
        (Some(Key::Backtab), "Find in message", "Replace with"),
    ] {
        if let Some(key) = key {
            phone.type_in(&slint::SharedString::from(key));
            phone.settle();
            phone.frame();
        }
        phone.assert_cursor_in(field);
        assert!(phone.item(field).is_visible(), "no {field}");
        assert!(!phone.item(other).is_visible(), "{other} is there too");
    }
}

/// With the largest text a narrow phone has no room for both buttons in a row, in English
/// either. Each is as wide as the field then.
#[test]
fn the_find_bars_buttons_stand_one_under_the_other() {
    let phone = Harness::phone(320, 844);
    phone.set_text_size(25.5);
    phone.write();
    phone.ui.global::<FindInText>().invoke_show();
    phone.settle();
    phone.frame();
    let [first, second] = ["Replace", "Replace all"].map(|label| phone.item(label));
    assert!(place(&first).end <= place(&second).start);
    // The bar's padding is 18px and 8px.
    for button in [first, second] {
        let geometry = button.geometry();
        assert_eq!(button.map_to_window(geometry.origin).x, 18.0);
        assert_eq!(geometry.width(), 320.0 - 18.0 - 8.0);
    }
}

/// The bar has its height for a whole search, also as the count gets longer.
#[test]
fn a_longer_count_moves_nothing_in_the_find_bar() {
    let phone = Harness::phone(320, 844);
    phone.write();
    let find = phone.ui.global::<FindInText>();
    find.invoke_show();
    find.set_query("cat".into());
    find.set_places(1_200);
    for size in [12.0, 14.0, 18.0, 21.0, 25.5] {
        phone.set_text_size(size);
        let heights = [1, 99, 1_200].map(|at| {
            find.set_place(at);
            phone.settle();
            phone.frame();
            let bar = place(&phone.item("Find and replace"));
            bar.end - bar.start
        });
        assert_eq!(heights, [heights[0]; 3], "at {size}px");
    }
}

/// Someone who has scrolled away from the cursor to read stays there as the
/// keyboard changes its height and closes.
#[test]
fn a_phones_keyboard_leaves_a_message_scrolled_away_from_the_cursor() {
    OPERATING_SYSTEM_OVERRIDE.set(Some(OperatingSystemType::Android));
    let phone = Harness::phone(375, 667);
    phone.write_a_long_message();
    phone.scroll_to(2000.0);
    phone.tap_at(phone.view().end - 1.5 * LINE);
    phone.raise_keyboard(260);
    phone.assert_line_in_view();
    phone.scroll_to(300.0);
    let composer = phone.ui.global::<ComposerUi>();
    let there = composer.get_editor_scroll_y();
    for keyboard in [300, 260, 0] {
        phone.raise_keyboard(keyboard);
        assert_eq!(composer.get_editor_scroll_y(), there);
    }
}

/// A press on a line that is whole in view leaves the text where it is, also at
/// the edges. The text would move under the pointer otherwise, and a drag from
/// there would select something else.
#[test]
fn a_press_on_a_line_in_view_does_not_scroll() {
    let phone = Harness::phone(375, 667);
    phone.write_a_long_message();
    let view = phone.view();
    // A line that starts 1px below the top of the view, and one that ends 1px
    // above its end.
    let at_the_top = MARGIN + 40.0 * LINE - 1.0;
    let at_the_end = MARGIN + 60.0 * LINE + 1.0 - (view.end - view.start);
    for (down, pressed) in [
        (at_the_top, view.start + LINE / 2.0),
        (at_the_end, view.end - LINE / 2.0),
    ] {
        phone.scroll_to(down);
        phone.tap_at(pressed);
        let line = phone.line();
        assert!(
            line.contains(&pressed),
            "the line under {pressed} went to {line:?}"
        );
    }
}

/// On an iPhone a tap on what is selected leaves that alone, and so does a finger that
/// rests there. The message stays where it is then, wherever its cursor is. A message
/// without the cursor has nothing selected any more, and a tap places the cursor.
#[test]
fn a_finger_on_a_long_selection_does_not_scroll_to_its_end() {
    OPERATING_SYSTEM_OVERRIDE.set(Some(OperatingSystemType::Ios));
    let phone = Harness::phone(375, 667);
    let text = "a line of the message\n".repeat(100);
    let composer = phone.ui.global::<ComposerUi>();
    composer.set_body(text.as_str().into());
    phone.write_a_long_message();
    phone.tap_at(phone.view().start + 2.5 * LINE);
    phone.assert_cursor_in(TEXT);

    composer.set_selection_start(0);
    composer.set_selection_end(text.len() as i32);
    let last = 99.0 * LINE;
    composer.set_editor_caret_y(last);
    composer.set_cursor_moves(composer.get_cursor_moves() + 1);
    phone.settle();
    phone.scroll_to(300.0);
    phone.settle();
    let there = composer.get_editor_scroll_y();
    assert!((250.0..350.0).contains(&there), "it is at {there}");
    let middle = (phone.view().start + phone.view().end) / 2.0;
    let touch = |held| {
        phone.finger(180.0, middle, TouchPhase::Started, held);
        phone.finger(180.0, middle, TouchPhase::Ended, 1000);
        phone.settle();
    };
    for held in [60, 700] {
        touch(held);
        assert_eq!(composer.get_editor_caret_y(), last, "held for {held} ms");
        assert_eq!(composer.get_editor_scroll_y(), there, "held for {held} ms");
    }

    phone.tap("Subject");
    phone.settle();
    phone.assert_cursor_in("Subject");
    touch(60);
    phone.assert_cursor_in(TEXT);
    assert!(composer.get_editor_caret_y() < last, "the cursor stayed");
}

/// With a hardware keyboard, Android can report the whole window as the place of
/// the one on the screen. The line with the cursor comes into view all the same.
#[test]
fn a_hardware_keyboard_leaves_the_cursor_in_view() {
    let phone = Harness::phone(375, 667);
    phone.ui.window().set_virtual_keyboard(
        slint::LogicalPosition::default(),
        slint::LogicalSize::new(375.0, 667.0),
        i_slint_core::InternalToken,
    );
    phone.write_a_long_message();
    let composer = phone.ui.global::<ComposerUi>();
    for number in [99.0, 40.0] {
        composer.set_editor_caret_y(number * LINE);
        phone.settle();
        phone.assert_line_in_view();
    }
}
