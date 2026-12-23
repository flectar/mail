//! A swipe in from the left edge of the screen, which goes a page back in the
//! system's own apps. An iPhone has no other Back than the one an app draws.

use crate::AppWindow;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_ui_kit::{
    UIGestureRecognizer, UIGestureRecognizerDelegate, UIGestureRecognizerState, UIRectEdge,
    UIScreenEdgePanGestureRecognizer, UIScrollViewDecelerationRateNormal, UITouch,
};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use std::cell::Cell;
use std::time::{Duration, Instant};

/// UIKit gives the finger that closes one of its menus to the window as well, a
/// turn of the run loop after the menu began to close. This leaves time for a
/// slow turn, and no finger that chose something in the menu is at the edge so
/// soon.
const CLOSING: Duration = Duration::from_millis(300);

thread_local! {
    /// When a menu of UIKit's last began to close.
    static MENU_CLOSED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// A menu of UIKit's begins to close.
#[cfg(uikit_look)]
pub(crate) fn system_menu_closes() {
    MENU_CLOSED.set(Some(Instant::now()));
}

struct Ivars {
    app: slint::Weak<AppWindow>,
    /// The finger closed a menu, and that is all it does: a page of UIKit's
    /// stays where it is then.
    closed_menu: Cell<bool>,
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
        /// A finger comes down at the edge.
        #[unsafe(method(gestureRecognizer:shouldReceiveTouch:))]
        fn should_receive(&self, _swipe: &UIGestureRecognizer, _finger: &UITouch) -> bool {
            let closed = MENU_CLOSED.get().is_some_and(|closed| closed.elapsed() < CLOSING);
            self.ivars().closed_menu.set(closed);
            // The swipe keeps it from the page in either case.
            true
        }
    }

    impl EdgeSwipe {
        #[unsafe(method(swiped:))]
        fn swiped(&self, swipe: &UIScreenEdgePanGestureRecognizer) {
            let ivars = self.ivars();
            if swipe.state() != UIGestureRecognizerState::Ended || ivars.closed_menu.get() {
                return;
            }
            let Some(view) = swipe.view() else {
                return;
            };
            let moved = swipe.translationInView(Some(&view)).x;
            let speed = swipe.velocityInView(Some(&view)).x;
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
            closed_menu: Cell::new(false),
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
        swipe.setEdges(UIRectEdge::Left);
        swipe.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        // The page under the finger hears of a touch once it is no swipe. That
        // is where the touch began and what it did since, so a finger that
        // scrolls from the edge isn't lost on it.
        swipe.setDelaysTouchesBegan(true);
        view.addGestureRecognizer(&swipe);
        // The main window lasts as long as the app, and UIKit doesn't keep
        // what it tells.
        std::mem::forget(target);
    });
}
