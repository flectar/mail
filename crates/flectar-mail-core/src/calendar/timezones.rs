//! Portable VTIMEZONE definitions from the bundled Jiff tzdb, not the host's
//! zoneinfo. Enumerate the entire RFC 5545 year range, then compress a trailing
//! run of at least 400 identical Gregorian yearly transitions into an unbounded
//! RRULE. Irregular transitions remain explicit RDATEs; no finite DST horizon
//! can silently turn an unbounded series into a fixed-offset series.
use std::collections::BTreeMap;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};

use super::{CalendarParts, Component};
use crate::error::{CoreError, Result};

const WALL: &str = "%Y%m%dT%H%M%S";
const MAX_TRANSITIONS: usize = 32_000;

pub(super) fn local_zone() -> Result<(String, jiff::tz::TimeZone)> {
    let bad = || {
        CoreError::Other("the local time zone is unavailable; configure an IANA time zone before creating a timed repeating event".into())
    };
    // An explicitly configured but invalid TZ must not be hidden by a guess
    // from /etc/localtime. It may describe a completely different clock.
    let id = match std::env::var("TZ") {
        Ok(id) => id.strip_prefix(':').unwrap_or(&id).to_owned(),
        Err(std::env::VarError::NotPresent) => iana_time_zone::get_timezone().map_err(|_| bad())?,
        Err(_) => return Err(bad()),
    };
    let zone = jiff::tz::db().get(&id).map_err(|_| bad())?;
    Ok((id, zone))
}

pub(super) fn ensure(parts: &mut CalendarParts, id: &str) -> Result<()> {
    if parts
        .components
        .iter()
        .any(|c| c.kind == "VTIMEZONE" && CalendarParts::zone_id(c).as_deref() == Some(id))
    {
        return Ok(());
    }
    // Unknown server clocks stay untouched. Do not invent a definition from
    // the device clock or replace a named zone by UTC.
    let Ok(zone) = jiff::tz::db().get(id) else {
        return Ok(());
    };
    let definition = definition(id, &zone)?;
    let at = parts
        .components
        .iter()
        .position(|c| c.kind == "VEVENT")
        .unwrap_or(parts.components.len());
    parts.components.insert(at, definition);
    Ok(())
}

// Offset pair, daylight flag, and a yearly month/ordinal-weekday/time pattern.
type Pattern = (i32, i32, bool, u32, i32, u32, u32);

fn pattern(from: i32, to: i32, daylight: bool, wall: NaiveDateTime) -> Pattern {
    let ordinal = if wall
        .date()
        .checked_add_signed(Duration::days(7))
        .is_none_or(|d| d.month() != wall.month())
    {
        -1
    } else {
        (wall.day() as i32 - 1) / 7 + 1
    };
    (
        from,
        to,
        daylight,
        wall.month(),
        ordinal,
        wall.weekday().num_days_from_monday(),
        wall.num_seconds_from_midnight(),
    )
}

fn offset(value: i32) -> String {
    let sign = if value < 0 { '-' } else { '+' };
    let value = value.unsigned_abs();
    if value.is_multiple_of(60) {
        format!("{sign}{:02}{:02}", value / 3600, value / 60 % 60)
    } else {
        format!(
            "{sign}{:02}{:02}{:02}",
            value / 3600,
            value / 60 % 60,
            value % 60
        )
    }
}

