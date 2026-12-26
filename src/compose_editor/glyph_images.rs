//! The glyphs of a message being written, as pictures. swash draws them, but not the colors of a
//! font in version 1 of the `COLR` table, as some Linux systems have for emoji: it knows the
//! layers of version 0 alone, and such a glyph often has no outline of its own, so nothing would
//! show (#1388). The reader's renderer draws those.

use anyrender::{ImageRenderer, PaintScene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use cosmic_text::{
    CacheKey, CacheKeyFlags, Color, Font, FontSystem, Placement, SwashCache, SwashContent,
    SwashImage, fontdb,
    skrifa::{
        self, GlyphId, MetadataProvider,
        color::{Brush, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode},
        instance::{LocationRef, Size},
        raw::TableProvider,
    },
};
use kurbo::Affine;
use std::collections::HashMap;

/// The palette entry that stands for the color of the text.
/// <https://learn.microsoft.com/typography/opentype/spec/colr>
const TEXT_COLOR: u16 = 0xffff;
/// The widest or highest a glyph is drawn, in pixels.
const MAX_SIDE: f32 = 2048.0;

/// Draws glyphs and keeps their pictures.
pub(super) struct GlyphImages {
    swash: SwashCache,
    /// Whether a font has glyphs in version 1 of the `COLR` table.
    fonts: HashMap<fontdb::ID, bool>,
    /// What each glyph of those fonts takes to draw.
    glyphs: HashMap<(fontdb::ID, u16), Drawn>,
    /// Their pictures, each with the color of the text when it shows in it.
    colored: HashMap<(CacheKey, Option<u32>), Option<SwashImage>>,
}

impl Default for GlyphImages {
    fn default() -> Self {
        Self {
            swash: SwashCache::new(),
            fonts: HashMap::new(),
            glyphs: HashMap::new(),
            colored: HashMap::new(),
        }
    }
}

/// Who draws a glyph.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Drawn {
    BySwash,
    /// It has colors swash doesn't know, and `with_text_color` that of the text among them.
    InColors {
        with_text_color: bool,
    },
}

impl GlyphImages {
    /// The picture of the glyph `key` names, for text in `color`.
    pub(super) fn get(
        &mut self,
        fonts: &mut FontSystem,
        key: CacheKey,
        color: Color,
    ) -> Option<&SwashImage> {
        let Drawn::InColors { with_text_color } = self.drawn(fonts, key) else {
            return self.swash.get_image(fonts, key).as_ref();
        };
        let color = if with_text_color {
            color
        } else {
            Color::rgb(0, 0, 0)
        };
        self.colored
            .entry((key, with_text_color.then_some(color.0)))
            .or_insert_with(|| {
                let font = fonts.get_font(key.font_id, key.font_weight)?;
                // Nothing to show is better than a message that can't be written.
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| draw(&font, key, color)))
                    .unwrap_or_default()
            })
            .as_ref()
    }

    fn drawn(&mut self, fonts: &mut FontSystem, key: CacheKey) -> Drawn {
        let has_colors = *self.fonts.entry(key.font_id).or_insert_with(|| {
            fonts
                .get_font(key.font_id, key.font_weight)
                .and_then(|font| {
                    let font = font.as_peniko();
                    let font = skrifa::FontRef::from_index(font.data.data(), font.index).ok()?;
                    Some(font.colr().ok()?.version() >= 1 && font.cpal().is_ok())
                })
                .unwrap_or_default()
        });
        if !has_colors {
            return Drawn::BySwash;
        }
        if let Some(drawn) = self.glyphs.get(&(key.font_id, key.glyph_id)) {
            return *drawn;
        }
        let drawn = (|| {
            let font = fonts.get_font(key.font_id, key.font_weight)?.as_peniko();
            let font = skrifa::FontRef::from_index(font.data.data(), font.index).ok()?;
            let glyph = GlyphId::from(key.glyph_id);
            // One with layers of version 0 too stays as swash draws it.
            let colors = font.color_glyphs();
            if colors
                .get_with_format(glyph, ColorGlyphFormat::ColrV0)
                .is_some()
            {
                return None;
            }
            let glyph = colors.get_with_format(glyph, ColorGlyphFormat::ColrV1)?;
            let mut used = TextColorUse(false);
            // As when it's drawn, a glyph can't take the message with it.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                glyph.paint(LocationRef::default(), &mut used).is_ok()
            }))
            .unwrap_or_default()
            .then_some(())?;
            Some(Drawn::InColors {
                with_text_color: used.0,
            })
        })()
        .unwrap_or(Drawn::BySwash);
        self.glyphs.insert((key.font_id, key.glyph_id), drawn);
        drawn
    }
}

/// Finds out whether a glyph shows the color of the text.
struct TextColorUse(bool);

impl ColorPainter for TextColorUse {
    fn push_transform(&mut self, _: skrifa::color::Transform) {}
    fn pop_transform(&mut self) {}
    fn push_clip_glyph(&mut self, _: GlyphId) {}
    fn push_clip_box(&mut self, _: skrifa::raw::types::BoundingBox<f32>) {}
    fn pop_clip(&mut self) {}
    fn push_layer(&mut self, _: CompositeMode) {}

