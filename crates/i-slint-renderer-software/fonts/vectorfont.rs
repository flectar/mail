// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cspell:ignore COLR CBDT sbix

use core::hash::{BuildHasherDefault, Hasher};
use core::num::NonZeroU16;

use alloc::rc::Rc;
use alloc::vec::Vec;
use skrifa::MetadataProvider;

use crate::fixed::Fixed;
use crate::{PhysicalLength, TextLength};
use i_slint_common::sharedfontique::fontique;
use i_slint_core::graphics::{Rgba8Pixel, SharedPixelBuffer};
use i_slint_core::lengths::PhysicalPx;
use i_slint_core::textlayout::{Glyph, TextShaper};

use super::{RenderableVectorGlyph, VectorGlyphPixels};

// A length in font design space.
struct FontUnit;
type FontLength = euclid::Length<i32, FontUnit>;
type FontScaleFactor = euclid::Scale<f32, FontUnit, PhysicalPx>;

/// Number of horizontal sub-pixel positions a glyph can be placed at. The
/// shaper produces sub-pixel accurate pen positions, but glyph bitmaps live on
/// the integer pixel grid; rendering each glyph at the nearest 1/N pixel bin
/// (instead of snapping the pen to a whole pixel) keeps inter-glyph spacing
/// even. 4 bins (quarter-pixel) is enough to remove the visible unevenness at
/// UI text sizes while keeping the glyph cache small.
pub(crate) const SUBPIXEL_BIN_COUNT: i32 = 4;

/// Steps per physical pixel that a glyph stroke width is quantized to.
/// Quantizing keeps an animated `stroke-width` from filling the glyph cache with
/// one entry per frame.
const STROKE_WIDTH_STEPS_PER_PIXEL: f32 = 8.;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct StrokeWidth(NonZeroU16);

impl StrokeWidth {
    /// Rounds `physical_width` to the nearest step. Zero, negative, and `NaN` widths become
    /// the smallest step.
    pub fn from_physical(physical_width: f32) -> Self {
        let steps = (physical_width * STROKE_WIDTH_STEPS_PER_PIXEL).round() as u16;
        Self(NonZeroU16::new(steps).unwrap_or(NonZeroU16::MIN))
    }

    fn to_physical(self) -> f32 {
        self.0.get() as f32 / STROKE_WIDTH_STEPS_PER_PIXEL
    }
}

/// What all glyphs of a run have in common.
#[derive(Clone, Copy, PartialEq)]
struct GlyphKind {
    /// Font blob id.
    font_blob_id: u64,
    /// Hash of the normalized variation coordinates.
    coords_hash: u64,
    /// Font index within the blob.
    font_index: u32,
    /// Rendered pixel size.
    pixel_size: PhysicalLength,
    /// Outline stroke width; `None` for a filled glyph.
    stroke_width: Option<StrokeWidth>,
    /// Faux-italic skew angle in degrees, bit-cast for `PartialEq`; `None` when the font has
    /// (or doesn't need) a real italic/oblique face.
    skew_bits: Option<u32>,
    /// Whether a color glyph was asked for, where the font has one, and for a font with color
    /// layers the text's color, which layers drawn in the text's color use (`[0; 3]` otherwise).
    color: Option<[u8; 3]>,
}

/// A glyph of a kind at a place within a pixel, in one number: from the lowest bit up the
/// horizontal sub-pixel bin (8 bits), the glyph id (16) and the number of the kind (32).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphCacheKey(u64);

impl GlyphCacheKey {
    fn new(kind: u32, glyph_id: NonZeroU16, subpixel_bin: u8) -> Self {
        Self((kind as u64) << 24 | (glyph_id.get() as u64) << 8 | subpixel_bin as u64)
    }
}

/// Hashes a [`GlyphCacheKey`] with one multiplication. A text chooses nothing of the key but
/// 16-bit glyph ids, and the odd factor gives each its own hash, so none can make the table slow.
#[derive(Default)]
struct GlyphHasher(u64);

