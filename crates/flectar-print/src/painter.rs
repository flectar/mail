//! Hands what the reader draws to the PDF writer, with text as text.

use anyrender::filters::{FilterEffect, color_transformation::ColorMatrix};
use anyrender::{Filter, Glyph, NormalizedCoord, Paint, PaintRef, PaintScene, RenderContext};
use blitz_paint::{KeepsText, RunText};
use krilla::color::rgb;
use krilla::geom::{Path, PathBuilder, Point, Size, Transform};
use krilla::image::Image;
use krilla::num::NormalizedF32;
use krilla::paint::{
    Fill as PdfFill, FillRule, LineCap, LineJoin, LinearGradient, Pattern, RadialGradient,
    SpreadMethod, Stop, Stroke as PdfStroke, StrokeDash, SweepGradient,
};
use krilla::surface::Surface;
use krilla::text::{Font, GlyphId, KrillaGlyph, Tag};
use kurbo::{Affine, Cap, Join, PathEl, Rect, Shape, Stroke};
use peniko::{
    BlendMode, Color, Compose, Extend, Fill, FontData, Gradient, GradientKind, ImageAlphaType,
    ImageBrushRef, ImageData, ImageFormat, Mix, StyleRef,
};
use skrifa::{FontRef, MetadataProvider as _};
use std::{any::Any, collections::HashMap, sync::Arc};

/// The fonts and pictures of a document. Each goes into the file once,
/// whatever number of pages shows it.
pub(crate) struct Resources {
    fonts: HashMap<(u64, u32, Vec<NormalizedCoord>), Option<Font>>,
    images: HashMap<u64, Option<Image>>,
    /// How much is drawn on all pages, and how much may be. A box is drawn on
    /// each page it reaches, and the PDF writer keeps all of it until the end.
    drawn: usize,
    most_drawn: usize,
}

impl Resources {
    pub(crate) fn new(most_drawn: usize) -> Self {
        Self {
            fonts: HashMap::new(),
            images: HashMap::new(),
            drawn: 0,
            most_drawn,
        }
    }

    /// Counts one more shape, clip or run of text, and says whether it may
    /// still be drawn.
    fn has_room(&mut self) -> bool {
        self.drawn += 1;
        !self.is_over()
    }

    /// Whether something was left out because there was too much.
    pub(crate) fn is_over(&self) -> bool {
        self.drawn > self.most_drawn
    }

    fn font(&mut self, font: &FontData, coords: &[NormalizedCoord]) -> Option<Font> {
        self.fonts
            .entry((font.data.id(), font.index, coords.to_vec()))
            .or_insert_with(|| {
                let data: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(font.data.clone());
                let axes = axis_values(font, coords);
                Font::new_variable(data.into(), font.index, &axes)
            })
            .clone()
    }

    fn image(&mut self, image: &ImageData) -> Option<Image> {
        self.images
            .entry(image.data.id())
            .or_insert_with(|| pdf_image(image))
            .clone()
    }
}