    fn fill(&mut self, brush: Brush<'_>) {
        let in_stops =
            |stops: &[ColorStop]| stops.iter().any(|stop| stop.palette_index == TEXT_COLOR);
        self.0 |= match brush {
            Brush::Solid { palette_index, .. } => palette_index == TEXT_COLOR,
            Brush::LinearGradient { color_stops, .. }
            | Brush::RadialGradient { color_stops, .. }
            | Brush::SweepGradient { color_stops, .. } => in_stops(color_stops),
        };
    }
}

/// Draws a glyph with its colors, cut to what shows.
fn draw(font: &Font, key: CacheKey, color: Color) -> Option<SwashImage> {
    let size = f32::from_bits(key.font_size_bits);
    let data = font.as_peniko();
    let bounds = skrifa::FontRef::from_index(data.data.data(), data.index)
        .ok()?
        .color_glyphs()
        .get_with_format(GlyphId::from(key.glyph_id), ColorGlyphFormat::ColrV1)?
        .bounding_box(LocationRef::default(), Size::new(size));
    // A glyph doesn't have to say how large it is. Few reach further than this.
    let (left, bottom, right, top) = match bounds {
        Some(bounds) => (bounds.x_min, bounds.y_min, bounds.x_max, bounds.y_max),
        None => (-size, -size, 2.0 * size, 2.0 * size),
    };
    let slant = if key.flags.contains(CacheKeyFlags::FAKE_ITALIC) {
        f64::from(14.0_f32).to_radians().tan()
    } else {
        0.0
    };
    let lean = |y: f32| y * slant as f32;
    // Room for the slant, the part of a pixel the glyph is moved by, and smooth edges.
    let left = (left + lean(bottom).min(lean(top)).min(0.0)).floor() - 2.0;
    let right = (right + lean(bottom).max(lean(top)).max(0.0)).ceil() + 2.0;
    let (bottom, top) = (bottom.floor() - 2.0, top.ceil() + 2.0);
    let (width, height) = (right - left, top - bottom);
    if !(1.0..=MAX_SIDE).contains(&width) || !(1.0..=MAX_SIDE).contains(&height) {
        return None;
    }
    let (width, height) = (width as u32, height as u32);
    let mut pixels = vec![0; width as usize * height as usize * 4];
    let place = Affine::translate((
        f64::from(key.x_bin.as_float() - left),
        f64::from(top - key.y_bin.as_float()),
    )) * Affine::skew(-slant, 0.0);
    VelloCpuImageRenderer::new(width, height).render(
        |scene| {
            scene.draw_glyphs(
                &data,
                size,
                false,
                &[],
                kurbo::Vec2::ZERO,
                peniko::Fill::NonZero,
                peniko::Color::from_rgba8(color.r(), color.g(), color.b(), color.a()),
                1.0,
                place,
                None,
                std::iter::once(anyrender::Glyph {
                    id: u32::from(key.glyph_id),
                    x: 0.0,
                    y: 0.0,
                }),
            );
        },
        &mut pixels,
    );
    cut_to_shown(&pixels, width, left as i32, top as i32)
}

