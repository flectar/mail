// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! An image whose pixels the application hands out each time a renderer needs them, so that it
//! can keep them in another form in between.

use super::{Image, ImageCacheKey, ImageInner, OpaqueImage, Rgb8Pixel, SharedPixelBuffer};
use crate::graphics::IntSize;
use alloc::boxed::Box;

pub(super) struct SuppliedImage {
    size: IntSize,
    pixels: Box<dyn Fn() -> SharedPixelBuffer<Rgb8Pixel>>,
}

impl SuppliedImage {
    pub(super) fn pixels(&self) -> SharedPixelBuffer<Rgb8Pixel> {
        (self.pixels)()
    }
}

impl OpaqueImage for SuppliedImage {
    fn size(&self) -> IntSize {
        self.size
    }
    fn cache_key(&self) -> ImageCacheKey {
        ImageCacheKey::Invalid
    }
}

impl Image {
    /// Creates a new Image of the given size that asks `pixels` for its pixels each time a
    /// renderer draws it, and doesn't keep them.
    ///
    /// Two such images are equal when one is a clone of the other. What `pixels` returns has to
    /// look the same every time, as nothing is drawn again because of it.
    ///
    /// The Skia renderer shows such an image as nothing.
    pub fn from_supplied_rgb8(
        width: u32,
        height: u32,
        pixels: impl Fn() -> SharedPixelBuffer<Rgb8Pixel> + 'static,
    ) -> Self {
        Image(ImageInner::BackendStorage(vtable::VRc::into_dyn(vtable::VRc::new(SuppliedImage {
            size: IntSize::new(width, height),
            pixels: Box::new(pixels),
        }))))
    }
}

#[test]
fn supplied_pixels_are_asked_for_each_time() {
    use alloc::rc::Rc;
    use core::cell::Cell;

    let asked = Rc::new(Cell::new(0u8));
    let image = Image::from_supplied_rgb8(2, 1, {
        let asked = asked.clone();
        move || {
            asked.set(asked.get() + 1);
            SharedPixelBuffer::clone_from_slice(&[1u8, 2, 3, 4, 5, 6], 2, 1)
        }
    });
    assert_eq!(image.size(), IntSize::new(2, 1));
    assert_eq!(image, image.clone());
    assert_eq!(asked.get(), 0, "neither the size nor a comparison needs the pixels");
    assert_eq!(image.to_rgb8().unwrap().as_bytes(), [1, 2, 3, 4, 5, 6]);
    assert_eq!(image.to_rgba8().unwrap().as_bytes(), [1, 2, 3, 255, 4, 5, 6, 255]);
    assert_eq!(asked.get(), 2);
}
