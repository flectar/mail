//! Apple's SF Symbols, drawn by the system at the pixels an icon takes.
//!
//! Apple licenses the symbols to apps for the system they run on, so none
//! of their artwork is in the build: the system draws each one while the
//! app runs, into a bitmap of exactly the device pixels the icon takes,
//! and Slint shows those pixels one to one. Qt draws them the same way
//! (`QAppleIconEngine`).
//!
//! A symbol is drawn as a template: black, with its shape in the alpha
//! channel, so the interface gives it the color of the text beside it.

use objc2::rc::autoreleasepool;
use objc2_core_graphics::CGContext;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::{OnceCell, RefCell};

#[cfg(target_os = "macos")]
mod appkit;
#[cfg(target_os = "macos")]
use appkit as system;
#[cfg(target_os = "ios")]
mod uikit;
#[cfg(target_os = "ios")]
use uikit as system;

/// The symbol's point size, as a share of the shorter side of its box. An
/// icon of 16 then holds a symbol of about 13, the size of a Mac's toolbars
/// and sidebars.
const POINT_SIZE_SHARE: f64 = 0.8;

/// The least alpha that counts as a symbol's ink: an eighth of a pixel
/// covered. Fainter than that is the soft edge of a line, which may leave
/// the box unseen.
const INK: u8 = 32;

/// How many sizes an image keeps drawn. An icon shows at a few sizes at
/// most, and a window that moves to a screen of another scale doubles them
/// for a moment.
const KEPT_SIZES: usize = 8;

/// How many point sizes a symbol is asked for until its ink stays in the
/// box. The second fits nearly always. After the last it is drawn as it is,
/// and the box cuts what leaves it.
const POINT_SIZES_TRIED: usize = 6;

/// The most that the next point size is of the one before, so that each one
/// tried is smaller.
const NEXT_POINT_SIZE: f64 = 0.98;

/// The room around a symbol's own box in which its ink is looked for, in
/// pixels.
const ROOM: u32 = 2;

/// A drawn symbol: premultiplied RGBA, the first row at the top.
type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// An image of the newest of `names` that this system has a symbol for,
/// `size` logical pixels wide and high where the interface gives it no
/// size. Apple adds symbols with each release, so a name newer than the
/// oldest system the app runs on is followed by an older one.
///
/// Nothing is asked of the system here: the image finds its symbol when it
/// is first drawn. Looking up every icon's symbol as a window opens takes
/// tens of milliseconds, most of them for icons the window never shows.
///
/// A renderer asks the image for its pixels at the size it takes, which may
/// be at every frame, so the image keeps what it drew: showing it again
/// costs a reference count. Windows that show the same image share that.
///
/// From right to left the system turns the symbols with a direction around,
/// such as `chevron.backward`, and draws a few in another way, such as a list
/// with numbers.
pub(crate) fn image(names: &'static [&'static str], size: u32, right_to_left: bool) -> Image {
    let chosen = OnceCell::new();
    let kept = RefCell::new(Vec::<((u32, u32), Option<Pixels>)>::new());
    Image::from_drawn(size, size, move |width, height| {
        let name = (*chosen.get_or_init(|| newest(names)))?;
        let mut kept = kept.borrow_mut();
        // The size used last is at the end, and the one at the front goes first.
        if let Some(position) = kept.iter().position(|(size, _)| *size == (width, height)) {
            let entry = kept.remove(position);
            kept.push(entry);
        } else {
            if kept.len() == KEPT_SIZES {
                kept.remove(0);
            }
            let pixels = draw(name, width, height, right_to_left);
            kept.push(((width, height), pixels));
        }
        kept.last().and_then(|(_, pixels)| pixels.clone())
    })
}

