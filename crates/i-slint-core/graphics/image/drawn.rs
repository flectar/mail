// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! With the `drawn-images` feature this file is the `svg` module of [`super`]. `svg.rs` is its
//! child [`parsed`], unchanged, and what `ImageInner::Svg` holds is either a parsed SVG or a
//! source that the application draws on demand.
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
use resvg::usvg;

#[path = "svg.rs"]
mod parsed;

/// Draws the image at the given width and height in physical pixels, as premultiplied RGBA.
type Draw = dyn Fn(u32, u32) -> Option<SharedPixelBuffer<Rgba8Pixel>>;

enum Source {
    Tree(parsed::ParsedSVG),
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
            Source::Drawn { size, .. } => f.debug_tuple("DrawnImage").field(size).finish(),
        }
    }
}

impl ParsedSVG {
    pub fn size(&self) -> IntSize {
        match &self.0 {
            Source::Tree(tree) => tree.size(),
            Source::Drawn { size, .. } => *size,
        }
    }

    pub fn cache_key(&self) -> &ImageCacheKey {
        match &self.0 {
            Source::Tree(tree) => tree.cache_key(),
            Source::Drawn { cache_key, .. } => cache_key,
        }
    }

    /// Approximate number of bytes the image keeps alive, for cache accounting.
    pub fn weight_in_bytes(&self) -> usize {
        match &self.0 {
            Source::Tree(tree) => tree.weight_in_bytes(),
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