fn observance(
    lines: &mut Vec<String>,
    from: i32,
    to: i32,
    daylight: bool,
    dates: &[NaiveDateTime],
    rule: Option<String>,
) {
    let kind = if daylight { "DAYLIGHT" } else { "STANDARD" };
    lines.extend([
        format!("BEGIN:{kind}"),
        format!("DTSTART:{}", dates[0].format(WALL)),
        format!("TZOFFSETFROM:{}", offset(from)),
        format!("TZOFFSETTO:{}", offset(to)),
    ]);
    if let Some(rule) = rule {
        lines.push(format!("RRULE:{rule}"));
    } else {
        // Bound each unfolded content line too; some interoperating parsers
        // impose a line-length limit even though RFC folding permits more.
        for chunk in dates[1..].chunks(100) {
            lines.push(format!(
                "RDATE:{}",
                chunk
                    .iter()
                    .map(|d| d.format(WALL).to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
    }
    lines.push(format!("END:{kind}"));
}

fn definition(id: &str, zone: &jiff::tz::TimeZone) -> Result<Component> {
    let base = NaiveDate::from_ymd_opt(1, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let first = jiff::Timestamp::from_millisecond(Utc.from_utc_datetime(&base).timestamp_millis())
        .map_err(|e| CoreError::Other(e.to_string()))?;
    let initial = zone.to_offset(first).seconds();
    let mut groups: BTreeMap<Pattern, Vec<NaiveDateTime>> = BTreeMap::new();
    for (count, transition) in zone.following(first).enumerate() {
        if count >= MAX_TRANSITIONS {
            return Err(CoreError::Other(
                "the time zone has too many transitions to embed safely".into(),
            ));
        }
        let ms = transition.timestamp().as_millisecond();
        let from = zone
            .to_offset(
                jiff::Timestamp::from_millisecond(ms - 1)
                    .map_err(|e| CoreError::Other(e.to_string()))?,
            )
            .seconds();
        let to = transition.offset().seconds();
        if from == to {
            continue;
        }
        let Some(wall) = Utc
            .timestamp_millis_opt(ms)
            .single()
            .and_then(|d| {
                d.naive_utc()
                    .checked_add_signed(Duration::seconds(from.into()))
            })
            .filter(|d| (1..=9999).contains(&d.year()))
        else {
            continue;
        };
        let daylight = transition.dst() == jiff::tz::Dst::Yes;
        groups
            .entry(pattern(from, to, daylight, wall))
            .or_default()
            .push(wall);
    }
    let mut lines = vec!["BEGIN:VTIMEZONE".into(), format!("TZID:{id}")];
    observance(&mut lines, initial, initial, false, &[base], None);
    // Combine all non-repeating history with equal offsets into compact
    // RDATE observances; only the proven annual suffix becomes an RRULE.
    let mut explicit: BTreeMap<(i32, i32, bool), Vec<NaiveDateTime>> = BTreeMap::new();
    for ((from, to, dst, month, nth, weekday, _), dates) in groups {
        let mut tail = dates.len() - 1;
        while tail > 0 && dates[tail - 1].year() + 1 == dates[tail].year() {
            tail -= 1;
        }
        // Jiff reserves a small margin at the end of year 9999 for offsets.
        // A December transition there may therefore end in year 9998.
        let annual = dates.len() - tail >= 400 && dates.last().unwrap().year() >= 9998;
        let explicit_end = if annual { tail } else { dates.len() };
        explicit
            .entry((from, to, dst))
            .or_default()
            .extend_from_slice(&dates[..explicit_end]);
        if annual {
            let day = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"][weekday as usize];
            observance(
                &mut lines,
                from,
                to,
                dst,
                &dates[tail..tail + 1],
                Some(format!("FREQ=YEARLY;BYMONTH={month};BYDAY={nth}{day}")),
            );
        }
    }
    for ((from, to, dst), mut dates) in explicit {
        if !dates.is_empty() {
            dates.sort_unstable();
            observance(&mut lines, from, to, dst, &dates, None);
        }
    }
    lines.push("END:VTIMEZONE".into());
    Ok(Component {
        kind: "VTIMEZONE".into(),
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_definitions_match_bundled_tzdb_including_far_future() {
        for id in [
            "Europe/Copenhagen",
            "Australia/Lord_Howe",
            "Asia/Kathmandu",
            "Africa/Casablanca",
            "Pacific/Apia",
        ] {
            let zone = jiff::tz::db().get(id).unwrap();
            let definition = definition(id, &zone).unwrap();
            let calendar = CalendarParts {
                properties: vec![],
                components: vec![definition],
            };
            let zones = calendar.zones();
            let observances = zones.get(id).unwrap();
            assert!(calendar.render().len() < 128 * 1024, "{id}");
            for year in [1900, 2026, 2027, 2100, 2400, 9998] {
                for month in 1..=12 {
                    let utc = NaiveDate::from_ymd_opt(year, month, 15)
                        .unwrap()
                        .and_hms_opt(12, 0, 0)
                        .unwrap();
                    let ms = Utc.from_utc_datetime(&utc).timestamp_millis();
                    let expected = super::super::iana_wall(&zone, ms).unwrap();
                    assert_eq!(
                        super::super::zone_wall(observances, ms),
                        Some(expected),
                        "{id} {utc}"
                    );
                    assert_eq!(
                        super::super::zone_instant(observances, expected),
                        Some(ms),
                        "{id} {utc}"
                    );
                }
            }
            // Check the UTC transition itself, including both sides of folds
            // (which a wall->instant round trip alone cannot distinguish).
            for year in [2026, 2400, 9998] {
                let start = format!("{year:04}-01-01T00:00:00Z")
                    .parse::<jiff::Timestamp>()
                    .unwrap();
                for transition in zone.following(start).take_while(|t| {
                    t.timestamp().as_millisecond()
                        < Utc
                            .with_ymd_and_hms(year + 1, 1, 1, 0, 0, 0)
                            .unwrap()
                            .timestamp_millis()
                }) {
                    for delta in [-1, 0, 1, 1_800_000] {
                        let ms = transition.timestamp().as_millisecond() + delta;
                        assert_eq!(
                            super::super::zone_wall(observances, ms),
                            super::super::iana_wall(&zone, ms),
                            "{id} {year} {delta}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn definitions_preserve_half_hour_gap_and_fold_semantics() {
        let zone = jiff::tz::db().get("Australia/Lord_Howe").unwrap();
        let parts = CalendarParts {
            properties: vec![],
            components: vec![definition("half", &zone).unwrap()],
        };
        let zones = parts.zones();
        let obs = zones.get("half").unwrap();
        for wall in ["20261004T021500", "20260405T014500"] {
            let wall = NaiveDateTime::parse_from_str(wall, WALL).unwrap();
            assert_eq!(
                super::super::zone_instant(obs, wall),
                super::super::iana_instant(&zone, wall)
            );
        }
    }
}
