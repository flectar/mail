//! The app's questions as the system's own alerts, AppKit's on a Mac and
//! UIKit's on an iPhone and an iPad. A window asks for one with what the
//! question says (`SystemAlerts` in ui/looks/apple/system-alert.slint), gets a
//! number for it, and hears under that number what someone answered.
//!
//! The system gives an alert its form.

mod content;

use crate::{AlertAnswer, AlertRequest, SystemAlerts};
use slint::{ComponentHandle, Global, ModelRc, Weak};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[cfg(appkit_look)]
#[path = "alerts/appkit.rs"]
mod system;
#[cfg(uikit_look)]
#[path = "alerts/uikit.rs"]
mod system;

/// An alert that is open, or opens in a moment.
struct Open {
    number: i32,
    alert: system::Alert,
    /// Where its answer goes.
    alerts: Weak<SystemAlerts<'static>>,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    static LAST: Cell<i32> = const { Cell::new(0) };
}

/// Ask the questions of `window` with the system's alerts.
pub(super) fn serve<'a, W>(window: &'a W)
where
    W: ComponentHandle + 'static,
    SystemAlerts<'a>: Global<'a, W, StaticSelf = SystemAlerts<'static>>,
{
    let alerts = SystemAlerts::get(window);
    alerts.on_show({
        let window = window.as_weak();
        let alerts = alerts.as_weak();
        let held = Rc::new(Cell::new(0_usize));
        move |request| {
            let Some(number) = open(&window, &alerts, &request) else {
                return ModelRc::default();
            };
            held.set(held.get() + 1);
            if let Some(alerts) = alerts.upgrade() {
                alerts.set_open(true);
            }
            let alerts = alerts.clone();
            let held = held.clone();
            super::Held::model(number, move |number| {
                close(number);
                held.set(held.get() - 1);
                // The part of the window that held it may be going just now, or
                // about to ask again.
                let alerts = alerts.clone();
                let held = held.clone();
                super::soon(move || {
                    if held.get() == 0
                        && let Some(alerts) = alerts.upgrade()
                    {
                        alerts.set_open(false);
                    }
                });
            })
        }
    });
    alerts.set_live(true);
}

/// Open an alert once the event that asks for it is over. The number stands
/// for it from now on. A window that can't show one now has none, and then the
/// app draws the question itself.
fn open<W: ComponentHandle + 'static>(
    window: &Weak<W>,
    alerts: &Weak<SystemAlerts<'static>>,
    request: &AlertRequest,
) -> Option<i32> {
    let number = LAST.get().checked_add(1).unwrap_or(1);
    let alert = system::Alert::new(window.upgrade()?.window(), request, number)?;
    LAST.set(number);
    let alerts = alerts.clone();
    OPEN.with_borrow_mut(|open| {
        open.push(Open {
            number,
            alert,
            alerts,
        });
    });
    super::once_over(move || begin(number));
    Some(number)
}

/// Show the alert of that number, unless the question was taken back.
fn begin(number: i32) {
    let alert = OPEN.with_borrow(|open| {
        let open = open.iter().find(|open| open.number == number)?;
        Some(open.alert.clone())
    });
    if let Some(alert) = alert {
        alert.begin(number);
    }
}

/// Someone answered the question of that number.
fn answered(number: i32, answer: i32) {
    if let Some(open) = take(number) {
        let _ = open.alerts.upgrade_in_event_loop(move |alerts| {
            alerts.set_answer(AlertAnswer {
                alert: number,
                answer,
            });
        });
    }
}

/// Take back the question of that number, if it still waits for its answer. Its
/// window can be in the middle of letting go of a part of itself, so the alert
/// closes a moment later.
fn close(number: i32) {
    if let Some(open) = take(number) {
        super::soon(move || open.alert.end());
    }
}

fn take(number: i32) -> Option<Open> {
    OPEN.try_with(|open| {
        let mut open = open.borrow_mut();
        let at = open.iter().position(|open| open.number == number)?;
        Some(open.remove(at))
    })
    .ok()
    .flatten()
}
