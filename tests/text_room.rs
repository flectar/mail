//! A text on the screen keeps no room that its layout doesn't use
//! (patches/slint-core, 0040).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, PlatformError};

struct Counting;

thread_local! {
    /// The bytes in use, as far as this thread took and gave them back.
    static LIVE: Cell<usize> = const { Cell::new(0) };
}

fn live() -> usize {
    LIVE.get()
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.set(LIVE.get().wrapping_add(layout.size()));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get().wrapping_sub(layout.size()));
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        LIVE.set(LIVE.get().wrapping_sub(layout.size()).wrapping_add(size));
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const TEXTS: usize = 200;
const WIDTH: u32 = 300;
const HEIGHT: u32 = 2000;

slint::slint! {
    #[edition = "1.19"]
    export component Texts inherits Window {
        in property <int> count;
        in property <bool> shown;
        in property <length> text-width: 140px;
        for index in root.count : Text {
            x: mod(index, 2) * 150px;
            y: floor(index / 2) * 20px;
            width: root.text-width;
            height: 20px;
            visible: root.shown;
            text: "A short text " + index;
            wrap: word-wrap;
        }
    }
}

struct Test(Rc<MinimalSoftwareWindow>);

impl Platform for Test {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

#[test]
fn short_texts_keep_no_spare_room() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Test(window.clone()))).unwrap();
    let ui = Texts::new().unwrap();
    ui.set_count(TEXTS as i32);
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
    let mut pixels = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
    let mut draw = || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, WIDTH as usize);
        });
        live()
    };

    let hidden = draw();
    ui.set_shown(true);
    let each = (draw() - hidden) / TEXTS;
    println!("{each} bytes for each text");
    assert!(each < LIMIT, "{each} bytes for each text");

    // Also when their lines are broken again at another width, and back.
    ui.set_text_width(60.0);
    draw();
    ui.set_text_width(140.0);
    let again = (draw() - hidden) / TEXTS;
    println!("{again} bytes after breaking the lines again");
    assert!(
        again < LIMIT,
        "{again} bytes after breaking the lines again"
    );
}

/// Bytes for each text, with its entry in the cache and its dependencies on
/// the text's properties: 2923 when this was written, and 5018 before.
const LIMIT: usize = 3500;
