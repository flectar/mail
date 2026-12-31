//! Work that waits until the main window has drawn its next frame (#1066).
//!
//! A zero timer isn't enough: on Wayland a redraw waits until the compositor
//! has shown the previous frame, so a timer started with the redraw request
//! can run before the frame is drawn. The main window's event filter
//! (`window_chrome`) reports each redraw instead. Where nothing reports them,
//! as in tests and on mobile, callers do their work at once.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

/// How long work waits for a frame that doesn't come, as when the window is
/// hidden.
const LONGEST_WAIT: Duration = Duration::from_millis(50);

/// The time of a frame on a screen that shows 60 a second.
const ONE_FRAME: Duration = Duration::from_millis(16);

/// How long work waits for the first frame of a start, which a slow GPU driver
/// can take this long for.
const LONGEST_START: Duration = Duration::from_secs(5);

type Work = Rc<Cell<Option<Box<dyn FnOnce()>>>>;

thread_local! {
    static REPORTED: Cell<bool> = const { Cell::new(false) };
    static DRAWN: Cell<bool> = const { Cell::new(false) };
    static WAITING: RefCell<Vec<Work>> = const { RefCell::new(Vec::new()) };
    /// What the first frame goes before, in order.
    static PIECES: RefCell<VecDeque<Box<dyn FnOnce()>>> = const { RefCell::new(VecDeque::new()) };
    static PIECES_RUN: Cell<bool> = const { Cell::new(false) };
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

/// Whether the main window has drawn a frame that shows.
#[cfg_attr(not(desktop), allow(dead_code))]
pub(crate) fn is_drawn() -> bool {
    DRAWN.get()
}

/// Called when the main window is about to draw a frame: the work waiting
/// for it runs once the frame is drawn.
#[cfg_attr(not(desktop), allow(dead_code))]
pub(crate) fn redraw() {
    DRAWN.set(true);
    let waiting = WAITING.take();
    if waiting.is_empty() && PIECES.with_borrow(VecDeque::is_empty) {
        return;
    }
    slint::Timer::single_shot(Duration::ZERO, move || {
        for work in waiting {
            run(&work);
        }
        run_pieces();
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

/// Runs `f` once what the window has now is on the screen: right after its next
/// frame, or after the time of a frame where redraws aren't reported.
pub(crate) fn once_shown(f: impl FnOnce() + 'static) {
    if is_reported() {
        after_next_frame(f);
    } else {
        slint::Timer::single_shot(ONE_FRAME, f);
    }
}

/// Runs `f` once the main window's first frame is on the screen, so that what
/// the window doesn't need is made after it. Call it before that frame, and
/// only when the window shows. Each `f` has a turn of the event loop to itself,
/// in the order they came, so a message that is ready shows in between.
pub(crate) fn after_first_frame(f: impl FnOnce() + 'static) {
    PIECES.with_borrow_mut(|pieces| pieces.push_back(Box::new(f)));
    slint::Timer::single_shot(LONGEST_START, run_pieces);
}

fn run_pieces() {
    if !PIECES.with_borrow(VecDeque::is_empty) && !PIECES_RUN.replace(true) {
        slint::Timer::single_shot(Duration::ZERO, run_piece);
    }
}

fn run_piece() {
    if let Some(f) = PIECES.with_borrow_mut(VecDeque::pop_front) {
        f();
    }
    PIECES_RUN.set(false);
    run_pieces();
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
        // Where nothing reports a frame, what has to be seen gets the time of one.
        let shown = Rc::new(Cell::new(0));
        let show = || {
            let shown = shown.clone();
            once_shown(move || shown.set(shown.get() + 1));
        };
        show();
        advance(Duration::ZERO);
        assert_eq!(shown.get(), 0);
        advance(ONE_FRAME);
        assert_eq!(shown.get(), 1);

        report_redraws();
        // Where a frame is reported, nothing waits any longer once it is drawn.
        show();
        advance(ONE_FRAME);
        assert_eq!(shown.get(), 1, "no frame drawn yet");
        redraw();
        advance(Duration::ZERO);
        assert_eq!(shown.get(), 2);
        advance(LONGEST_WAIT);
        assert_eq!(shown.get(), 2);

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

        // What the window doesn't need comes one by one after all other work.
        let order = Rc::new(RefCell::new(String::new()));
        let note = |name: char| {
            let order = order.clone();
            move || order.borrow_mut().push(name)
        };
        after_first_frame(note('a'));
        after_first_frame(note('b'));
        after_next_frame(note('w'));
        advance(LONGEST_WAIT - Duration::from_millis(1));
        assert_eq!(*order.borrow(), "", "no frame drawn yet");
        redraw();
        for expected in ["w", "wa", "wab", "wab"] {
            advance(Duration::ZERO);
            assert_eq!(*order.borrow(), expected);
        }
        after_first_frame(note('c'));
        advance(LONGEST_START);
        advance(Duration::ZERO);
        assert_eq!(*order.borrow(), "wabc", "without a frame as well");
    }
}
