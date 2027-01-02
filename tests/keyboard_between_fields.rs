//! A phone's keyboard stays up while the cursor goes from one text field to the next, and comes
//! back at a tap into the field it was put away over. The app tells the system's input method
//! what to do, so these tests watch what it says.
//!
//! A word that an input method hasn't finished, as every Korean text has at its end, stays in the
//! field the cursor leaves. The system can still finish it there itself.
//!
//! Android's long press selects the word at the cursor, so a text says when a press took the
//! cursor there.
//!
//! Android hangs a round handle from the cursor, which goes as its line scrolls away. So the
//! system also has to know where the field shows. Two more hang from a selection, and where the
//! app draws the text itself, it says where that starts and ends.
//!
//! A field for a number takes only digits, whatever else Android's keyboard has for it.

use i_slint_core::InternalToken;
use i_slint_core::input::{InternalKeyEvent, KeyEventType};
use i_slint_core::items::{DrawnText, TextCursorAffinity, TextInput};
use i_slint_core::lengths::{LogicalPoint, LogicalRect};
use i_slint_core::window::{
    InputMethodProperties, InputMethodRequest, WindowAdapterInternal, WindowInner,
};
use slint::platform::software_renderer::SoftwareRenderer;
use slint::platform::{Key, Platform, PointerEventButton, Renderer, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, PhysicalSize, PlatformError, Window};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

#[path = "../crates/i-slint-backend-android-activity/ime.rs"]
mod android_ime;
#[path = "../src/input_method.rs"]
#[allow(dead_code)]
mod input_method;

slint::slint! {
    #[edition = "1.19"]
    export component Fields inherits Window {
        width: 200px;
        height: 200px;
        out property <bool> first-focused: first.has-focus;
        out property <bool> second-focused: second.has-focus;
        out property <string> texts: first.text + "|" + second.text;
        out property <string> unfinished: first.preedit-text + "|" + second.preedit-text;
        public function select-second() { second.select-all(); }
        public function select-drawn() { drawn.select-all(); }
        public function select-in-second(text: string, start: int, end: int) {
            second.text = text;
            second.set-selection-offsets(start, end);
        }
        public function leave() { second.clear-focus(); }
        in property <bool> sending;
        in property <bool> hides-second;
        // What is typed into the first field takes the cursor to the last.
        in property <bool> moves-on;
        out property <bool> drawn-focused: drawn.has-focus;
        public function go-on() { drawn.focus(); }
        public function open-menu() { menu.show(); }
        public function close-menu() { menu.close(); }
        callback lifted();

        first := TextInput {
            y: 0px;
            height: 40px;
            edited => { if root.moves-on { drawn.focus(); } }
        }
        second := TextInput { y: 40px; height: 40px; visible: !root.hides-second; }
        TextInput { y: 80px; height: 40px; read-only: true; text: "To read"; }
        FocusScope { y: 120px; height: 40px; focus-on-click: true; }
        // What is typed into its field takes the cursor to the first.
        menu := PopupWindow {
            y: 120px;
            width: 200px;
            height: 40px;
            close-policy: no-auto-close;
            TextInput { edited => { first.focus(); } }
        }

        // As the message's text, whose touches go to what the app draws over it.
        drawn := TextInput { y: 160px; height: 40px; enabled: !root.sending; }
        TouchArea {
            y: 160px;
            height: 40px;
            pointer-event(event) => {
                if event.kind == PointerEventKind.down { drawn.focus(); }
                if event.kind == PointerEventKind.up { root.lifted(); }
            }
        }
    }

    export component Digits inherits Window {
        in-out property <string> text <=> field.text;
        public function write() { field.focus(); }

        field := TextInput { input-type: number; }
    }

    // A field in a page that scrolls.
    export component Page inherits Window {
        in property <length> scrolled;
        in property <length> room: 100px;
        width: 200px;
        height: 200px;
        public function write() { field.focus(); }

        Flickable {
            y: 20px;
            height: root.room;
            content-height: 400px;
            content-y: -root.scrolled;

            field := TextInput {
                y: 50px;
                height: 300px;
            }
        }
    }
}

