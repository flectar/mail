//! Gives back the memory that the windows only need for their next frames.
//!
//! On Wayland the software renderer draws into two buffers of the window's
//! size, as some compositors read the one they show for as long as it is on
//! screen. While nothing changes, the other one holds a picture nobody will
//! see: 4 MB for a small window and 32 MB for one of 4K. Once no window has
//! drawn for a while its pages are returned, and the next frame starts with a
//! copy of what is shown. On macOS there are up to two such pictures, of 17 MB
//! each for a small window on a Retina screen. On X11 and Windows a frame is
//! drawn into one picture and shown from another, and the first is returned.
//! The painted tiles of messages are packed in the same step.
//!
//! The first frame afterwards takes longer, on a 4K screen by about one
//! refresh. So the step waits until a pause is longer than reading what is on
//! screen takes, and doesn't come with the idle step of [`crate::memory`].

use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

/// How long no window has drawn a frame when the memory goes. Reading a
/// screen of a message takes 5 to 20 seconds, and scrolling on after that is
/// as quick as before.
pub(crate) const REST: Duration = Duration::from_secs(30);

/// Slint counts whole milliseconds, so a timer can be up to one early.
const TIMER_STEP: Duration = Duration::from_millis(2);

thread_local! {
    /// The last frame since the memory was returned.
    static LAST_FRAME: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Whether the next frame takes memory again, even one that no input led
    /// to.
    static AGAIN: Cell<bool> = const { Cell::new(false) };
    static TIMER: slint::Timer = slint::Timer::default();
    static RELEASE: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
}

/// Register, on the UI thread, what returns the memory. It answers whether
/// the next frame takes some again.
pub(crate) fn on_rest(release: impl Fn() -> bool + 'static) {
    RELEASE.with_borrow_mut(|current| *current = Some(Box::new(release)));
}

/// A window draws a frame.
pub(crate) fn drawn() {
    LAST_FRAME.set(Some(now()));
    if AGAIN.get() {
        return_after_rest();
    }
}

/// Return the memory once the windows have rested, if any drew since it was
/// last returned. Frames push that back without starting the timer again: it
/// looks at the last one when it fires.
pub(crate) fn return_after_rest() {
    if let Some(last) = LAST_FRAME.get()
        && !TIMER.with(slint::Timer::running)
    {
        wait(REST.saturating_sub(now() - last));
    }
}

fn wait(left: Duration) {
    TIMER.with(|timer| {
        timer.start(slint::TimerMode::SingleShot, left + TIMER_STEP, || {
            let left = LAST_FRAME
                .get()
                .map_or(Duration::ZERO, |last| REST.saturating_sub(now() - last));
            if left.is_zero() {
                return_now();
                crate::memory::release_free_heap();
            } else {
                wait(left);
            }
        });
    });
}

/// Return it now, as the windows rest or the system is short of memory.
pub(crate) fn return_now() {
    LAST_FRAME.set(None);
    AGAIN.set(RELEASE.with_borrow(|release| release.as_ref().is_some_and(|release| release())));
}

fn now() -> Instant {
    #[cfg(test)]
    return tests::now();
    #[cfg(not(test))]
    Instant::now()
}

#[cfg(test)]
mod tests {
    use super::{AGAIN, REST, drawn, on_rest, return_after_rest, return_now};
    use std::{
        cell::Cell,
        rc::Rc,
        sync::LazyLock,
        time::{Duration, Instant},
    };

    thread_local! {
        static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    /// Frames and Slint's timers go by the same clock.
    pub(super) fn now() -> Instant {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        *START + CLOCK.get()
    }

    struct Clock;

    impl slint::platform::Platform for Clock {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Err(slint::PlatformError::NoPlatform)
        }

        fn duration_since_start(&self) -> Duration {
            CLOCK.get()
        }
    }

    /// How often the memory was returned, with `held` as what that answers.
    fn count_returns(held: bool) -> Rc<Cell<u32>> {
        slint::platform::set_platform(Box::new(Clock)).unwrap();
        let returned = Rc::new(Cell::new(0));
        on_rest({
            let returned = returned.clone();
            move || {
                returned.set(returned.get() + 1);
                held
            }
        });
        returned
    }

    /// Lets `seconds` pass and counts the wakeups in them.
    fn pass(seconds: u64) -> u32 {
        let end = CLOCK.get() + Duration::from_secs(seconds);
        let mut wakeups = 0;
        while let Some(next) = slint::platform::duration_until_next_timer_update()
            && CLOCK.get() + next <= end
        {
            CLOCK.set(CLOCK.get() + next);
            slint::platform::update_timers_and_animations();
            wakeups += 1;
        }
        CLOCK.set(end);
        wakeups
    }

    #[test]
    fn a_frame_during_the_wait_pushes_it_back() {
        let returned = count_returns(false);
        drawn();
        assert_eq!(pass(3), 0);
        return_after_rest();
        assert_eq!(pass(17), 0);
        // Read for 20 seconds, then scroll on.
        for _ in 0..60 {
            drawn();
            CLOCK.set(CLOCK.get() + Duration::from_millis(16));
        }
        return_after_rest();
        assert_eq!(pass(28), 1, "the timer looks at the last frame");
        assert_eq!(returned.get(), 0);
        assert_eq!(pass(2), 1);
        assert_eq!(returned.get(), 1);
        assert_eq!(pass(600), 0, "nothing wakes the app at rest");
    }

    #[test]
    fn a_frame_by_itself_takes_and_returns_it_once_more() {
        let returned = count_returns(true);
        drawn();
        return_after_rest();
        assert_eq!((pass(REST.as_secs() + 1), returned.get()), (1, 1));
        assert!(AGAIN.get());
        drawn();
        assert_eq!((pass(REST.as_secs() + 1), returned.get()), (1, 2));
        assert_eq!((pass(60), returned.get()), (0, 2));
    }

    #[test]
    fn input_that_draws_nothing_starts_no_timer() {
        let returned = count_returns(true);
        return_after_rest();
        assert_eq!((pass(60), returned.get()), (0, 0));
        drawn();
        return_after_rest();
        pass(60);
        assert_eq!(returned.get(), 1);
        return_after_rest();
        assert_eq!((pass(60), returned.get()), (0, 1));
    }

    #[test]
    fn a_frame_after_a_return_that_left_nothing_waits_for_input() {
        let returned = count_returns(false);
        drawn();
        return_now();
        drawn();
        assert_eq!((pass(60), returned.get()), (0, 1));
        return_after_rest();
        assert_eq!((pass(1), returned.get()), (1, 2));
    }
}
