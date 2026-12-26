//! Keeps the painted tiles of messages packed while the window rests.
//!
//! A tile holds three bytes a pixel, and at a scale of two those of one open
//! message were half of the app's private memory. While nothing on the window
//! changes, nobody reads them. Most of a message is one colour, so LZ4 packs
//! them to a tenth or less in about a millisecond. The next frame that draws
//! a tile unpacks it, and it stays so until the window rests again.
//!
//! Slint keeps the same image all the while, so packing draws nothing again.
//! Only the software renderer asks for the pixels with every frame. The GPU
//! renderer draws from textures, so its tiles are left as they are.

use slint::{Image, Rgb8Pixel, SharedPixelBuffer};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

type Pixels = SharedPixelBuffer<Rgb8Pixel>;

/// A tile drawn within this time of the idle step waits for the next one:
/// something on it still moves. The step comes three seconds after the last
/// input, which mostly draws within a second.
const STILL_DRAWN: Duration = Duration::from_secs(2);

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    /// The tiles that aren't packed. One whose pixels don't pack isn't listed.
    static UNPACKED: RefCell<Vec<Weak<Tile>>> = const { RefCell::new(Vec::new()) };
}

enum Held {
    Pixels(Pixels),
    Packed(Box<[u8]>),
}

struct Tile {
    size: (u32, u32),
    held: RefCell<Held>,
    drawn: Cell<Instant>,
}

/// Pack tiles from now on, on this thread: the software renderer draws the
/// window.
pub(crate) fn enable() {
    ENABLED.set(true);
}

/// An image of `pixels`, which are packed while the window rests.
pub(crate) fn image(pixels: Pixels) -> Image {
    if ENABLED.get() {
        Tile::new(pixels).image()
    } else {
        Image::from_rgb8(pixels)
    }
}

/// Pack the tiles that nothing draws any more, in the idle step of
/// [`crate::memory`], before that returns the freed pages.
pub(crate) fn pack_resting() {
    if pack(|tile| tile.drawn.get().elapsed() >= STILL_DRAWN) {
        crate::memory::release_free_heap_when_idle();
    }
}

/// Pack every tile now, as the system is short of memory.
pub(crate) fn pack_all() {
    pack(|_| true);
}

/// Pack the tiles `ready` picks. Returns whether there are others.
fn pack(ready: impl Fn(&Tile) -> bool) -> bool {
    let mut room = Vec::new();
    UNPACKED.with_borrow_mut(|tiles| {
        tiles.retain(|tile| {
            let Some(tile) = tile.upgrade() else {
                return false;
            };
            let ready = ready(&tile);
            if ready {
                tile.pack(&mut room);
            }
            !ready
        });
        !tiles.is_empty()
    })
}

impl Tile {
    fn new(pixels: Pixels) -> Rc<Self> {
        let tile = Rc::new(Self {
            size: (pixels.width(), pixels.height()),
            held: RefCell::new(Held::Pixels(pixels)),
            drawn: Cell::new(Instant::now()),
        });
        tile.list_unpacked();
        tile
    }

    fn image(self: Rc<Self>) -> Image {
        let (width, height) = self.size;
        Image::from_supplied_rgb8(width, height, move || self.pixels())
    }

    fn list_unpacked(self: &Rc<Self>) {
        UNPACKED.with_borrow_mut(|tiles| tiles.push(Rc::downgrade(self)));
    }

    /// Its pixels, for a renderer to draw.
    fn pixels(self: &Rc<Self>) -> Pixels {
        self.drawn.set(Instant::now());
        let mut held = self.held.borrow_mut();
        let packed = match &*held {
            Held::Pixels(pixels) => return pixels.clone(),
            Held::Packed(packed) => packed,
        };
        let mut pixels = Pixels::new(self.size.0, self.size.1);
        let bytes = pixels.make_mut_bytes();
        let unpacked = lz4_flex::block::decompress_into(packed, bytes);
        debug_assert!(unpacked.is_ok_and(|length| length == bytes.len()));
        *held = Held::Pixels(pixels.clone());
        self.list_unpacked();
        // Not every frame follows input, which has the idle step come too.
        crate::memory::release_free_heap_when_idle();
        pixels
    }