/// A window that notes when the input method is switched on and off, how often a text was
/// pressed, and what it last heard about the field.
struct Noting {
    window: Window,
    renderer: SoftwareRenderer,
    asked: RefCell<Vec<&'static str>>,
    pressed: Cell<usize>,
    field: RefCell<Option<InputMethodProperties>>,
    /// The word that wasn't finished as a field was about to be left.
    left: RefCell<slint::SharedString>,
    /// What the system itself makes of that word, once.
    finishes_as: Cell<&'static str>,
}

impl WindowAdapter for Noting {
    fn window(&self) -> &Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        PhysicalSize::new(200, 200)
    }
    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }
    fn internal(&self, _: InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

impl WindowAdapterInternal for Noting {
    fn input_method_request(&self, request: InputMethodRequest) {
        match request {
            InputMethodRequest::Enable(field) => {
                self.asked.borrow_mut().push("on");
                self.field.replace(Some(field));
            }
            InputMethodRequest::Update(field) => {
                self.field.replace(Some(field));
            }
            InputMethodRequest::Disable => self.asked.borrow_mut().push("off"),
            _ => {}
        }
    }
    fn text_pressed(&self) {
        self.pressed.set(self.pressed.get() + 1);
    }
    fn focus_is_left(&self) {
        let window = WindowInner::from_pub(&self.window);
        let focused = window.focus_item.borrow().upgrade();
        let field = focused.and_then(|item| item.downcast::<TextInput>());
        let word = field.map(|field| field.as_pin_ref().preedit_text());
        self.left.replace(word.unwrap_or_default());
        let finished = self.finishes_as.take();
        if !finished.is_empty() {
            let mut event = InternalKeyEvent {
                event_type: KeyEventType::CommitComposition,
                ..InternalKeyEvent::default()
            };
            event.key_event.text = finished.into();
            self.window.dispatch_event(WindowEvent::internal(event));
        }
    }
}

struct Headless(Rc<Noting>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// The fields in the window in front, which notes what it asks the input method for.
fn fields() -> (Rc<Noting>, Fields) {
    in_front(Fields::new)
}

fn in_front<T: ComponentHandle>(create: fn() -> Result<T, PlatformError>) -> (Rc<Noting>, T) {
    let noting = Rc::new_cyclic(|me: &Weak<Noting>| Noting {
        window: Window::new(me.clone() as Weak<dyn WindowAdapter>),
        renderer: SoftwareRenderer::new(),
        asked: RefCell::default(),
        pressed: Cell::default(),
        field: RefCell::default(),
        left: RefCell::default(),
        finishes_as: Cell::default(),
    });
    slint::platform::set_platform(Box::new(Headless(noting.clone()))).unwrap();
    let ui = create().unwrap();
    ui.show().unwrap();
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    (noting, ui)
}

fn tap(ui: &Fields, y: f32) {
    let position = LogicalPosition::new(100., y);
    let button = PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn key(ui: &Fields, key: Key) {
    let text = slint::SharedString::from(key);
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

/// Show a word that an input method is still at, as it does.
fn compose(ui: &Fields, word: &str) {
    show_unfinished(ui, word);
    assert_eq!(ui.get_unfinished().replace('|', ""), word);
}

fn show_unfinished(ui: &Fields, word: &str) {
    let event = InternalKeyEvent {
        event_type: KeyEventType::UpdateComposition,
        preedit_text: word.into(),
        ..InternalKeyEvent::default()
    };
    ui.window().dispatch_event(WindowEvent::internal(event));
}

#[test]
fn the_keyboard_only_goes_when_no_field_takes_the_cursor() {
    let (noting, ui) = fields();
    let asked = || std::mem::take(&mut *noting.asked.borrow_mut());
    let tap = |y| tap(&ui, y);
    let key = |by| key(&ui, by);

    tap(20.);
    assert_eq!(asked(), ["on"], "the first field");
    tap(60.);
    assert!(ui.get_second_focused());
    assert_eq!(asked(), ["on"], "a tap into the second field");
    key(Key::Backtab);
    assert_eq!(asked(), ["on"], "back to the first by key");
    key(Key::Tab);
    assert!(ui.get_second_focused());
    assert_eq!(asked(), ["on"], "and to the second again");

    tap(100.);
    assert_eq!(asked(), ["off"], "a text that can only be read");
    tap(60.);
    assert_eq!(asked(), ["on"], "a field after the text");
    tap(140.);
    assert_eq!(asked(), ["off"], "something that takes no text");
    tap(60.);
    asked();
    ui.invoke_leave();
    assert_eq!(asked(), ["off"], "the focus goes nowhere");

    // Whoever puts the keyboard away with the system's own key doesn't tell the app, and the
    // field keeps the focus.
    tap(180.);
    assert_eq!(asked(), ["on"], "a text the app draws itself");
    tap(180.);
    assert_eq!(
        asked(),
        [""; 0],
        "nothing asks again for such a text by itself"
    );
    let window = ui.as_weak();
    ui.on_lifted(move || input_method::show_keyboard_again(window.unwrap().window()));
    tap(180.);
    assert_eq!(asked(), ["on"], "until the app does as the finger lifts");
    ui.set_sending(true);
    tap(180.);
    assert_eq!(asked(), [""; 0], "a message on its way takes no text");

    tap(100.);
    asked();
    input_method::show_keyboard_again(ui.window());
    assert_eq!(asked(), [""; 0], "a text that can only be read");
    tap(140.);
    asked();
    input_method::show_keyboard_again(ui.window());
    assert_eq!(asked(), [""; 0], "something that takes no text");
}

#[test]
fn an_unfinished_word_stays_in_the_field_the_cursor_leaves() {
    let (noting, ui) = fields();
    let asked = || std::mem::take(&mut *noting.asked.borrow_mut());
    let tap = |y| tap(&ui, y);
    let compose = |word: &str| {
        compose(&ui, word);
        asked();
    };
    let left_with = |texts: &str, what: &str| {
        assert_eq!(ui.get_texts(), texts, "{what}");
        assert_eq!(ui.get_unfinished(), "|", "{what}");
    };
    let heard = || noting.left.take();

    tap(20.);
    compose("하");
    tap(60.);
    left_with("하|", "a tap into the second field");
    assert_eq!(asked(), ["on"], "where the keyboard stays");
    assert_eq!(heard(), "하", "the system hears of it first");

    compose("가");
    tap(60.);
    left_with("하|가", "a tap into the same field");
    // The input method is told to let go of the word, and the keyboard stays.
    assert!(asked().iter().all(|request| *request == "on"));

    ui.invoke_select_second();
    compose("나");
    tap(20.);
    left_with("하|나", "a word written over a selection");

    compose("다");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(false));
    left_with("하다|나", "another window comes to the front");
    assert_eq!(heard(), "다", "the system hears of it first");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    left_with("하다|나", "and goes again");

    // What a field does with the word it is left with can take the cursor elsewhere.
    ui.set_moves_on(true);
    compose("라");
    tap(60.);
    left_with("하다라|나", "a field that moves on by itself");
    assert!(ui.get_drawn_focused() && !ui.get_second_focused());
    tap(20.);
    compose("마");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(false));
    left_with("하다라마|나", "and as another window comes");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    assert!(ui.get_drawn_focused());
}

/// An iPhone's keyboard finishes the word itself before the cursor goes, for Chinese with another
/// one than the letters that were typed.
#[test]
fn a_field_takes_the_word_that_the_system_makes_of_an_unfinished_one() {
    let (noting, ui) = fields();
    let active = |is: bool| {
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(is));
    };
    let compose_at = |y: f32| {
        ui.set_hides_second(false);
        active(true);
        // Two taps at the same place would select.
        tap(&ui, 140.);
        tap(&ui, y);
        compose(&ui, "ni\u{2006}hao");
        noting.finishes_as.set("你好");
    };
    let left_with = |texts: &str, what: &str| {
        assert_eq!(ui.get_texts(), texts, "{what}");
        assert_eq!(ui.get_unfinished(), "|", "{what}");
    };

    compose_at(60.);
    tap(&ui, 20.);
    left_with("|你好", "a tap into the first field");

    // The page can have hidden the field already.
    compose_at(60.);
    ui.set_hides_second(true);
    slint::platform::update_timers_and_animations();
    left_with("|你好你好", "a page that hides it");
    assert!(!ui.get_second_focused());
    compose_at(60.);
    ui.set_hides_second(true);
    tap(&ui, 20.);
    left_with("|你好你好你好", "a tap before the page is drawn again");
    compose_at(60.);
    ui.set_hides_second(true);
    ui.invoke_go_on();
    left_with("|你好你好你好你好", "a page that hides it and moves on");
    assert!(ui.get_drawn_focused());
    compose_at(60.);
    ui.set_hides_second(true);
    active(false);
    left_with("|你好你好你好你好你好", "another window comes to the front");

    // What a field does with the word can take the cursor elsewhere, and nothing takes it back.
    ui.set_moves_on(true);
    compose_at(20.);
    tap(&ui, 60.);
    left_with("你好|你好你好你好你好你好", "a field that moves on");
    assert!(ui.get_drawn_focused() && !ui.get_second_focused());
    compose_at(20.);
    active(false);
    left_with(
        "你好你好|你好你好你好你好你好",
        "and as another window comes",
    );
    active(true);
    assert!(ui.get_drawn_focused());
    compose_at(20.);
    ui.invoke_open_menu();
    left_with("你好你好你好|你好你好你好你好你好", "a popup over it");
    assert!(!ui.get_drawn_focused());
    ui.invoke_close_menu();
    assert!(ui.get_drawn_focused(), "as the popup goes");
    ui.invoke_open_menu();
    tap(&ui, 140.);
    show_unfinished(&ui, "ni\u{2006}hao");
    noting.finishes_as.set("你好");
    ui.invoke_close_menu();
    assert!(ui.get_first_focused(), "as one goes with a word in it");
}

#[test]
fn a_command_finishes_the_word_the_cursor_is_at() {
    let (noting, ui) = fields();
    let compose = |word: &str| compose(&ui, word);
    let finish = || input_method::finish_word(ui.window());

    tap(&ui, 60.);
    noting.asked.take();
    assert!(!finish(), "no word is being written");
    assert_eq!(noting.asked.take(), [""; 0]);
    compose("하");
    assert!(finish());
    assert_eq!(noting.left.take(), "하", "the system hears of it first");
    assert_eq!(ui.get_texts(), "|하");
    assert_eq!(ui.get_unfinished(), "|");
    assert!(ui.get_second_focused());
    // The input method lets go of the word, and typing goes on behind it.
    assert_eq!(noting.asked.take(), ["off", "on"]);
    compose("나");
    assert!(finish());
    assert_eq!(ui.get_texts(), "|하나");

    tap(&ui, 140.);
    assert!(!finish(), "no field has the cursor");
}

/// A phone's input method can have the cursor inside of the word it is still at, where a finger
/// put it. A text that the app draws itself shows it there as well.
#[test]
fn a_phones_cursor_can_be_inside_an_unfinished_word() {
    let (_, ui) = fields();
    let cursor = |word: &str, selection: Option<std::ops::Range<i32>>| {
        let event = InternalKeyEvent {
            event_type: KeyEventType::UpdateComposition,
            preedit_text: word.into(),
            preedit_selection: selection,
            ..InternalKeyEvent::default()
        };
        ui.window().dispatch_event(WindowEvent::internal(event));
        let window = WindowInner::from_pub(ui.window());
        let item = window.focus_item.borrow().upgrade().unwrap();
        let field = item.downcast::<TextInput>().unwrap();
        let cursor = field.as_pin_ref().cursor_in_preedit();
        let shown = if cfg!(desktop) { None } else { cursor };
        assert_eq!(input_method::cursor_in_word(ui.window()), shown, "{word}");
        cursor
    };

    tap(&ui, 180.);
    assert_eq!(cursor("", None), None, "nothing is being written");
    for (selection, place) in [(0..0, 0), (2..2, 2), (6..6, 6), (0..2, 2)] {
        assert_eq!(cursor("ni hao", Some(selection)), Some(place));
    }
    assert_eq!(cursor("ni hao", None), None, "nobody says where it is");
    tap(&ui, 140.);
    let shown = input_method::cursor_in_word(ui.window());
    assert_eq!(shown, None, "no field has the cursor");
}

/// The keyboard goes on from the text that it has, so it hears that a sign was left out.
#[test]
fn a_number_from_androids_keyboard_has_only_digits() {
    let (noting, ui) = in_front(Digits::new);
    ui.invoke_write();
    for (sent, kept) in [
        ("1", "1"),
        ("1-", "1"),
        ("12", "12"),
        ("12 34,5", "12345"),
        ("-", ""),
    ] {
        noting.field.take();
        let end = sent.len() as i32;
        android_ime::ImeEditState::new(sent.into(), end, end).apply(ui.window(), true);
        assert_eq!(ui.get_text(), kept, "{sent:?}");
        let told = noting.field.take().expect("the keyboard hears of it");
        assert_eq!(
            (
                told.text.as_str(),
                told.cursor_position,
                told.anchor_position
            ),
            (kept, kept.len(), None),
            "{sent:?}"
        );
    }
}

/// Typing and a focus that moves don't count, as a thumb can rest on the page meanwhile.
#[test]
fn a_text_says_that_it_was_pressed() {
    let (noting, ui) = fields();
    let pressed = || noting.pressed.take();

    tap(&ui, 20.);
    assert_eq!(pressed(), 1, "a field without the cursor");
    tap(&ui, 20.);
    assert_eq!(pressed(), 1, "one with it");
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
    compose(&ui, "하");
    key(&ui, Key::Tab);
    assert!(ui.get_second_focused());
    assert_eq!(pressed(), 0, "a word is typed, and a key goes on");
    tap(&ui, 100.);
    assert_eq!(pressed(), 1, "a text that can only be read");
    tap(&ui, 140.);
    assert_eq!(pressed(), 0, "something that takes no text");

    tap(&ui, 180.);
    assert!(ui.get_drawn_focused());
    assert_eq!(pressed(), 0, "a text the app draws itself");
    let window = ui.as_weak();
    ui.on_lifted(move || input_method::text_pressed(window.unwrap().window()));
    tap(&ui, 180.);
    assert_eq!(pressed(), 1, "for which the app says so");
}

/// A text on lines twice as high as those of the field that stands for it. The selection comes
/// from the line above, further left.
struct Shown;

impl DrawnText for Shown {
    fn cursor_and_anchor(&self) -> Option<(LogicalRect, LogicalRect)> {
        let on_line = |x, y| LogicalRect::new(LogicalPoint::new(x, y), (0., 36.).into());
        Some((on_line(0., 0.), on_line(-30., -36.)))
    }
    fn cursor_rect_for_byte_offset(
        &self,
        byte_offset: usize,
        affinity: TextCursorAffinity,
    ) -> Option<LogicalRect> {
        let x = if affinity == TextCursorAffinity::NextCharacter {
            10.
        } else {
            20.
        };
        (byte_offset == 1).then(|| LogicalRect::new(LogicalPoint::new(x, 0.), (0., 36.).into()))
    }
    fn byte_offset_for_position(&self, position: LogicalPoint) -> Option<usize> {
        Some(if position.y < 0. { 0 } else { 2 })
    }
}

#[test]
fn handles_hang_where_the_app_shows_the_text() {
    let (noting, ui) = fields();
    let told = || {
        noting
            .field
            .borrow()
            .clone()
            .expect("a field has the cursor")
    };
    tap(&ui, 180.);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: "wörd".into(),
    });
    ui.invoke_select_drawn();
    let own = told();
    let (cursor, line) = (own.cursor_rect_origin, own.cursor_rect_size);
    assert!(cursor.x > 0. && line.height < 36.);
    assert_eq!(own.anchor_position, Some(0));
    assert_eq!(
        (own.anchor_point.x, own.anchor_point.y),
        (line.width, 160. + line.height),
        "the field's own text starts at its left"
    );

    input_method::shows_in_field(ui.window(), Rc::new(Shown));
    ui.invoke_select_drawn();
    let shown = told();
    assert_eq!(
        shown.cursor_rect_origin, cursor,
        "the cursors are at one place"
    );
    assert_eq!(shown.cursor_rect_size, LogicalSize::new(0., 36.));
    assert_eq!(
        (shown.anchor_point.x, shown.anchor_point.y),
        (cursor.x - 30., cursor.y)
    );

    // A handle finds the letters that show as well.
    let window = WindowInner::from_pub(ui.window());
    let item = window.focus_item.borrow().upgrade().unwrap();
    let field = item.downcast::<TextInput>().unwrap();
    let letter_at = |y: f32| {
        let place = LogicalPoint::new(cursor.x, cursor.y - 160. + y);
        let field = field.as_pin_ref();
        field
            .byte_offset_for_shown_position(place, &window.window_adapter(), &item)
            .0
    };
    assert_eq!(letter_at(-5.), 0, "on the line above");
    assert_eq!(letter_at(5.), 3, "and never within a letter");

    // An input method can ask for a place other than the cursor's.
    let place_of = |byte_offset, affinity| {
        let place = field.as_pin_ref().shown_cursor_rect(
            byte_offset,
            affinity,
            &window.window_adapter(),
            &item,
        );
        (place.origin.x, place.origin.y, place.size.height)
    };
    let top = cursor.y - 160.;
    for (affinity, x) in [
        (TextCursorAffinity::NextCharacter, 10.),
        (TextCursorAffinity::PreviousCharacter, 20.),
    ] {
        assert_eq!(place_of(1, affinity), (cursor.x + x, top, 36.));
    }
    assert_eq!(
        place_of(0, TextCursorAffinity::NextCharacter),
        (0., 0., line.height),
        "one the app doesn't know is the field's own"
    );

    // Which word a held finger is on is up to the app.
    let shown = field.as_pin_ref();
    shown.set_selection_offsets(&window.window_adapter(), &item, 1, 1);
    shown.select_word_on_long_press(&window.window_adapter(), &item);
    assert_eq!(told().anchor_position, None, "the cursor alone");
}