/// The first of `names` that this system has. The last one is taken without
/// asking, as a call the oldest system has needs no check of the system's
/// version: `scripts/check-looks.py` holds the table of symbols to that.
pub(crate) fn newest(names: &'static [&'static str]) -> Option<&'static str> {
    let (oldest, newer) = names.split_last()?;
    let found = autoreleasepool(|_| newer.iter().copied().find(|name| system::exists(name)));
    Some(found.unwrap_or(oldest))
}

/// The symbol in a box of `width` x `height` pixels, on the box's center.
/// Its point size is `POINT_SIZE_SHARE` of the box's shorter side, at
/// regular weight, so the icons of a row share one weight of line. `None`
/// when this system has no symbol of that name.
fn draw(name: &str, width: u32, height: u32, right_to_left: bool) -> Option<Pixels> {
    if width == 0 || height == 0 {
        return None;
    }
    autoreleasepool(|_| {
        let within = (f64::from(width), f64::from(height));
        let (symbol, placed) = fitting(name, within, right_to_left)?;
        let mut pixels = bitmap(width, height, |context| {
            symbol.paint(context, &placed, within.1);
        })?;
        // Only the shape is the system's to decide: whatever color it drew
        // with, the template is black.
        for pixel in pixels.make_mut_slice() {
            (pixel.r, pixel.g, pixel.b) = (0, 0, 0);
        }
        Some(pixels)
    })
}

