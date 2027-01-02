//! Events stored before the names Windows has for time zones were known here.
//! Their start was read on this device's clock, while their copy now reads in
//! the zone it names. What is stored follows the copy once (see
//! [`crate::db::repo::calendar::reread_windows_times`]).

use super::edit::{read_alone, renamed_occurrences};
use super::{
    CalendarParts, Component, IcsEvent, SeriesClock, TzObservance, line_tzid, parse_dt,
    property_is, repetition, split_value, windows_zones,
};
use crate::caldav::rrule::expand;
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
    pub(crate) all_day: bool,
    pub(crate) sequence: i64,
    pub(crate) dtstamp_ms: Option<i64>,
    /// The names of the occurrences that the copy has on their own.
    alone: Vec<i64>,
    series: Option<Series>,
}

/// The dates of a repeating event, by the start that was stored for it.
struct Series {
    dates: Dates,
    clock: SeriesClock,
    /// How far the clock it was read on was from UTC at its start. None for
    /// this device's.
    ahead: Option<i64>,
}

enum Dates {
    Rule {
        rule: String,
        starts_at: i64,
        length: i64,
        /// The calendar with the series alone, without the dates it leaves
        /// out. They and the cancelled ones have a name as well.
        calendar: String,
    },
    /// Those of a copy that has some of them without their series.
    Alone(Vec<i64>),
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

/// The calendar that stored events have as their copy. Those of one file all
/// have the same.
pub(crate) struct StoredCopy {
    parts: CalendarParts,
    zones: Zones,
    /// The UID of each component that is an event.
    uids: Vec<Option<String>>,
}

impl StoredCopy {
    /// None when no time of an event in `raw` is in a zone known by its
    /// Windows name alone.
    pub(crate) fn with_windows_names(raw: &str) -> Option<Self> {
        let parts = CalendarParts::parse(raw);
        let zones = parts.zones();
        let named = parts.components.iter().any(|component| {
            component.kind == "VEVENT" && times_by_windows_name(component, &zones)
        });
        // Most copies have none, so their events aren't read any further.
        if !named {
            return None;
        }
        let uids = parts
            .components
            .iter()
            .map(|component| CalendarParts::event_key(component, &zones).map(|key| key.uid))
            .collect();
        Some(Self { parts, zones, uids })
    }

    /// The event `uid`, stored as starting at `stored`: the whole event, or
    /// else the one occurrence that it stands for. None when its times name
    /// no such zone, or when the copy has several occurrences and none or
    /// more than one was stored at that time.
    pub(crate) fn times(&self, uid: &str, stored: i64) -> Option<StoredTimes> {
        let Self { parts, zones, uids } = self;
        let read_here = |component: &Component, event: &IcsEvent| {
            component
                .own_lines()
                .find(|line| property_is(line, &["DTSTART"]))
                .filter(|line| by_windows_name(line, zones))
                .and_then(|line| parse_dt(split_value(line)?.1))
                .map_or(event.starts_at_ms, |(at, _)| at)
                == stored
        };
        let own: Vec<(&Component, IcsEvent)> = parts
            .components
            .iter()
            .enumerate()
            .filter(|(index, _)| uids[*index].as_deref() == Some(uid))
            .filter_map(|(index, component)| Some((component, read_alone(parts, index, false)?)))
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
        if !times_by_windows_name(component, zones) {
            return None;
        }
        let here = read_here(component, event);
        let alone: Vec<i64> = own
            .iter()
            .filter_map(|(_, event)| event.recurrence_id_ms)
            .collect();
        let dates = match &event.rrule {
            Some(rule) => Some(Dates::Rule {
                rule: rule.clone(),
                starts_at: event.starts_at_ms,
                length: event.ends_at_ms.map_or(0, |end| end - event.starts_at_ms),
                calendar: all_dates(parts, component),
            }),
            None if whole.is_none() => Some(Dates::Alone(alone.clone())),
            None => None,
        };
        let series = dates
            // Stored right on another clock than this device's, its dates are
            // right as well.
            .filter(|_| !event.all_day && (here || event.starts_at_ms != stored))
            .and_then(|dates| {
                let clock = SeriesClock::of(component, zones);
                let wall = clock.wall(event.starts_at_ms)?;
                Some(Series {
                    dates,
                    ahead: (!here).then(|| wall.and_utc().timestamp_millis() - stored),
                    clock,
                })
            });
        Some(StoredTimes {
            starts_at: event.starts_at_ms,
            ends_at: event.ends_at_ms,
            read_here: here,
            all_day: event.all_day,
            sequence: event.sequence,
            dtstamp_ms: event.dtstamp_ms,
            alone,
            series,
        })
    }
}

impl StoredTimes {
    /// When the event ends now, which was stored from `starts_at` to
    /// `ends_at`: where the copy has it, or as long after its start as it was
    /// when `changed` says that the copy doesn't know its length. So it is
    /// when the copy has it end before it starts, after a change of the end
    /// alone that went up by the other clock.
    pub(crate) fn end_now(
        &self,
        starts_at: i64,
        ends_at: Option<i64>,
        changed: bool,
    ) -> Option<i64> {
        if changed || self.ends_at.is_some_and(|end| end < self.starts_at) {
            ends_at.map(|end| self.starts_at + (end - starts_at))
        } else {
            self.ends_at
        }
    }

