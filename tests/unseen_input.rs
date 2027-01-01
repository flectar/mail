//! The input that stands for a message's text shows nothing, so its own text is only laid out
//! while something reads it (patches/slint-core, 0048).

use i_slint_core::{
    InternalToken,
    input::{InternalKeyEvent, KeyEventType},
    item_tree::ItemRc,
    items::{TextCursorAffinity, TextInput},
    lengths::LogicalPoint,
    renderer::{Renderer, RendererSealed},
    window::{
        InputMethodProperties, InputMethodRequest, WindowAdapter, WindowAdapterInternal,
        WindowInner,
    },
};
use slint::{
    ComponentHandle, LogicalPosition, PhysicalSize, PlatformError, SharedString, Window,
    platform::{
        Key, Platform, PointerEventButton, WindowEvent, software_renderer::SoftwareRenderer,
    },
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

struct Counting;

thread_local! {
    /// The bytes this thread asked for, whether it gave them back or not.
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ASKED.set(ASKED.get() + layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ASKED.set(ASKED.get() + size);
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailComposer } from "../ui/components/email-composer.slint";

    export component Composer inherits Window {
        in-out property <string> text <=> composer.body;
        in property <float> caret-x;
        in property <float> caret-y;
        in property <float> content-height: 20;
        in-out property <int> anchor;
        in-out property <int> cursor;
        out property <int> moves;
        public function write() { composer.focus-body(); }

        composer := EmailComposer {
            width: parent.width;
            height: parent.height;
            open: true;
            selection-start: root.anchor;
            selection-end: root.cursor;
            editor-content-height: root.content-height;
            editor-caret-x: root.caret-x;
            editor-caret-y: root.caret-y;
            editor-caret-height: 20;
            body-edited(text, anchor, cursor, key) => {
                root.anchor = anchor;
                root.cursor = cursor;
            }
            selection-changed(text, anchor, cursor) => {
                root.moves += 1;
                root.anchor = anchor;
                root.cursor = cursor;
            }
        }
    }

    // A page that scrolls, with a text the app draws itself in it.
    export component Page inherits Window {
        in property <length> caret-y;
        in property <length> text-height;
        in property <length> scrolled;
        in-out property <string> text;
        out property <length> top: -page.content-y;
        private property <length> own-caret-x;
        private property <length> own-caret-y;
        public function write() { field.focus(); }
        public function put-cursor(at: int) { field.set-selection-offsets(at, at); }

        page := Flickable {
            y: 20px;
            height: 200px;
            content-height: 3000px;
            content-y: -root.scrolled;

            field := TextInput {
                x: 10px - root.own-caret-x;
                y: 100px + root.caret-y - root.own-caret-y;
                width: 280px;
                height: root.text-height;
                text <=> root.text;
                font-size: 14px;
                color: transparent;
                selection-background-color: transparent;
                selection-foreground-color: transparent;
                text-cursor-width: 0px;
                single-line: false;
                cursor-position-changed(position) => {
                    root.own-caret-x = position.x;
                    root.own-caret-y = position.y;
                }
            }
        }
    }
}

/// A window that notes what the input method hears about the field.
struct Noting {
    window: Window,
    renderer: SoftwareRenderer,
    read: Cell<bool>,
    field: RefCell<Option<InputMethodProperties>>,
}

impl WindowAdapter for Noting {
    fn window(&self) -> &Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        PhysicalSize::new(900, 640)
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
        if let InputMethodRequest::Enable(field) | InputMethodRequest::Update(field) = request {
            self.field.replace(Some(field));
        }
    }
    fn has_text_reader(&self) -> bool {
        self.read.get()
    }
}

struct Headless {
    window: Rc<Noting>,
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

struct Screen<T> {
    noting: Rc<Noting>,
    clock: Rc<Cell<Duration>>,
    ui: T,
}

impl<T: ComponentHandle> Screen<T> {
    fn new(create: fn() -> Result<T, PlatformError>, read: bool) -> Self {
        let noting = Rc::new_cyclic(|me: &Weak<Noting>| Noting {
            window: Window::new(me.clone() as Weak<dyn WindowAdapter>),
            renderer: SoftwareRenderer::new(),
            read: Cell::new(read),
            field: RefCell::default(),
        });
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: noting.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = create().unwrap();
        ui.show().unwrap();
        ui.window().dispatch_event(WindowEvent::Resized {
            size: slint::LogicalSize::new(900., 640.),
        });
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        Self { noting, clock, ui }
    }

