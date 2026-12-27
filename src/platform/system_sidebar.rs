//! AppKit's own sidebar, under what a window draws.
//!
//! macOS draws the material of a sidebar itself: Liquid Glass since macOS 26,
//! and before that the desktop, blurred. AppKit gives it to the sidebar of a
//! split view controller, in the shape a sidebar has on that macOS: a panel
//! that floats in the window on macOS 26, and the window's whole edge on
//! macOS 27. The material turns plain by itself in a window that isn't the
//! active one and where the user asked for less transparency, and it is light
//! or dark as the window is, so the app needs no code of its own for any of
//! that.
//!
//! The app draws the whole of its window, so it puts an empty sidebar under
//! its own pixels and leaves those clear there.

use i_slint_core::mirroring::is_right_to_left;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSColor, NSSplitViewController, NSSplitViewItem,
    NSView, NSViewController, NSWindowOrderingMode,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

define_class!(
    /// Holds the sidebar at the window's edge and leaves every click to the
    /// view the app draws in.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailSidebarGround"]
    struct Ground;

    impl Ground {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

/// A sidebar of AppKit's in a window.
pub(crate) struct Sidebar {
    ground: Retained<Ground>,
    item: Retained<NSSplitViewItem>,
    /// AppKit's views don't keep their controllers.
    _split: Retained<NSSplitViewController>,
    margin: f64,
}

impl Sidebar {
    /// Put a sidebar at the edge of `view` the interface starts at, under what
    /// the app draws in it. With the room AppKit keeps around the sidebar it
    /// takes `width` of the window.
    pub(crate) fn new(view: &NSView, width: f64) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let height = view.bounds().size.height;
        let frame = |width| NSRect::new(NSPoint::ZERO, NSSize::new(width, height));
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let ground: Retained<Ground> =
            unsafe { msg_send![Ground::alloc(main_thread), initWithFrame: frame(width)] };
        ground.setAccessibilityHidden(true);
        ground.setWantsLayer(true);
        // The app's pixels are a layer of the view's own, which AppKit knows
        // nothing of, so the sidebar's goes under it by its height.
        // SAFETY: the view has a layer now, and a CALayer has the property.
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&ground, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&layer, setZPosition: -1.0_f64];
            }
        }

        let inside = NSViewController::new(main_thread);
        inside.setView(&NSView::new(main_thread));
        let item = NSSplitViewItem::sidebarWithViewController(&inside);
        item.setCanCollapse(false);
        item.setSpringLoaded(false);
        let split = NSSplitViewController::new(main_thread);
        split.addSplitViewItem(&item);
        let split_view = split.view();
        split_view.setFrame(frame(width));
        split_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        ground.addSubview(&split_view);
        view.addSubview_positioned_relativeTo(&ground, NSWindowOrderingMode::Below, None);
        lay_out(&ground, &item, width, 0.0);

        // What AppKit laid out says how far it keeps the sidebar from the
        // window's edges. The room is the same on each side.
        let margin = place_in(&ground, &item).origin.y.clamp(0.0, 16.0);
        if margin > 0.0 {
            lay_out(&ground, &item, width, margin);
            // The window itself shows around the panel, as the content beside
            // it does.
            if let Some(window) = view.window() {
                window.setBackgroundColor(Some(&NSColor::textBackgroundColor()));
            }
        }
        Some(Self {
            ground,
            item,
            _split: split,
            margin,
        })
    }

    /// How far AppKit keeps the sidebar from the window's edges.
    pub(crate) fn margin(&self) -> f64 {
        self.margin
    }

    /// Take `width` of the window, with the room around the sidebar.
    pub(crate) fn set_width(&self, width: f64) {
        lay_out(&self.ground, &self.item, width, self.margin);
    }

    /// Go to the edge the interface starts at now.
    pub(crate) fn turn(&self) {
        to_the_edge(&self.ground, &self.item, self.margin);
    }

    /// Whether the sidebar is in `view`.
    pub(crate) fn is_in(&self, view: &NSView) -> bool {
        // SAFETY: called on the main thread, and the view is retained.
        let parent = unsafe { self.ground.superview() };
        parent.is_some_and(|parent| std::ptr::eq::<NSView>(&*parent, view))
    }

    pub(crate) fn set_hidden(&self, hidden: bool) {
        self.ground.setHidden(hidden);
    }

    /// Take the sidebar out of its window.
    pub(crate) fn remove(self) {
        self.ground.removeFromSuperview();
    }
}

/// Give the sidebar in `ground` `width` of the window, where AppKit keeps it
/// `margin` from the window's edges and from the content beside it.
fn lay_out(ground: &Ground, item: &NSSplitViewItem, width: f64, margin: f64) {
    let height = ground.frame().size.height;
    ground.setFrameSize(NSSize::new(width - margin, height));
    set_thickness(item, width - 2.0 * margin);
    ground.layoutSubtreeIfNeeded();
    to_the_edge(ground, item, margin);
}

/// Where the sidebar is in `ground`.
fn place_in(ground: &Ground, item: &NSSplitViewItem) -> NSRect {
    let content = item.viewController(ground.mtm()).view();
    content.convertRect_toView(content.bounds(), Some(ground))
}

/// Put the sidebar `margin` from the edge of the window the interface starts
/// at, and have it stay there as the window changes its size. macOS 26 leaves
/// the room beside it in `ground` on the side where the Mac's own language
/// starts, whichever way the split view is told to go.
fn to_the_edge(ground: &Ground, item: &NSSplitViewItem, margin: f64) {
    // SAFETY: called on the main thread, and the view is retained.
    let Some(view) = (unsafe { ground.superview() }) else {
        return;
    };
    let sidebar = place_in(ground, item);
    let mut x = margin - sidebar.origin.x;
    let mut stays = NSAutoresizingMaskOptions::ViewHeightSizable;
    if is_right_to_left() {
        let end = sidebar.origin.x + sidebar.size.width;
        x = view.bounds().size.width - margin - end;
        stays |= NSAutoresizingMaskOptions::ViewMinXMargin;
    }
    ground.setAutoresizingMask(stays);
    ground.setFrameOrigin(NSPoint::new(x, 0.0));
}

/// Make `item` exactly `width` wide. The least width goes down before the
/// greatest does, and up after it, so that AppKit never has two that
/// contradict each other.
fn set_thickness(item: &NSSplitViewItem, width: f64) {
    item.setMinimumThickness(item.minimumThickness().min(width));
    item.setMaximumThickness(width);
    item.setMinimumThickness(width);
}
