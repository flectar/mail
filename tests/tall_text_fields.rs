//! A text field of several lines can be taller than the room a phone's keyboard leaves.
//! Then the line with the cursor shows, as in Android's and the iPhone's own fields. The
//! page scrolls to it as the keyboard comes, and as the field gets the cursor by a key or
//! from the app, and it stays where a finger has moved it.
use i_slint_core::InternalToken;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, PhysicalSize, Rgb8Pixel};
use std::{cell::Cell, ops::Range, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    export component Form inherits Window {
        width: 300px;
        height: 400px;
        in-out property <length> page <=> flick.content-y;
        in-out property <length> long-page <=> long.content-y;
        // Where the line with the cursor is on the screen, and the fields.
        out property <length> line: tall.absolute-position.y + tall.cursor-y;
        out property <length> long-line: longer.absolute-position.y + longer.cursor-y;
        out property <length> short-place: short.absolute-position.y;
        out property <length> long-place: long.absolute-position.y;
        out property <length> box-place: box.absolute-position.y;
        out property <length> box-page: box.content-y;
        public function to-tall() { tall.focus(); }
        public function to-longer() { longer.focus(); }
        public function to-nothing() { tall.clear-focus(); longer.clear-focus(); short.clear-focus(); fitting.clear-focus(); }
        public function put-cursor(at: int) { tall.set-selection-offsets(at, at); }
        // As a field that the app draws itself, which takes the press and then
        // places the cursor.
        public function to-tall-at(at: int) { tall.focus(); tall.set-selection-offsets(at, at); }

        flick := Flickable {
            content-height: 1000px;
            tall := TextInput {
                property <length> cursor-y;
                y: 100px;
                height: 300px;
                font-size: 10px;
                single-line: false;
                text: "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\n19\n20";
                cursor-position-changed(at) => { self.cursor-y = at.y; }
            }
            short := TextInput {
                y: 440px;
                height: 40px;
                single-line: false;
                text: "1\n2";
            }
            // A field with a scroll of its own.
            long := Flickable {
                y: 500px;
                height: 60px;
                content-height: longer.height;
                longer := TextInput {
                    property <length> cursor-y;
                    height: 300px;
                    font-size: 10px;
                    single-line: false;
                    text <=> tall.text;
                    cursor-position-changed(at) => { self.cursor-y = at.y; }
                }
            }
            // Another one, whose text fits in it.
            box := Flickable {
                y: 600px;
                height: 60px;
                content-height: fitting.height;
                fitting := TextInput {
                    height: 60px;
                    font-size: 10px;
                    single-line: false;
                    text: "1\n2\n3\n4\n5";
                }
            }
        }
    }

    // A page whose field is elsewhere on a turned phone, and beside the keyboard,
    // for which the app lays it out in a callback.
    export component Page inherits Window {
        preferred-width: 300px;
        preferred-height: 400px;
        private property <length> keyboard: self.virtual-keyboard-size.height;
        private property <bool> beside-keyboard;
        changed keyboard => { self.beside-keyboard = self.keyboard > 0px; }
        out property <length> line: tall.absolute-position.y + tall.cursor-y;

        Flickable {
            content-height: 1000px;
            tall := TextInput {
                property <length> cursor-y;
                y: root.width > root.height ? 500px : root.beside-keyboard ? 300px : 100px;
                height: 300px;
                font-size: 10px;
                single-line: false;
                text: "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\n19\n20";
                cursor-position-changed(at) => { self.cursor-y = at.y; }
            }
        }
    }
}

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

struct Phone<Ui> {
    ui: Ui,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

const UPRIGHT: PhysicalSize = PhysicalSize::new(300, 400);
const TURNED: PhysicalSize = PhysicalSize::new(400, 300);
/// A line of the fields is at least this high.
const LINE: f32 = 8.0;

impl<Ui: ComponentHandle> Phone<Ui> {
    fn new(ui: fn() -> Result<Ui, slint::PlatformError>) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        window.set_size(UPRIGHT);
        let ui = ui().unwrap();
        ui.show().unwrap();
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        let phone = Self { ui, window, clock };
        phone.settle();
        phone
    }

    fn frame(&self) {
        self.clock.set(self.clock.get() + Duration::from_millis(16));
        slint::platform::update_timers_and_animations();
        self.window.draw_if_needed(|renderer| {
            let size = self.window.size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
        });
    }

    /// A second, in which the page comes to rest.
    fn settle(&self) {
        for _ in 0..60 {
            self.frame();
        }
    }

    /// The system says that the keyboard leaves this much of the screen.
    fn report(&self, room: f32, screen: PhysicalSize) {
        self.ui.window().set_virtual_keyboard(
            LogicalPosition::new(0.0, room),
            LogicalSize::new(screen.width as f32, screen.height as f32 - room),
            InternalToken,
        );
    }

    /// Opens a keyboard that leaves this much of the screen, or closes it with 400.
    /// Android up to 14 reports it once.
    fn room(&self, height: f32) {
        self.report(height, UPRIGHT);
        self.settle();
    }

    /// The same on an iPhone and from Android 15 on, which report it in every frame.
    fn room_in_frames(&self, height: f32) {
        for frame in 1..=16 {
            self.report(400.0 - (400.0 - height) * frame as f32 / 16.0, UPRIGHT);
            self.frame();
        }
        self.settle();
    }

    fn tap(&self, y: f32) {
        let position = LogicalPosition::new(20.0, y);
        let button = PointerEventButton::Left;
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        self.settle();
    }

    fn key(&self, key: Key) {
        let text = slint::SharedString::from(key);
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }
}

