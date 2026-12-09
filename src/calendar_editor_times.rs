//! The event editor's times in the window: `CalendarEditorTimes` in
//! ui/dialogs/calendar-event-dialog.slint, kept by `calendar_editor`'s rules.
//! It needs only the generated global, so the editor's UI test runs it too.

use crate::calendar_editor::{EditorFields, EditorTiming, EventTimeError, editor_timestamp};
use crate::{CalendarEditorProblem, CalendarEditorTimes};
use slint::{ComponentHandle, Global};
use std::{cell::RefCell, rc::Rc};

/// The times as the editor shows them.
pub(crate) fn fields(times: &CalendarEditorTimes<'_>) -> EditorFields {
    EditorFields {
        start_date: times.get_start_date().into(),
        start_minutes: times.get_start_minutes(),
        end_date: times.get_end_date().into(),
        end_minutes: times.get_end_minutes(),
        all_day: times.get_all_day(),
    }
}

/// Shows `fields` in the editor, with nothing wrong with them.
pub(crate) fn show(times: &CalendarEditorTimes<'_>, fields: &EditorFields) {
    times.set_all_day(fields.all_day);
    times.set_start_date(fields.start_date.as_str().into());
    times.set_start_minutes(fields.start_minutes);
    times.set_end_date(fields.end_date.as_str().into());
    times.set_end_minutes(fields.end_minutes);
    times.set_problem(CalendarEditorProblem::None);
    times.set_keep_duration(true);
}

/// What the editor says of times it can't save: under the end for an end
/// before the start, and under the time the clocks skip.
pub(crate) fn problem(error: EventTimeError, fields: &EditorFields) -> CalendarEditorProblem {
    match error {
        EventTimeError::EndBeforeStart => CalendarEditorProblem::EndBeforeStart,
        EventTimeError::MissingLocalTime => {
            let start_on_clock = fields
                .start()
                .is_some_and(|start| editor_timestamp(start, fields.all_day, false).is_ok());
            if start_on_clock {
                CalendarEditorProblem::EndNotOnClock
            } else {
                CalendarEditorProblem::StartNotOnClock
            }
        }
    }
}

/// Keeps the times in `component`'s editor: a new start moves the end along,
/// a new end sets the event's length, and each change shows what is wrong
/// with the times, if anything.
pub(crate) fn install<C>(component: &C, timing: Rc<RefCell<EditorTiming>>)
where
    C: ComponentHandle + 'static,
    for<'a> CalendarEditorTimes<'a>: Global<'a, C>,
{
    let times = component.global::<CalendarEditorTimes>();

    let weak = component.as_weak();
    let start_timing = Rc::clone(&timing);
    times.on_start_changed(move || {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let times = component.global::<CalendarEditorTimes>();
        let mut fields = fields(&times);
        if let Some((date, minutes)) = start_timing.borrow().start_changed(&fields) {
            times.set_end_date(date.as_str().into());
            times.set_end_minutes(minutes);
            fields.end_date = date;
            fields.end_minutes = minutes;
        }
        check(&times, &start_timing.borrow(), &fields);
    });

    let weak = component.as_weak();
    let end_timing = Rc::clone(&timing);
    times.on_end_changed(move || {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let times = component.global::<CalendarEditorTimes>();
        let fields = fields(&times);
        // An end before the start keeps the length the event had, and says so.
        let _ = end_timing.borrow_mut().end_changed(&fields);
        check(&times, &end_timing.borrow(), &fields);
    });

    let weak = component.as_weak();
    let mode_timing = Rc::clone(&timing);
    times.on_mode_changed(move || {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let times = component.global::<CalendarEditorTimes>();
        let fields = fields(&times);
        let _ = mode_timing.borrow_mut().mode_changed(&fields);
        check(&times, &mode_timing.borrow(), &fields);
    });
    let weak = component.as_weak();
    times.on_lock_changed(move || {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let times = component.global::<CalendarEditorTimes>();
        let fields = fields(&times);
        if timing
            .borrow_mut()
            .set_locked(times.get_keep_duration(), &fields)
            .is_err()
        {
            times.set_keep_duration(false);
        }
        check(&times, &timing.borrow(), &fields);
    });
}

/// Shows what is wrong with the times shown, as saving would find it.
fn check(times: &CalendarEditorTimes<'_>, timing: &EditorTiming, fields: &EditorFields) {
    times.set_problem(timing.check(fields).map_or_else(
        |error| problem(error, fields),
        |()| CalendarEditorProblem::None,
    ));
}