impl Hasher for GlyphHasher {
    fn write_u64(&mut self, key: u64) {
        let product = (self.0 ^ key).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        // The table takes its place from the low bits, and the high ones are mixed best.
        self.0 = product.rotate_left(32);
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(*byte as u64);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

struct RenderableGlyphWeightScale;

impl clru::WeightScale<GlyphCacheKey, RenderableVectorGlyph> for RenderableGlyphWeightScale {
    fn weight(&self, _: &GlyphCacheKey, value: &RenderableVectorGlyph) -> usize {
        value.byte_size()
    }
}

/// The kinds of glyphs that have a number. Glyphs of a kind that has lost its number aren't found
/// again, and leave the cache as the least recently used.
const MAX_KINDS: usize = 64;

struct GlyphCache {
    glyphs: clru::CLruCache<
        GlyphCacheKey,
        RenderableVectorGlyph,
        BuildHasherDefault<GlyphHasher>,
        RenderableGlyphWeightScale,
    >,
    /// The kinds with their numbers, the most recently used last.
    kinds: Vec<(GlyphKind, u32)>,
    next_kind: u32,
}

impl GlyphCache {
    fn new() -> Self {
        Self {
            glyphs: clru::CLruCache::with_config(
                clru::CLruCacheConfig::new(core::num::NonZeroUsize::new(1024 * 1024).unwrap())
                    .with_hasher(Default::default())
                    .with_scale(RenderableGlyphWeightScale),
            ),
            kinds: Vec::new(),
            next_kind: 0,
        }
    }

    /// The number of a kind, which is the same for as long as the kind is in use.
    fn kind_number(&mut self, kind: GlyphKind) -> u32 {
        if let Some(at) = self.kinds.iter().rposition(|(known, _)| *known == kind) {
            self.kinds[at..].rotate_left(1);
        } else {
            if self.kinds.len() == MAX_KINDS {
                self.kinds.remove(0);
            }
            self.kinds.push((kind, self.next_kind));
            self.next_kind = self.next_kind.wrapping_add(1);
        }
        self.kinds.last().unwrap().1
    }
}

i_slint_core::thread_local!(static GLYPH_CACHE: core::cell::RefCell<GlyphCache>  =
    core::cell::RefCell::new(GlyphCache::new())
);

/// Drops the rendered glyphs of this thread, and the cache's own storage with them.
pub(crate) fn clear_glyph_cache() {
    // A run that is being drawn keeps the number of its kind, so numbers go on from here.
    GLYPH_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let next_kind = cache.next_kind;
        *cache = GlyphCache { next_kind, ..GlyphCache::new() };
    });
}

struct VectorFontMetrics {
    ascender: TextLength,
    descender: TextLength,
    height: TextLength,
    x_height: TextLength,
    cap_height: TextLength,
}

pub struct VectorFont {
    font_index: u32,
    font_blob: fontique::Blob<u8>,
    swash_key: swash::CacheKey,
    swash_offset: u32,
    pixel_size: PhysicalLength,
    /// Worked out when it's first asked for. Drawing text doesn't need it.
    metrics: core::cell::OnceCell<VectorFontMetrics>,
    /// Normalized variation coordinates (F2Dot14, fvar axis order) for variable font rendering.
    normalized_coords: Vec<i16>,
    /// Hash of normalized_coords for use in the glyph cache key.
    coords_hash: u64,
    /// Faux-italic/faux-bold hints from fontique, applied at render time via
    /// [`with_synthesis`](Self::with_synthesis). Left at the default (no-op) for instances used
    /// only for shaping and metrics, where synthesis is irrelevant.
    synthesis: fontique::Synthesis,
}

fn hash_coords(coords: &[i16]) -> u64 {
    use core::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    coords.hash(&mut hasher);
    hasher.finish()
}

