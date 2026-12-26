//! The symbols as UIKit draws them (iOS).

use super::Placed;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGContext;
use objc2_foundation::NSString;
use objc2_ui_kit::{
    UIGraphicsPopContext, UIGraphicsPushContext, UIImage, UIImageSymbolConfiguration,
    UIImageSymbolScale, UIImageSymbolWeight, UIMutableTraits, UITraitCollection,
    UIUserInterfaceStyle,
};
use std::ptr::NonNull;

/// Whether this system has a symbol of that name.
pub(super) fn exists(name: &str) -> bool {
    UIImage::systemImageNamed(&NSString::from_str(name)).is_some()
}

/// What the system is told of where a symbol shows.
///
/// UIKit makes an image for a screen: of that screen's pixels to the point,
/// and in its light or its dark style, for which it has a second drawing of
/// a few symbols, the printer for one. Both are settled as the image is
/// made. A symbol is drawn into a bitmap in which a point is a pixel, and
/// an image keeps what was drawn, so the system is told of one pixel to the
/// point and of the light style, whatever the screen is. Its drawing is then
/// pixel for pixel what UIKit shows on a screen. Made for a screen of three
/// pixels to the point, its box lies between this bitmap's pixels and its
/// lines are softer.
fn shown_in() -> Retained<UITraitCollection> {
    let traits = RcBlock::new(|traits: NonNull<ProtocolObject<dyn UIMutableTraits>>| {
        // SAFETY: UIKit hands the block its traits for the length of the call.
        let traits = unsafe { traits.as_ref() };
        traits.setDisplayScale(1.0);
        traits.setUserInterfaceStyle(UIUserInterfaceStyle::Light);
    });
    // SAFETY: the block is a valid one, which UIKit calls before it returns.
    unsafe { UITraitCollection::traitCollectionWithTraits(RcBlock::as_ptr(&traits)) }
}

/// A symbol at one point size, as the system draws it.
pub(super) struct Symbol(Retained<UIImage>);

impl Symbol {
    /// The symbol of that name at regular weight. `None` when this system
    /// has none.
    pub(super) fn new(name: &str, point_size: f64) -> Option<Self> {
        let configuration = UIImageSymbolConfiguration::configurationWithPointSize_weight_scale(
            point_size,
            UIImageSymbolWeight::Regular,
            UIImageSymbolScale::Medium,
        );
        let configuration = configuration.configurationWithTraitCollection(Some(&shown_in()));
        UIImage::systemImageNamed_withConfiguration(&NSString::from_str(name), Some(&configuration))
            .map(Self)
    }

    /// Its own box, which holds room around its ink.
    pub(super) fn size(&self) -> (f64, f64) {
        // SAFETY: nothing else has this image, which `new` made.
        let size = unsafe { self.0.size() };
        (size.width, size.height)
    }

    /// Draw it at `placed` in a bitmap of `height` rows.
    pub(super) fn paint(&self, context: &CGContext, placed: &Placed, height: f64) {
        // UIKit counts rows from the top, so the bitmap is turned over for it.
        CGContext::save_g_state(Some(context));
        CGContext::translate_ctm(Some(context), 0.0, height);
        CGContext::scale_ctm(Some(context), 1.0, -1.0);
        let rect = CGRect::new(
            CGPoint::new(placed.x, placed.y),
            CGSize::new(placed.width, placed.height),
        );
        // SAFETY: the context is pushed and popped on this thread, around
        // one drawing call.
        unsafe { UIGraphicsPushContext(context) };
        self.0.drawInRect(rect);
        // SAFETY: as above.
        unsafe { UIGraphicsPopContext() };
        CGContext::restore_g_state(Some(context));
    }
}
