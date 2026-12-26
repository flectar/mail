//! Emoji that a font keeps as pictures, as Noto Color Emoji does in its `CBDT` table and Apple
//! Color Emoji in `sbix`.
//!
//! vello_cpu leaves these out unless it is built with its `png` feature, and then it decodes the
//! picture of every emoji again in each paint. Here each is decoded and scaled once for a size.
//! Vello draws them itself on the GPU.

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
}

impl<'a> PictureFont<'a> {
    pub(super) fn new(data: &'a FontData) -> Option<Self> {
        let font = FontRef::from_index(data.data.as_ref(), data.index).ok()?;
        let strikes = font.bitmap_strikes();
        matches!(
            strikes.format(),
            Some(BitmapFormat::Sbix | BitmapFormat::Cbdt)
        )
        .then_some(Self {
            key: (data.data.id(), data.index),
            font,
            strikes,
        })
    }

    /// Where a picture goes, in ems from the glyph's origin with y down, as Skia has it:
    /// <https://github.com/google/skia/blob/61ac357e8e3338b90fb84983100d90768230797f/src/ports/SkTypeface_fontations.cpp#L664>
    fn place(&self, glyph: &BitmapGlyph) -> Option<Rect> {
        let units = f64::from(self.font.head().ok()?.units_per_em());
        let (across, down) = (f64::from(glyph.ppem_x), f64::from(glyph.ppem_y));
        let is_apples = self.strikes.format() == Some(BitmapFormat::Sbix)
            && self
                .font
                .localized_strings(StringId::POSTSCRIPT_NAME)
                .any(|name| name.chars().eq("AppleColorEmoji".chars()));
        // CoreText moves this one font down, which nothing in the font tells.
        // <https://github.com/harfbuzz/harfbuzz/issues/2679#issuecomment-1345595425>
        let outer = if is_apples {
            Vec2::new(0.0, 1.0 / 8.0)
        } else {
            Vec2::new(f64::from(glyph.bearing_x), -f64::from(glyph.bearing_y)) / units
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

    fn decode(&self, glyph: u32, size: f32) -> Option<EmojiPicture> {
        let glyph = GlyphId::new(glyph);
        if self.font.color_glyphs().get(glyph).is_some() {
            return None;
        }
        let glyph = self.strikes.glyph_for_size(Size::new(size), glyph)?;
        let BitmapData::Png(png) = glyph.data else {
            return None;
        };
        let place = self.place(&glyph)?;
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
            // Pixel on pixel, which keeps it sharp.
            return Affine::translate((ems * corner.to_point()).to_vec2().round());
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

/// The pictures of the last paints.
#[derive(Default)]
pub(super) struct EmojiPictures {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    paint: u64,
}

impl EmojiPictures {
    /// The picture of a glyph for a font size in device pixels.
    pub(super) fn get(
        &mut self,
        font: &PictureFont,
        glyph: u32,
        size: f32,
    ) -> Option<&EmojiPicture> {
        let key = (font.key, glyph, size.to_bits());
        let entry = self.entries.entry(key).or_insert_with(|| {
            let entry = Entry {
                picture: font.decode(glyph, size),
                paint: 0,
            };
            self.bytes += entry.bytes();
            entry
        });
        entry.paint = self.paint;
        entry.picture.as_ref()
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

    #[test]
    fn a_picture_is_decoded_once_for_a_size() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let face = font.font.charmap().map(FACE).unwrap().to_u32();
        let mut pictures = EmojiPictures::default();
        let mut id = |size| pictures.get(&font, face, size).unwrap().image.data.id();
        let first = id(16.0);
        assert_eq!(id(16.0), first);
        assert_ne!(id(32.0), first);
    }

    #[test]
    fn a_picture_has_the_pixels_the_device_shows() {
        let data = font();
        let font = PictureFont::new(&data).unwrap();
        let face = font.font.charmap().map(FACE).unwrap().to_u32();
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
        let face = font.font.charmap().map(FACE).unwrap().to_u32();
        let mut pictures = EmojiPictures::default();
        for size in 20..120 {
            pictures.get(&font, face, size as f32).unwrap();
            pictures.end_paint();
            assert!(pictures.bytes <= MAX_BYTES);
        }
        assert!(pictures.entries.len() > 5);
        assert!(pictures.entries.len() < 100);
    }
}
