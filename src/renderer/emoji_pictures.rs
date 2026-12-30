//! Emoji that a font keeps as pictures, as Noto Color Emoji does in its `CBDT` table and Apple
//! Color Emoji in `sbix`.
//!
//! vello_cpu leaves these out unless it is built with its `png` feature, and then it decodes the
//! picture of every emoji again in each paint. Here each is decoded and scaled once for a size.
//! Vello draws them itself on the GPU.
//!
//! Hand the pictures to glifo instead once AnyRender uses a version with its `BitmapGlyphProvider`,
//! <https://github.com/linebender/vello/blob/main/glifo/src/lib.rs>.

use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider,
    bitmap::{BitmapData, BitmapFormat, BitmapGlyph, BitmapStrikes, Origin},
    instance::Size,
    raw::TableProvider,
    string::StringId,
};
use kurbo::{Affine, Rect, Vec2};
use peniko::{Blob, FontData, ImageAlphaType, ImageData, ImageFormat};
use std::{collections::HashMap, io::Cursor, sync::Arc};

/// What the pictures kept may take, unless one paint needs more.
const MAX_BYTES: usize = 2 * 1024 * 1024;

/// The widest and highest picture decoded. Apple's largest have 160 pixels.
const MAX_SIDE: u32 = 1024;

/// A font with emoji that are pictures.
pub(super) struct PictureFont<'a> {
    key: (u64, u32),
    font: FontRef<'a>,
    strikes: BitmapStrikes<'a>,
    units_per_em: f64,
    is_apples: bool,
}

impl<'a> PictureFont<'a> {
    pub(super) fn new(data: &'a FontData) -> Option<Self> {
        let font = FontRef::from_index(data.data.as_ref(), data.index).ok()?;
        let strikes = font.bitmap_strikes();
        let format = strikes.format();
        if !matches!(format, Some(BitmapFormat::Sbix | BitmapFormat::Cbdt)) {
            return None;
        }
        let is_apples = format == Some(BitmapFormat::Sbix)
            && font
                .localized_strings(StringId::POSTSCRIPT_NAME)
                .any(|name| name.chars().eq("AppleColorEmoji".chars()));
        Some(Self {
            key: (data.data.id(), data.index),
            units_per_em: font.head().ok()?.units_per_em().into(),
            is_apples,
            font,
            strikes,
        })
    }

    /// The picture of a glyph as the font has it, unless the font draws it, and its place.
    fn find(&self, glyph: u32, size: f32) -> Option<(BitmapGlyph<'a>, Rect)> {
        let glyph = GlyphId::new(glyph);
        if self.font.color_glyphs().get(glyph).is_some() {
            return None;
        }
        let picture = self.strikes.glyph_for_size(Size::new(size), glyph)?;
        let place = place(&picture, self.units_per_em, self.is_apples)?;
        Some((picture, place))
    }

