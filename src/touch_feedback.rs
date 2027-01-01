//! What a finger feels on a phone as something answers it, and how long it
//! holds still until then (ui/touch-feedback.slint). Both are the phone's own.
//! When a finger came down is told on every system.

#[cfg(mobile)]
use crate::AppWindow;
use crate::TouchFeedback;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use std::time::Duration;

/// What a finger does.
#[cfg(mobile)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum Touch {
    /// It has held still for long enough.
    Held,
    /// It starts a swipe or a pull.
    Begun,
    /// Letting go of that would act now, or no longer would.
    Armed(bool),
}

#[cfg(mobile)]
pub(crate) fn watch(app: &AppWindow) {
    let feedback = app.global::<TouchFeedback>();
    let weak = app.as_weak();
    let feel = move |touch| {
        if let Some(app) = weak.upgrade() {
            crate::platform::touch_feedback(app.window(), touch);
        }
    };
    feedback.on_held({
        let feel = feel.clone();
        move || feel(Touch::Held)
    });
    feedback.on_begun({
        let feel = feel.clone();
        move || feel(Touch::Begun)
    });
    feedback.on_armed(move |on| feel(Touch::Armed(on)));
    refresh(app);
}

/// Answer when `window` was pressed last, and how long ago that was.
pub(crate) fn tell_presses<T>(window: &T)
where
    T: ComponentHandle + 'static,
    for<'a> TouchFeedback<'a>: slint::Global<'a, T>,
{
    let feedback = window.global::<TouchFeedback>();
    let weak = window.as_weak();
    feedback.on_since_press(move || {
        weak.upgrade().map_or(0, |window| {
            milliseconds(WindowInner::from_pub(window.window()).time_since_press())
        })
    });
    let weak = window.as_weak();
    feedback.on_press_time(move || {
        weak.upgrade()
            .and_then(|window| WindowInner::from_pub(window.window()).time_of_press())
            .map_or(0, |time| milliseconds(time.into()))
    });
}

fn milliseconds(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

/// The user may have chosen another time to hold something while the app was
/// away. UI thread only.
#[cfg(mobile)]
pub(crate) fn refresh(app: &AppWindow) {
    if let Some(time) = crate::platform::hold_time(app.window()) {
        app.global::<TouchFeedback>()
            .set_hold_time(milliseconds(time));
    }
}