    /// Pack it, unless that saves less than half, as with photos. `room` is
    /// where it is packed first.
    fn pack(&self, room: &mut Vec<u8>) {
        let mut held = self.held.borrow_mut();
        let Held::Pixels(pixels) = &*held else {
            return;
        };
        let bytes = pixels.as_bytes();
        if bytes.is_empty() {
            return;
        }
        let most = lz4_flex::block::get_maximum_output_size(bytes.len());
        room.resize(room.len().max(most), 0);
        if let Ok(length) = lz4_flex::block::compress_into(bytes, room)
            && length <= bytes.len() / 2
        {
            *held = Held::Packed(Box::from(&room[..length]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{
        ComponentHandle,
        platform::{
            Platform, WindowAdapter,
            software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        },
    };

    impl Tile {
        fn is_packed(&self) -> bool {
            matches!(&*self.held.borrow(), Held::Packed(_))
        }
    }

    /// Lines of text on a white page, about.
    fn page(width: u32, height: u32) -> Pixels {
        let mut pixels = Pixels::new(width, height);
        for (at, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
            let (x, y) = (at as u32 % width, at as u32 / width);
            let ink = y % 20 < 12 && (x * 7 + y * 3) % 11 < 3 && x % 90 < 60;
            let shade = if ink { (x % 5 * 40) as u8 } else { 255 };
            *pixel = Rgb8Pixel::new(shade, shade, shade.saturating_add(9));
        }
        pixels
    }

    /// No byte says anything about the next one, as in a photo at its worst.
    fn noise(width: u32, height: u32) -> Pixels {
        let mut pixels = Pixels::new(width, height);
        let mut state = 0x2545_f491_u32;
        for byte in pixels.make_mut_bytes() {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = (state >> 11) as u8;
        }
        pixels
    }

    #[test]
    fn every_size_keeps_its_pixels() {
        for (width, height) in [
            (0, 0),
            (1, 1),
            (1, 2),
            (1, 256),
            (3, 5),
            (4, 1),
            (5, 1),
            (640, 1),
            (591, 256),
            (2287, 256),
        ] {
            for pixels in [
                page(width, height),
                noise(width, height),
                Pixels::new(width, height),
            ] {
                let tile = Tile::new(pixels.clone());
                let shown = tile.clone().image();
                assert_eq!((shown.size().width, shown.size().height), (width, height));
                for _ in 0..2 {
                    pack_all();
                    let kept = shown.to_rgb8().unwrap();
                    assert_eq!((kept.width(), kept.height()), (width, height));
                    assert!(kept.as_bytes() == pixels.as_bytes(), "{width}x{height}");
                }
            }
        }
    }

    #[test]
    fn only_what_shrinks_to_half_is_packed() {
        let (text, photo) = (Tile::new(page(600, 256)), Tile::new(noise(600, 256)));
        pack_all();
        assert!(text.is_packed());
        assert!(!photo.is_packed());
        let packed = match &*text.held.borrow() {
            Held::Packed(packed) => packed.len(),
            Held::Pixels(_) => unreachable!(),
        };
        assert!(packed < 600 * 256 * 3 / 2);
        // A photo isn't tried again with every rest.
        assert!(UNPACKED.with_borrow(Vec::is_empty));
        // One drawn again is packed again.
        text.pixels();
        assert!(!text.is_packed());
        pack_all();
        assert!(text.is_packed());
    }

    #[test]
    fn a_tile_drawn_a_moment_ago_waits() {
        let (moving, still) = (Tile::new(page(600, 256)), Tile::new(page(600, 256)));
        still.drawn.set(Instant::now() - STILL_DRAWN);
        pack_resting();
        assert!(still.is_packed());
        assert!(!moving.is_packed());
        moving.drawn.set(Instant::now() - STILL_DRAWN);
        pack_resting();
        assert!(moving.is_packed());
    }

    #[test]
    fn a_tile_that_is_gone_is_not_kept() {
        let tile = Tile::new(page(60, 20));
        let gone = Rc::downgrade(&tile);
        let shown = tile.image();
        assert!(gone.upgrade().is_some());
        drop(shown);
        assert!(gone.upgrade().is_none());
        assert!(!pack(|_| true));
    }

    struct Headless(Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    slint::slint! {
        #[edition = "1.19"]
        export component Tiles inherits Window {
            in property <image> tile;
            in property <length> scrolled;
            in property <color> dot: red;
            background: #808080;
            // As the reader shows it, and one that has to be scaled.
            Image {
                y: -root.scrolled;
                source: root.tile;
                image-rendering: pixelated;
            }
            Image {
                x: 20px;
                y: 150px;
                width: 77px;
                height: 31px;
                source: root.tile;
            }
            Rectangle {
                x: 230px;
                y: 190px;
                width: 4px;
                height: 4px;
                background: root.dot;
            }
        }
    }

    #[test]
    fn a_packed_tile_is_drawn_as_before_and_not_drawn_again_by_itself() {
        const SIZE: (u32, u32) = (240, 200);
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = Tiles::new().unwrap();
        window.set_size(slint::PhysicalSize::new(SIZE.0, SIZE.1));
        app.show().unwrap();
        let mut frame = vec![PremultipliedRgbaColor::default(); (SIZE.0 * SIZE.1) as usize];
        let draw = |frame: &mut Vec<PremultipliedRgbaColor>| {
            window.draw_if_needed(|renderer| {
                renderer.render(frame, SIZE.0 as usize);
            })
        };
        let bytes = |frame: &[PremultipliedRgbaColor]| -> Vec<[u8; 4]> {
            frame
                .iter()
                .map(|pixel| [pixel.red, pixel.green, pixel.blue, pixel.alpha])
                .collect()
        };

        // What a plain image looks like, at the top and scrolled.
        app.set_tile(Image::from_rgb8(page(210, 180)));
        assert!(draw(&mut frame));
        let top = bytes(&frame);
        app.set_scrolled(33.0);
        assert!(draw(&mut frame));
        let scrolled = bytes(&frame);
        assert!(top != scrolled);

        let tile = Tile::new(page(210, 180));
        app.set_tile(tile.clone().image());
        app.set_scrolled(0.0);
        assert!(draw(&mut frame));
        assert!(bytes(&frame) == top);
        pack_all();
        assert!(!draw(&mut frame), "packing draws nothing");
        assert!(tile.is_packed());
        // A change beside it leaves it packed.
        app.set_dot(slint::Color::from_rgb_u8(0, 0, 255));
        assert!(draw(&mut frame));
        app.set_dot(slint::Color::from_rgb_u8(255, 0, 0));
        assert!(draw(&mut frame));
        assert!(tile.is_packed());
        assert!(bytes(&frame) == top);
        app.set_scrolled(33.0);
        assert!(draw(&mut frame));
        assert!(!tile.is_packed());
        assert!(bytes(&frame) == scrolled);
    }
}
