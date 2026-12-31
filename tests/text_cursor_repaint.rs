//! Writing repaints what changed. The composer keeps an input that shows
//! nothing over the text it draws itself, and each letter and each blink of
//! the cursor used to repaint the window under all of it.
use i_slint_core::{
    accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
};
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel, SharedString};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailComposer } from "../ui/components/email-composer.slint";
    export { MotionSettings, UiDirection } from "../ui/design-system.slint";

    export component Composer inherits Window {
        in-out property <int> letters;
        // As the app lays out one line of text.
        in property <float> caret: root.letters * 8;
        out property <float> text-width: composer.editor-width / 1px;
        in property <string> align: "auto";
        in property <string> direction: "auto";
        public function write() { composer.focus-body(); }

        composer := EmailComposer {
            width: parent.width;
            height: parent.height;
            open: true;
            selection-start: root.letters;
            selection-end: root.letters;
            editor-content-height: 20;
            editor-caret-x: root.caret;
            active-align: root.align;
            active-direction: root.direction;
            auto-align-right: root.align == "auto" && root.direction == "rtl";
            editor-caret-height: 20;
            body-edited(text, anchor, cursor, key) => { root.letters = cursor; }
        }
    }

    export component Inputs inherits Window {
        in property <color> second-color: black;
        public function move-second-cursor() { second.set-selection-offsets(1, 1); }
        public function write-second(text: string) { second.text = text; }

        first := TextInput {
            y: 0px;
            height: 40px;
            text: "First";
        }
        second := TextInput {
            y: 100px;
            height: 40px;
            text: "Second";
            color: root.second-color;
            selection-background-color: root.second-color;
            selection-foreground-color: root.second-color;
            text-cursor-width: root.second-color == transparent ? 0px : 1px;
        }
    }
}

const WIDTH: u32 = 900;
const HEIGHT: u32 = 640;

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

struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    pixels: RefCell<Vec<Rgb8Pixel>>,
}

/// The part of the window a frame painted, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Painted {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
}

impl Screen {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        Self {
            window,
            clock,
            pixels: RefCell::new(vec![Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize]),
        }
    }

    /// Lets time pass and says what was painted then, if anything.
    fn wait(&self, milliseconds: u64) -> Option<Painted> {
        self.clock
            .set(self.clock.get() + Duration::from_millis(milliseconds));
        slint::platform::update_timers_and_animations();
        let mut painted = None;
        self.window.draw_if_needed(|renderer| {
            let region = renderer.render(&mut self.pixels.borrow_mut(), WIDTH as usize);
            let origin = region.bounding_box_origin();
            let size = region.bounding_box_size();
            painted = Some(Painted {
                left: origin.x,
                top: origin.y,
                width: size.width,
                height: size.height,
            });
        });
        painted
    }

    /// Draws until nothing changes any more, apart from the cursor.
    fn settle(&self) {
        for _ in 0..5 {
            self.wait(100);
        }
    }

    fn key(&self, text: impl Into<SharedString>) {
        let text = text.into();
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text });
    }
}

#[test]
fn a_letter_in_the_composer_repaints_its_line_and_a_blink_the_caret() {
    // Half of the time between two blinks of the caret.
    const STEP: u64 = 250;
    let screen = Screen::new();
    let ui = Composer::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    ui.invoke_write();
    screen.settle();
    // The first letter takes the hint away and lets the message be sent.
    screen.key("a");
    screen.settle();

    screen.wait(STEP);
    screen.key("b");
    assert_eq!(ui.get_letters(), 2);
    // The letters are drawn by the application, so only the caret moves here,
    // by 8 px.
    let letter = screen.wait(1).expect("the caret moved");
    assert!(
        (1..=10).contains(&letter.width) && (20..=24).contains(&letter.height),
        "a letter repainted {letter:?}"
    );

    assert_eq!(screen.wait(STEP), None, "the caret left while typing");
    let mut blinks = 0;
    for _ in 0..8 {
        if let Some(blink) = screen.wait(STEP) {
            assert!(
                (1..=2).contains(&blink.width) && (20..=24).contains(&blink.height),
                "a blink repainted {blink:?}"
            );
            blinks += 1;
        }
    }
    assert_eq!(blinks, 4);

    // A draft left open comes to rest.
    for _ in 0..40 {
        screen.wait(STEP);
    }
    for _ in 0..20 {
        assert_eq!(screen.wait(STEP), None, "the window still repaints");
    }

    // The next letter starts the caret over.
    screen.key("c");
    screen.wait(1);
    assert_eq!(screen.wait(STEP), None);
    assert!(screen.wait(STEP).is_some(), "the caret didn't blink again");
}

/// The application lays the text out from the left in every language, so the
/// caret goes to the right with each letter from right to left too.
#[test]
fn the_caret_keeps_its_place_on_the_text_from_right_to_left() {
    let screen = Screen::new();
    let ui = Composer::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    ui.invoke_write();
    screen.key("a");
    let places = [false, true].map(|right_to_left| {
        i_slint_core::mirroring::set_right_to_left(right_to_left);
        ui.global::<UiDirection>().set_right_to_left(right_to_left);
        screen.settle();
        screen.key("b");
        screen.settle();
        let blink = (0..4).find_map(|_| screen.wait(250));
        blink.expect("the caret blinks").left - ui.get_letters() * 8
    });
    assert_eq!(places[0], places[1]);
}