    fn settle(&self) {
        for _ in 0..5 {
            self.clock
                .set(self.clock.get() + Duration::from_millis(200));
            slint::platform::update_timers_and_animations();
            self.ui.window().take_snapshot().unwrap();
        }
    }

    /// A screen reader starts or stops.
    fn read(&self, read: bool) {
        self.noting.read.set(read);
        WindowInner::from_pub(self.ui.window()).text_reader_changed();
        self.settle();
    }

    fn key(&self, text: impl Into<SharedString>) {
        let text = text.into();
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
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

    /// Where the input method's window goes.
    fn told(&self) -> (f32, f32) {
        let field = self.noting.field.borrow();
        let field = field.as_ref().expect("the text has the cursor");
        assert!(
            (10. ..30.).contains(&field.cursor_rect_size.height),
            "the cursor is as high as a line, not {:?}",
            field.cursor_rect_size
        );
        (field.cursor_rect_origin.x, field.cursor_rect_origin.y)
    }

    fn with_field<R>(&self, f: impl FnOnce(&ItemRc, std::pin::Pin<&TextInput>) -> R) -> R {
        let item = WindowInner::from_pub(self.ui.window())
            .focus_item
            .borrow()
            .upgrade()
            .expect("the text has the cursor");
        let input = item.downcast::<TextInput>().unwrap();
        f(&item, input.as_pin_ref())
    }
}

fn long_text() -> String {
    (0..1000)
        .map(|line| format!("Line {line} of a long text\n"))
        .collect()
}

#[test]
fn the_input_method_hears_of_the_cursor_that_shows() {
    let screen = Screen::new(Composer::new, false);
    let ui = &screen.ui;
    ui.invoke_write();
    screen.settle();
    let start = screen.told();
    let shows = |x: f32, y: f32| {
        ui.set_caret_x(x);
        ui.set_caret_y(y);
        screen.settle();
        for read in [false, true, false] {
            let moves = ui.get_moves();
            let known = screen.noting.read.get();
            screen.read(read);
            let told = screen.told();
            assert!(
                (told.0 - start.0 - x).abs() < 0.1 && (told.1 - start.1 - y).abs() < 0.1,
                "at {told:?} with the start at {start:?} and the cursor {x}, {y} from it"
            );
            assert_eq!(
                ui.get_moves() - moves,
                (read != known) as i32,
                "the place is told once if it changed"
            );
        }
    };
    shows(0., 0.);

    for letter in ["w", "o", "r", "d"] {
        screen.key(letter);
    }
    assert_eq!(ui.get_text(), "word");
    shows(35., 0.);
    screen.key("\n");
    screen.key("a");
    shows(9., 24.);
    for _ in 0..3 {
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        });
        screen.key(Key::LeftArrow);
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Shift.into(),
        });
    }
    assert_eq!((ui.get_anchor(), ui.get_cursor()), (6, 3));
    shows(27., 0.);
    screen.key(Key::RightArrow);
    screen.compose("한");
    shows(20., 24.);
    screen.compose("");
    shows(9., 24.);

    let text = long_text();
    ui.set_text(text.as_str().into());
    screen.settle();
    shows(60., 48.);
}

/// A screen reader hears of the lines of the input's own text, which stands so that its cursor
/// is at the one that shows.
#[test]
fn a_text_that_is_read_stands_where_it_shows() {
    let screen = Screen::new(Composer::new, false);
    let ui = &screen.ui;
    ui.invoke_write();
    for letter in ["w", "o", "r", "d", "\n", "a", "b"] {
        screen.key(letter);
    }
    ui.set_caret_x(17.);
    ui.set_caret_y(24.);
    screen.read(true);
    let shows = screen.told();
    screen.with_field(|item, input| {
        let own = screen
            .noting
            .renderer
            .text_input_cursor_rect_for_byte_offset(
                input,
                item,
                7,
                TextCursorAffinity::NextCharacter,
            );
        assert!(
            own.origin.x > 5. && own.origin.y > 10.,
            "in the second line"
        );
        let text = item.map_to_window(item.geometry().origin);
        let cursor = text + own.origin.to_vector();
        assert!(
            (cursor - LogicalPoint::new(shows.0, shows.1)).length() < 0.1,
            "{cursor:?} instead of {shows:?}"
        );
    });
}

