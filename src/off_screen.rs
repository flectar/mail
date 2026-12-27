//! What a phone's app gives back while it isn't on the screen.
//!
//! The system keeps a picture of the app and draws nothing of it, while it
//! ends the apps that hold the most memory first. The tiles of the open
//! message are the largest part that would have to be painted again. They
//! leave the window packed, and are back before its next picture.

use std::{
    cell::RefCell,
    sync::atomic::{AtomicBool, Ordering},
};

static ON_SCREEN: AtomicBool = AtomicBool::new(true);

type Follow = Box<dyn Fn(bool)>;

thread_local! {
    static FOLLOW: RefCell<Option<Follow>> = const { RefCell::new(None) };
}

/// Register, on the UI thread, what follows the app off the screen and back.
/// It is told more than once of the same.
pub(crate) fn on_change(follow: impl Fn(bool) + 'static) {
    FOLLOW.with_borrow_mut(|current| *current = Some(Box::new(follow)));
}

/// The app left the screen or is about to come back to it, from any thread.
/// [`follow`] has to run next, on the UI thread.
pub(crate) fn set_on_screen(on_screen: bool) {
    ON_SCREEN.store(on_screen, Ordering::Relaxed);
}

/// Bring the window in line with where the app is by now, which counts when
/// it left and came back in a moment.
pub(crate) fn follow() {
    FOLLOW.with_borrow(|follow| {
        if let Some(follow) = follow {
            follow(ON_SCREEN.load(Ordering::Relaxed));
        }
    });
}

/// The app has been idle for a moment. A message can be painted off the
/// screen too, as its pictures arrive.
pub(crate) fn follow_after_rest() {
    if !ON_SCREEN.load(Ordering::Relaxed) {
        follow();
    }
}
