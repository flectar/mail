//! Events stored before the names Windows has for time zones were known here.
//! Their start was read on this device's clock, while their copy now reads in
//! the zone it names. What is stored follows the copy once (see
//! [`crate::db::repo::calendar::reread_windows_times`]).

use super::edit::{read_alone, renamed_occurrences};
use super::{
    CalendarParts, Component, IcsEvent, SeriesClock, TzObservance, line_tzid, parse_dt, parse_ics,
    property_is, repetition, split_value, windows_zones,
};
use crate::caldav::rrule::expand;
use chrono::DateTime;
use std::collections::HashMap;

const SAME_MS: u64 = 60_000;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

type Zones = HashMap<String, Vec<TzObservance>>;

/// An event whose start or end is in a zone known by its Windows name alone,
/// as its copy reads now.
pub(crate) struct StoredTimes {
    pub(crate) starts_at: i64,
    pub(crate) ends_at: Option<i64>,
    /// Whether the time stored is the copy's on this device's clock.
    pub(crate) read_here: bool,
    pub(crate) sequence: i64,
    pub(crate) dtstamp_ms: Option<i64>,
    series: Option<Series>,
}

/// The dates of a repeating event, by the start that was stored for it.
struct Series {
    rule: String,
    starts_at: i64,
    length: i64,
    clock: SeriesClock,
    /// How far the clock it was read on was from UTC at its start.
    ahead: i64,
}

/// Whether `line` is in a zone known by its Windows name alone.
fn by_windows_name(line: &str, zones: &Zones) -> bool {
    line_tzid(line).is_some_and(|id| {
        !zones.contains_key(&id)
            && jiff::tz::db().get(&id).is_err()
            && windows_zones::iana_name(&id).is_some()
    })
}

fn times_by_windows_name(component: &Component, zones: &Zones) -> bool {
    component
        .own_lines()
        .any(|line| property_is(line, &["DTSTART", "DTEND"]) && by_windows_name(line, zones))
}

/// Whether the calendar `raw` has an event for [`StoredTimes::of`].
pub(crate) fn has_windows_names(raw: &str) -> bool {
    let parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    parts
        .components
        .iter()
        .any(|component| component.kind == "VEVENT" && times_by_windows_name(component, &zones))
}

impl StoredTimes {
    /// The event `uid` of the calendar `raw`, stored as starting at `stored`:
    /// the whole event, or else the one occurrence that it stands for. None
    /// when its times name no such zone, or when the copy has several
    /// occurrences and none or more than one was stored at that time.
    pub(crate) fn of(raw: &str, uid: &str, stored: i64) -> Option<Self> {
        let parts = CalendarParts::parse(raw);
        let zones = parts.zones();
        let read_here = |component: &Component, event: &IcsEvent| {
            component
                .own_lines()
                .find(|line| property_is(line, &["DTSTART"]))
                .filter(|line| by_windows_name(line, &zones))
                .and_then(|line| parse_dt(split_value(line)?.1))
                .map_or(event.starts_at_ms, |(at, _)| at)
                == stored
        };
        let own: Vec<(&Component, IcsEvent)> = parts
            .components
            .iter()
            .enumerate()
            .filter(|(_, component)| component.kind == "VEVENT")
            .filter_map(|(index, component)| Some((component, read_alone(&parts, index, false)?)))
            .filter(|(_, event)| event.uid == uid)
            .collect();
        let whole = own
            .iter()
            .find(|(_, event)| event.recurrence_id_ms.is_none());
        let (component, event) = match (whole, own.as_slice()) {
            (Some(whole), _) => whole,
            (None, [only]) => only,
            (None, several) => {
                let mut stored = several
                    .iter()
                    .filter(|(component, event)| read_here(component, event));
                stored.next().filter(|_| stored.next().is_none())?
            }
        };
        if !times_by_windows_name(component, &zones) {
            return None;
        }
        let series = event
            .rrule
            .clone()
            .filter(|_| !event.all_day)
            .and_then(|rule| {
                let clock = SeriesClock::of(component, &zones);
                let wall = clock.wall(event.starts_at_ms)?;
                Some(Series {
                    rule,
                    starts_at: event.starts_at_ms,
                    length: event.ends_at_ms.map_or(0, |end| end - event.starts_at_ms),
                    ahead: wall.and_utc().timestamp_millis() - stored,
                    clock,
                })
            });
        Some(Self {
            starts_at: event.starts_at_ms,
            ends_at: event.ends_at_ms,
            read_here: read_here(component, event),
            sequence: event.sequence,
            dtstamp_ms: event.dtstamp_ms,
            series,
        })
    }

    /// When the event ends now, which was stored from `starts_at` to
    /// `ends_at`: where the copy has it, or as long after its start as it was
    /// when `changed` says that the copy doesn't know its length.
    pub(crate) fn end_now(
        &self,
        starts_at: i64,
        ends_at: Option<i64>,
        changed: bool,
    ) -> Option<i64> {
        if changed {
            ends_at.map(|end| self.starts_at + (end - starts_at))
        } else {
            self.ends_at
        }
    }

    /// The name now of the occurrence of the series in `raw` that was named
    /// `was`. None for one that is named right, or not known.
    pub(crate) fn name_now(&self, raw: &str, was: i64) -> Option<i64> {
        self.series.as_ref()?.name_now(raw, was)
    }

    /// `raw` with each occurrence of the series `uid` changed or left out
    /// here by the name it had then under the one it has now. None when there
    /// is none.
    pub(crate) fn renamed(&self, raw: &str, uid: &str) -> Option<String> {
        let series = self.series.as_ref()?;
        let changed = parse_ics(raw)
            .into_iter()
            .filter(|event| event.uid == uid)
            .filter_map(|event| event.recurrence_id_ms);
        let mut names = repetition(raw).1.into_iter().chain(changed);
        names
            .any(|was| series.name_now(raw, was).is_some())
            .then(|| {
                renamed_occurrences(raw, uid, |was| {
                    series.name_now(raw, was).map_or(0, |now| was - now)
                })
            })?
    }
}

impl Series {
    fn name_now(&self, raw: &str, was: i64) -> Option<i64> {
        let read = DateTime::from_timestamp_millis(was + self.ahead)?.naive_utc();
        let about = self.clock.instant(read)?;
        let mut names: Vec<i64> = expand(
            &self.rule,
            self.starts_at,
            self.length,
            false,
            Some(raw),
            about - 2 * DAY_MS,
            about + 2 * DAY_MS,
        )?
        .into_iter()
        .map(|occurrence| occurrence.original)
        .collect();
        if names.iter().any(|name| name.abs_diff(was) < SAME_MS) {
            return None;
        }
        // The clock it was read on may have changed on other days.
        names.retain(|name| {
            self.clock
                .wall(*name)
                .is_some_and(|wall| (wall - read).num_milliseconds().unsigned_abs() <= HOUR_MS)
        });
        match names[..] {
            [name] => Some(name),
            _ => None,
        }
    }
}
