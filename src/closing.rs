//! The work the app does as it closes, however it ends.
//!
//! `run` has it done once its event loop has ended. On macOS the app can end
//! without that: Quit in the menu bar, Command-Q, Quit in the Dock and
//! logging out have AppKit end the process itself, and nothing after the
//! event loop runs (#1277). AppKit tells the app first, which is where
//! `terminate(_:)`'s documentation puts this work.

use std::cell::RefCell;

thread_local! {
    static WORK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// Have `work` done as the app closes. It outlives the caller on macOS, so it
/// holds the app's state weakly.
pub(crate) fn prepare(work: impl FnOnce() + 'static) {
    WORK.with(|slot| *slot.borrow_mut() = Some(Box::new(work)));
    #[cfg(target_os = "macos")]
    macos::finish_with_the_app();
}

/// The app is closing: do the work, unless it is done.
pub(crate) fn finish() {
    if let Some(work) = WORK.with(|slot| slot.borrow_mut().take()) {
        work();
    }
}

#[cfg(all(look_library, target_os = "macos"))]
pub(crate) use macos::as_appkit_ends_the_app;
#[cfg(target_os = "macos")]
pub(crate) use macos::stay_open_while;

#[cfg(target_os = "macos")]
mod macos {
    use block2::RcBlock;
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{MainThreadMarker, sel};
    use objc2_app_kit::{
        NSApplication, NSApplicationTerminateReply, NSApplicationWillTerminateNotification,
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter};
    use std::cell::RefCell;
    use std::ptr::NonNull;

    thread_local! {
        static STAYS: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
    }

    /// Have AppKit ask `stays` before it ends the app, which stays open while
    /// the answer is yes, as an app with an unsaved document does.
    pub(crate) fn stay_open_while(stays: impl Fn() -> bool + 'static) {
        extern "C-unwind" fn should_terminate(
            _delegate: *mut AnyObject,
            _selector: Sel,
            _app: *mut AnyObject,
        ) -> NSApplicationTerminateReply {
            let stays = STAYS.with_borrow(|stays| stays.as_ref().is_some_and(|stays| stays()));
            if stays {
                NSApplicationTerminateReply::TerminateCancel
            } else {
                NSApplicationTerminateReply::TerminateNow
            }
        }

        let Some(main_thread) = MainThreadMarker::new() else {
            return;
        };
        STAYS.set(Some(Box::new(stays)));
        // SAFETY: AppKit takes this reply for its question.
        unsafe {
            crate::platform::app_delegate::answer(
                main_thread,
                sel!(applicationShouldTerminate:),
                should_terminate,
            );
        }
    }

    /// Call `work` when AppKit is about to end the process.
    pub(crate) fn as_appkit_ends_the_app(work: impl Fn() + 'static) {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| work());
        // SAFETY: the name is AppKit's own constant. AppKit posts it on the
        // main thread, where the observer without a queue is called too.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillTerminateNotification),
                None,
                None,
                &block,
            )
        };
        // The observer lasts as long as the app.
        std::mem::forget(observer);
    }

    pub(super) fn finish_with_the_app() {
        as_appkit_ends_the_app(|| {
            // Messages may still have to leave, so the windows go first, as
            // the main window does when the app ends itself.
            if let Some(main_thread) = MainThreadMarker::new() {
                for window in NSApplication::sharedApplication(main_thread).windows() {
                    window.orderOut(None);
                }
            }
            super::finish();
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn the_closing_work_is_done_once() {
        super::finish();
        let done = Rc::new(Cell::new(0));
        let counted = Rc::clone(&done);
        // What Quit ends inside AppKit reaches it first, and `run` after it
        // where the app goes on.
        super::WORK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || counted.set(counted.get() + 1)));
        });
        super::finish();
        super::finish();
        assert_eq!(done.get(), 1);
    }
}