/// Where on a variable font's axes `coords` are. The reader has them as the
/// font does internally, and the PDF writer wants them as CSS writes them.
fn axis_values(font: &FontData, coords: &[NormalizedCoord]) -> Vec<(Tag, f32)> {
    if coords.iter().all(|coord| *coord == 0) {
        return Vec::new();
    }
    let Ok(font) = FontRef::from_index(font.data.as_ref(), font.index) else {
        return Vec::new();
    };
    let axes = font.axes();
    axes.iter()
        .zip(coords)
        .filter(|(_, coord)| **coord != 0)
        .map(|(axis, coord)| {
            // A font bends its axes with a table that has no way back, but
            // they always rise.
            let (mut low, mut high) = (axis.min_value(), axis.max_value());
            for _ in 0..24 {
                let middle = (low + high) / 2.0;
                let there = axes.location([(axis.tag(), middle)]);
                if there.coords()[axis.index()].to_bits() < *coord {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            (Tag::new(&axis.tag().to_be_bytes()), high)
        })
        .collect()
}

fn pdf_image(image: &ImageData) -> Option<Image> {
    let mut pixels = image.data.data().to_vec();
    if pixels.len() != image.width as usize * image.height as usize * 4 || pixels.is_empty() {
        return None;
    }
    let swapped = match image.format {
        ImageFormat::Rgba8 => false,
        ImageFormat::Bgra8 => true,
        _ => return None,
    };
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if swapped {
            pixel.swap(0, 2);
        }
        let alpha = u32::from(pixel[3]);
        if image.alpha_type == ImageAlphaType::AlphaPremultiplied && alpha != 0 && alpha != 255 {
            for color in &mut pixel[..3] {
                *color = ((u32::from(*color) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Some(Image::from_rgba8(pixels, image.width, image.height))
}

/// One page as the reader's scene.
pub(crate) struct PageScene<'p, 's> {
    surface: &'p mut Surface<'s>,
    resources: &'p mut Resources,
    text: KeepsText,
    /// How far down the page goes.
    height: f64,
    /// Whether light text is darkened.
    on_white: bool,
    /// How much each open layer has pushed, or `None` for one that isn't drawn.
    layers: Vec<Option<usize>>,
    /// Whether there is anything to see on the page.
    drawn: bool,
}

impl<'p, 's> PageScene<'p, 's> {
    /// Nothing is drawn outside of `width` and `height`.
    pub(crate) fn new(
        surface: &'p mut Surface<'s>,
        resources: &'p mut Resources,
        (width, height): (f32, f32),
        on_white: bool,
    ) -> Self {
        let mut scene = Self {
            surface,
            resources,
            text: KeepsText::default(),
            height: f64::from(height),
            on_white,
            layers: Vec::new(),
            drawn: false,
        };
        let page = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
        scene.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &page);
        scene
    }

    /// Whether there was anything to draw that shows on white paper.
    pub(crate) fn finish(mut self) -> bool {
        while !self.layers.is_empty() {
            self.pop_layer();
        }
        self.drawn
    }

    /// Whether a shape is on this page. One that only touches the edge belongs
    /// to the next page or the one before, and would leave a hairline here.
    fn is_here(&self, place: Option<Rect>) -> bool {
        let Some(place) = place else {
            return false;
        };
        let before = place.y1 <= 0.0 || (place.y0 < 0.0 && place.y1 < 1.0);
        let after =
            place.y0 >= self.height || (place.y1 > self.height && place.y0 > self.height - 1.0);
        !before && !after
    }

    /// Whether to draw a shape, which is noted if it shows on white paper.
    fn note(&mut self, brush: &PaintRef<'_>, place: Option<Rect>) -> bool {
        let white =
            matches!(brush, Paint::Solid(color) if color.to_rgba8().to_u8_array()[..3] == [255; 3]);
        let here = self.is_here(place) && self.resources.has_room();
        self.drawn |= here && !white;
        here
    }
}

/// Smaller text is left out, in pixels. Nobody sees it, and the PDF writer
/// divides by its size.
const SMALLEST_TEXT: f32 = 0.01;

/// Farther than any page goes, and near enough that the PDF writer's sums and
/// products stay within an f32. It panics where they don't.
const FAR: f64 = 1e9;

/// Where `bounds` are on the page, unless that is too far to be written.
fn placed(transform: Affine, bounds: Rect) -> Option<Rect> {
    let near = |values: &[f64]| values.iter().all(|value| value.abs() <= FAR);
    let edges = |rect: Rect| [rect.x0, rect.y0, rect.x1, rect.y1];
    let place = transform.transform_rect_bbox(bounds);
    (near(&transform.as_coeffs()) && near(&edges(bounds)) && near(&edges(place))).then_some(place)
}

/// How much `filter` lets through, as far as that is all it does.
fn filter_opacity(filter: &Filter) -> f32 {
    let nodes = filter.nodes().iter();
    nodes
        .filter_map(|node| match &node.effect {
            FilterEffect::ColorMatrix(matrix) if *matrix == ColorMatrix::opacity(matrix.0[18]) => {
                Some(matrix.0[18])
            }
            _ => None,
        })
        .product()
}

fn unit(value: f32) -> NormalizedF32 {
    NormalizedF32::new(value.clamp(0.0, 1.0)).unwrap_or(NormalizedF32::ONE)
}

fn matrix(transform: Affine) -> Transform {
    let [a, b, c, d, e, f] = transform.as_coeffs().map(|value| value as f32);
    Transform::from_row(a, b, c, d, e, f)
}

/// Text that is too light for white paper, darkened as WebKit does when it
/// prints without backgrounds (`PaintTextStyle.cpp` and `Color::darkened`).
fn legible_on_white(color: Color) -> Color {
    let [red, green, blue, alpha] = color.components;
    let linear = |part: f32| match part {
        part if part <= 0.04045 => part / 12.92,
        part => ((part + 0.055) / 1.055).powf(2.4),
    };
    let luminance = 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue);
    // The contrast that WCAG 2.0 asks for.
    if 1.05 / (luminance + 0.05) >= 4.5 {
        return color;
    }
    let lightest = red.max(green).max(blue);
    let darker = ((lightest - 0.33) / lightest).max(0.0);
    // WebKit keeps a constant for white.
    let darker = if [red, green, blue] == [1.0; 3] {
        0.33
    } else {
        darker
    };
    Color::new([red * darker, green * darker, blue * darker, alpha])
}

fn color(color: Color) -> (rgb::Color, NormalizedF32) {
    let [r, g, b, _] = color.to_rgba8().to_u8_array();
    (rgb::Color::new(r, g, b), unit(color.components[3]))
}

fn rule(fill: Fill) -> FillRule {
    match fill {
        Fill::NonZero => FillRule::NonZero,
        Fill::EvenOdd => FillRule::EvenOdd,
    }
}

fn spread(extend: Extend) -> SpreadMethod {
    match extend {
        Extend::Pad => SpreadMethod::Pad,
        Extend::Repeat => SpreadMethod::Repeat,
        Extend::Reflect => SpreadMethod::Reflect,
    }
}

fn path(shape: &impl Shape) -> Option<Path> {
    let mut path = PathBuilder::new();
    for element in shape.path_elements(0.05) {
        let xy = |p: kurbo::Point| (p.x as f32, p.y as f32);
        match element {
            PathEl::MoveTo(p) => {
                let (x, y) = xy(p);
                path.move_to(x, y);
            }
            PathEl::LineTo(p) => {
                let (x, y) = xy(p);
                path.line_to(x, y);
            }
            PathEl::QuadTo(a, b) => {
                let ((ax, ay), (bx, by)) = (xy(a), xy(b));
                path.quad_to(ax, ay, bx, by);
            }
            PathEl::CurveTo(a, b, c) => {
                let ((ax, ay), (bx, by), (cx, cy)) = (xy(a), xy(b), xy(c));
                path.cubic_to(ax, ay, bx, by, cx, cy);
            }
            PathEl::ClosePath => path.close(),
        }
    }
    path.finish()
}

/// None for a gradient without an extent, which the PDF writer can't write.
fn gradient(gradient: &Gradient, transform: Affine) -> Option<krilla::paint::Paint> {
    let bounds = match gradient.kind {
        GradientKind::Linear(line) if line.start == line.end => return None,
        GradientKind::Linear(line) => Rect::from_points(line.start, line.end),
        GradientKind::Radial(circles) => {
            Rect::from_points(circles.start_center, circles.end_center)
                .inflate(circles.end_radius.into(), circles.end_radius.into())
        }
        GradientKind::Sweep(sweep) => Rect::from_points(sweep.center, sweep.center),
    };
    placed(transform, bounds).filter(|_| transform.determinant().abs() > 1e-9)?;
    let transform = matrix(transform);
    let spread_method = spread(gradient.extend);
    let stops = gradient
        .stops
        .iter()
        .map(|stop| {
            let (color, opacity) = color(stop.color.to_alpha_color());
            Stop {
                offset: unit(stop.offset),
                color: color.into(),
                opacity,
            }
        })
        .collect();
    Some(match gradient.kind {
        GradientKind::Linear(line) => LinearGradient {
            x1: line.start.x as f32,
            y1: line.start.y as f32,
            x2: line.end.x as f32,
            y2: line.end.y as f32,
            transform,
            spread_method,
            stops,
            anti_alias: false,
        }
        .into(),
        GradientKind::Radial(circles) => RadialGradient {
            fx: circles.start_center.x as f32,
            fy: circles.start_center.y as f32,
            fr: circles.start_radius,
            cx: circles.end_center.x as f32,
            cy: circles.end_center.y as f32,
            cr: circles.end_radius,
            transform,
            spread_method,
            stops,
            anti_alias: false,
        }
        .into(),
        GradientKind::Sweep(sweep) => SweepGradient {
            cx: sweep.center.x as f32,
            cy: sweep.center.y as f32,
            start_angle: sweep.start_angle.to_degrees(),
            end_angle: sweep.end_angle.to_degrees(),
            transform,
            spread_method,
            stops,
            anti_alias: false,
        }
        .into(),
    })
}

impl PageScene<'_, '_> {
    fn hidden(&self) -> bool {
        self.layers.iter().any(Option::is_none)
    }

    /// The colour or gradient of `brush` and how opaque it is. Pictures are
    /// drawn by [`Self::draw_picture`].
    fn paint(
        &self,
        brush: &PaintRef<'_>,
        brush_transform: Affine,
    ) -> Option<(krilla::paint::Paint, NormalizedF32)> {
        match brush {
            Paint::Solid(solid) => {
                let (color, opacity) = color(*solid);
                (opacity.get() > 0.0).then(|| (color.into(), opacity))
            }
            Paint::Gradient(brush) => Some((gradient(brush, brush_transform)?, NormalizedF32::ONE)),
            Paint::Image(_) | Paint::Resource(_) | Paint::Custom(_) => None,
        }
    }

    fn draw_picture(&mut self, brush: ImageBrushRef<'_>, brush_transform: Affine, shape: &Path) {
        let Some(image) = self.resources.image(brush.image) else {
            return;
        };
        let (width, height) = (brush.image.width as f32, brush.image.height as f32);
        let Some(size) = Size::from_wh(width, height) else {
            return;
        };
        self.surface.push_opacity(unit(brush.sampler.alpha));
        if [brush.sampler.x_extend, brush.sampler.y_extend] == [Extend::Pad, Extend::Pad] {
            self.surface.push_clip_path(shape, &FillRule::NonZero);
            self.surface.push_transform(&matrix(brush_transform));
            self.surface.draw_image(image, size);
            self.surface.pop();
            self.surface.pop();
        } else {
            let mut tile = self.surface.stream_builder();
            let mut surface = tile.surface();
            surface.draw_image(image, size);
            surface.finish();
            let stream = tile.finish();
            self.surface.set_stroke(None);
            self.surface.set_fill(Some(PdfFill {
                paint: Pattern {
                    stream,
                    transform: matrix(brush_transform),
                    width,
                    height,
                }
                .into(),
                ..PdfFill::default()
            }));
            self.surface.draw_path(shape);
        }
        self.surface.pop();
    }
}

impl RenderContext for PageScene<'_, '_> {
    fn renderer_specific_context(&self) -> Option<Box<dyn Any>> {
        Some(Box::new(self.text.clone()))
    }
}

impl PaintScene for PageScene<'_, '_> {
    fn reset(&mut self) {}

    /// Of the filters only the opacity is applied. A picture that is grey on the
    /// screen prints in colour. Nor are masks, whose content prints whole.
    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<Arc<Filter>>,
        _backdrop_filter: Option<Arc<Filter>>,
    ) {
        let blend = blend.into();
        let alpha = alpha * filter.map_or(1.0, |filter| filter_opacity(&filter));
        if blend.compose != Compose::SrcOver || alpha <= 0.0 {
            self.layers.push(None);
            return;
        }
        self.push_clip_layer(fill, transform, clip);
        if let Some(Some(pushed)) = self.layers.last_mut() {
            *pushed += 2;
            self.surface.push_blend_mode(blend_mode(blend.mix));
            self.surface.push_opacity(unit(alpha));
        }
    }

    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        let place = placed(transform, clip.bounding_box());
        let open = self.is_here(place) && place.is_some_and(|place| !place.is_zero_area());
        let open = open && self.resources.has_room();
        let clip = path(clip)
            .filter(|_| open)
            .and_then(|clip| clip.transform(matrix(transform)));
        // An empty clip shows nothing.
        self.layers.push(clip.map(|clip| {
            self.surface.push_clip_path(&clip, &rule(fill));
            1
        }));
    }

    fn pop_layer(&mut self) {
        for _ in 0..self.layers.pop().flatten().unwrap_or(0) {
            self.surface.pop();
        }
    }

    fn stroke<'a>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let brush_transform = brush_transform.unwrap_or_default();
        let brush = brush.into();
        let Some((paint, opacity)) = self.paint(&brush, brush_transform) else {
            return;
        };
        let Some(path) = path(shape).filter(|_| !self.hidden()) else {
            return;
        };
        let around = shape
            .bounding_box()
            .inflate(style.width / 2.0, style.width / 2.0);
        if !self.note(&brush, placed(transform, around)) {
            return;
        }
        self.surface.set_fill(None);
        self.surface.set_stroke(Some(PdfStroke {
            paint,
            width: style.width as f32,
            miter_limit: style.miter_limit as f32,
            line_cap: match style.start_cap {
                Cap::Butt => LineCap::Butt,
                Cap::Square => LineCap::Square,
                Cap::Round => LineCap::Round,
            },
            line_join: match style.join {
                Join::Bevel => LineJoin::Bevel,
                Join::Miter => LineJoin::Miter,
                Join::Round => LineJoin::Round,
            },
            opacity,
            dash: (!style.dash_pattern.is_empty()).then(|| StrokeDash {
                array: style.dash_pattern.iter().map(|dash| *dash as f32).collect(),
                offset: style.dash_offset as f32,
            }),
        }));
        self.surface.push_transform(&matrix(transform));
        self.surface.draw_path(&path);
        self.surface.pop();
    }

    fn fill<'a>(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
    ) {
        let Some(path) = path(shape).filter(|_| !self.hidden()) else {
            return;
        };
        let brush = brush.into();
        let brush_transform = brush_transform.unwrap_or_default();
        let place = placed(transform, shape.bounding_box());
        self.surface.push_transform(&matrix(transform));
        if let Paint::Image(picture) = brush {
            if placed(brush_transform, Rect::ZERO).is_some() && self.note(&brush, place) {
                self.draw_picture(picture, brush_transform, &path);
            }
        } else if let Some((paint, opacity)) = self.paint(&brush, brush_transform)
            && self.note(&brush, place)
        {
            self.surface.set_stroke(None);
            self.surface.set_fill(Some(PdfFill {
                paint,
                opacity,
                rule: rule(style),
            }));
            self.surface.draw_path(&path);
        }
        self.surface.pop();
    }

    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        size: f32,
        _hint: bool,
        coords: &'a [NormalizedCoord],
        embolden: kurbo::Vec2,
        _style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
    ) {
        let text = self.text.0.borrow_mut().take();
        let glyphs: Vec<Glyph> = glyphs.collect();
        let Some(first) = glyphs
            .first()
            .filter(|_| size >= SMALLEST_TEXT && !self.hidden())
        else {
            return;
        };
        // A line reaches over the edge of its page here and there. It is written
        // only where it stands, or it would be read twice.
        let line = transform * kurbo::Point::new(first.x.into(), first.y.into());
        if !(0.0..self.height).contains(&line.y) {
            return;
        }
        // A slant is drawn around the line the glyphs stand on. It comes in
        // font space, where up is up, and krilla turns the glyphs over later.
        let start = Affine::translate((f64::from(first.x), f64::from(first.y)));
        let slant = Affine::FLIP_Y * glyph_transform.unwrap_or_default() * Affine::FLIP_Y;
        let place = transform * start * slant;
        let width = glyphs.iter().fold(size, |width, glyph| {
            let far = (glyph.x - first.x).abs().max((glyph.y - first.y).abs());
            width.max(far + size)
        });
        if placed(place, Rect::new(0.0, 0.0, width.into(), size.into())).is_none() {
            return;
        }
        let brush = match brush.into() {
            Paint::Solid(solid) if self.on_white => Paint::Solid(legible_on_white(solid)),
            brush => brush,
        };
        let Some((paint, opacity)) = self.paint(&brush, Affine::IDENTITY) else {
            return;
        };
        if !self.resources.has_room() {
            return;
        }
        self.drawn = true;
        let opacity = unit(opacity.get() * brush_alpha);
        let Some(font) = self.resources.font(font, coords) else {
            return;
        };
        // Glyphs without their text are drawn as shapes, which nobody reads
        // back, such as the hyphen at the end of a line.
        let named = text.filter(|text| text.clusters.len() == glyphs.len());
        let outlined = named.is_none();
        let RunText { text, clusters } = named.unwrap_or_else(|| RunText {
            text: String::new(),
            clusters: vec![0..0; glyphs.len()],
        });
        let placed: Vec<KrillaGlyph> = glyphs
            .iter()
            .zip(clusters)
            .enumerate()
            .map(|(index, (glyph, cluster))| {
                let next = glyphs.get(index + 1).map_or(glyph.x, |next| next.x);
                KrillaGlyph::new(
                    GlyphId::new(glyph.id),
                    (next - glyph.x) / size,
                    0.0,
                    (first.y - glyph.y) / size,
                    0.0,
                    cluster,
                    None,
                )
            })
            .collect();

        self.surface
            .set_stroke((embolden.x > 0.0).then(|| PdfStroke {
                paint: paint.clone(),
                // The amount is for each side of an outline.
                width: embolden.x as f32 * 2.0,
                line_join: LineJoin::Miter,
                opacity,
                ..PdfStroke::default()
            }));
        self.surface.set_fill(Some(PdfFill {
            paint,
            opacity,
            rule: FillRule::NonZero,
        }));
        self.surface.push_transform(&matrix(place));
        self.surface.draw_glyphs(
            Point::from_xy(0.0, 0.0),
            &placed,
            font,
            &text,
            size,
            outlined,
        );
        self.surface.pop();
    }

    /// Paper has no shadows.
    fn draw_box_shadow(&mut self, _: Affine, _: Rect, _: Color, _: f64, _: f64) {}
}