/// Where a symbol goes in its box, in pixels from the box's top left corner.
#[derive(Debug, PartialEq)]
struct Placed {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// The part of a symbol's own box that its ink takes, in pixels from that
/// box's top left corner.
#[derive(Debug, PartialEq)]
struct Ink {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

/// The symbol of that name for a box of the size `within`, and where it
/// goes there: at the largest point size, from `POINT_SIZE_SHARE` of the
/// box's shorter side down, at which it stays in the box at its own size.
///
/// The system's own drawing at its own size, from a whole pixel, is all
/// that is ever shown: a symbol drawn into a smaller rectangle has softer
/// lines, and on iOS it does not land where it was sent. So a symbol that
/// is too wide is the system's at a smaller point size. `None` when this
/// system has no symbol of that name.
fn fitting(
    name: &str,
    within: (f64, f64),
    right_to_left: bool,
) -> Option<(system::Symbol, Placed)> {
    let mut point_size = POINT_SIZE_SHARE * within.0.min(within.1);
    let mut left = POINT_SIZES_TRIED;
    loop {
        let symbol = system::Symbol::new(name, point_size, right_to_left)?;
        let own = symbol.size();
        if !(own.0 > 0.0 && own.1 > 0.0) {
            return None;
        }
        left -= 1;
        match fitted(own, &ink_of(&symbol, own, within)?, within) {
            Ok(placed) => return Some((symbol, placed)),
            Err(_) if left == 0 => {
                let center = centered(own, within);
                let (x, y) = (center.x.round(), center.y.round());
                return Some((symbol, Placed { x, y, ..center }));
            }
            Err(share) => point_size *= share.min(NEXT_POINT_SIZE),
        }
    }
}

/// The part of its own box, of the size `own`, that the ink of `symbol`
/// takes. A symbol's own box holds room around its ink, and many are wider
/// than an icon's square, so what has to stay in a box of the size `within`
/// is the ink. A symbol whose own box fits is not looked at.
fn ink_of(symbol: &system::Symbol, own: (f64, f64), within: (f64, f64)) -> Option<Ink> {
    let all = Ink {
        left: 0.0,
        top: 0.0,
        right: own.0,
        bottom: own.1,
    };
    if own.0 <= within.0 && own.1 <= within.1 {
        return Some(all);
    }
    // Its ink shows only once it is drawn, so it is drawn at its own size
    // first, with room around it for ink that leaves its own box.
    let room = f64::from(ROOM);
    let (width, height) = (
        own.0.ceil() as u32 + 2 * ROOM,
        own.1.ceil() as u32 + 2 * ROOM,
    );
    let whole = Placed {
        x: room,
        y: room,
        width: own.0,
        height: own.1,
    };
    let drawn = bitmap(width, height, |context| {
        symbol.paint(context, &whole, f64::from(height));
    })?;
    Some(ink(&drawn).map_or(all, |ink| Ink {
        left: ink.left - room,
        top: ink.top - room,
        right: ink.right - room,
        bottom: ink.bottom - room,
    }))
}

/// The ink in `pixels`. `None` without any.
fn ink(pixels: &Pixels) -> Option<Ink> {
    let width = pixels.width() as usize;
    let (mut left, mut right, mut top, mut bottom) = (usize::MAX, 0usize, usize::MAX, 0usize);
    for (index, pixel) in pixels.as_slice().iter().enumerate() {
        if pixel.a >= INK {
            let (x, y) = (index % width, index / width);
            left = left.min(x);
            right = right.max(x + 1);
            top = top.min(y);
            bottom = bottom.max(y + 1);
        }
    }
    (right > 0).then_some(Ink {
        left: left as f64,
        top: top as f64,
        right: right as f64,
        bottom: bottom as f64,
    })
}

/// Where a symbol of the size `own` with that `ink` goes in a box of the
/// size `within`: on the box's center at its own size, from a whole pixel
/// as a view places an image, which keeps its lines as sharp as the system
/// draws them. Where its ink would leave the box from both whole pixels
/// around the center, the share of its size at which the ink would stay.
fn fitted(own: (f64, f64), ink: &Ink, within: (f64, f64)) -> Result<Placed, f64> {
    let center = centered(own, within);
    let x = whole_pixel(center.x, (ink.left, ink.right), within.0);
    let y = whole_pixel(center.y, (ink.top, ink.bottom), within.1);
    match (x, y) {
        (Some(x), Some(y)) => Ok(Placed { x, y, ..center }),
        _ => Err(fit(own, ink, within)),
    }
}

/// A symbol of the size `own` on the center of a box of the size `within`.
fn centered(own: (f64, f64), within: (f64, f64)) -> Placed {
    Placed {
        x: (within.0 - own.0) / 2.0,
        y: (within.1 - own.1) / 2.0,
        width: own.0,
        height: own.1,
    }
}

/// The whole pixel beside `start`, the nearest one first, from which ink
/// between `ink.0` and `ink.1` stays in a box of `within` pixels.
fn whole_pixel(start: f64, ink: (f64, f64), within: f64) -> Option<f64> {
    [start.round(), start.floor(), start.ceil()]
        .into_iter()
        .find(|start| start + ink.0 >= 0.0 && start + ink.1 <= within)
}

/// How much smaller a symbol of the size `own` has to be for its `ink` to
/// stay in a box of the size `within` that it is on the center of: 1 where
/// it fits as it is.
fn fit(own: (f64, f64), ink: &Ink, within: (f64, f64)) -> f64 {
    // How far the ink reaches from the symbol's center.
    let sideways = (own.0 / 2.0 - ink.left).max(ink.right - own.0 / 2.0);
    let upright = (own.1 / 2.0 - ink.top).max(ink.bottom - own.1 / 2.0);
    (within.0 / 2.0 / sideways)
        .min(within.1 / 2.0 / upright)
        .min(1.0)
}

/// A bitmap of `width` x `height` pixels that `paint` draws into with
/// CoreGraphics: sRGB, premultiplied, one unit a pixel. CoreGraphics has
/// its origin at the bottom left and keeps the top row first in memory,
/// which is the order Slint reads.
fn bitmap(width: u32, height: u32, paint: impl FnOnce(&CGContext)) -> Option<Pixels> {
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGImageAlphaInfo, kCGColorSpaceSRGB,
    };

