// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Small shapes that take long to work out for the few pixels they have: rounded gradients, such
//! as the circle behind a person's initials, and shadows. They are kept finished, so that drawing
//! them again, there or elsewhere, only blends them.

use super::draw_functions::{self, PremultipliedRgbaColor, TargetPixel};
use super::{
    BoxShadowCommand, LinearGradientCommand, PhysicalLength, PhysicalRect, PhysicalSize, ShapeClip,
    box_shadow,
};
use alloc::rc::Rc;
use alloc::vec::Vec;
use i_slint_core::lengths::ScaleFactor;
use std::cell::RefCell;

/// The longest side of a shape that is kept, at scale 1.
const LONGEST_SIDE: f32 = 64.;
/// The bytes kept at scale 1, and at others as many more as a shape has more pixels: a circle of
/// 38 pixels in each of ten colors.
const BUDGET: f32 = 64. * 1024.;

enum Key {
    Gradient(PhysicalSize, ShapeClip, LinearGradientCommand),
    Shadow(PhysicalSize, box_shadow::ShadowOutline),
}

#[derive(Clone)]
enum Pixels {
    Gradient(Rc<Gradient>),
    Shadow(Rc<Shadow>),
}

/// What each pixel is blended with, line by line.
pub(super) struct Gradient {
    width: usize,
    colors: Vec<PremultipliedRgbaColor>,
    /// The opaque pixels in the middle of each line.
    opaque: Vec<core::ops::Range<u16>>,
}

/// The coverage of each pixel in Q16, line by line. The color isn't part of it, because it changes
/// with every step while a shadow fades.
pub(super) struct Shadow {
    width: usize,
    coverage: Vec<u16>,
}

struct Entry {
    key: Key,
    pixels: Pixels,
    bytes: usize,
    last_use: u64,
}

#[derive(Default)]
struct Cache {
    entries: Vec<Entry>,
    bytes: usize,
    uses: u64,
}

std::thread_local!(static CACHE: RefCell<Cache> = RefCell::default());

/// Drops the shapes of this thread.
pub(super) fn clear() {
    CACHE.with(|cache| *cache.borrow_mut() = Cache::default());
}

pub(super) fn is_small(size: PhysicalSize, scale_factor: ScaleFactor) -> bool {
    let longest = LONGEST_SIDE * scale_factor.get();
    !size.is_empty() && size.width as f32 <= longest && size.height as f32 <= longest
}

/// The `gradient` in a rectangle of `size` with the corners of `clip`, or `None` when it isn't one
/// to keep: a part of one, cut off at the edge of a list, rarely comes again, and neither does one
/// that is fading.
pub(super) fn gradient(
    size: PhysicalSize,
    gradient: &LinearGradientCommand,
    clip: ShapeClip,
    scale_factor: ScaleFactor,
) -> Option<Rc<Gradient>> {
    let cut =
        [clip.shape.left_clip, clip.shape.right_clip, clip.shape.top_clip, clip.shape.bottom_clip];
    if cut.iter().any(|cut| cut.get() != 0) || !gradient.covers_line() {
        return None;
    }
    let is_same = |key: &Key| matches!(key, Key::Gradient(s, c, g) if *s == size && *c == clip && g.is_same(gradient));
    let kept = find_or_keep(is_same, scale_factor, || {
        let pixels = Gradient::new(size, gradient, clip);
        let bytes = pixels.colors.len() * size_of::<PremultipliedRgbaColor>()
            + pixels.opaque.len() * size_of::<core::ops::Range<u16>>();
        (Key::Gradient(size, clip, gradient.clone()), Pixels::Gradient(Rc::new(pixels)), bytes)
    });
    match kept {
        Pixels::Gradient(gradient) => Some(gradient),
        Pixels::Shadow(_) => None,
    }
}

pub(super) fn shadow(
    geometry: &PhysicalRect,
    shadow: &BoxShadowCommand,
    scale_factor: ScaleFactor,
) -> Option<Rc<Shadow>> {
    let size = geometry.size;
    let outline = shadow.outline(geometry.min_x());
    let is_same = |key: &Key| matches!(key, Key::Shadow(s, o) if *s == size && *o == outline);
    let kept = find_or_keep(is_same, scale_factor, || {
        let pixels = Shadow::new(geometry, shadow);
        let bytes = pixels.coverage.len() * size_of::<u16>();
        (Key::Shadow(size, outline), Pixels::Shadow(Rc::new(pixels)), bytes)
    });
    match kept {
        Pixels::Shadow(shadow) => Some(shadow),
        Pixels::Gradient(_) => None,
    }
}

