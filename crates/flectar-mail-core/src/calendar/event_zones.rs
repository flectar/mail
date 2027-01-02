//! The time zones of an event's start and end, as the editor shows and sets
//! them (#2220).

use super::timezones::ensure;
use super::{
    CalendarParts, Component, SeriesClock, TzObservance, fmt_utc, iana_instant, iana_wall,
    line_tzid, parse_dt, parse_duration, property_is, resolve_dt, split_prop, split_value,
    windows_zones,
};
use crate::error::{CoreError, Result};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// One name for each place, without old ones. See data/README.md.
const NAMES: &str = include_str!("data/zone-names.txt");
const UTC: &str = "Etc/UTC";
pub const KEPT_ZONE_ERROR: &str =
    "this series has dates changed on their own, so its time zone can't be changed";

/// The zones of an event's start and end, by their IANA names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventZones {
    pub start: String,
    pub end: String,
}

/// The zones an event can be given. Those that Outlook has no name for are
/// left out for its calendars.
pub fn offered(microsoft: bool) -> impl Iterator<Item = &'static str> {
    std::iter::once(UTC)
        .chain(NAMES.lines())
        .filter(move |name| !microsoft || windows_zones::graph_time_zone(name).is_ok())
}

/// `text` as a search for a zone compares it: without case, accents or the
/// marks between the words of a name.
pub fn folded(text: &str) -> String {
    crate::search::fold(text).replace(['_', '/', '-'], " ")
}

/// This device's time zone.
pub fn device() -> Option<String> {
    super::local_zone().ok().map(|(name, _)| name)
}

fn known(name: &str) -> Option<jiff::tz::TimeZone> {
    jiff::tz::db().get(name).ok()
}

/// What the clocks in the zone `name` read at `ms`.
pub fn wall(name: &str, ms: i64) -> Option<NaiveDateTime> {
    iana_wall(&known(name)?, ms)
}

/// When the clocks there read `wall`, the first time where they do so twice.
/// None for a time that they skip.
pub fn instant(name: &str, wall: NaiveDateTime) -> Option<i64> {
    let zone = known(name)?;
    let at = iana_instant(&zone, wall)?;
    (iana_wall(&zone, at)? == wall).then_some(at)
}

/// How far the clocks there are ahead of UTC at `ms`, in minutes.
pub fn offset_minutes(name: &str, ms: i64) -> Option<i32> {
    let at = jiff::Timestamp::from_millisecond(ms).ok()?;
    Some(known(name)?.to_offset(at).seconds() / 60)
}

type Zones = HashMap<String, Vec<TzObservance>>;

/// The IANA name of the zone that a DTSTART or DTEND is in. None for a date,
/// for a time without a zone, and for a zone only its calendar knows.
fn zone_of(line: &str) -> Option<String> {
    let (_, value) = split_value(line)?;
    if !value.contains('T') {
        return None;
    }
    if value.trim().ends_with('Z') {
        return Some(UTC.into());
    }
    let id = line_tzid(line)?;
    let name = known(&id).and_then(|zone| zone.iana_name().map(str::to_owned));
    name.or_else(|| windows_zones::iana_name(&id).map(str::to_owned))
}

fn line<'a>(component: &'a Component, name: &str) -> Option<&'a str> {
    component
        .own_lines()
        .find(|line| property_is(line, &[name]))
}

/// The zones an event is in, when its copy names them. A single event in UTC
/// was given none, and a series there repeats on that clock.
pub(super) fn of(component: &Component) -> Option<EventZones> {
    let start = zone_of(line(component, "DTSTART")?)?;
    let end = line(component, "DTEND")
        .and_then(zone_of)
        .unwrap_or_else(|| start.clone());
    let named = ["DTSTART", "RRULE"]
        .iter()
        .filter_map(|name| line(component, name))
        .any(|line| line_tzid(line).is_some() || property_is(line, &["RRULE"]));
    (named || end != UTC).then_some(EventZones { start, end })
}

/// The zones that Outlook names for the start and the end of an event. None
/// for one made in UTC, and for a zone that only its mailbox knows.
pub(crate) fn of_outlook(start: Option<&str>, end: Option<&str>) -> Option<EventZones> {
    let name = |zone: Option<&str>| crate::exchange::time_zone::named(zone?).map(|(name, _)| name);
    let start = name(start)?;
    let end = name(end).unwrap_or_else(|| start.clone());
    let utc = |zone: &str| matches!(zone, UTC | "UTC");
    (!utc(&start) || !utc(&end)).then_some(EventZones { start, end })
}

