//! The symbols as AppKit draws them (macOS).

use super::Placed;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSCompositingOperation, NSFontWeightRegular,
    NSGraphicsContext, NSImage, NSImageSymbolConfiguration, NSImageSymbolScale,
};
use objc2_core_graphics::CGContext;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

/// Whether this system has a symbol of that name.
pub(super) fn exists(name: &str) -> bool {
    named(name).is_some()
}

/// A symbol at one point size, as the system draws it.
pub(super) struct Symbol(Retained<NSImage>);

impl Symbol {
    /// The symbol of that name at regular weight. `None` when this system
    /// has none.
    pub(super) fn new(name: &str, point_size: f64) -> Option<Self> {
        // SAFETY: the weight is a constant of AppKit.
        let regular = unsafe { NSFontWeightRegular };
        let configuration = NSImageSymbolConfiguration::configurationWithPointSize_weight_scale(
            point_size,
            regular,
            NSImageSymbolScale::Medium,
        );
        named(name)?
            .imageWithSymbolConfiguration(&configuration)
            .map(Self)
    }

    /// Its own box, which holds room around its ink.
    pub(super) fn size(&self) -> (f64, f64) {
        let size = self.0.size();
        (size.width, size.height)
    }

    /// Draw it at `placed` in a bitmap of `height` rows.
    ///
    /// The system has a second drawing of a few symbols, the printer for
    /// one, which it takes while the dark appearance is the current one,
    /// and it chooses as it draws. An image keeps what was drawn, so each
    /// symbol is drawn as under the light appearance, whichever is current.
    pub(super) fn paint(&self, context: &CGContext, placed: &Placed, height: f64) {
        // AppKit counts rows from the bottom, as CoreGraphics does.
        let rect = NSRect::new(
            NSPoint::new(placed.x, height - placed.y - placed.height),
            NSSize::new(placed.width, placed.height),
        );
        let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(context, false);
        let draw = RcBlock::new(|| {
            NSGraphicsContext::saveGraphicsState_class();
            NSGraphicsContext::setCurrentContext(Some(&graphics));
            self.0.drawInRect_fromRect_operation_fraction(
                rect,
                NSRect::ZERO,
                NSCompositingOperation::SourceOver,
                1.0,
            );
            graphics.flushGraphics();
            NSGraphicsContext::restoreGraphicsState_class();
        });
        // SAFETY: the name is a constant of AppKit.
        match NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }) {
            Some(light) => light.performAsCurrentDrawingAppearance(&draw),
            None => draw.call(()),
        }
    }
}

fn named(name: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)
}
