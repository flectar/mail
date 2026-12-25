//! What fades in or out is blended a row at a time, and comes out as if each pixel were blended
//! by itself. What is opaque is copied several pixels at a time, and keeps its colors too.
#[path = "../crates/i-slint-backend-winit/renderer/sw/opaque_blend.rs"]
mod opaque_blend;
#[path = "../crates/i-slint-backend-winit/renderer/sw/opaque_copy.rs"]
mod opaque_copy;

use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    export component FadedPicture inherits Window {
        in property <image> picture;
        in property <float> shown;
        in property <brush> behind;
        width: 256px;
        height: 4px;
        background: root.behind;

        Image {
            width: 256px;
            height: 4px;
            source: root.picture;
            opacity: root.shown;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// `over`, `alpha` of 255 opaque, on top of the opaque `under`.
fn blended(under: u8, over: u8, alpha: u8) -> u8 {
    let part = |value: u8, share: u8| u16::from(value) * u16::from(share) / 255;
    (part(under, u8::MAX - alpha) + part(over, alpha)) as u8
}

#[test]
fn a_faded_picture_shows_all_its_colors() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = FadedPicture::new().unwrap();
    window.set_size(slint::PhysicalSize::new(256, 4));

    // Every value of each channel, black in the first pixel of the first row, white in its last.
    let picture = (0..4u8)
        .flat_map(|row| (0..=u8::MAX).map(move |x| Rgb8Pixel::new(x, x ^ row, x ^ (row * 31))))
        .collect::<Vec<_>>();
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(256, 4);
    pixels.make_mut_slice().copy_from_slice(&picture);
    ui.set_picture(Image::from_rgb8(pixels));
    ui.show().unwrap();

    let render = |shown: f32, behind: Rgb8Pixel| {
        ui.set_shown(shown);
        ui.set_behind(slint::Color::from_rgb_u8(behind.r, behind.g, behind.b).into());
        window.request_redraw();
        let mut frame = vec![Rgb8Pixel::new(1, 2, 3); picture.len()];
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut frame, 256);
        }));
        frame
    };
    for shown in [0.05, 0.28, 0.5, 0.73, 0.99, 1.0] {
        // White over black shows the opacity itself.
        let alpha = render(shown, Rgb8Pixel::new(0, 0, 0))[255].r;
        assert!(alpha.abs_diff((shown * 255.0) as u8) <= 1);
        for behind in [Rgb8Pixel::new(255, 255, 255), Rgb8Pixel::new(24, 130, 201)] {
            for (at, (found, over)) in render(shown, behind).iter().zip(&picture).enumerate() {
                let expected = Rgb8Pixel::new(
                    blended(behind.r, over.r, alpha),
                    blended(behind.g, over.g, alpha),
                    blended(behind.b, over.b, alpha),
                );
                assert_eq!(*found, expected, "pixel {at} at {shown}");
            }
        }
    }
}

#[test]
fn a_translucent_color_covers_every_pixel_alike() {
    for alpha in 0..=u8::MAX {
        let color = [alpha, alpha / 2, 0, alpha];
        for length in [0, 1, 3, 4, 7, 64] {
            let under = (0..length)
                .map(|x| [x as u8 * 4, 255 - x as u8, 128, 255])
                .collect::<Vec<_>>();
            let mut pixels = under.clone();
            opaque_blend::blend_over_opaque(&mut pixels, color, alpha);
            for (found, under) in pixels.iter().zip(&under) {
                let expected: [u8; 4] =
                    std::array::from_fn(|byte| blended(under[byte], 0, alpha) + color[byte]);
                assert_eq!(*found, expected);
                assert_eq!(found[3], 255, "an opaque pixel stays opaque");
            }
        }
    }
}

#[test]
fn an_opaque_row_keeps_its_colors() {
    let rgb: Vec<[u8; 3]> = (0..40u8).map(|n| [n, n + 100, n + 200]).collect();
    for length in 0..=rgb.len() {
        // One more than there is to copy, which stays as it was.
        let mut pixels = vec![7; length + 1];
        opaque_copy::copy_rgb(&mut pixels, &rgb[..length]);
        let expected = rgb[..length].iter().map(|[r, g, b]| {
            0xff00_0000 | u32::from(*r) << 16 | u32::from(*g) << 8 | u32::from(*b)
        });
        assert_eq!(pixels, expected.chain([7]).collect::<Vec<_>>());
    }
}