#[test]
fn a_letter_in_a_long_text_lays_nothing_out() {
    let screen = Screen::new(Composer::new, false);
    let ui = &screen.ui;
    let text = long_text();
    ui.set_text(text.as_str().into());
    ui.invoke_write();
    screen.settle();
    let letter = || {
        let before = ASKED.get();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "a".into() });
        ASKED.get() - before
    };
    letter();
    screen.settle();
    let unread = letter();
    screen.read(true);
    let read = letter();
    screen.read(false);
    let again = letter();
    println!(
        "{unread} bytes for a letter in {} bytes, {read} while a screen reader runs, {again} after it",
        text.len()
    );
    // The text itself is copied a few times.
    assert!(unread < 12 * text.len(), "{unread} bytes");
    assert!(again < 12 * text.len(), "{again} bytes");
    assert!(
        read > 5 * unread,
        "{read} bytes, so a layout would be noticed"
    );
}

/// Reveals the text as before: all of it where it fits, and else the line with the cursor.
#[test]
fn a_focus_by_key_shows_the_text_or_the_cursor() {
    for (what, lines, at, scrolled) in [
        ("a short text with the cursor at its end", 5, usize::MAX, 0.),
        ("one above the view", 5, usize::MAX, 400.),
        ("one of which the top is out of view", 5, usize::MAX, 140.),
        ("one below the view", 5, 0, 0.),
        (
            "a text higher than the page, at its end",
            100,
            usize::MAX,
            0.,
        ),
        ("the same at its start", 100, 0, 900.),
        ("one between the page and the window", 20, 60, 0.),
    ] {
        let top = |read: bool| {
            std::thread::spawn(move || {
                let screen = Screen::new(Page::new, read);
                let ui = &screen.ui;
                let text = vec!["some text"; lines].join("\n");
                let at = at.min(text.len());
                ui.set_text(text.as_str().into());
                ui.set_text_height(lines as f32 * 17.);
                screen.settle();
                // The cursor has no place in an input without a height.
                ui.invoke_put_cursor(at as i32);
                let line = text[..at].matches('\n').count() as f32;
                ui.set_caret_y(line * 17.);
                ui.set_scrolled(scrolled);
                screen.settle();
                ui.invoke_write();
                screen.settle();
                ui.get_top()
            })
            .join()
            .unwrap()
        };
        let (unread, read) = (top(false), top(true));
        assert!((unread - read).abs() < 1.5, "{what}: {unread} and {read}");
    }
}

/// While an input method is at a word, the keys go to the input itself. That lays its text out
/// for as long as the key takes.
#[test]
fn keys_find_their_line_without_a_layout() {
    let keys = [
        (3, Key::DownArrow),
        (8, Key::UpArrow),
        (8, Key::Home),
        (6, Key::End),
    ];
    let screen = Screen::new(Page::new, false);
    let ui = &screen.ui;
    ui.set_text_height(100.);
    ui.set_text("mmmm\nmmmm\nmmmm".into());
    ui.invoke_write();
    screen.settle();
    let moved = |at: i32, key: Key| {
        ui.invoke_put_cursor(at);
        screen.key(key);
        screen.with_field(|_, input| input.cursor_position_byte_offset())
    };
    for read in [true, false] {
        screen.read(read);
        let found = keys.map(|(at, key)| moved(at, key));
        assert_eq!(found, [8, 3, 5, 9], "with a reader: {read}");
    }
}

/// The input stands at its cursor, so it can reach over what is below the text.
#[test]
fn the_input_takes_no_press_beside_the_text() {
    let screen = Screen::new(Page::new, false);
    let ui = &screen.ui;
    ui.set_text_height(40.);
    ui.set_text("one\ntwo".into());
    ui.invoke_put_cursor(7);
    ui.set_caret_y(20.);
    screen.settle();
    let position = LogicalPosition::new(100., 20. + 100. + 50.);
    let button = PointerEventButton::Left;
    for event in [
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        ui.window().dispatch_event(event);
    }
    screen.settle();
    let focused = WindowInner::from_pub(ui.window())
        .focus_item
        .borrow()
        .upgrade();
    assert!(focused.is_none(), "the press went to the input");
}
