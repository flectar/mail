//! The software renderer keeps SVG renderings between frames
//! (`patches/slint-renderer-software`). A frame drawn from kept renderings
//! matches one drawn from scratch, and a new size is rendered again.
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
};
use std::rc::Rc;

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

slint::slint! {
    #[edition = "1.19"]
    export component SvgIcons inherits Window {
        in property <length> size: 24px;
        background: #ffffff;
        HorizontalLayout {
            alignment: start;
            spacing: 4px;
            Image {
                width: root.size;
                height: root.size;
                source: @image-url("../ui/icons/lucide/outline/archive.svg");
            }
            Image {
                width: root.size;
                height: root.size;
                source: @image-url("../ui/icons/lucide/outline/bell.svg");
                colorize: #c00000;
            }
            Image {
                width: root.size;
                height: root.size;
                source: @image-url("../ui/icons/lucide/outline/book.svg");
            }
        }
    }
}

const WIDTH: u32 = 120;
const HEIGHT: u32 = 40;

/// Shows the icons at each of `sizes` in turn, in a thread of its own, whose
/// kept renderings start empty, and returns the last frame.
fn last_frame(sizes: &'static [f32]) -> Vec<[u8; 4]> {
    std::thread::spawn(move || {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let icons = SvgIcons::new().unwrap();
        window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        icons.show().unwrap();
        let mut frame = Vec::new();
        for size in sizes {
            icons.set_size(*size);
            let mut pixels = vec![PremultipliedRgbaColor::default(); (WIDTH * HEIGHT) as usize];
            window.request_redraw();
            assert!(window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, WIDTH as usize);
            }));
            frame = pixels
                .iter()
                .map(|pixel| [pixel.red, pixel.green, pixel.blue, pixel.alpha])
                .collect();
        }
        frame
    })
    .join()
    .unwrap()
}

#[test]
fn kept_svg_renderings_draw_as_fresh_ones() {
    let fresh = last_frame(&[24.0]);
    assert!(
        fresh.iter().any(|pixel| *pixel != [255, 255, 255, 255]),
        "the icons weren't drawn"
    );
    // Drawn again at a size kept from before.
    assert!(last_frame(&[24.0, 20.0, 24.0]) == fresh);
    // A new size is rendered again, not taken from another size.
    assert!(last_frame(&[24.0, 20.0]) == last_frame(&[20.0]));
}
