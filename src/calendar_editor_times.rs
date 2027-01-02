//! The event editor's times in the window: `CalendarEditorTimes` in
//! ui/dialogs/calendar-event-dialog.slint, kept by `calendar_editor`'s rules.
//! It needs only the generated global, so the editor's UI test runs it too.

use crate::calendar_editor::{
    EditorFields, EditorTiming, EditorZones, EventTimeError, editor_timestamp, editor_wall,
};
use crate::{CalendarEditorProblem, CalendarEditorTimes, calendar_zones};
use chrono::{NaiveDateTime, Timelike};
use flectar_mail_core::calendar::event_zones;
use slint::{ComponentHandle, Global, ModelRc, VecModel};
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
}

/// Shows an event's zones as the editor opens it. `kept` is whether it has to
/// stay in them.
pub(crate) fn open_zones(
    times: &CalendarEditorTimes<'_>,
    timing: &EditorTiming,
    fields: &EditorFields,
    kept: bool,
) {
    let zones = timing.zones();
    times.set_two_zones(zones.start != zones.end);
    times.set_zones_kept(kept);
    show_zones(times, zones, fields);
}

/// The zones shown, with their distance from UTC on the event's day, and when
/// that is on this device's clock.
fn show_zones(times: &CalendarEditorTimes<'_>, zones: &EditorZones, fields: &EditorFields) {
    let of = |shown: Option<NaiveDateTime>, zone: &str| {
        let at = shown.and_then(|shown| editor_timestamp(shown, false, false, zone).ok());
        let here = at
            .filter(|_| !fields.all_day && !zone.is_empty())
            .and_then(|at| editor_wall(at, ""))
            .filter(|here| Some(*here) != shown);
        let day = at.unwrap_or_else(|| shown.unwrap_or_default().and_utc().timestamp_millis());
        let label = calendar_zones::label(zone, day);
        let (date, minutes) = here.map_or_else(Default::default, |here| {
            (
                here.format("%Y-%m-%d").to_string(),
                (here.hour() * 60 + here.minute()) as i32,
            )
        });
        (label, date, minutes)
    };
    let (label, date, minutes) = of(fields.start(), &zones.start);
    times.set_start_zone(zones.start.as_str().into());
    times.set_start_zone_label(label.into());
    times.set_start_here_date(date.into());
    times.set_start_here_minutes(minutes);
    let (label, date, minutes) = of(fields.end(), &zones.end);
    times.set_end_zone(zones.end.as_str().into());
    times.set_end_zone_label(label.into());
    times.set_end_here_date(date.into());
    times.set_end_here_minutes(minutes);
}

/// What the editor says of times it can't save: under the end for an end
/// before the start, and under the time the clocks skip.
pub(crate) fn problem(
    error: EventTimeError,
    fields: &EditorFields,
    zones: &EditorZones,
) -> CalendarEditorProblem {
    match error {
        EventTimeError::EndBeforeStart => CalendarEditorProblem::EndBeforeStart,
        EventTimeError::MissingLocalTime => {
            let start_on_clock = fields.start().is_some_and(|start| {
                editor_timestamp(start, fields.all_day, false, &zones.start).is_ok()
            });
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

    install_zones(component, timing);
}

/// The time zones: the picker's search, and what is chosen there.
fn install_zones<C>(component: &C, timing: Rc<RefCell<EditorTiming>>)
where
    C: ComponentHandle + 'static,
    for<'a> CalendarEditorTimes<'a>: Global<'a, C>,
{
    let times = component.global::<CalendarEditorTimes>();
    let weak = component.as_weak();
    let shown_timing = Rc::clone(&timing);
    times.on_zones_searched(move |for_end, outlook| {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let times = component.global::<CalendarEditorTimes>();
        let fields = fields(&times);
        let timing = shown_timing.borrow();
        let zones = timing.zones();
        let (shown, zone) = if for_end {
            (fields.end(), &zones.end)
        } else {
            (fields.start(), &zones.start)
        };
        let day = shown
            .or_else(|| fields.start())
            .unwrap_or_default()
            .and_utc()
            .timestamp_millis();
        let query = times.get_zone_query();
        let rows = calendar_zones::matching(&query, &times.get_device_zone(), outlook, day);
        // A search starts on its best match.
        times.set_zone_row(if query.trim().is_empty() {
            calendar_zones::row_of(&rows, zone, outlook)
        } else {
            -1
        });
        times.set_zone_rows(ModelRc::new(VecModel::from(rows)));
    });

    let choose = Rc::new(
        move |times: &CalendarEditorTimes<'_>, change: &dyn Fn(&mut EditorZones)| {
            let fields = fields(times);
            let mut timing = timing.borrow_mut();
            let mut zones = timing.zones().clone();
            change(&mut zones);
            if zones != *timing.zones() {
                // An end that now comes before the start says so.
                let _ = timing.zones_chosen(zones, &fields);
                check(times, &timing, &fields);
            }
        },
    );

    let weak = component.as_weak();
    let chosen = Rc::clone(&choose);
    times.on_zone_chosen(move |index, for_end, outlook| {
        let Some((component, zone)) = weak.upgrade().zip(calendar_zones::chosen(index, outlook))
        else {
            return;
        };
        let times = component.global::<CalendarEditorTimes>();
        let apart = times.get_two_zones();
        chosen(&times, &|zones| {
            if !for_end {
                zones.start = zone.into();
            }
            if for_end || !apart {
                zones.end = zone.into();
            }
        });
    });

    let weak = component.as_weak();
    let together = Rc::clone(&choose);
    times.on_two_zones_changed(move || {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let times = component.global::<CalendarEditorTimes>();
        if !times.get_two_zones() {
            together(&times, &|zones| zones.end.clone_from(&zones.start));
        }
    });

    let weak = component.as_weak();
    times.on_calendar_changed(move |outlook| {
        let Some(component) = weak.upgrade() else {
            return;
        };
        // A zone that the calendar chosen now can't take goes back to this
        // device's.
        let taken = |zone: &str| {
            zone.is_empty() || event_zones::offered(outlook).any(|offered| offered == zone)
        };
        choose(&component.global::<CalendarEditorTimes>(), &|zones| {
            for zone in [&mut zones.start, &mut zones.end] {
                if !taken(zone) {
                    zone.clear();
                }
            }
        });
    });
}

/// Shows what is wrong with the times shown, as saving would find it.
pub(crate) fn check(times: &CalendarEditorTimes<'_>, timing: &EditorTiming, fields: &EditorFields) {
    times.set_problem(timing.check(fields).map_or_else(
        |error| problem(error, fields, timing.zones()),
        |()| CalendarEditorProblem::None,
    ));
    show_zones(times, timing.zones(), fields);
}