/// The property `name` with the moment `ms` on the clocks of `zone`, or in
/// UTC where they don't tell it from an hour later.
pub(super) fn property(name: &str, zone: Option<&str>, ms: i64) -> (String, String) {
    zone.and_then(|zone| {
        let wall = wall(zone, ms)?;
        (instant(zone, wall)? == ms).then(|| {
            (
                format!("{name};TZID={zone}"),
                wall.format("%Y%m%dT%H%M%S").to_string(),
            )
        })
    })
    .unwrap_or_else(|| (name.to_owned(), fmt_utc(ms)))
}

/// Whether some of a series' dates are named by their start, which another
/// zone would leave without the date they stand for.
pub(super) fn kept(parts: &CalendarParts, uid: &str, zones: &Zones) -> bool {
    parts.components.iter().any(|component| {
        CalendarParts::event_key(component, zones).is_some_and(|key| {
            key.uid == uid
                && (key.recurrence_id_ms.is_some()
                    || component
                        .own_lines()
                        .any(|line| property_is(line, &["EXDATE", "RDATE"])))
        })
    })
}

/// `raw` with the event `uid` in `to`, at the same moments. A series repeats
/// on the clock of its start from then on.
pub(crate) fn put_in(raw: &str, uid: &str, to: &EventZones) -> Result<String> {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let index = parts
        .components
        .iter()
        .position(|component| {
            CalendarParts::event_key(component, &zones)
                .is_some_and(|key| key.uid == uid && key.recurrence_id_ms.is_none())
        })
        .ok_or_else(|| CoreError::NotFound("event's calendar copy".into()))?;
    let event = &parts.components[index];
    if of(event).as_ref() == Some(to) {
        return Ok(raw.to_owned());
    }
    if kept(&parts, uid, &zones) {
        return Err(CoreError::Other(KEPT_ZONE_ERROR.into()));
    }
    let moment = |line: &str| {
        let (_, value) = split_value(line)?;
        resolve_dt(value, line_tzid(line).as_deref(), &zones)
            .filter(|(_, date)| !date)
            .map(|(ms, _)| ms)
    };
    // All-day events are in no zone.
    let Some(start) = line(event, "DTSTART").and_then(moment) else {
        return Ok(raw.to_owned());
    };
    let end = match line(event, "DTEND") {
        Some(line) => moment(line),
        None => line(event, "DURATION")
            .and_then(split_value)
            .and_then(|(_, value)| parse_duration(value))
            .map(|length| start + length),
    };
    let written = |name: &str, zone: &str, ms: i64| -> Result<String> {
        let unknown = || CoreError::Other(format!("there is no time zone {zone:?}"));
        let wall = wall(zone, ms).ok_or_else(unknown)?;
        Ok(format!(
            "{name};TZID={zone}:{}",
            wall.format("%Y%m%dT%H%M%S")
        ))
    };
    // A series ends on the day that its rule has, on its own clock.
    let was = SeriesClock::of(event, &zones);
    let until = |rule: &str| -> Option<String> {
        let (head, value) = split_value(rule)?;
        let parts = value.split(';').map(|part| {
            let moved = part
                .strip_prefix("UNTIL=")
                .filter(|until| until.ends_with('Z'))
                .and_then(parse_dt)
                .and_then(|(ms, _)| was.wall(ms))
                .and_then(|there| iana_instant(&known(&to.start)?, there));
            moved.map_or_else(|| part.to_owned(), |ms| format!("UNTIL={}", fmt_utc(ms)))
        });
        Some(format!("{head}:{}", parts.collect::<Vec<_>>().join(";")))
    };
    let mut depth = 0usize;
    let mut lines = Vec::with_capacity(event.lines.len() + 1);
    for line in &event.lines {
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("BEGIN:") {
            depth += 1;
        }
        let name = split_prop(line).map(|(name, _, _)| name);
        match name.as_deref().filter(|_| depth == 1) {
            Some("DTSTART") => {
                lines.push(written("DTSTART", &to.start, start)?);
                if let Some(end) = end {
                    lines.push(written("DTEND", &to.end, end)?);
                }
            }
            Some("DTEND" | "DURATION") if end.is_some() => {}
            Some("RRULE") => lines.push(until(line).unwrap_or_else(|| line.clone())),
            _ => lines.push(line.clone()),
        }
        if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
        }
    }
    parts.components[index].lines = lines;
    for zone in [&to.start, &to.end] {
        ensure(&mut parts, zone, start)?;
    }
    Ok(parts.render())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zones(start: &str, end: &str) -> EventZones {
        EventZones {
            start: start.into(),
            end: end.into(),
        }
    }

    fn event(lines: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:one\r\n{lines}\
             SUMMARY:Flight\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDURATION:PT5M\r\n\
             END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    fn times(raw: &str) -> (i64, Option<i64>) {
        let event = super::super::parse_ics(raw).remove(0);
        (event.starts_at_ms, event.ends_at_ms)
    }

    fn read(raw: &str) -> Option<EventZones> {
        super::super::editor::read(raw, "one", None).zones
    }

    #[test]
    fn outlooks_names_say_the_zones_of_its_events() {
        let of = |start, end| of_outlook(Some(start), Some(end));
        assert_eq!(
            of("Eastern Standard Time", "Romance Standard Time"),
            Some(zones("America/New_York", "Europe/Paris"))
        );
        assert_eq!(
            of_outlook(Some("Asia/Tokyo"), None),
            Some(zones("Asia/Tokyo", "Asia/Tokyo"))
        );
        assert_eq!(of("UTC", "UTC"), None);
        assert_eq!(of("tzone://Microsoft/Utc", "UTC"), None);
        assert_eq!(of("tzone://Microsoft/Custom", "UTC"), None);
        assert_eq!(of_outlook(None, None), None);
    }

    /// The copy of an event from Outlook is in its zones, at the same moments.
    #[test]
    fn an_outlook_events_copy_is_in_its_zones() {
        let copy = |starts_at_ms, zones| {
            let event = super::super::IcsEvent {
                uid: "one".into(),
                starts_at_ms,
                ends_at_ms: Some(starts_at_ms + 3_600_000),
                ..Default::default()
            };
            let details = super::super::editor::EventEditorDetails {
                zones,
                ..Default::default()
            };
            super::super::editor::event_copy(&event, &details).unwrap()
        };
        let flight = Some(zones("America/New_York", "Europe/Paris"));
        // 2026-12-10T14:00:00Z
        let raw = copy(1_796_911_200_000, flight.clone());
        assert!(
            raw.contains("DTSTART;TZID=America/New_York:20261210T090000"),
            "{raw}"
        );
        assert!(
            raw.contains("DTEND;TZID=Europe/Paris:20261210T160000"),
            "{raw}"
        );
        assert_eq!(times(&raw), (1_796_911_200_000, Some(1_796_914_800_000)));
        assert_eq!(read(&raw), flight);
        assert_eq!(
            super::super::editor::graph_event_details(&raw).zones,
            flight
        );
        // The second of the two half past ones of the night the clocks go back.
        let second = 1_793_514_600_000;
        let raw = copy(second, Some(zones("America/New_York", "America/New_York")));
        assert!(raw.contains("DTSTART:20261101T063000Z"), "{raw}");
        assert_eq!(times(&raw), (second, Some(second + 3_600_000)));
        assert!(copy(second, None).contains("DTEND:20261101T073000Z"));
    }

    #[test]
    fn every_name_is_known_and_none_is_an_old_one() {
        let all: Vec<_> = offered(false).collect();
        assert!(all.iter().all(|name| known(name).is_some()));
        for name in ["Europe/Kyiv", "Asia/Kolkata", "America/Nuuk", "Etc/UTC"] {
            assert!(all.contains(&name), "{name}");
        }
        for name in ["Europe/Kiev", "Asia/Calcutta", "US/Eastern", "GMT"] {
            assert!(!all.contains(&name), "{name}");
        }
        let outlook: Vec<_> = offered(true).collect();
        assert!(outlook.contains(&"Europe/Madrid"));
        assert!(outlook.len() > 300 && outlook.len() <= all.len());
    }

    #[test]
    fn a_time_the_clocks_skip_is_no_moment_there() {
        let at = |day: u32, hour, minute| {
            chrono::NaiveDate::from_ymd_opt(2027, 3, day)
                .and_then(|day| day.and_hms_opt(hour, minute, 0))
                .unwrap()
        };
        // Madrid goes from 2:00 to 3:00 on 28 March.
        assert_eq!(instant("Europe/Madrid", at(28, 2, 30)), None);
        let ms = instant("Europe/Madrid", at(28, 3, 30)).unwrap();
        assert_eq!(wall("Europe/Madrid", ms), Some(at(28, 3, 30)));
        assert_eq!(wall("Asia/Kolkata", ms), Some(at(28, 7, 0)));
        assert_eq!(offset_minutes("Europe/Madrid", ms), Some(120));
        assert_eq!(offset_minutes("Asia/Kolkata", ms), Some(330));
        assert_eq!(instant("Europe/Nowhere", at(1, 1, 0)), None);
    }

    #[test]
    fn a_flight_ends_in_another_zone_at_the_same_moments() {
        for end in ["DTEND:20270301T180000Z\r\n", "DURATION:PT8H\r\n"] {
            let raw = event(&format!("DTSTART:20270301T100000Z\r\n{end}"));
            assert_eq!(read(&raw), None);
            let to = zones("Europe/Madrid", "America/New_York");
            let moved = put_in(&raw, "one", &to).unwrap();
            for line in [
                "DTSTART;TZID=Europe/Madrid:20270301T110000",
                "DTEND;TZID=America/New_York:20270301T130000",
                "DURATION:PT5M",
                "TZID:Europe/Madrid",
                "TZID:America/New_York",
            ] {
                assert_eq!(moved.matches(&format!("{line}\r\n")).count(), 1, "{line}");
            }
            assert_eq!(times(&moved), times(&raw));
            assert_eq!(read(&moved), Some(to.clone()));
            assert_eq!(put_in(&moved, "one", &to).unwrap(), moved);
            let there = put_in(&moved, "one", &zones(UTC, UTC)).unwrap();
            assert_eq!(read(&there), Some(zones(UTC, UTC)));
            assert_eq!(times(&there), times(&raw));
        }
    }

    #[test]
    fn a_zone_reads_by_its_name_in_windows_and_an_old_name_stays() {
        let at = |zone: &str| {
            read(&event(&format!(
                "DTSTART;TZID={zone}:20270301T100000\r\nDTEND;TZID={zone}:20270301T110000\r\n"
            )))
        };
        let madrid = at("Romance Standard Time").unwrap();
        assert_eq!(
            madrid.start,
            windows_zones::iana_name("Romance Standard Time").unwrap()
        );
        assert_eq!(at("Europe/Kiev"), Some(zones("Europe/Kiev", "Europe/Kiev")));
        assert_eq!(at("Somewhere"), None);
        assert_eq!(read(&event("DTSTART;VALUE=DATE:20270301\r\n")), None);
    }

    #[test]
    fn a_series_goes_on_the_clock_of_its_new_zone_to_the_same_day() {
        let raw = event(
            "DTSTART;TZID=Europe/Madrid:20270301T100000\r\n\
             DTEND;TZID=Europe/Madrid:20270301T110000\r\n\
             RRULE:FREQ=WEEKLY;UNTIL=20270405T215959Z\r\n",
        );
        let new = zones("America/New_York", "America/New_York");
        let moved = put_in(&raw, "one", &new).unwrap();
        assert!(moved.contains("DTSTART;TZID=America/New_York:20270301T040000\r\n"));
        // The end of 5 April there and not in Madrid.
        assert!(
            moved.contains("RRULE:FREQ=WEEKLY;UNTIL=20270406T035959Z\r\n"),
            "{moved}"
        );
        // A series in UTC repeats there, and says so.
        let utc = event("DTSTART:20270301T100000Z\r\nRRULE:FREQ=WEEKLY\r\n");
        assert_eq!(read(&utc), Some(zones(UTC, UTC)));
    }

    #[test]
    fn a_series_with_dates_of_their_own_keeps_its_zone() {
        let start = "DTSTART;TZID=Europe/Madrid:20270301T100000\r\nRRULE:FREQ=WEEKLY\r\n";
        let left_out = event(&format!(
            "{start}EXDATE;TZID=Europe/Madrid:20270308T100000\r\n"
        ));
        let changed = event(start).replace(
            "END:VCALENDAR",
            "BEGIN:VEVENT\r\nUID:one\r\n\
             RECURRENCE-ID;TZID=Europe/Madrid:20270308T100000\r\n\
             DTSTART;TZID=Europe/Madrid:20270308T120000\r\nEND:VEVENT\r\nEND:VCALENDAR",
        );
        for raw in [left_out, changed] {
            assert!(super::super::editor::read(&raw, "one", None).zones_kept);
            let same = zones("Europe/Madrid", "Europe/Madrid");
            assert_eq!(put_in(&raw, "one", &same).unwrap(), raw);
            assert!(put_in(&raw, "one", &zones("Asia/Tokyo", "Asia/Tokyo")).is_err());
        }
        assert!(!super::super::editor::read(&event(start), "one", None).zones_kept);
    }
}
