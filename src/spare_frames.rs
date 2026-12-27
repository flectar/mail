//! Gives back the memory that the windows only need for their next frames.
//!
//! On Wayland the software renderer draws into two buffers of the window's
//! size, as some compositors read the one they show for as long as it is on
//! screen. While nothing changes, the other one holds a picture nobody will
//! see: 4 MB for a small window and 32 MB for one of 4K. The idle step of
//! [`crate::memory`] returns its pages, and the next frame starts with a copy
//! of what is shown. On macOS there are up to two such pictures, of 17 MB
//! each for a small window on a Retina screen. On X11 and Windows a frame is
//! drawn into one picture and shown from another, and the first is returned.

use slint::winit_030::WinitWindowAccessor;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

/// A window that drew within this time of the idle step still draws, as with
/// a text cursor that blinks. Its buffers wait until that ends.
const STILL_DRAWN: Duration = Duration::from_secs(2);

thread_local! {
    static LAST_FRAME: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Whether the idle step comes again after a frame that no input led to.
    static AGAIN: Cell<bool> = const { Cell::new(false) };
}

/// A window draws a frame. The idle step follows the last one, so drawing
/// again and again wakes the app once more in all.
pub(crate) fn drawn() {
    LAST_FRAME.set(Some(Instant::now()));
    if AGAIN.get() {
        crate::memory::release_free_heap_when_idle();
    }
}

/// Return what the windows don't need while they rest, in the idle step.
/// `window` is any of them.
pub(crate) fn release_resting(window: &slint::Window) {
    release_after_the_last_frame(|| window.release_spare_frames());
}

fn release_after_the_last_frame(release: impl FnOnce() -> bool) {
    if LAST_FRAME
        .get()
        .is_some_and(|last| last.elapsed() < STILL_DRAWN)
    {
        // The step comes once more, whether or not another frame does, and
        // every frame until then pushes it back.
        AGAIN.set(true);
        crate::memory::release_free_heap_when_idle();
    } else {
        AGAIN.set(release());
    }
}

/// Return it now, as the system is short of memory.
pub(crate) fn release_now(window: &slint::Window) {
    AGAIN.set(window.release_spare_frames());
}

#[cfg(test)]
mod tests {
    use super::{AGAIN, LAST_FRAME, STILL_DRAWN, drawn, release_after_the_last_frame};
    use crate::memory::{on_ui_idle, release_free_heap_when_idle};
    use std::{
        cell::Cell,
        rc::Rc,
        time::{Duration, Instant},
    };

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

    /// The idle steps that came and those that released, with `held` as what
    /// a release answers.
    fn count_steps(held: bool) -> (Rc<Cell<u32>>, Rc<Cell<u32>>, impl Fn(u64)) {
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Clock(clock.clone()))).unwrap();
        let (steps, released) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        on_ui_idle({
            let (steps, released) = (steps.clone(), released.clone());
            move || {
                steps.set(steps.get() + 1);
                release_after_the_last_frame(|| {
                    released.set(released.get() + 1);
                    held
                });
            }
        });
        let pass = move |seconds: u64| {
            for _ in 0..seconds * 10 {
                clock.set(clock.get() + Duration::from_millis(100));
                slint::platform::update_timers_and_animations();
            }
        };
        (steps, released, pass)
    }

    /// The last frame was a while ago. Slint's clock is the test's own, the
    /// one frames are timed with isn't.
    fn frames_are_over() {
        LAST_FRAME.set(Instant::now().checked_sub(STILL_DRAWN));
    }

    #[test]
    fn a_frame_shortly_before_the_step_brings_one_more() {
        let (steps, released, pass) = count_steps(false);
        release_free_heap_when_idle();
        pass(2);
        drawn();
        pass(2);
        assert_eq!((steps.get(), released.get()), (1, 0), "it still drew");

        frames_are_over();
        pass(4);
        assert_eq!((steps.get(), released.get()), (2, 1), "without a new frame");
        pass(60);
        assert_eq!(steps.get(), 2, "and then not again");
    }

    #[test]
    fn frames_push_the_step_back() {
        let (steps, released, pass) = count_steps(true);
        drawn();
        release_free_heap_when_idle();
        pass(4);
        // A cursor that blinks for ten seconds.
        for _ in 0..10 {
            drawn();
            pass(1);
        }
        assert_eq!((steps.get(), released.get()), (1, 0));
        frames_are_over();
        pass(4);
        assert_eq!((steps.get(), released.get()), (2, 1));

        // A frame by itself takes the memory again, and one step returns it.
        assert!(AGAIN.get());
        drawn();
        frames_are_over();
        pass(60);
        assert_eq!((steps.get(), released.get()), (3, 2));
    }
}
