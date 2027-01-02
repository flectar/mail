//! An event's time in its own time zone, as its details show it under this
//! device's (`EventOwnTime` in ui/event-own-time.slint).

use crate::calendar::{LocalCalendarEvent, LocalCalendarState};
use crate::calendar_editor::{EditorZones, editor_wall};
use crate::date_format::{DateFormats, DateStyle};
use crate::{AppWindow, EventOwnTime, InboxState, calendar_zones};
use chrono::{NaiveDate, NaiveDateTime, Timelike};
use flectar_mail_core::calendar::event_zones::EventZones;
use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct OwnTime {
    pub(crate) times: String,
    pub(crate) zone: String,
    pub(crate) end: String,
    pub(crate) end_zone: String,
}

/// None to show for an event whose clocks read the same as this device's.
pub(crate) fn own_time(
    event: &LocalCalendarEvent,
    zones: &EventZones,
    formats: &DateFormats,
) -> OwnTime {
    let zones = EditorZones::of(Some(zones), None);
    let start = event.editor_start(&zones.start);
    let end = event.given_end.map(|_| event.editor_end(&zones));
    let here = |ms: i64| editor_wall(ms, "");
    let same = editor_wall(event.occurrence_start, &zones.start) == here(event.occurrence_start)
        && event
            .given_end
            .is_none_or(|end| editor_wall(end, &zones.end) == here(end));
    if event.all_day || event.private || same {
        return OwnTime::default();
    }
    // With the date where that isn't the one before it.
    let time = |at: NaiveDateTime, before: NaiveDate| {
        if at.date() == before {
            formats.time(at.hour(), at.minute())
        } else {
            formats.date_time(DateStyle::Medium, at)
        }
    };
    let starts = time(start, event.date);
    let ends = end
        .filter(|end| *end != start || zones.start != zones.end)
        .map(|end| time(end, start.date()));
    let zone = calendar_zones::place(&zones.start);
    match ends {
        Some(end) if zones.start != zones.end => OwnTime {
            times: starts,
            zone,
            end,
            end_zone: calendar_zones::place(&zones.end),
        },
        ends => OwnTime {
            times: ends.map_or_else(|| starts.clone(), |end| formats.range(&starts, &end)),
            zone,
            ..OwnTime::default()
        },
    }
}

fn show(app: &AppWindow, own: &OwnTime) {
    let ui = app.global::<EventOwnTime>();
    ui.set_times(own.times.as_str().into());
    ui.set_zone(own.zone.as_str().into());
    ui.set_end(own.end.as_str().into());
    ui.set_end_zone(own.end_zone.as_str().into());
}

pub(crate) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    calendar: &Rc<RefCell<LocalCalendarState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<EventOwnTime>();
    let (weak, state, calendar, runtime) = (
        app.as_weak(),
        Rc::clone(state),
        Rc::clone(calendar),
        runtime.clone(),
    );
    ui.on_load(move |event_id, occurrence| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let occurrence = occurrence.parse::<i64>().ok();
        let core = state.borrow().core.clone();
        let own = core
            .and_then(|core| {
                let details =
                    runtime.block_on(core.event_editor_details(i64::from(event_id), occurrence));
                // The details say nothing of it then.
                details
                    .inspect_err(|error| tracing::warn!(%error, "an event's time zone isn't known"))
                    .ok()?
                    .zones
            })
            .and_then(|zones| {
                let calendar = calendar.borrow();
                let event = calendar.events.iter().find(|event| {
                    event.id == event_id
                        && (occurrence.is_none() || event.recurrence_id == occurrence)
                })?;
                Some(own_time(event, &zones, &crate::date_format::current()))
            })
            .unwrap_or_default();
        show(&app, &own);
    });
}
