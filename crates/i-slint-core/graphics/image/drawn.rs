// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! With the `drawn-images` feature this file is the `svg` module of [`super`]. `svg.rs` is its
//! child [`parsed`], unchanged, and what `ImageInner::Svg` holds is a parsed SVG, one that is
//! part of the program and parsed as it is drawn, or a source that the application draws on
//! demand.
//!
//! Renderers already ask an SVG for its natural size and for a rendering at the size it takes
//! on the screen in physical pixels, so they show a drawn source without knowing of it.

use super::{
    Image, ImageCacheKey, ImageInner, OpaqueImage, Rgba8Pixel, SharedImageBuffer,
    SharedPixelBuffer,
};
#[cfg(all(
    feature = "image-decoders",
    any(not(target_arch = "wasm32"), target_os = "emscripten")
))]
use crate::SharedString;
use crate::graphics::IntSize;
use crate::lengths::PhysicalPx;
use alloc::boxed::Box;
use resvg::{tiny_skia, usvg};

#[path = "svg.rs"]
mod parsed;

/// Draws the image at the given width and height in physical pixels, as premultiplied RGBA.
type Draw = dyn Fn(u32, u32) -> Option<SharedPixelBuffer<Rgba8Pixel>>;

enum Source {
    Tree(parsed::ParsedSVG),
    /// An SVG in the program itself, which stays as it is there. A parsed icon takes a few
    /// kilobytes, and an application may hold a hundred that it draws once, or never.
    Embedded {
        data: &'static [u8],
        /// The natural size, in logical pixels.
        size: IntSize,
        cache_key: ImageCacheKey,
    },
    Drawn {
        /// The natural size, in logical pixels.
        size: IntSize,
        cache_key: ImageCacheKey,
        draw: Box<Draw>,
    },
}

pub struct ParsedSVG(Source);

impl OpaqueImage for ParsedSVG {
    fn size(&self) -> IntSize {
        self.size()
    }
    fn cache_key(&self) -> ImageCacheKey {
        self.cache_key().clone()
    }
}

impl core::fmt::Debug for ParsedSVG {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.0 {
            Source::Tree(tree) => core::fmt::Debug::fmt(tree, f),
            Source::Embedded { size, .. } => f.debug_tuple("EmbeddedSVG").field(size).finish(),
            Source::Drawn { size, .. } => f.debug_tuple("DrawnImage").field(size).finish(),
        }
    }
}

impl ParsedSVG {
    pub fn size(&self) -> IntSize {
        match &self.0 {
            Source::Tree(tree) => tree.size(),
            Source::Embedded { size, .. } | Source::Drawn { size, .. } => *size,
        }
    }

    pub fn cache_key(&self) -> &ImageCacheKey {
        match &self.0 {
            Source::Tree(tree) => tree.cache_key(),
            Source::Embedded { cache_key, .. } | Source::Drawn { cache_key, .. } => cache_key,
        }
    }

    /// The source of an SVG that is part of the program and not parsed yet.
    pub fn embedded_data(&self) -> Option<&'static [u8]> {
        match &self.0 {
            Source::Embedded { data, .. } => Some(data),
            Source::Tree(_) | Source::Drawn { .. } => None,
        }
    }

    /// Approximate number of bytes the image keeps alive, for cache accounting.
    pub fn weight_in_bytes(&self) -> usize {
        match &self.0 {
            Source::Tree(tree) => tree.weight_in_bytes(),
            // As much as a parsed one, so that the cache keeps the other images no longer.
            Source::Embedded { data, .. } => data.len().saturating_mul(16).saturating_add(8192),
            // Its key is `ImageCacheKey::Invalid`, so the cache never holds it.
            Source::Drawn { .. } => 0,
        }
    }

    /// Renders the image with the specified size, if no size is specified, get the size from the image
    pub fn render(
        &self,
        size: Option<euclid::Size2D<u32, PhysicalPx>>,
    ) -> Result<SharedImageBuffer, usvg::Error> {
        match &self.0 {
            Source::Tree(tree) => tree.render(size),
            Source::Embedded { data, size: natural, .. } => {
                match parsed::load_from_data(data, ImageCacheKey::Invalid) {
                    Ok(tree) => tree.render(size),
                    // Its header was fine. As below, it is shown as nothing.
                    Err(err) => {
                        crate::debug_log!("Error loading SVG: {}", err);
                        let size = size.unwrap_or_else(|| natural.cast_unit());
                        Ok(SharedImageBuffer::RGBA8Premultiplied(SharedPixelBuffer::new(
                            size.width,
                            size.height,
                        )))
                    }
                }
            }
            Source::Drawn { size: natural, draw, .. } => {
                let (width, height) = match size {
                    Some(size) => (size.width, size.height),
                    None => (natural.width, natural.height),
                };
                // The software renderer panics on an image that gives it no buffer, so what
                // the source could not draw, or drew at another size, is shown as nothing.
                let drawn = if width == 0 || height == 0 { None } else { draw(width, height) };
                let buffer = drawn
                    .filter(|buffer| buffer.width() == width && buffer.height() == height)
                    .unwrap_or_else(|| SharedPixelBuffer::new(width, height));
                Ok(SharedImageBuffer::RGBA8Premultiplied(buffer))
            }
        }
    }
}