    fn decode(&self, glyph: u32, size: f32) -> Option<EmojiPicture> {
        let (glyph, place) = self.find(glyph, size)?;
        let BitmapData::Png(png) = glyph.data else {
            return None;
        };
        let mut png = image::ImageReader::with_format(Cursor::new(png), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        (limits.max_image_width, limits.max_image_height) = (Some(MAX_SIDE), Some(MAX_SIDE));
        png.limits(limits);
        let mut pixels = png.decode().ok()?.into_rgba8();
        for pixel in pixels.pixels_mut() {
            let [r, g, b, a] = pixel.0;
            let times_alpha = |side: u8| ((u16::from(side) * u16::from(a) + 127) / 255) as u8;
            pixel.0 = [times_alpha(r), times_alpha(g), times_alpha(b), a];
        }
        let shown = |ems: f64| (ems * f64::from(size)).round().max(1.0) as u32;
        let (width, height) = (shown(place.width()), shown(place.height()));
        let fitted = width <= pixels.width() && height <= pixels.height();
        if fitted && (width, height) != pixels.dimensions() {
            let smooth = image::imageops::FilterType::Triangle;
            pixels = image::imageops::resize(&pixels, width, height, smooth);
        }
        let (width, height) = pixels.dimensions();
        Some(EmojiPicture {
            image: ImageData {
                data: Blob::new(Arc::new(pixels.into_raw())),
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
                width,
                height,
            },
            place,
            fitted,
        })
    }
}

/// Where a picture goes, in ems from the glyph's origin with y down, as Skia has it:
/// <https://github.com/google/skia/blob/61ac357e8e3338b90fb84983100d90768230797f/src/ports/SkTypeface_fontations.cpp#L664>
fn place(glyph: &BitmapGlyph, units_per_em: f64, is_apples: bool) -> Option<Rect> {
    let (across, down) = (f64::from(glyph.ppem_x), f64::from(glyph.ppem_y));
    // CoreText moves this one font down, which nothing in the font tells.
    // <https://github.com/harfbuzz/harfbuzz/issues/2679#issuecomment-1345595425>
    let outer = if is_apples {
        Vec2::new(0.0, 1.0 / 8.0)
    } else {
        Vec2::new(f64::from(glyph.bearing_x), -f64::from(glyph.bearing_y)) / units_per_em
    };
    let (width, height) = (
        f64::from(glyph.width) / across,
        f64::from(glyph.height) / down,
    );
    let x = outer.x + f64::from(glyph.inner_bearing_x) / across;
    let mut y = outer.y - f64::from(glyph.inner_bearing_y) / down;
    if matches!(glyph.placement_origin, Origin::BottomLeft) {
        y -= height;
    }
    let place = Rect::new(x, y, x + width, y + height);
    (place.is_finite() && place.area() > 0.0).then_some(place)
}

pub(super) struct EmojiPicture {
    pub(super) image: ImageData,
    place: Rect,
    /// Whether it has as many pixels as the device shows. One that is shown larger than the font
    /// has it keeps its size.
    fitted: bool,
}

impl EmojiPicture {
    /// Where the picture's own pixels go. `ems` takes a point in ems from the glyph's origin to
    /// the device.
    pub(super) fn transform(&self, ems: Affine) -> Affine {
        let corner = self.place.origin().to_vec2();
        let [a, b, c, d, _, _] = ems.as_coeffs();
        let almost = |one: f64, other: f64| (one - other).abs() < 1e-3;
        if self.fitted && a > 0.0 && almost(a, d) && almost(b, 0.0) && almost(c, 0.0) {
            // Pixel on pixel, which keeps it sharp. Halves go one way in every tile, or a picture
            // across two of them is torn.
            let whole = |at: f64| (at + 0.5 + 1e-3).floor();
            let at = ems * corner.to_point();
            return Affine::translate((whole(at.x), whole(at.y)));
        }
        ems * Affine::translate(corner)
            * Affine::scale_non_uniform(
                self.place.width() / f64::from(self.image.width),
                self.place.height() / f64::from(self.image.height),
            )
    }
}

/// A glyph of a font at a size.
type Key = ((u64, u32), u32, u32);

struct Entry {
    /// `None` for a glyph that is no picture.
    picture: Option<EmojiPicture>,
    paint: u64,
}

impl Entry {
    fn bytes(&self) -> usize {
        let picture = self.picture.as_ref();
        size_of::<(Key, Self)>() + picture.map_or(0, |picture| picture.image.data.len())
    }
}

/// What is known of a glyph before it is painted.
pub(super) enum Emoji<'a> {
    Picture(&'a EmojiPicture),
    /// Nothing of it shows on the surface.
    Outside,
    /// The glyph is no picture.
    Other,
}

/// The pictures of the last paints.
#[derive(Default)]
pub(super) struct EmojiPictures {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    paint: u64,
    /// What is painted, in device pixels. Without it every picture counts as shown.
    surface: Option<Rect>,
    /// For each open layer whether it or one around it has a filter, which can bring in what lies
    /// outside of the surface.
    filtered: Vec<bool>,
}

impl EmojiPictures {
    /// Call it before each paint of a surface.
    pub(super) fn begin_paint(&mut self, width: u32, height: u32) {
        self.surface = Some(Rect::new(0.0, 0.0, width.into(), height.into()));
        self.filtered.clear();
    }