fn find_or_keep(
    is_same: impl Fn(&Key) -> bool,
    scale_factor: ScaleFactor,
    make: impl FnOnce() -> (Key, Pixels, usize),
) -> Pixels {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.uses += 1;
        let last_use = cache.uses;
        if let Some(entry) = cache.entries.iter_mut().find(|entry| is_same(&entry.key)) {
            entry.last_use = last_use;
            return entry.pixels.clone();
        }
        let (key, pixels, bytes) = make();
        let budget = (BUDGET * scale_factor.get() * scale_factor.get()) as usize;
        while cache.bytes + bytes > budget
            && let Some(oldest) =
                (0..cache.entries.len()).min_by_key(|at| cache.entries[*at].last_use)
        {
            cache.bytes -= cache.entries.swap_remove(oldest).bytes;
        }
        if bytes <= budget {
            cache.bytes += bytes;
            cache.entries.push(Entry { key, pixels: pixels.clone(), bytes, last_use });
        }
        pixels
    })
}

impl Gradient {
    fn new(size: PhysicalSize, gradient: &LinearGradientCommand, clip: ShapeClip) -> Self {
        let rect = PhysicalRect::from_size(size);
        let width = size.width as usize;
        // Every pixel is blended once at most, and blending a color with nothing gives the color.
        let mut colors =
            alloc::vec![PremultipliedRgbaColor::default(); width * size.height as usize];
        let opaque = colors
            .chunks_exact_mut(width)
            .zip(rect.y_range())
            .map(|(row, line)| {
                let line = PhysicalLength::new(line);
                draw_functions::draw_clipped_line(&rect, line, &[clip], gradient, row, 0, 0);
                let start = row.iter().position(|c| c.alpha == u8::MAX).unwrap_or(width);
                let len = row[start..].iter().take_while(|c| c.alpha == u8::MAX).count();
                start as u16..(start + len) as u16
            })
            .collect();
        Self { width, colors, opaque }
    }

    /// Draws a line, or the part of it that begins `skipped` pixels from the left.
    pub(super) fn draw_line<T: TargetPixel>(&self, line: usize, skipped: usize, buffer: &mut [T]) {
        let colors = &self.colors[line * self.width..][skipped..self.width];
        let within = |x: u16| (x as usize).saturating_sub(skipped).min(buffer.len());
        let (start, end) = (within(self.opaque[line].start), within(self.opaque[line].end));
        let blend = |pixels: &mut [T], colors: &[PremultipliedRgbaColor]| {
            for (pixel, color) in pixels.iter_mut().zip(colors) {
                pixel.blend(*color);
            }
        };
        blend(&mut buffer[..start], colors);
        for (pixel, color) in buffer[start..end].iter_mut().zip(&colors[start..]) {
            *pixel = T::from_rgb(color.red, color.green, color.blue);
        }
        blend(&mut buffer[end..], &colors[end..]);
    }
}

impl Shadow {
    fn new(geometry: &PhysicalRect, shadow: &BoxShadowCommand) -> Self {
        let width = geometry.width() as usize;
        let mut coverage = alloc::vec![0; width * geometry.height() as usize];
        for (row, line) in coverage.chunks_exact_mut(width).zip(geometry.y_range()) {
            let line = PhysicalLength::new(line);
            box_shadow::draw_box_shadow_line(
                geometry,
                line,
                shadow,
                box_shadow::KeepCoverage,
                row,
                0,
            );
        }
        Self { width, coverage }
    }

    /// Draws a line, or the part of it that begins `skipped` pixels from the left.
    pub(super) fn draw_line(
        &self,
        line: usize,
        skipped: usize,
        color: PremultipliedRgbaColor,
        buffer: &mut [impl TargetPixel],
    ) {
        let coverage = &self.coverage[line * self.width..][skipped..self.width];
        box_shadow::draw_kept_shadow_line(coverage, color, buffer);
    }
}

/// How many shapes were looked for, and how many are kept.
#[cfg(test)]
fn counts() -> (u64, usize) {
    CACHE.with(|cache| (cache.borrow().uses, cache.borrow().entries.len()))
}