impl VectorFont {
    fn swash_font_ref(&self) -> swash::FontRef<'_> {
        swash::FontRef {
            data: self.font_blob.data(),
            offset: self.swash_offset,
            key: self.swash_key,
        }
    }

    pub fn new(
        font: fontique::QueryFont,
        swash_key: swash::CacheKey,
        swash_offset: u32,
        pixel_size: PhysicalLength,
    ) -> Self {
        Self::new_from_blob_and_index(font.blob, font.index, swash_key, swash_offset, pixel_size)
    }

    pub fn new_from_blob_and_index(
        font_blob: fontique::Blob<u8>,
        font_index: u32,
        swash_key: swash::CacheKey,
        swash_offset: u32,
        pixel_size: PhysicalLength,
    ) -> Self {
        Self::new_from_blob_and_index_with_coords(
            font_blob,
            font_index,
            swash_key,
            swash_offset,
            pixel_size,
            &[],
        )
    }

    pub fn new_from_blob_and_index_with_coords(
        font_blob: fontique::Blob<u8>,
        font_index: u32,
        swash_key: swash::CacheKey,
        swash_offset: u32,
        pixel_size: PhysicalLength,
        normalized_coords: &[i16],
    ) -> Self {
        Self {
            font_index,
            font_blob,
            swash_key,
            swash_offset,
            pixel_size,
            metrics: Default::default(),
            normalized_coords: normalized_coords.to_vec(),
            coords_hash: hash_coords(normalized_coords),
            synthesis: fontique::Synthesis::default(),
        }
    }

    fn metrics(&self) -> &VectorFontMetrics {
        self.metrics.get_or_init(|| {
            let face = skrifa::FontRef::from_index(self.font_blob.data(), self.font_index).unwrap();

            let skrifa_coords: Vec<skrifa::instance::NormalizedCoord> = self
                .normalized_coords
                .iter()
                .map(|&c| skrifa::instance::NormalizedCoord::from_bits(c))
                .collect();
            let location = skrifa::instance::LocationRef::new(&skrifa_coords);

            let metrics = face.metrics(skrifa::instance::Size::unscaled(), location);

            let ascender = FontLength::new(metrics.ascent as _);
            let descender = FontLength::new(metrics.descent as _);
            let height = FontLength::new((metrics.ascent - metrics.descent) as _);
            let x_height = FontLength::new(metrics.x_height.unwrap_or_default() as _);
            let cap_height = FontLength::new(metrics.cap_height.unwrap_or_default() as _);
            let units_per_em = metrics.units_per_em;
            let scale = FontScaleFactor::new(self.pixel_size.get() as f32 / units_per_em as f32);
            VectorFontMetrics {
                ascender: (ascender.cast() * scale).cast(),
                descender: (descender.cast() * scale).cast(),
                height: (height.cast() * scale).cast(),
                x_height: (x_height.cast() * scale).cast(),
                cap_height: (cap_height.cast() * scale).cast(),
            }
        })
    }

    /// Attaches fontique's synthesis suggestions (currently only faux-italic skew is applied,
    /// see [`glyph_run`](Self::glyph_run)) to use when rasterizing glyphs.
    /// Only meaningful for a font instance used to render (as opposed to shape) text, since
    /// synthesis changes the glyph outline, not its advance width.
    pub fn with_synthesis(mut self, synthesis: fontique::Synthesis) -> Self {
        self.synthesis = synthesis;
        self
    }

    /// Starts a run of glyphs. With `color` (the text's red, green and blue), a glyph the font
    /// draws in color (an emoji's layers or bitmap) comes back as [`VectorGlyphPixels::Color`],
    /// its layers that use the text's color drawn in `color`; otherwise, and for a stroke, it's
    /// the outline's coverage.
    pub fn glyph_run(
        &self,
        stroke_width: Option<StrokeWidth>,
        color: Option<[u8; 3]>,
    ) -> VectorGlyphRun<'_> {
        // A stroke is drawn from the outline, so color makes no difference to it. Only color
        // layers (a `COLR` table) can use the text's color: other glyphs keep one cache entry
        // whatever the text's color is.
        let color = color.filter(|_| stroke_width.is_none()).map(|rgb| {
            let has_layers = self.swash_font_ref().table(swash::tag_from_bytes(b"COLR")).is_some();
            if has_layers { rgb } else { [0; 3] }
        });
        let kind = GlyphKind {
            font_blob_id: self.font_blob.id(),
            coords_hash: self.coords_hash,
            font_index: self.font_index,
            pixel_size: self.pixel_size,
            stroke_width,
            skew_bits: self.synthesis.skew().map(f32::to_bits),
            color,
        };
        let number = GLYPH_CACHE.with(|cache| cache.borrow_mut().kind_number(kind));
        VectorGlyphRun { font: self, number, stroke_width, color }
    }
}

/// Glyphs of one font, size and style, as [`VectorFont::glyph_run`] starts them.
pub struct VectorGlyphRun<'a> {
    font: &'a VectorFont,
    /// The number of the run's [`GlyphKind`].
    number: u32,
    stroke_width: Option<StrokeWidth>,
    color: Option<[u8; 3]>,
}