    pub(super) fn push_layer(&mut self, has_filter: bool) {
        self.filtered.push(has_filter || self.is_filtered());
    }

    pub(super) fn pop_layer(&mut self) {
        self.filtered.pop();
    }

    fn is_filtered(&self) -> bool {
        self.filtered.last().is_some_and(|filtered| *filtered)
    }

    /// The picture of a glyph for a font size in device pixels. `ems` is as for
    /// [`EmojiPicture::transform`].
    pub(super) fn get(
        &mut self,
        font: &PictureFont,
        glyph: u32,
        size: f32,
        ems: Affine,
    ) -> Emoji<'_> {
        let key = (font.key, glyph, size.to_bits());
        if let Some(surface) = self.surface.filter(|_| !self.is_filtered()) {
            let place = match self.entries.get(&key) {
                Some(entry) => entry.picture.as_ref().map(|picture| picture.place),
                None => font.find(glyph, size).map(|(_, place)| place),
            };
            // A picture moves by up to half a pixel to lie on whole ones.
            let shown = |place| ems.transform_rect_bbox(place).inflate(1.0, 1.0);
            if place.is_some_and(|place| !shown(place).overlaps(surface)) {
                return Emoji::Outside;
            }
        }
        let entry = self.entries.entry(key).or_insert_with(|| {
            let entry = Entry {
                picture: font.decode(glyph, size),
                paint: 0,
            };
            self.bytes += entry.bytes();
            entry
        });
        entry.paint = self.paint;
        entry.picture.as_ref().map_or(Emoji::Other, Emoji::Picture)
    }

    /// Call it after each paint. Past the limit only what that one showed stays.
    pub(super) fn end_paint(&mut self) {
        if self.bytes > MAX_BYTES {
            self.entries.retain(|_, entry| entry.paint == self.paint);
            self.bytes = self.entries.values().map(Entry::bytes).sum();
        }
        self.paint += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FACE: char = '😀';

    fn font() -> FontData {
        let font = include_bytes!("../../resources/test-fonts/NotoColorEmoji-digits.ttf");
        FontData::new(Blob::new(Arc::new(font.as_slice())), 0)
    }

    fn face(font: &PictureFont) -> u32 {
        font.font.charmap().map(FACE).unwrap().to_u32()
    }

    fn assert_place(place: Option<Rect>, expected: [f64; 4]) {
        let place = place.unwrap();
        let sides = [place.x0, place.y0, place.x1, place.y1];
        let close = |(side, expected): (&f64, &f64)| (side - expected).abs() < 1e-3;
        assert!(sides.iter().zip(&expected).all(close), "{sides:?}");
    }

    #[test]
    fn a_picture_stands_on_the_line() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let (_, place) = font.find(face(&font), 20.0).unwrap();
        // 136 by 128 pixels at 109 for an em, of which 101 are above the line.
        assert_place(Some(place), [0.0, -0.927, 1.248, 0.248]);
    }

    #[test]
    fn a_picture_placed_from_its_bottom_stands_on_the_line() {
        let glyph = BitmapGlyph {
            data: BitmapData::Png(&[]),
            bearing_x: 80.0,
            bearing_y: -40.0,
            inner_bearing_x: 16.0,
            inner_bearing_y: 8.0,
            ppem_x: 160.0,
            ppem_y: 160.0,
            advance: None,
            width: 160,
            height: 160,
            placement_origin: Origin::BottomLeft,
        };
        // A tenth of an em to the right and a twentieth down from the bearings in font units, then
        // a tenth to the right and a twentieth up from those in pixels.
        assert_place(place(&glyph, 800.0, false), [0.2, -1.0, 1.2, 0.0]);
        // An eighth down in place of the font units.
        assert_place(place(&glyph, 800.0, true), [0.1, -0.925, 1.1, 0.075]);
    }

