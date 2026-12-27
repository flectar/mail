//! The symbols as AppKit draws them (macOS).

use super::Placed;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSCompositingOperation, NSFontWeightRegular,
    NSGraphicsContext, NSImage, NSImageHintUserInterfaceLayoutDirection,
    NSImageSymbolConfiguration, NSImageSymbolScale, NSUserInterfaceLayoutDirection,
};
use objc2_core_graphics::CGContext;
use objc2_foundation::{NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString};

/// Whether this system has a symbol of that name.
pub(super) fn exists(name: &str) -> bool {
    named(name).is_some()
}

/// A symbol at one point size, as the system draws it.
pub(super) struct Symbol {
    image: Retained<NSImage>,
    direction: NSUserInterfaceLayoutDirection,
}

impl Symbol {
    /// The symbol of that name at regular weight. `None` when this system
    /// has none.
    pub(super) fn new(name: &str, point_size: f64, right_to_left: bool) -> Option<Self> {
        // SAFETY: the weight is a constant of AppKit.
        let regular = unsafe { NSFontWeightRegular };
        let configuration = NSImageSymbolConfiguration::configurationWithPointSize_weight_scale(
            point_size,
            regular,
            NSImageSymbolScale::Medium,
        );
        Some(Self {
            image: named(name)?.imageWithSymbolConfiguration(&configuration)?,
            direction: if right_to_left {
                NSUserInterfaceLayoutDirection::RightToLeft
            } else {
                NSUserInterfaceLayoutDirection::LeftToRight
            },
        })
    }

    /// Its own box, which holds room around its ink.
    pub(super) fn size(&self) -> (f64, f64) {
        let size = self.image.size();
        (size.width, size.height)
    }

    /// Draw it at `placed` in a bitmap of `height` rows.
    ///
    /// The system has a second drawing of a few symbols, the printer for
    /// one, which it takes while the dark appearance is the current one, and
    /// it turns some around, a list for one, where it reads from right to
    /// left. It chooses as it draws. An image keeps what was drawn, so each
    /// symbol is drawn as under the light appearance, whichever is current,
    /// and in the app's direction, which can be another than the system's.
    pub(super) fn paint(&self, context: &CGContext, placed: &Placed, height: f64) {
        // AppKit counts rows from the bottom, as CoreGraphics does.
        let rect = NSRect::new(
            NSPoint::new(placed.x, height - placed.y - placed.height),
            NSSize::new(placed.width, placed.height),
        );
        let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(context, false);
        // SAFETY: the name is a constant of AppKit.
        let hint = unsafe { NSImageHintUserInterfaceLayoutDirection };
        let direction = NSNumber::new_isize(self.direction.0);
        let hints = NSDictionary::from_slices(&[hint], &[direction.as_ref()]);
        let draw = RcBlock::new(|| {
            NSGraphicsContext::saveGraphicsState_class();
            NSGraphicsContext::setCurrentContext(Some(&graphics));
            // SAFETY: the hint for the direction is a number.
            unsafe {
                self.image
                    .drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                        rect,
                        NSRect::ZERO,
                        NSCompositingOperation::SourceOver,
                        1.0,
                        false,
                        Some(&hints),
                    );
            }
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