/// `pixels`, premultiplied RGBA in rows of `width`, as an image of the part that shows, whose
/// colors aren't multiplied, as swash gives them. `left` and `top` are where they start from
/// the glyph's origin.
fn cut_to_shown(pixels: &[u8], width: u32, left: i32, top: i32) -> Option<SwashImage> {
    let row_bytes = width as usize * 4;
    let shows = |pixel: &[u8]| pixel[3] != 0;
    let (mut first, mut last) = (usize::MAX, 0);
    let (mut start, mut end) = (usize::MAX, 0);
    for (y, row) in pixels.chunks_exact(row_bytes).enumerate() {
        let mut row = row.as_chunks::<4>().0.iter();
        let Some(x) = row.position(|pixel| shows(pixel)) else {
            continue;
        };
        let until = row
            .rposition(|pixel| shows(pixel))
            .map_or(x + 1, |after| x + after + 2);
        (first, last) = (first.min(y), y + 1);
        (start, end) = (start.min(x), end.max(until));
    }
    if first >= last {
        return None;
    }
    let mut data = Vec::with_capacity((last - first) * (end - start) * 4);
    for row in pixels.chunks_exact(row_bytes).take(last).skip(first) {
        for &[red, green, blue, alpha] in row[start * 4..end * 4].as_chunks::<4>().0 {
            let whole = |channel: u8| {
                (u32::from(channel) * 255 + u32::from(alpha) / 2)
                    .checked_div(u32::from(alpha))
                    .unwrap_or_default()
                    .min(255) as u8
            };
            data.extend([whole(red), whole(green), whole(blue), alpha]);
        }
    }
    Some(SwashImage {
        content: SwashContent::Color,
        placement: Placement {
            left: left + start as i32,
            top: top - first as i32,
            width: (end - start) as u32,
            height: (last - first) as u32,
        },
        data,
        ..SwashImage::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::{Attrs, Buffer, Family, Metrics, Shaping};
    use std::sync::Arc;

    const EMOJI: &[u8] = include_bytes!("../../resources/test-fonts/NotoColorEmoji-COLRv1.ttf");

    fn fonts() -> FontSystem {
        let mut db = fontdb::Database::new();
        db.load_font_source(fontdb::Source::Binary(Arc::new(EMOJI)));
        FontSystem::new_with_locale_and_db("en-US".into(), db)
    }

    /// The glyph `text` has at `size` pixels.
    fn key(fonts: &mut FontSystem, text: &str, size: f32) -> CacheKey {
        let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.5));
        let attrs = Attrs::new().family(Family::Name("Noto Color Emoji"));
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let run = buffer.layout_runs().next().unwrap();
        assert_eq!(run.glyphs.len(), 1, "{text} is one glyph");
        run.glyphs[0].physical((0.0, 0.0), 1.0).cache_key
    }

    fn average(image: &SwashImage) -> [u32; 3] {
        let solid = image.data.as_chunks::<4>().0.iter().filter(|p| p[3] > 200);
        let count = solid.clone().count().max(1) as u32;
        std::array::from_fn(|channel| {
            solid.clone().map(|p| u32::from(p[channel])).sum::<u32>() / count
        })
    }

    #[test]
    fn a_colrv1_emoji_shows_in_its_colors() {
        let mut fonts = fonts();
        for size in [16.0, 40.0] {
            let face = key(&mut fonts, "😀", size);
            // What made it invisible.
            let by_swash = SwashCache::new().get_image_uncached(&mut fonts, face);
            assert!(by_swash.is_none_or(|image| image.data.iter().all(|byte| *byte == 0)));

            let mut images = GlyphImages::default();
            let image = images
                .get(&mut fonts, face, Color::rgb(0, 0, 0))
                .expect("a picture of the emoji");
            assert_eq!(image.content, SwashContent::Color);
            let Placement {
                left,
                top,
                width,
                height,
            } = image.placement;
            assert_eq!(image.data.len(), (width * height * 4) as usize);
            // About as large as the text, and standing on its line.
            let sides = size * 0.9..size * 1.4;
            assert!(sides.contains(&(width as f32)), "{width} at {size}");
            assert!(sides.contains(&(height as f32)), "{height} at {size}");
            assert!((-2..=size as i32 / 4).contains(&left), "{left} at {size}");
            assert!(top > 0 && top as u32 <= height, "{top} at {size}");
            let [red, green, blue] = average(image);
            assert!(
                red > 200 && green > 140 && blue < 130,
                "{red} {green} {blue}"
            );
        }
    }

    #[test]
    fn joined_emoji_are_one_picture() {
        let mut fonts = fonts();
        let joined = key(&mut fonts, "👩\u{200d}💻", 32.0);
        let woman = key(&mut fonts, "👩", 32.0);
        assert_ne!(joined.glyph_id, woman.glyph_id);
        let mut images = GlyphImages::default();
        let black = Color::rgb(0, 0, 0);
        assert!(images.get(&mut fonts, joined, black).is_some());
    }

    /// The heart of the test font has the color of the text.
    #[test]
    fn a_glyph_in_the_color_of_the_text_follows_it() {
        let mut fonts = fonts();
        let heart = key(&mut fonts, "❤", 40.0);
        let face = key(&mut fonts, "😀", 40.0);
        let mut images = GlyphImages::default();
        for (color, expected) in [
            (Color::rgb(250, 10, 10), [250, 10, 10]),
            (Color::rgb(10, 10, 250), [10, 10, 250]),
            (Color::rgb(250, 10, 10), [250, 10, 10]),
        ] {
            let shown = average(images.get(&mut fonts, heart, color).unwrap());
            for (shown, expected) in shown.into_iter().zip(expected) {
                assert!(shown.abs_diff(expected) < 8, "{shown} for {expected}");
            }
            images.get(&mut fonts, face, color).unwrap();
        }
        // Two hearts, and one face for every color of text.
        assert_eq!(images.colored.len(), 3);
    }

    #[test]
    fn a_slanted_emoji_leans_and_stays_whole() {
        let mut fonts = fonts();
        let upright = key(&mut fonts, "😀", 40.0);
        let slanted = CacheKey {
            flags: upright.flags | CacheKeyFlags::FAKE_ITALIC,
            ..upright
        };
        let mut images = GlyphImages::default();
        let black = Color::rgb(0, 0, 0);
        let ink = |image: &SwashImage| {
            image
                .data
                .iter()
                .skip(3)
                .step_by(4)
                .map(|a| u32::from(*a))
                .sum::<u32>()
                / 255
        };
        let before = ink(images.get(&mut fonts, upright, black).unwrap());
        let after = ink(images.get(&mut fonts, slanted, black).unwrap());
        assert!(before.abs_diff(after) < before / 20, "{before} and {after}");
    }
}