/// A line that runs in both directions goes on elsewhere where they meet, so each end of a
/// selection is beside the letter that is selected there, not beside the next one.
#[test]
fn the_ends_of_a_selection_are_beside_its_letters() {
    let (noting, ui) = fields();
    tap(&ui, 60.);
    let ends = |text: &str, start: usize, end: usize| {
        ui.invoke_select_in_second(text.into(), start as i32, end as i32);
        let field = noting.field.borrow();
        let field = field.as_ref().expect("the field has the cursor");
        assert_eq!(field.anchor_position, Some(start));
        let anchor = field.anchor_point.x - field.cursor_rect_size.width;
        (anchor.round(), field.cursor_rect_origin.x.round())
    };
    let word = "שלום";
    let text = format!("Re {word} now");
    let (from, to) = (3, 3 + word.len());
    let (before, after) = (ends(&text, 0, from).1, ends(&text, to, text.len()).0);
    assert!(before < after, "{before} {after}");
    assert_eq!(
        ends(&text, from, to),
        (after, before),
        "the word starts on the right"
    );
    assert_eq!(ends(&text, to, from), (before, after), "from its end");
    assert_eq!(ends(&text, 0, text.len()).0, 0., "all of it");
}

#[test]
fn a_field_says_where_it_shows() {
    let (noting, page) = in_front(Page::new);
    let cursor_and_page = || {
        slint::platform::update_timers_and_animations();
        let field = noting.field.borrow();
        let field = field.as_ref().expect("the field has the cursor");
        let shown = field.clip_rect.expect("the page clips it");
        (field.cursor_rect_origin.y, shown.min_y(), shown.max_y())
    };
    page.invoke_write();
    assert_eq!(cursor_and_page(), (70., 20., 120.));
    let keyboard = |top: f32| {
        noting.window.set_virtual_keyboard(
            LogicalPosition::new(0., top),
            LogicalSize::new(200., 200. - top),
            InternalToken,
        );
    };
    keyboard(110.);
    assert_eq!(
        cursor_and_page(),
        (70., 20., 110.),
        "in part behind a keyboard"
    );
    keyboard(200.);
    assert_eq!(cursor_and_page(), (70., 20., 120.), "without the keyboard");
    page.set_scrolled(60.);
    assert_eq!(cursor_and_page(), (10., 20., 120.), "scrolled");
    page.set_room(40.);
    assert_eq!(cursor_and_page(), (10., 20., 60.), "with less room");
}