    let mut pixels = Pixels::new(width, height);
    // SAFETY: the name is a constant of CoreGraphics.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let bytes = pixels.make_mut_bytes();
    debug_assert_eq!(bytes.len(), width as usize * height as usize * 4);
    // SAFETY: `bytes` are `height` rows of `width` pixels of four bytes,
    // which nothing else touches while the context lives. The context is
    // released below, before the pixels leave this function.
    let context = unsafe {
        CGBitmapContextCreate(
            bytes.as_mut_ptr().cast(),
            width as usize,
            height as usize,
            8,
            width as usize * 4,
            Some(&*space),
            // With the default byte order a pixel's bytes are R, G, B, A.
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    paint(&context);
    drop(context);
    Some(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    fn at(x: f64, y: f64, width: f64, height: f64) -> Placed {
        Placed {
            x,
            y,
            width,
            height,
        }
    }

    fn ink_at(left: f64, top: f64, right: f64, bottom: f64) -> Ink {
        Ink {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_symbol_sits_on_the_center_of_its_box() {
        let within = (32.0, 32.0);
        assert_eq!(centered((20.0, 10.0), within), at(6.0, 11.0, 20.0, 10.0));
        // Its own box may be wider than the icon's.
        assert_eq!(centered((36.0, 20.0), within), at(-2.0, 6.0, 36.0, 20.0));
    }

    #[test]
    fn a_symbol_at_its_own_size_starts_on_a_whole_pixel() {
        // Between two pixels it takes the next one.
        let all = ink_at(0.0, 0.0, 13.0, 13.0);
        assert_eq!(
            fitted((13.0, 13.0), &all, (16.0, 16.0)),
            Ok(at(2.0, 2.0, 13.0, 13.0))
        );
        // A box wider than the icon's keeps its size while its ink fits.
        let ink = ink_at(3.0, 2.0, 32.0, 25.0);
        assert_eq!(
            fitted((35.0, 27.0), &ink, (32.0, 32.0)),
            Ok(at(-2.0, 3.0, 35.0, 27.0))
        );
        // Of the two pixels beside the center, it takes the one that keeps
        // its ink in the box.
        let ink = ink_at(1.0, 2.0, 33.0, 25.0);
        assert_eq!(
            fitted((35.0, 27.0), &ink, (32.0, 32.0)),
            Ok(at(-1.0, 3.0, 35.0, 27.0))
        );
        // Ink that leaves its own box counts from where it is.
        let ink = ink_at(-1.0, 0.0, 31.0, 20.0);
        assert_eq!(
            fitted((30.0, 20.0), &ink, (32.0, 32.0)),
            Ok(at(1.0, 6.0, 30.0, 20.0))
        );
        assert_eq!(whole_pixel(-1.5, (1.0, 33.0), 32.0), Some(-1.0));
        assert_eq!(whole_pixel(-1.5, (2.0, 34.0), 32.0), Some(-2.0));
        assert_eq!(whole_pixel(-1.5, (1.0, 34.0), 32.0), None);
        assert_eq!(whole_pixel(-2.0, (2.0, 34.0), 32.0), Some(-2.0));
        assert_eq!(whole_pixel(-2.0, (1.0, 33.0), 32.0), None);
    }

    #[test]
    fn a_symbol_whose_ink_is_too_wide_has_to_be_smaller() {
        let within = (32.0, 32.0);
        // Ink that reaches 20 from the center fits at 16 / 20.
        let ink = ink_at(0.0, 2.0, 40.0, 18.0);
        assert_eq!(fit((40.0, 20.0), &ink, within), 0.8);
        assert_eq!(fitted((40.0, 20.0), &ink, within), Err(0.8));
        // Off the center, the far side counts: 20 to the left here.
        let ink = ink_at(0.0, 2.0, 30.0, 18.0);
        assert_eq!(fit((40.0, 20.0), &ink, within), 0.8);
        assert_eq!(fitted((40.0, 20.0), &ink, within), Err(0.8));
        // The height counts as the width does.
        let ink = ink_at(2.0, 0.0, 18.0, 40.0);
        assert_eq!(fit((20.0, 40.0), &ink, within), 0.8);
        // Ink that fits leaves the symbol as it is.
        let ink = ink_at(5.0, 2.0, 35.0, 18.0);
        assert_eq!(fit((40.0, 20.0), &ink, within), 1.0);
        // Ink as wide as the box stays as it is from the one pixel that
        // holds it.
        let ink = ink_at(0.0, 0.0, 32.0, 20.0);
        assert_eq!(
            fitted((33.0, 20.0), &ink, within),
            Ok(at(0.0, 6.0, 33.0, 20.0))
        );
    }

    #[test]
    fn the_ink_is_what_a_pixel_shows_at_least_an_eighth_of() {
        let mut pixels = Pixels::new(8, 6);
        assert_eq!(ink(&pixels), None);
        let slice = pixels.make_mut_slice();
        // Ink in the columns 1 to 6 of the rows 2 and 3, and a soft edge
        // beside it that doesn't count.
        for y in 2..4 {
            for x in 1..7 {
                slice[y * 8 + x].a = 255;
            }
            slice[y * 8].a = INK - 1;
        }
        assert_eq!(ink(&pixels), Some(ink_at(1.0, 2.0, 7.0, 4.0)));
        pixels.make_mut_slice()[7].a = INK;
        assert_eq!(ink(&pixels), Some(ink_at(1.0, 0.0, 8.0, 4.0)));
    }

    /// What `draw` takes for granted about the bitmap: its first row is the
    /// top one, and a pixel's bytes are premultiplied R, G, B, A.
    #[test]
    fn the_bitmap_has_its_top_row_first_as_premultiplied_rgba() {
        use objc2_core_foundation::{CGPoint, CGRect, CGSize};

        let (width, height) = (8u32, 6u32);
        let pixels = bitmap(width, height, |context| {
            // Half-transparent red in the top left quarter. CoreGraphics
            // counts rows from the bottom, so the top half starts at half
            // the height.
            CGContext::set_rgb_fill_color(Some(context), 1.0, 0.0, 0.0, 0.5);
            CGContext::fill_rect(
                Some(context),
                CGRect::new(
                    CGPoint::new(0.0, f64::from(height) / 2.0),
                    CGSize::new(f64::from(width) / 2.0, f64::from(height) / 2.0),
                ),
            );
        })
        .unwrap();
        let pixel = |x: u32, y: u32| {
            let pixel = pixels.as_slice()[(y * width + x) as usize];
            [pixel.r, pixel.g, pixel.b, pixel.a]
        };
        let top_left = pixel(0, 0);
        assert!((127..=128).contains(&top_left[0]), "{top_left:?}");
        assert_eq!(top_left[1..3], [0, 0]);
        assert!((127..=128).contains(&top_left[3]), "{top_left:?}");
        assert_eq!(pixel(width - 1, 0), [0; 4]);
        assert_eq!(pixel(0, height - 1), [0; 4]);
    }

    #[test]
    fn the_system_draws_a_symbol_as_a_black_template() {
        assert!(draw("no.such.symbol", 32, 32, false).is_none());
        let pixels = draw("folder", 32, 32, false).unwrap();
        assert!(pixels.as_slice().iter().any(|pixel| pixel.a == 255));
        assert!(
            pixels
                .as_slice()
                .iter()
                .all(|pixel| (pixel.r, pixel.g, pixel.b) == (0, 0, 0))
        );
        // A folder is wider than it is tall, so the box's corner stays clear.
        assert_eq!(pixels.as_slice()[0].a, 0);
    }

    #[test]
    fn only_a_symbol_whose_ink_leaves_the_box_is_smaller() {
        autoreleasepool(|_| {
            let within = (32.0, 32.0);
            let size = POINT_SIZE_SHARE * 32.0;
            // A folder's own box is wider than this one, and its ink is not.
            let folder = system::Symbol::new("folder", size, false).unwrap();
            assert!(folder.size().0 > within.0, "{:?}", folder.size());
            let (fitting_folder, placed) = fitting("folder", within, false).unwrap();
            assert_eq!(fitting_folder.size(), folder.size());
            assert_eq!((placed.width, placed.height), folder.size());
            assert_eq!((placed.x.fract(), placed.y.fract()), (0.0, 0.0));
            // Two people's ink is wider too. They are the system's at a
            // smaller point size, at their own size from a whole pixel.
            let people = system::Symbol::new("person.2", size, false).unwrap();
            let (fitting_people, placed) = fitting("person.2", within, false).unwrap();
            assert!(
                fitting_people.size().0 < people.size().0,
                "{:?}",
                people.size()
            );
            assert_eq!((placed.width, placed.height), fitting_people.size());
            assert_eq!((placed.x.fract(), placed.y.fract()), (0.0, 0.0));
        });
        // What is smaller still takes most of its box's width, and the
        // corners stay clear.
        let pixels = draw("person.2", 32, 32, false).unwrap();
        let inked = |x: &u32| (0..32).any(|y| pixels.as_slice()[(y * 32 + x) as usize].a >= INK);
        let columns: Vec<u32> = (0..32).filter(inked).collect();
        let (left, right) = (columns[0], columns[columns.len() - 1]);
        assert!(right - left >= 26, "{left} to {right}");
        assert_eq!(pixels.as_slice()[0].a, 0);
    }

    #[test]
    fn the_system_turns_a_symbol_with_a_direction_around() {
        let drawn = |name: &str, right_to_left: bool| {
            let pixels = draw(name, 32, 32, right_to_left).unwrap();
            pixels.as_slice().to_vec()
        };
        // Most of an arrow's ink is in its head.
        let left_against_right = |arrow: Vec<Rgba8Pixel>| {
            let ink = |half: std::ops::Range<usize>| {
                let lines = arrow.chunks(32).flat_map(|line| &line[half.clone()]);
                lines.map(|pixel| u32::from(pixel.a)).sum::<u32>()
            };
            ink(0..16).cmp(&ink(16..32))
        };
        let arrow = |right_to_left| left_against_right(drawn("arrow.backward", right_to_left));
        assert_eq!(arrow(false), Ordering::Greater);
        assert_eq!(arrow(true), Ordering::Less);
        // One named by its side keeps it, as does one without a direction.
        for name in ["arrow.left", "folder"] {
            assert!(drawn(name, true) == drawn(name, false), "{name}");
        }
    }

    #[test]
    fn the_newest_name_the_system_has_is_chosen() {
        assert_eq!(newest(&["folder", "no.such.symbol"]), Some("folder"));
        assert_eq!(newest(&["no.such.symbol", "folder"]), Some("folder"));
        // The oldest name isn't asked about.
        assert_eq!(newest(&["no.such.symbol"]), Some("no.such.symbol"));
        assert_eq!(newest(&[]), None);
    }

    #[test]
    fn an_image_shows_the_newest_symbol_the_system_has() {
        let drawn = |image: Image| {
            let pixels = image.to_rgba8_premultiplied().unwrap();
            assert_eq!((pixels.width(), pixels.height()), (24, 24));
            pixels
        };
        let folder = drawn(image(&["folder"], 24, false));
        assert!(folder.as_slice().iter().any(|pixel| pixel.a >= INK));
        let after_a_newer_name = drawn(image(&["no.such.symbol", "folder"], 24, false));
        assert!(after_a_newer_name.as_slice() == folder.as_slice());
        // A symbol the system lacks shows nothing.
        let none = drawn(image(&["no.such.symbol"], 24, false));
        assert!(none.as_slice().iter().all(|pixel| pixel.a == 0));
        let no_names = drawn(image(&[], 24, false));
        assert!(no_names.as_slice().iter().all(|pixel| pixel.a == 0));
    }
}
