//! A row of a list that is replaced by one with the same text keeps the text's
//! letters, and a row with another text, weight or width gets new ones
//! (patches/slint-core, 0073).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, PlatformError, Rgb8Pixel, VecModel};

struct Counting;

thread_local! {
    /// All the bytes this thread asked for.
    static TAKEN: Cell<usize> = const { Cell::new(0) };
    static NEXT: Cell<Option<Rc<MinimalSoftwareWindow>>> = const { Cell::new(None) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TAKEN.set(TAKEN.get() + layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        TAKEN.set(TAKEN.get() + size);
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const WIDTH: u32 = 300;
const HEIGHT: u32 = 200;

slint::slint! {
    #[edition = "1.19"]
    import { ListView } from "std-widgets.slint";

    export struct Row { title: string, excerpt: string, weight: int, selected: bool, spacing: length }

    export component Rows inherits Window {
        in property <[Row]> rows;
        in property <length> text-width: 280px;
        in property <color> other: green;
        background: white;
        ListView {
            for row in root.rows: Rectangle {
                height: 80px;
                Text {
                    x: 0;
                    y: 0;
                    width: root.text-width;
                    text: row.title;
                    font-weight: row.weight;
                    letter-spacing: row.spacing;
                    color: row.selected ? blue : root.other;
                    overflow: elide;
                }
                Text {
                    x: 0;
                    y: 24px;
                    width: root.text-width;
                    height: 50px;
                    text: row.excerpt;
                    color: row.selected ? blue : root.other;
                    wrap: word-wrap;
                    overflow: elide;
                }
            }
        }
    }
}

struct Test;

impl Platform for Test {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        NEXT.set(Some(window.clone()));
        Ok(window)
    }
}

struct Shown {
    ui: Rows,
    window: Rc<MinimalSoftwareWindow>,
    model: Rc<VecModel<Row>>,
    pixels: Vec<Rgb8Pixel>,
}

impl Shown {
    fn new(row: Row, text_width: f32, other: slint::Color) -> Self {
        let ui = Rows::new().unwrap();
        let window = NEXT.take().unwrap();
        let model = Rc::new(VecModel::from(vec![row.clone(), row]));
        ui.set_rows(ModelRc::from(model.clone()));
        ui.set_text_width(text_width);
        ui.set_other(other);
        ui.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let pixels = vec![Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize];
        let mut shown = Self {
            ui,
            window,
            model,
            pixels,
        };
        shown.draw();
        shown
    }

    /// Draws what changed and returns how many bytes that asked for.
    fn draw(&mut self) -> usize {
        let before = TAKEN.get();
        slint::platform::update_timers_and_animations();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut self.pixels, WIDTH as usize);
        });
        TAKEN.get() - before
    }

    /// Replaces both rows, draws, and compares with a window that opens so.
    fn replace(&mut self, row: Row) -> usize {
        for index in 0..self.model.row_count() {
            self.model.set_row_data(index, row.clone());
        }
        self.drawn()
    }

    fn drawn(&mut self) -> usize {
        let before = self.pixels.clone();
        let bytes = self.draw();
        assert!(before != self.pixels, "nothing on the screen changed");
        let fresh = Self::new(
            self.model.row_data(0).unwrap(),
            self.ui.get_text_width(),
            self.ui.get_other(),
        );
        assert!(fresh.pixels == self.pixels, "a new window looks different");
        bytes
    }
}

fn row(title: &str) -> Row {
    Row {
        title: title.into(),
        excerpt: "Dear all, please find the plan for the next weeks below, and tell me \
                  by Friday whether something in it doesn't suit you, so that we can move it"
            .into(),
        weight: 400,
        selected: false,
        spacing: 0.0,
    }
}

#[test]
fn a_replaced_row_keeps_the_letters_that_stay_the_same() {
    slint::platform::set_platform(Box::new(Test)).unwrap();
    let green = slint::Color::from_rgb_u8(0, 128, 0);
    let mut shown = Shown::new(row("Plan for Monday and the days after"), 280.0, green);
    // The first few pictures still fill caches of their own.
    for blue in [40, 80, 120, 160] {
        shown.ui.set_other(slint::Color::from_rgb_u8(0, 128, blue));
        shown.draw();
    }

    // Another colour lays nothing out: that much every picture of the rows asks for.
    shown.ui.set_other(slint::Color::from_rgb_u8(200, 0, 0));
    let picture = shown.drawn();
    let selected = |title: &str| Row {
        selected: true,
        ..row(title)
    };
    // Strings of their own, as a row from the store has.
    let same = shown.replace(selected("Plan for Monday and the days after"));
    let text = shown.replace(selected("Note for Sunday and the days after"));
    let weight = shown.replace(Row {
        weight: 700,
        ..selected("Note for Sunday and the days after")
    });
    let spacing = shown.replace(Row {
        weight: 700,
        spacing: 1.0,
        ..selected("Note for Sunday and the days after")
    });
    println!(
        "bytes: a picture {picture}, the same text {same}, another {text}, weight {weight}, \
         spacing {spacing}"
    );
    for (what, bytes) in [("text", text), ("weight", weight), ("spacing", spacing)] {
        assert!(
            same < picture + bytes.saturating_sub(picture) / 4,
            "the same text asks for {same} bytes, another {what} for {bytes}, a picture {picture}"
        );
    }

    // A narrower text ends earlier and breaks its lines elsewhere, then a wider one again.
    shown.ui.set_text_width(120.0);
    shown.drawn();
    shown.ui.set_text_width(250.0);
    shown.drawn();
    // The same with rows that are replaced in the same picture.
    shown.ui.set_text_width(140.0);
    shown.replace(row("Note for Sunday and the days after"));
}