fn blend_mode(mix: Mix) -> krilla::blend::BlendMode {
    use krilla::blend::BlendMode as Pdf;
    match mix {
        Mix::Normal => Pdf::Normal,
        Mix::Multiply => Pdf::Multiply,
        Mix::Screen => Pdf::Screen,
        Mix::Overlay => Pdf::Overlay,
        Mix::Darken => Pdf::Darken,
        Mix::Lighten => Pdf::Lighten,
        Mix::ColorDodge => Pdf::ColorDodge,
        Mix::ColorBurn => Pdf::ColorBurn,
        Mix::HardLight => Pdf::HardLight,
        Mix::SoftLight => Pdf::SoftLight,
        Mix::Difference => Pdf::Difference,
        Mix::Exclusion => Pdf::Exclusion,
        Mix::Hue => Pdf::Hue,
        Mix::Saturation => Pdf::Saturation,
        Mix::Color => Pdf::Color,
        Mix::Luminosity => Pdf::Luminosity,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_text_is_darkened_for_white_paper() {
        let blue = Color::from_rgb8(11, 92, 173);
        assert_eq!(legible_on_white(blue), blue);
        let white = legible_on_white(Color::WHITE).to_rgba8().to_u8_array();
        assert_eq!(white, [84, 84, 84, 255]);
        let yellow = legible_on_white(Color::from_rgb8(255, 235, 120));
        assert_eq!(yellow.to_rgba8().to_u8_array(), [171, 157, 80, 255]);
    }
}