/// A screen reader finds the text by the unseen field over it, so that has to
/// be there from the start, whichever side the text starts from.
#[test]
fn the_unseen_field_stays_over_the_text() {
    let screen = Screen::new();
    for (right_to_left, letter) in [(false, "a"), (false, "ا"), (true, "a"), (true, "ا")] {
        i_slint_core::mirroring::set_right_to_left(right_to_left);
        let ui = Composer::new().unwrap();
        ui.global::<UiDirection>().set_right_to_left(right_to_left);
        ui.global::<MotionSettings>().set_enabled(false);
        ui.show().unwrap();
        screen.settle();
        let right = ui.get_text_width();
        // The text has as much room beside it on either side.
        let left_edge = (WIDTH as f32 - right) / 2.0;
        ui.set_caret(if right_to_left { right } else { 0.0 });
        screen.settle();
        let field_is_off_by = || {
            let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
            let field = root.visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                match name.as_deref() == Some("Write your message…") {
                    true => ControlFlow::Break(item.clone()),
                    false => ControlFlow::Continue(()),
                }
            });
            let field = field.expect("the composer has a field for its text");
            field.map_to_window(field.geometry().origin).x - left_edge
        };
        assert_eq!(field_is_off_by(), 0.0, "{right_to_left}, before {letter}");

        ui.invoke_write();
        let (side, after_letter) = if letter == "a" {
            (0.0, 8.0)
        } else {
            (right, right - 8.0)
        };
        // The app draws an empty line's caret at the side of the line above, and digits from
        // the left.
        for (key, caret) in [(letter, after_letter), ("\n", side), ("1", 8.0)] {
            ui.set_caret(caret);
            screen.key(key);
            screen.settle();
            // The field's own letters are as wide as they are, and not 8 px.
            let off = field_is_off_by();
            assert!(
                off.abs() <= 16.0,
                "{right_to_left}, {letter}, {key:?} by {off}"
            );
        }
        assert_eq!(ui.get_letters() as usize, letter.len() + 2);
        for (align, direction, caret) in [
            ("center", "auto", right / 2.0),
            ("right", "auto", right),
            ("left", "rtl", 8.0),
            ("auto", "rtl", right),
            ("auto", "ltr", 8.0),
        ] {
            ui.set_align(align.into());
            ui.set_direction(direction.into());
            ui.set_caret(caret);
            screen.settle();
            let off = field_is_off_by();
            assert!(
                off.abs() <= 16.0,
                "{right_to_left}, {align}, {direction} by {off}"
            );
        }
        ui.hide().unwrap();
    }
}

/// People can turn the blinking off in their system, also while they write.
#[test]
fn a_caret_that_is_not_to_blink_stays() {
    let screen = Screen::new();
    let ui = Composer::new().unwrap();
    let motion = ui.global::<MotionSettings>();
    motion.set_enabled(false);
    let blink_time = Rc::new(Cell::new(500));
    motion.on_cursor_blink_time({
        let blink_time = blink_time.clone();
        move || blink_time.get()
    });
    ui.show().unwrap();
    ui.invoke_write();
    screen.settle();
    screen.key("a");
    screen.settle();

    blink_time.set(0);
    screen.key("b");
    screen.settle();
    screen.key("c");
    assert!(screen.wait(1).is_some(), "the caret shows");
    for _ in 0..60 {
        assert_eq!(screen.wait(250), None, "the caret blinks");
    }
}

#[test]
fn only_the_input_with_the_focus_blinks_and_not_for_ever() {
    let screen = Screen::new();
    let ui = Inputs::new().unwrap();
    ui.show().unwrap();
    screen.key(Key::Tab);
    screen.settle();

    // The application moves the cursor of the other input.
    ui.invoke_move_second_cursor();
    screen.settle();
    let mut blinks = 0;
    for _ in 0..8 {
        if let Some(blink) = screen.wait(250) {
            assert!(
                blink.top == 0 && (1..=40).contains(&blink.height),
                "a blink repainted {blink:?}"
            );
            blinks += 1;
        }
    }
    assert_eq!(blinks, 4);

    for _ in 0..40 {
        screen.wait(250);
    }
    for _ in 0..20 {
        assert_eq!(screen.wait(250), None, "the window still repaints");
    }
}

#[test]
fn an_input_that_shows_nothing_paints_nothing_until_it_shows() {
    let screen = Screen::new();
    let ui = Inputs::new().unwrap();
    ui.set_second_color(slint::Color::from_argb_u8(0, 0, 0, 0));
    ui.show().unwrap();
    screen.settle();
    let before = screen.pixels.borrow().clone();

    ui.invoke_write_second("Changed".into());
    let painted = screen.wait(1);
    assert!(
        painted.is_none_or(|painted| painted.width == 0 || painted.height == 0),
        "hidden text repainted {painted:?}"
    );

    ui.set_second_color(slint::Color::from_rgb_u8(0, 0, 0));
    let painted = screen.wait(1).expect("the text shows now");
    assert!(painted.top <= 100 && painted.height >= 10, "{painted:?}");
    assert!(*screen.pixels.borrow() != before);
}