    /// The name now of the occurrence of the series that was named `was`.
    /// None for one that is named right, or not known with certainty.
    pub(crate) fn name_now(&self, was: i64) -> Option<i64> {
        self.series.as_ref()?.name_now(was)
    }

    /// `raw` with each occurrence of the series `uid` changed or left out
    /// here by the name it had then under the one it has now. None when there
    /// is none.
    pub(crate) fn renamed(&self, raw: &str, uid: &str) -> Option<String> {
        let series = self.series.as_ref()?;
        let alone = self.alone.iter().copied();
        let mut names = repetition(raw).1.into_iter().chain(alone);
        names.any(|was| series.name_now(was).is_some()).then(|| {
            renamed_occurrences(raw, uid, |was| {
                series.name_now(was).map_or(0, |now| was - now)
            })
        })?
    }
}

/// The calendar with `series` alone, without the dates it leaves out.
fn all_dates(parts: &CalendarParts, series: &Component) -> String {
    let mut series = series.clone();
    series.lines.retain(|line| !property_is(line, &["EXDATE"]));
    let zones = parts.components.iter().filter(|it| it.kind == "VTIMEZONE");
    CalendarParts {
        properties: Vec::new(),
        components: zones.cloned().chain([series]).collect(),
    }
    .render()
}

impl Series {
    fn name_now(&self, was: i64) -> Option<i64> {
        let names: Vec<i64> = match &self.dates {
            Dates::Alone(names) => names.clone(),
            Dates::Rule {
                rule,
                starts_at,
                length,
                calendar,
            } => expand(
                rule,
                *starts_at,
                *length,
                false,
                Some(calendar),
                was - 2 * DAY_MS,
                was + 2 * DAY_MS,
            )?
            .into_iter()
            .map(|occurrence| occurrence.original)
            .collect(),
        };
        if names.iter().any(|name| name.abs_diff(was) < SAME_MS) {
            return None;
        }
        // When the clock it was read on had the one named so now.
        let then = |name: i64| {
            let wall = self.clock.wall(name)?;
            match self.ahead {
                Some(ahead) => Some(wall.and_utc().timestamp_millis() - ahead),
                None => SeriesClock::device().instant(wall),
            }
        };
        // Another clock than this device's may have been an hour off on other
        // days. So one that had that very time there isn't certain when
        // another is an hour from it.
        let off = |then: i64| match then.abs_diff(was) {
            0 => true,
            HOUR_MS => self.ahead.is_some(),
            _ => false,
        };
        let mut near = names
            .iter()
            .copied()
            .filter(|name| then(*name).is_some_and(off));
        near.next().filter(|_| near.next().is_none())
    }
}