    #[test]
    fn a_picture_is_decoded_once_for_a_size() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let face = face(&font);
        let mut pictures = EmojiPictures::default();
        let mut id = |size| match pictures.get(&font, face, size, Affine::IDENTITY) {
            Emoji::Picture(picture) => picture.image.data.id(),
            _ => panic!("no picture"),
        };
        let first = id(16.0);
        assert_eq!(id(16.0), first);
        assert_ne!(id(32.0), first);
    }

    #[test]
    fn a_picture_outside_of_the_surface_is_not_decoded() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let face = face(&font);
        let mut pictures = EmojiPictures::default();
        pictures.begin_paint(100, 50);
        let is_outside = |pictures: &mut EmojiPictures, x: f64, y: f64| {
            let ems = Affine::translate((x, y)) * Affine::scale(20.0);
            matches!(pictures.get(&font, face, 20.0, ems), Emoji::Outside)
        };
        // It reaches from 19 pixels above the line to 5 below, and 25 to the right.
        for (x, y) in [(10.0, 75.0), (10.0, -10.0), (-30.0, 20.0), (105.0, 20.0)] {
            assert!(is_outside(&mut pictures, x, y), "{x}, {y}");
        }
        assert!(pictures.entries.is_empty());
        for (x, y) in [
            (10.0, 20.0),
            (10.0, 65.0),
            (10.0, -3.0),
            (-20.0, 20.0),
            (95.0, 20.0),
        ] {
            assert!(!is_outside(&mut pictures, x, y), "{x}, {y}");
        }
        // Also once it is decoded.
        assert!(is_outside(&mut pictures, 10.0, 75.0));
    }

    #[test]
    fn a_picture_outside_of_the_surface_counts_in_a_layer_with_a_filter() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let face = face(&font);
        let mut pictures = EmojiPictures::default();
        pictures.begin_paint(100, 50);
        let below = Affine::translate((10.0, 75.0)) * Affine::scale(20.0);
        let is_outside = |pictures: &mut EmojiPictures| {
            matches!(pictures.get(&font, face, 20.0, below), Emoji::Outside)
        };
        pictures.push_layer(true);
        pictures.push_layer(false);
        assert!(!is_outside(&mut pictures));
        pictures.pop_layer();
        pictures.pop_layer();
        pictures.push_layer(false);
        assert!(is_outside(&mut pictures));
    }

    #[test]
    fn a_picture_has_the_pixels_the_device_shows() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let face = face(&font);
        let small = font.decode(face, 20.0).unwrap();
        assert!((20..=30).contains(&small.image.width));
        let at = Affine::translate((10.3, 40.4)) * Affine::scale(20.0);
        let [a, b, c, d, x, y] = small.transform(at).as_coeffs();
        assert_eq!(
            [a, b, c, d, x.fract(), y.fract()],
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        );
        // The font has it 136 pixels wide.
        let large = font.decode(face, 400.0).unwrap();
        assert_eq!(large.image.width, 136);
        let [a, ..] = large.transform(Affine::scale(400.0)).as_coeffs();
        assert!((3.0..5.0).contains(&a), "{a}");
    }

    #[test]
    fn pictures_no_longer_shown_go_past_the_limit() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let face = face(&font);
        let mut pictures = EmojiPictures::default();
        for size in 20..120 {
            pictures.get(&font, face, size as f32, Affine::IDENTITY);
            pictures.end_paint();
            assert!(pictures.bytes <= MAX_BYTES);
        }
        assert!(pictures.entries.len() > 5);
        assert!(pictures.entries.len() < 100);
    }
}
