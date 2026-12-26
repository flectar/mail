//! A tap on the status bar, which takes a page back to its top in the
//! system's own apps. UIKit asks a scroll view of its own and nothing else
//! (https://developer.apple.com/documentation/uikit/uiscrollview/scrollstotop).
//! The app draws its pages itself, so one that shows nothing answers for them.
//! An iPad has pages side by side, and there UIKit asks the view below the tap
//! without saying where that was, so several of them lie along its status bar.

use crate::AppWindow;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_ui_kit::{UIDevice, UIScrollView, UIScrollViewDelegate, UIUserInterfaceIdiom};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;

/// How far a view reaches on an iPad, which is as wide as what a finger should have to press
/// (https://developer.apple.com/design/human-interface-guidelines/accessibility).
const REACH: f64 = 44.0;
/// They go across the largest iPad together.
const VIEWS: usize = 32;

define_class!(
    /// Hears of the taps.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailStatusBar"]
    #[ivars = slint::Weak<AppWindow>]
    struct StatusBar;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for StatusBar {}

    // SAFETY: the method has the signature UIKit declares.
    unsafe impl UIScrollViewDelegate for StatusBar {
        /// The status bar was tapped above this view, which itself stays where
        /// it is, so that UIKit asks it again.
        #[unsafe(method(scrollViewShouldScrollToTop:))]
        fn should_scroll_to_top(&self, view: &UIScrollView) -> bool {
            let x = (view.frame().origin.x + REACH / 2.0) as f32;
            let _ = self
                .ivars()
                .upgrade_in_event_loop(move |app| app.invoke_status_bar_tapped(x));
            false
        }
    }
);

/// Listens at the top of the main window, once it is made.
pub(crate) fn watch_status_bar(app: &AppWindow) {
    let app = app.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(app) = app.upgrade() else {
            return;
        };
        if app.window().winit_window().await.is_err() {
            return;
        }
        let (Some(page), Some(main_thread)) = (
            super::window::ui_view(app.window()),
            MainThreadMarker::new(),
        ) else {
            return;
        };
        let target = StatusBar::alloc(main_thread).set_ivars(app.as_weak());
        // SAFETY: the signature of NSObject's initializer.
        let target: Retained<StatusBar> = unsafe { msg_send![super(target), init] };
        // On an iPhone every page is as wide as the screen, and UIKit is only
        // sure to ask a view that is alone.
        let idiom = UIDevice::currentDevice(main_thread).userInterfaceIdiom();
        let views = if idiom == UIUserInterfaceIdiom::Pad {
            VIEWS
        } else {
            1
        };
        for index in 0..views {
            // The last one goes on, for a window on a larger screen. None has
            // any height.
            let width = if index + 1 < views { REACH } else { 10_000.0 };
            let place = CGRect::new(
                CGPoint::new(index as f64 * REACH, 0.0),
                CGSize::new(width, 0.0),
            );
            let view = UIScrollView::initWithFrame(UIScrollView::alloc(main_thread), place);
            // UIKit asks only a view that has somewhere to go, so it stands a
            // little below its top.
            view.setContentSize(CGSize::new(2.0, 2.0));
            view.setContentOffset(CGPoint::new(0.0, 2.0));
            // SAFETY: the target outlives the view, as below.
            unsafe { view.setDelegate(Some(ProtocolObject::from_ref(&*target))) };
            // Since iOS 26 a scroll view dims and blurs what lies at its edges.
            if view.respondsToSelector(sel!(topEdgeEffect)) {
                view.topEdgeEffect().setHidden(true);
                view.bottomEdgeEffect().setHidden(true);
                view.leftEdgeEffect().setHidden(true);
                view.rightEdgeEffect().setHidden(true);
            }
            page.addSubview(&view);
        }
        // The main window lasts as long as the app, and UIKit doesn't keep
        // what it tells.
        std::mem::forget(target);
    });
}
