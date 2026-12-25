//! A window whose background turns clear lets everything behind it through, also
//! where the part that turns it so only comes to be while the frame is drawn.
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{
        LineBufferProvider, MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
        SoftwareRenderer,
    },
};
use std::ops::Range;
use std::rc::Rc;

/// The window's width and height.
const SIDE: usize = 40;

slint::slint! {
    #[edition = "1.19"]
    export component Ground inherits Window {
        in property <bool> live;
        in property <bool> content;
        in property <color> mark: red;
        private property <length> pane;
        width: 40px;
        height: 40px;
        background: root.live && root.pane > 0px ? transparent : white;

        if root.content : Rectangle {
            init => { root.pane = 20px; }
        }
        Rectangle { x: 30px; width: 10px; background: root.mark; }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The pixels that are still painted after each of four frames, beside the mark:
/// an opaque window, one that may turn clear, the frame that creates the part
/// which turns it clear, and one that paints something else.
fn painted(render: fn(&SoftwareRenderer, &mut [PremultipliedRgbaColor])) -> [usize; 4] {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = Ground::new().unwrap();
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(SIDE as u32, SIDE as u32));

    let mut picture = vec![PremultipliedRgbaColor::default(); SIDE * SIDE];
    let changes: [fn(&Ground); 4] = [
        |_| {},
        |ui| ui.set_live(true),
        |ui| ui.set_content(true),
        |ui| ui.set_mark(slint::Color::from_rgb_u8(0, 0, 255)),
    ];
    changes.map(|change| {
        change(&ui);
        window.draw_if_needed(|renderer| render(renderer, &mut picture));
        let beside = picture.iter().enumerate().filter(|(at, _)| at % SIDE < 30);
        beside.filter(|(_, pixel)| pixel.alpha != 0).count()
    })
}

const OPAQUE: usize = 30 * SIDE;

#[test]
fn a_background_that_turns_clear_within_a_frame_is_cleared() {
    let frames = painted(|renderer, picture| {
        renderer.render(picture, SIDE);
    });
    assert_eq!(frames, [OPAQUE, OPAQUE, 0, 0]);
}

#[test]
fn it_is_cleared_line_by_line_too() {
    struct Lines<'a>(&'a mut [PremultipliedRgbaColor]);
    impl LineBufferProvider for Lines<'_> {
        type TargetPixel = PremultipliedRgbaColor;
        fn process_line(
            &mut self,
            line: usize,
            range: Range<usize>,
            render: impl FnOnce(&mut [PremultipliedRgbaColor]),
        ) {
            render(&mut self.0[line * SIDE..][range]);
        }
    }
    let frames = painted(|renderer, picture| {
        renderer.render_by_line(Lines(picture));
    });
    assert_eq!(frames, [OPAQUE, OPAQUE, 0, 0]);
}