impl VectorGlyphRun<'_> {
    /// The rendered glyph, from the cache if it's there.
    pub fn glyph(
        &self,
        glyph_id: NonZeroU16,
        subpixel_bin: u8,
        slint_context: &i_slint_core::SlintContext,
    ) -> Option<RenderableVectorGlyph> {
        let key = GlyphCacheKey::new(self.number, glyph_id, subpixel_bin);
        GLYPH_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if let Some(glyph) = cache.glyphs.get(&key) {
                return Some(glyph.clone());
            }
            let glyph = self.render(glyph_id, subpixel_bin, slint_context)?;
            cache.glyphs.put_with_weight(key, glyph.clone()).ok();
            Some(glyph)
        })
    }

    #[cold]
    fn render(
        &self,
        glyph_id: NonZeroU16,
        subpixel_bin: u8,
        slint_context: &i_slint_core::SlintContext,
    ) -> Option<RenderableVectorGlyph> {
        let Self { font, stroke_width, color, .. } = *self;
        let subpixel_offset_x = subpixel_bin as f32 / SUBPIXEL_BIN_COUNT as f32;

        let font_ref = font.swash_font_ref();
        let mut ctx = slint_context.swash_scale_context().borrow_mut();
        let mut scaler = ctx
            .builder(font_ref)
            .size(font.pixel_size.get() as f32)
            .normalized_coords(&font.normalized_coords)
            .build();
        // Faux italic, for fonts fontique picked as the closest match to an `italic`
        // request but that carry neither a true italic face nor an `ital`/`slnt`
        // variation axis (common for CJK fonts, see issue #10178). This transform runs
        // in the outline's own font-design space (Y-up: ascenders have larger Y), not
        // device pixels, so the sign that leans glyphs forward here is the opposite of
        // the device-space renderers -- verified by rendering both ways and comparing
        // which one actually leans right, not derived from a convention doc alone.
        let transform = font.synthesis.skew().map(|degrees| {
            swash::zeno::Transform::skew(
                swash::zeno::Angle::from_degrees(degrees),
                swash::zeno::Angle::ZERO,
            )
        });
        // Color first: the layers of a `COLR` font (version 0), then the bitmaps of a
        // `CBDT` or `sbix` font, scaled to the pixel size. A font without either, and a
        // stroke, gives the outline.
        use swash::scale::{Source, StrikeWith};
        let sources: &[Source] = if color.is_some() {
            &[Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline]
        } else {
            &[Source::Outline]
        };
        let mut render = swash::scale::Render::new(sources);
        render
            .format(swash::zeno::Format::Alpha)
            .offset(swash::zeno::Vector::new(subpixel_offset_x, 0.0))
            .transform(transform);
        if let Some([r, g, b]) = color {
            // Opaque: the text's alpha applies when the glyph is drawn.
            render.default_color([r, g, b, 255]);
        }
        if let Some(stroke_width) = stroke_width {
            let mut stroke = swash::zeno::Stroke::new(stroke_width.to_physical());
            // Matches the Skia and FemtoVG text stroke.
            stroke.join(swash::zeno::Join::Miter).miter_limit(10.).cap(swash::zeno::Cap::Butt);
            render.style(stroke);
        }
        let image = render.render(&mut scaler, glyph_id.get())?;

        let placement = image.placement;
        let pixels = match image.content {
            swash::scale::image::Content::Color => {
                let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    &image.data,
                    placement.width,
                    placement.height,
                );
                // Layers come composited over transparent, so premultiplied; bitmaps
                // are decoded from PNG with straight alpha.
                if matches!(image.source, Source::ColorBitmap(_)) {
                    for pixel in buffer.make_mut_slice() {
                        let alpha = pixel.a as u16;
                        pixel.r = ((pixel.r as u16 * alpha + 127) / 255) as u8;
                        pixel.g = ((pixel.g as u16 * alpha + 127) / 255) as u8;
                        pixel.b = ((pixel.b as u16 * alpha + 127) / 255) as u8;
                    }
                }
                VectorGlyphPixels::Color(Rc::new(buffer))
            }
            _ => VectorGlyphPixels::AlphaMap(image.data.into()),
        };

        Some(RenderableVectorGlyph {
            left: placement.left,
            bottom: placement.top - placement.height as i32,
            width: PhysicalLength::new(placement.width.try_into().unwrap()),
            height: PhysicalLength::new(placement.height.try_into().unwrap()),
            pixels,
        })
    }
}

impl TextShaper for VectorFont {
    type LengthPrimitive = i32;
    type Length = TextLength;
    fn shape_text<GlyphStorage: core::iter::Extend<Glyph<TextLength>>>(
        &self,
        text: &str,
        glyphs: &mut GlyphStorage,
    ) {
        let font_ref = self.swash_font_ref();
        let charmap = font_ref.charmap();
        let gm = font_ref.glyph_metrics(&[]);
        let metrics = font_ref.metrics(&[]);
        let scale = self.pixel_size.get() as f32 / metrics.units_per_em as f32;

        glyphs.extend(text.char_indices().map(|(byte_offset, char)| {
            let glyph_id = NonZeroU16::try_from(charmap.map(char)).ok();
            let x_advance = glyph_id.map_or_else(
                || self.pixel_size.get().into(),
                |id| (gm.advance_width(id.get()) * scale) as _,
            );

            Glyph {
                glyph_id,
                advance: TextLength::new(x_advance),
                text_byte_offset: byte_offset,
                ..Default::default()
            }
        }));
    }

