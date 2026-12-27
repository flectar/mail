//! Work that waits until the main window has drawn its next frame (#1066).
//!
//! A zero timer isn't enough: on Wayland a redraw waits until the compositor
//! has shown the previous frame, so a timer started with the redraw request
//! can run before the frame is drawn. The main window's event filter
//! (`window_chrome`) reports each redraw instead. Where nothing reports them,
//! as in tests and on mobile, callers do their work at once.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// How long work waits for a frame that doesn't come, as when the window is
/// hidden.
const LONGEST_WAIT: Duration = Duration::from_millis(50);

type Work = Rc<Cell<Option<Box<dyn FnOnce()>>>>;

thread_local! {
    static REPORTED: Cell<bool> = const { Cell::new(false) };
    static WAITING: RefCell<Vec<Work>> = const { RefCell::new(Vec::new()) };
}

/// Called by the main window's event filter once it reports redraws.
#[cfg_attr(not(desktop), allow(dead_code))]
pub(crate) fn report_redraws() {
    REPORTED.set(true);
}

/// Whether the main window reports its redraws, so work can wait for one.
pub(crate) fn is_reported() -> bool {
    REPORTED.get()
}

/// Called when the main window is about to draw a frame: the work waiting
/// for it runs once the frame is drawn.
#[cfg_attr(not(desktop), allow(dead_code))]
pub(crate) fn redraw() {
    let waiting = WAITING.take();
    if waiting.is_empty() {
        return;
    }
    slint::Timer::single_shot(Duration::ZERO, move || {
        for work in waiting {
            run(&work);
        }
    });
}

/// Runs `f` once the main window has drawn its next frame, or after
/// [`LONGEST_WAIT`] when it draws none, or at once where redraws aren't
/// reported.
pub(crate) fn after_next_frame(f: impl FnOnce() + 'static) {
    if !is_reported() {
        f();
        return;
    }
    let work: Work = Rc::new(Cell::new(Some(Box::new(f))));
    WAITING.with_borrow_mut(|waiting| waiting.push(Rc::clone(&work)));
    slint::Timer::single_shot(LONGEST_WAIT, move || run(&work));
}

fn run(work: &Work) {
    if let Some(f) = work.take() {
        f();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Clock(Rc<Cell<Duration>>);

    impl slint::platform::Platform for Clock {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Err(slint::PlatformError::NoPlatform)
        }

        fn duration_since_start(&self) -> Duration {
            self.0.get()
        }
    }

    #[test]
    fn work_waits_for_the_next_frame_where_redraws_are_reported() {
        // Unreported, work runs at once.
        let ran = Rc::new(Cell::new(0));
        after_next_frame({
            let ran = ran.clone();
            move || ran.set(ran.get() + 1)
        });
        assert_eq!(ran.get(), 1);

        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Clock(clock.clone()))).unwrap();
        let advance = |by: Duration| {
            clock.set(clock.get() + by);
            slint::platform::update_timers_and_animations();
        };
        report_redraws();
        after_next_frame({
            let ran = ran.clone();
            move || ran.set(ran.get() + 1)
        });
        advance(Duration::from_millis(5));
        assert_eq!(ran.get(), 1, "no frame drawn yet");
        redraw();
        advance(Duration::ZERO);
        assert_eq!(ran.get(), 2, "runs once the frame is drawn");
        advance(LONGEST_WAIT);
        assert_eq!(ran.get(), 2, "and only once");

        // Without a frame, it runs after the longest wait.
        after_next_frame({
            let ran = ran.clone();
            move || ran.set(ran.get() + 1)
        });
        advance(LONGEST_WAIT);
        assert_eq!(ran.get(), 3);
        redraw();
        advance(Duration::ZERO);
        assert_eq!(ran.get(), 3);
    }
}
