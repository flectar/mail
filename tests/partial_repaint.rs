//! Repainting a part of the window leaves the same picture as repainting all
//! of it, also where the part ends within a pixel that a line beside it is in as
//! well, and where two parts overlap.
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{Color, ComponentHandle, Rgb8Pixel};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    export component Framed inherits Window {
        in property <color> fill: white;
        in property <color> shade: white;
        background: white;

        // Lines right beside what changes, on each side of it. At any scale it
        // has a pixel in common with one of them.
        // Two are components of their own, which are left out as a whole.
        for line in [9.75px, 31.25px] : Rectangle { x: 0px; y: line; width: 100px; height: 1px; background: black; }
        Rectangle { x: 20px; y: 0px; width: 1px; height: 50px; background: black; }
        Rectangle { x: 62px; y: 0px; width: 1px; height: 50px; background: black; }

        Rectangle { x: 21px; y: 10.75px; width: 41px; height: 20.5px; background: root.fill; }

        // Two parts that overlap, and a shape with its smooth edge through both.
        Rectangle { x: 10px; y: 60px; width: 40px; height: 20px; background: root.shade; }
        Rectangle { x: 40px; y: 70px; width: 40px; height: 20px; background: root.shade; }
        Path {
            x: 10px;
            y: 58px;
            width: 70px;
            height: 34px;
            viewbox-width: 70;
            viewbox-height: 34;
            commands: "M 0 0 L 70 34 L 0 34 Z";
            fill: black;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

#[test]
fn a_part_repainted_matches_the_whole_at_any_scale() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = Framed::new().unwrap();
    ui.show().unwrap();

    for scale_factor in [1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.25] {
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        let (width, height) = ((100.0 * scale_factor) as u32, (100.0 * scale_factor) as u32);
        window.set_size(slint::PhysicalSize::new(width, height));
        let stride = width as usize;
        // Gives what was painted, in pixels.
        let render = |kind: RepaintBufferType, picture: &mut [Rgb8Pixel]| {
            let mut painted = 0;
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.set_repaint_buffer_type(kind);
                let size = renderer.render(picture, stride).bounding_box_size();
                painted = size.width * size.height;
            });
            painted
        };
        let blank = vec![Rgb8Pixel::new(255, 0, 0); stride * height as usize];
        let (mut part, mut whole) = (blank.clone(), blank);

        let (white, blue) = (
            Color::from_rgb_u8(255, 255, 255),
            Color::from_rgb_u8(0, 120, 215),
        );
        for change in [Framed::set_fill, Framed::set_shade] {
            // The change of buffer paints all of it, for the next frame to add to.
            ui.set_fill(white);
            ui.set_shade(white);
            assert!(render(RepaintBufferType::ReusedBuffer, &mut part) > width * height / 2);

            change(&ui, blue);
            let painted = render(RepaintBufferType::ReusedBuffer, &mut part);
            assert!(
                painted > 0 && painted < width * height / 2,
                "{painted} pixels at {scale_factor}"
            );
            render(RepaintBufferType::NewBuffer, &mut whole);
            let wrong = part.iter().zip(&whole).filter(|(a, b)| a != b).count();
            assert_eq!(wrong, 0, "pixels at {scale_factor}");
        }
    }
}