#[cfg(all(feature = "image-decoders", any(not(target_arch = "wasm32"), target_os = "emscripten")))]
pub fn load_from_path(
    path: &SharedString,
    cache_key: ImageCacheKey,
) -> Result<ParsedSVG, std::io::Error> {
    parsed::load_from_path(path, cache_key).map(|tree| ParsedSVG(Source::Tree(tree)))
}

#[cfg(any(not(target_arch = "wasm32"), target_os = "emscripten", feature = "image-decoders"))]
pub fn load_from_data(slice: &[u8], cache_key: ImageCacheKey) -> Result<ParsedSVG, usvg::Error> {
    parsed::load_from_data(slice, cache_key).map(|tree| ParsedSVG(Source::Tree(tree)))
}

/// Loads an SVG that is part of the program without parsing it, if its size is plain to see.
/// The others are for [`load_from_data()`].
#[cfg(any(not(target_arch = "wasm32"), target_os = "emscripten", feature = "image-decoders"))]
pub fn load_embedded(data: &'static [u8], cache_key: &ImageCacheKey) -> Option<ParsedSVG> {
    let size = plain_size(core::str::from_utf8(data).ok()?)?;
    Some(ParsedSVG(Source::Embedded { data, size, cache_key: cache_key.clone() }))
}

/// The natural size of an SVG whose root element says it in plain numbers: both `width` and
/// `height`, or neither and a `viewBox`. The same size as `usvg` finds, or `None` for all that
/// takes a parser to know.
fn plain_size(svg: &str) -> Option<IntSize> {
    use tiny_skia::{NonZeroRect, Size};

    // A style sheet can set the size, and a text looks for its fonts as it is parsed, which is
    // not possible while the window is drawn.
    if svg.contains("<style") || svg.contains("<text") || svg.contains("<!DOCTYPE") {
        return None;
    }
    let mut rest = svg.trim_start();
    if let Some(declaration) = rest.strip_prefix("<?xml ") {
        rest = declaration.split_once("?>")?.1.trim_start();
    }
    while let Some(comment) = rest.strip_prefix("<!--") {
        rest = comment.split_once("-->")?.1.trim_start();
    }
    let mut rest = rest.strip_prefix("<svg")?;

    let (mut width, mut height, mut view_box, mut namespace) = (None, None, None, false);
    loop {
        let attribute = rest.trim_start();
        if attribute.starts_with(['>', '/']) {
            break;
        }
        // A space before each.
        if attribute.len() == rest.len() {
            return None;
        }
        let (name, value) = attribute.split_once('=')?;
        let value = value.trim_start();
        let quote = value.chars().next().filter(|quote| matches!(quote, '"' | '\''))?;
        let (value, after) = value[1..].split_once(quote)?;
        if value.contains(['&', '<']) {
            return None;
        }
        match name.trim_end() {
            "width" => width = Some(plain_number(value)?),
            "height" => height = Some(plain_number(value)?),
            "viewBox" => {
                let mut numbers = value.split_ascii_whitespace().map(plain_number);
                let mut next = || numbers.next().flatten();
                view_box = Some(NonZeroRect::from_xywh(next()?, next()?, next()?, next()?)?);
                if numbers.next().is_some() {
                    return None;
                }
            }
            "xmlns" => namespace = value == "http://www.w3.org/2000/svg",
            "style" => return None,
            _ => {}
        }
        rest = after;
    }
    let size = match (width, height, view_box) {
        _ if !namespace => return None,
        (Some(width), Some(height), _) => Size::from_wh(width, height)?,
        (None, None, Some(view_box)) => Size::from_wh(view_box.width(), view_box.height())?,
        _ => return None,
    }
    .to_int_size();
    Some(IntSize::new(size.width(), size.height()))
}

/// A number of digits, with a sign and a fraction if need be, and no unit.
fn plain_number(value: &str) -> Option<f32> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let plain = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    // `usvg` reads an `f64` first, too.
    (plain(whole) && plain(fraction)).then(|| value.parse::<f64>().ok())?.map(|value| value as f32)
}

impl Image {
    /// Creates a new Image that `draw` draws each time a renderer needs it, at exactly the size
    /// it takes on the screen.
    ///
    /// `width` and `height` are the natural size of the image in logical pixels: what
    /// [`Self::size()`] returns and what an `Image` element without a size of its own takes.
    ///
    /// `draw` is called with a width and a height in physical pixels, which is the natural size
    /// when the image is asked for its pixels without a size. It returns premultiplied RGBA of
    /// that width and height. If it returns `None` or a buffer of another size, the image is
    /// fully transparent. A renderer may call it for every frame, so it should keep what it drew.
    ///
    /// This function is only available with the `drawn-images` feature.
    pub fn from_drawn(
        width: u32,
        height: u32,
        draw: impl Fn(u32, u32) -> Option<SharedPixelBuffer<Rgba8Pixel>> + 'static,
    ) -> Image {
        Image(ImageInner::Svg(vtable::VRc::new(ParsedSVG(Source::Drawn {
            size: IntSize::new(width, height),
            cache_key: ImageCacheKey::Invalid,
            draw: Box::new(draw),
        }))))
    }
}