#[cfg(test)]
fn draw_shapes(
    numbers: &mut crate::TestNumbers,
    screen: PhysicalSize,
    processor: &mut dyn crate::ProcessScene,
) {
    use crate::target_pixel_buffer::DrawRectangleArgs;
    use crate::{Brush, RenderingRotation, RotationInfo, RoundedClip};
    use i_slint_core::Color;
    use i_slint_core::graphics::boxshadow::BoxShadowOptions;
    use i_slint_core::graphics::{GradientStop, LinearGradientBrush};

    let whole = PhysicalRect::from_size(screen);
    let ground = Color::from_rgb_u8(numbers.within(0..256) as u8, 90, 200);
    processor.process_simple_rectangle(whole, ground.into(), &[]);
    let (rounded_clips, clip) = match numbers.within(0..4) {
        0 => {
            let rect = numbers.rect(screen);
            let radius = numbers.within(0..rect.width().min(rect.height()) / 2 + 1);
            let radius = crate::PhysicalBorderRadius::new_uniform(radius);
            (alloc::vec![RoundedClip { rect, radius }], rect)
        }
        1 => (Vec::new(), numbers.rect(screen)),
        _ => (Vec::new(), whole),
    };
    let is_shadow = numbers.within(0..2) == 0;
    let mut choices: [i16; 8] = core::array::from_fn(|_| numbers.within(0..24));
    // The same one at several places, as the rows of a list have it, or one that differs from it in
    // a single way.
    for _ in 0..6 {
        if numbers.within(0..2) == 0 {
            choices[numbers.within(0..8) as usize] = numbers.within(0..24);
        }
        let [width, height, radius, fraction, blur, angle, border, colors] = choices;
        let (width, height) = (width as f32 * 2. + 6., height as f32 * 2. + 6.);
        let radius = [width.min(height) / 2., 3., 5.][radius as usize % 3];
        let fraction = (fraction % 4) as f32 / 4.;
        let blur = blur as f32;
        let angle = [135., 30., 180., 270.][angle as usize % 4];
        let border = [0., 0., 1., 2.][border as usize % 4];
        let first = Color::from_rgb_u8([255, 9][colors as usize % 2], 20, 100);
        let last = Color::from_argb_u8([255, 255, 200][colors as usize % 3], 200, 3, 77);
        let end = [0.9, 0.7][colors as usize / 12];
        let x = numbers.within(-5..screen.width) as f32 + fraction;
        let y = numbers.within(-5..screen.height) as f32 + fraction;
        if is_shadow {
            let options = box_shadow::with_opaque_source(BoxShadowOptions {
                width: euclid::Length::new(width),
                height: euclid::Length::new(height),
                blur: euclid::Length::new(blur),
                radius: crate::BorderRadius::new_uniform(radius),
                ..Default::default()
            });
            let color = Color::from_argb_u8(numbers.within(0..256) as u8, 250, 0, 120);
            let orientation = RenderingRotation::NoRotation;
            let rotation = RotationInfo { orientation, screen_size: screen };
            let origin = euclid::point2(x, y);
            box_shadow::process_drop_shadow(
                processor,
                &options,
                origin,
                color,
                &clip,
                &rounded_clips,
                rotation,
            );
            continue;
        }
        let stops =
            [(first, 0.1), (last, end)].map(|(color, position)| GradientStop { color, position });
        let args = DrawRectangleArgs {
            x,
            y,
            width,
            height,
            top_left_radius: radius,
            top_right_radius: radius,
            bottom_right_radius: radius,
            bottom_left_radius: radius,
            border_width: border,
            background: Brush::LinearGradient(LinearGradientBrush::new(angle, stops)),
            border: Brush::SolidColor(first),
            alpha: 255,
            rotation: RenderingRotation::NoRotation,
        };
        processor.process_rectangle(&args, clip, &rounded_clips);
    }
}

#[test]
fn kept_shapes_match_drawn_ones() {
    let screen = PhysicalSize::new(240, 200);
    let mut numbers = crate::TestNumbers(3);
    clear();
    let mut made = 0;
    for _ in 0..2000 {
        let region: Vec<_> = (0..numbers.within(1..4)).map(|_| numbers.rect(screen)).collect();
        let before = counts();
        // Nothing is small enough to keep it at a scale near 0.
        let [drawn, kept] = [0.001, 2.].map(|scale_factor| {
            let mut numbers = crate::TestNumbers(numbers.0);
            crate::render_region(screen, &region, ScaleFactor::new(scale_factor), |processor| {
                assert_eq!(counts().0, before.0);
                draw_shapes(&mut numbers, screen, processor)
            })
        });
        assert_eq!(bytemuck::cast_slice::<_, u8>(&drawn), bytemuck::cast_slice::<_, u8>(&kept));
        made += counts().1.saturating_sub(before.1);
        numbers.within(0..2);
    }
    let (looked_for, entries) = counts();
    assert!(looked_for > 1000 && made < looked_for as usize / 2, "{made} for {looked_for}");
    CACHE.with(|cache| {
        let cache = cache.borrow();
        assert!(cache.bytes <= 4 * BUDGET as usize && entries > 10, "{} in {entries}", cache.bytes);
        assert_eq!(cache.bytes, cache.entries.iter().map(|entry| entry.bytes).sum::<usize>());
    });
    crate::api::clear_shape_cache();
    assert_eq!(counts(), (0, 0));
}

#[test]
fn full_coverage_keeps_the_shadows_color() {
    for value in 0..=255 {
        let color = PremultipliedRgbaColor { red: value, green: value, blue: value, alpha: value };
        let mut kept = 0;
        box_shadow::ShadowInk::draw(box_shadow::KeepCoverage, &mut kept, 1 << 16);
        let mut pixels = [PremultipliedRgbaColor::default(); 2];
        box_shadow::ShadowInk::draw(color, &mut pixels[0], 1 << 16);
        box_shadow::draw_kept_shadow_line(&[kept], color, &mut pixels[1..]);
        assert_eq!(bytemuck::bytes_of(&pixels[0]), bytemuck::bytes_of(&pixels[1]));
        assert_eq!(pixels[0].alpha, value);
    }
}