    fn glyph_for_char(&self, ch: char) -> Option<Glyph<TextLength>> {
        let font_ref = self.swash_font_ref();
        let charmap = font_ref.charmap();
        let gm = font_ref.glyph_metrics(&[]);
        let metrics = font_ref.metrics(&[]);
        let scale = self.pixel_size.get() as f32 / metrics.units_per_em as f32;

        NonZeroU16::try_from(charmap.map(ch)).ok().map(|glyph_id| Glyph {
            glyph_id: Some(glyph_id),
            advance: TextLength::new((gm.advance_width(glyph_id.get()) * scale) as _),
            ..Default::default()
        })
    }
}

impl i_slint_core::textlayout::FontMetrics<TextLength> for VectorFont {
    fn ascent(&self) -> TextLength {
        self.metrics().ascender
    }

    fn height(&self) -> TextLength {
        self.metrics().height
    }

    fn descent(&self) -> TextLength {
        self.metrics().descender
    }

    fn x_height(&self) -> TextLength {
        self.metrics().x_height
    }

    fn cap_height(&self) -> TextLength {
        self.metrics().cap_height
    }
}

impl super::GlyphRenderer for VectorFont {
    fn render_glyph(
        &self,
        glyph_id: core::num::NonZeroU16,
        slint_context: &i_slint_core::SlintContext,
    ) -> Option<super::RenderableGlyph> {
        // A coverage map, like the bitmap fonts' glyphs this path also draws.
        self.glyph_run(None, None).glyph(glyph_id, 0, slint_context).and_then(|glyph| {
            let VectorGlyphPixels::AlphaMap(alpha_map) = glyph.pixels else { return None };
            Some(super::RenderableGlyph {
                x: Fixed::from_integer(glyph.left),
                y: Fixed::from_integer(glyph.bottom),
                width: glyph.width,
                height: glyph.height,
                alpha_map: alpha_map.into(),
                pixel_stride: glyph.width.get() as u16,
                sdf: false,
            })
        })
    }

    fn scale_delta(&self) -> super::Fixed<u16, 8> {
        super::Fixed::from_integer(1)
    }
}

#[cfg(test)]
fn test_kind(size: i16) -> GlyphKind {
    GlyphKind {
        font_blob_id: 1,
        coords_hash: 0,
        font_index: 0,
        pixel_size: PhysicalLength::new(size),
        stroke_width: None,
        skew_bits: None,
        color: Some([0; 3]),
    }
}

#[test]
fn kinds_in_use_keep_their_numbers() {
    let mut cache = GlyphCache::new();
    let used = cache.kind_number(test_kind(12));
    // As many more as a text with a different color for each word could make.
    let numbers: std::collections::HashSet<_> = (0..500)
        .map(|n| {
            let number =
                cache.kind_number(GlyphKind { color: Some([1, 0, n as u8]), ..test_kind(n) });
            assert_eq!(cache.kind_number(test_kind(12)), used);
            number
        })
        .collect();
    assert_eq!(numbers.len(), 500);
    assert!(!numbers.contains(&used));
    assert_eq!(cache.kinds.len(), MAX_KINDS);
}

#[test]
fn glyphs_have_their_own_hashes() {
    use core::hash::BuildHasher;
    let hasher = BuildHasherDefault::<GlyphHasher>::default();
    let mut hashes = std::collections::HashSet::new();
    // How many glyphs share a place in a table of 65536, all glyphs of a font at once.
    let mut places = std::vec![0u8; 1 << 16];
    for glyph in 1..=u16::MAX {
        let hash = hasher.hash_one(GlyphCacheKey::new(7, NonZeroU16::new(glyph).unwrap(), 1));
        assert!(hashes.insert(hash));
        places[hash as u16 as usize] += 1;
    }
    assert!(places.iter().all(|glyphs| *glyphs < 8));
}

#[test]
fn a_kept_glyph_is_small() {
    assert!(size_of::<(GlyphCacheKey, RenderableVectorGlyph)>() <= 40);
}
