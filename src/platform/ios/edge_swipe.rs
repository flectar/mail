//! A swipe in from the edge of the screen the interface starts at, which goes a
//! page back in the system's own apps. An iPhone has no other Back than the one
//! an app draws.

use crate::AppWindow;
use i_slint_core::mirroring::is_right_to_left;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_ui_kit::{
    UIGestureRecognizer, UIGestureRecognizerDelegate, UIGestureRecognizerState, UIRectEdge,
    UIScreenEdgePanGestureRecognizer, UIScrollViewDecelerationRateNormal, UITouch,
};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use std::cell::{Cell, OnceCell};

thread_local! {
    /// When a menu of UIKit's last began to close, by the clock of the touches.
    static MENU_CLOSED: Cell<f64> = const { Cell::new(0.0) };
    /// The main window's, which lasts as long as the app.
    static SWIPE: OnceCell<Retained<UIScreenEdgePanGestureRecognizer>> =
        const { OnceCell::new() };
}

/// A menu of UIKit's begins to close.
#[cfg(uikit_look)]
pub(crate) fn system_menu_closes() {
    MENU_CLOSED.set(objc2_foundation::NSProcessInfo::processInfo().systemUptime());
}

struct Ivars {
    app: slint::Weak<AppWindow>,
    /// When the swipe's finger came down.
    came_down: Cell<f64>,
}

define_class!(
    /// Hears of the swipes.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailEdgeSwipe"]
    #[ivars = Ivars]
    struct EdgeSwipe;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for EdgeSwipe {}

    // SAFETY: the method has the signature UIKit declares.
    unsafe impl UIGestureRecognizerDelegate for EdgeSwipe {
        /// A finger comes down on the page.
        #[unsafe(method(gestureRecognizer:shouldReceiveTouch:))]
        fn should_receive(&self, swipe: &UIGestureRecognizer, finger: &UITouch) -> bool {
            if swipe.numberOfTouches() == 0 {
                self.ivars().came_down.set(finger.timestamp());
            }
            true
        }
    }

    impl EdgeSwipe {
        #[unsafe(method(swiped:))]
        fn swiped(&self, swipe: &UIScreenEdgePanGestureRecognizer) {
            let ivars = self.ivars();
            if swipe.state() != UIGestureRecognizerState::Ended {
                return;
            }
            // UIKit gives the finger that closes one of its menus to the window as
            // well. Closing the menu is all it does: a page of UIKit's stays where
            // it is then.
            if ivars.came_down.get() < MENU_CLOSED.get() {
                return;
            }
            let Some(view) = swipe.view() else {
                return;
            };
            let into_the_page = if is_right_to_left() { -1.0 } else { 1.0 };
            let moved = swipe.translationInView(Some(&view)).x * into_the_page;
            let speed = swipe.velocityInView(Some(&view)).x * into_the_page;
            // A flick glides on as what a finger scrolls does, which keeps this
            // much of its speed each millisecond
            // (https://developer.apple.com/videos/play/wwdc2018/803/).
            // SAFETY: a constant of UIKit's.
            let kept = unsafe { UIScrollViewDecelerationRateNormal };
            let glides = speed / 1000.0 * kept / (1.0 - kept);
            // It goes back when that takes it past the middle of the screen.
            if moved + glides > view.bounds().size.width / 2.0 {
                let _ = ivars.app.upgrade_in_event_loop(|app| {
                    // A menu the app draws over the page closes first, as at a
                    // tap beside it.
                    if !crate::popup_back::close_top_popup(app.window()) {
                        app.invoke_swiped_from_edge();
                    }
                });
            }
        }
    }
);

/// Listens at the edge the interface starts at now.
pub(super) fn turn() {
    SWIPE.with(|swipe| {
        if let Some(swipe) = swipe.get() {
            swipe.setEdges(if is_right_to_left() {
                UIRectEdge::Right
            } else {
                UIRectEdge::Left
            });
        }
    });
}

/// Listens for swipes on the main window, once it is made.
pub(crate) fn watch_edge_swipes(app: &AppWindow) {
    let app = app.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(app) = app.upgrade() else {
            return;
        };
        if app.window().winit_window().await.is_err() {
            return;
        }
        let (Some(view), Some(main_thread)) = (
            super::window::ui_view(app.window()),
            MainThreadMarker::new(),
        ) else {
            return;
        };
        let target = EdgeSwipe::alloc(main_thread).set_ivars(Ivars {
            app: app.as_weak(),
            came_down: Cell::new(0.0),
        });
        // SAFETY: the signature of NSObject's initializer.
        let target: Retained<EdgeSwipe> = unsafe { msg_send![super(target), init] };
        // SAFETY: the target has the method, which takes the recognizer.
        let swipe = unsafe {
            UIScreenEdgePanGestureRecognizer::initWithTarget_action(
                UIScreenEdgePanGestureRecognizer::alloc(main_thread),
                Some(&target),
                Some(sel!(swiped:)),
            )
        };
        swipe.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        // The page under the finger hears of a touch once it is no swipe. That
        // is where the touch began and what it did since, so a finger that
        // scrolls from the edge isn't lost on it.
        swipe.setDelaysTouchesBegan(true);
        SWIPE.with(|kept| _ = kept.set(swipe.clone()));
        turn();
        view.addGestureRecognizer(&swipe);
        // UIKit doesn't keep what it tells.
        std::mem::forget(target);
    });
}