#[track_caller]
fn assert_line_in(line: f32, room: Range<f32>) {
    assert!(
        line >= room.start - 0.5 && line + LINE <= room.end + 0.5,
        "the line at {line} is not in {room:?}"
    );
}

/// A smooth scroll ends a hair from where it goes.
#[track_caller]
fn assert_near(is: f32, wanted: f32) {
    assert!((is - wanted).abs() < 0.05, "{is} instead of {wanted}");
}

#[test]
fn the_line_with_the_cursor_shows_above_the_keyboard() {
    let phone = Phone::new(Form::new);
    let ui = &phone.ui;

    // A tap into the lower half of the field, which the keyboard then covers.
    phone.tap(300.0);
    assert_eq!(ui.get_page(), 0.0, "a tap leaves the page where it is");
    assert_line_in(ui.get_line(), 280.0..310.0);
    phone.room(120.0);
    assert_line_in(ui.get_line(), 0.0..120.0);
    let page = ui.get_page();
    assert!(page < 0.0);

    // Another keyboard, which leaves less.
    phone.room(80.0);
    assert_line_in(ui.get_line(), 0.0..80.0);
    assert!(ui.get_page() < page);

    // Someone looks further down and puts the keyboard away. The page stays there.
    ui.set_page(-500.0);
    phone.settle();
    phone.room(400.0);
    assert_eq!(ui.get_page(), -500.0);
}

#[test]
fn a_field_that_fits_shows_whole() {
    let phone = Phone::new(Form::new);
    let ui = &phone.ui;
    ui.set_page(-200.0);
    phone.settle();
    // The first line of two, at 240 to 280.
    phone.tap(245.0);
    phone.room(100.0);
    assert_near(ui.get_short_place(), 60.0);
}

#[test]
fn a_field_that_gets_the_cursor_shows_the_line_with_it() {
    let phone = Phone::new(Form::new);
    let ui = &phone.ui;
    phone.room(100.0);

    ui.invoke_put_cursor(40);
    ui.invoke_to_tall();
    phone.settle();
    assert_line_in(ui.get_line(), 0.0..100.0);
    let page = ui.get_page();
    assert!(page < 0.0, "the line is not at the field's start");

    // The app places the cursor once the field has it, on a line that shows already.
    ui.invoke_to_nothing();
    ui.invoke_put_cursor(0);
    ui.set_page(page);
    phone.settle();
    ui.invoke_to_tall_at(40);
    phone.settle();
    assert_eq!(ui.get_page(), page);

    // By key from the field before it.
    ui.invoke_put_cursor(0);
    phone.settle();
    let first = ui.get_page();
    phone.key(Key::Tab);
    assert_ne!(ui.get_page(), first, "the next field shows");
    phone.key(Key::Backtab);
    assert_line_in(ui.get_line(), 0.0..100.0);

    // Back from another window, the page is as it was left.
    ui.set_page(-600.0);
    phone.settle();
    for active in [false, true] {
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(active));
        phone.settle();
    }
    assert_eq!(ui.get_page(), -600.0);
}

#[test]
fn a_field_with_a_scroll_of_its_own_shows_as_far_as_it_fits() {
    let phone = Phone::new(Form::new);
    let ui = &phone.ui;
    phone.room(100.0);
    ui.invoke_to_longer();
    phone.key(Key::PageDown);
    ui.invoke_to_nothing();
    ui.set_page(0.0);
    ui.set_long_page(0.0);
    phone.settle();
    ui.invoke_to_longer();
    phone.settle();
    // The field takes 60 px of the screen, and the line is in there.
    let place = ui.get_long_place();
    assert_near(place, 40.0);
    assert_line_in(ui.get_long_line(), place..place + 60.0);
}

#[test]
fn a_field_with_a_scroll_of_its_own_shows_whole_where_it_fits() {
    let phone = Phone::new(Form::new);
    let ui = &phone.ui;
    for open in [Phone::room, Phone::room_in_frames] {
        // The keyboard's top comes to lie across the field, which is at 60 to 120.
        ui.set_page(-540.0);
        phone.settle();
        phone.tap(114.0);
        open(&phone, 100.0);
        assert_near(ui.get_box_place(), 40.0);
        assert_eq!(ui.get_box_page(), 0.0, "its text stays where it was");
        ui.invoke_to_nothing();
        phone.room(400.0);
    }
}

/// An iPhone tells a window its size again as a menu of the system's opens over it.
#[test]
fn a_window_that_keeps_its_size_leaves_the_page_where_it_is() {
    let phone = Phone::new(Form::new);
    let ui = &phone.ui;
    phone.tap(110.0);
    phone.room(100.0);
    ui.set_page(-600.0);
    phone.settle();
    let size = LogicalSize::new(UPRIGHT.width as f32, UPRIGHT.height as f32);
    ui.window().dispatch_event(WindowEvent::Resized { size });
    phone.settle();
    assert_eq!(ui.get_page(), -600.0);
}

#[test]
fn a_page_laid_out_for_the_keyboard_shows_the_line_with_the_cursor() {
    let phone = Phone::new(Page::new);
    phone.tap(300.0);
    assert_line_in(phone.ui.get_line(), 280.0..310.0);
    phone.room(120.0);
    assert_line_in(phone.ui.get_line(), 0.0..120.0);

    // Turned with the keyboard open, whose report can come before the window's.
    phone.report(100.0, TURNED);
    phone.window.set_size(TURNED);
    phone.settle();
    assert_line_in(phone.ui.get_line(), 0.0..100.0);
}
