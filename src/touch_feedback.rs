//! What a finger feels on a phone as something answers it, and how long it
//! holds still until then (ui/touch-feedback.slint). Both are the phone's own.

use crate::{AppWindow, TouchFeedback};
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use std::time::Duration;

/// What a finger does.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Touch {
    /// It has held still for long enough.
    Held,
    /// It starts a swipe or a pull.
    Begun,
    /// Letting go of that would act now, or no longer would.
    Armed(bool),
}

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
    let weak = app.as_weak();
    feedback.on_since_press(move || {
        weak.upgrade().map_or(0, |app| {
            milliseconds(WindowInner::from_pub(app.window()).time_since_press())
        })
    });
    refresh(app);
}

fn milliseconds(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

/// The user may have chosen another time to hold something while the app was
/// away. UI thread only.
pub(crate) fn refresh(app: &AppWindow) {
    if let Some(time) = crate::platform::hold_time(app.window()) {
        app.global::<TouchFeedback>()
            .set_hold_time(milliseconds(time));
    }
}
