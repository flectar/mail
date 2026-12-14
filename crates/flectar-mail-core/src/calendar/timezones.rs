//! Portable VTIMEZONE definitions from the bundled Jiff tzdb, not the host's
//! zoneinfo. Keep the last transition before DTSTART and future transitions.
//! A repeating Gregorian suffix becomes an unbounded RRULE, including shifted
//! weekday rules; irregular future transitions stay explicit RDATEs.
use std::collections::BTreeMap;

use chrono::{Datelike, Duration, NaiveDateTime, TimeZone, Timelike, Utc};

use super::{CalendarParts, Component};
use crate::error::{CoreError, Result};

const WALL: &str = "%Y%m%dT%H%M%S";
const MAX_TRANSITIONS: usize = 32_000;

pub(super) fn local_zone() -> Result<(String, jiff::tz::TimeZone)> {
    let bad = || CoreError::Other(super::editor::LOCAL_TIME_ZONE_ERROR.into());
    #[cfg(test)]
    if let Some(id) = test_zone::current() {
        let zone = jiff::tz::db().get(&id).map_err(|_| bad())?;
        return Ok((id, zone));
    }
    // An explicitly configured but invalid TZ must not be hidden by a guess
    // from /etc/localtime. It may describe a completely different clock.
    let id = match std::env::var_os("TZ") {
        Some(value) => {
            let id = value.to_str().ok_or_else(bad)?;
            let id = id.strip_prefix(':').unwrap_or(id);
            if jiff::tz::db().get(id).is_ok() {
                id.to_owned()
            } else {
                // This build intentionally uses bundled tzdb without Jiff's
                // tz-system feature. Resolve a configured zoneinfo file's name,
                // then use that same bundled database for the portable copy.
                let path = std::fs::canonicalize(id).map_err(|_| bad())?;
                path.to_str()
                    .and_then(|path| path.split_once("/zoneinfo/"))
                    .map(|(_, id)| id.to_owned())
                    .or_else(|| {
                        (id == "/etc/localtime")
                            .then(iana_time_zone::get_timezone)
                            .and_then(|id| id.ok())
                    })
                    .ok_or_else(bad)?
            }
        }
        None => iana_time_zone::get_timezone().map_err(|_| bad())?,
    };
    let zone = jiff::tz::db().get(&id).map_err(|_| bad())?;
    Ok((id, zone))
}

/// A time zone a test has [`local_zone`] give as this device's, on the
/// test's own thread, so that what it checks doesn't depend on where it runs.
#[cfg(test)]
pub(crate) mod test_zone {
    use std::cell::RefCell;

    thread_local! {
        static ZONE: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// `id` as this device's time zone until the guard goes. An id the
    /// time zone database doesn't have leaves the device without one.
    pub(crate) fn set(id: &str) -> Guard {
        ZONE.set(Some(id.to_owned()));
        Guard
    }

    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            ZONE.set(None);
        }
    }

    pub(super) fn current() -> Option<String> {
        ZONE.with_borrow(Clone::clone)
    }
}

pub(super) fn ensure(parts: &mut CalendarParts, id: &str, start: i64) -> Result<()> {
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
    let definition = definition(id, &zone, start)?;
    let at = parts
        .components
        .iter()
        .position(|c| c.kind == "VEVENT")
        .unwrap_or(parts.components.len());
    parts.components.insert(at, definition);
    Ok(())
}

// Offset pair, daylight flag, month and time.
type Pattern = (i32, i32, bool, u32, u32);

fn pattern(from: i32, to: i32, daylight: bool, wall: NaiveDateTime) -> Pattern {
    (
        from,
        to,
        daylight,
        wall.month(),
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

fn definition(id: &str, zone: &jiff::tz::TimeZone, start: i64) -> Result<Component> {
    let start =
        jiff::Timestamp::from_millisecond(start).map_err(|e| CoreError::Other(e.to_string()))?;
    let first = zone.preceding(start).next().map_or(start, |transition| {
        transition
            .timestamp()
            .checked_sub(jiff::SignedDuration::from_secs(1))
            .unwrap_or(start)
    });
    let initial = zone.to_offset(first).seconds();
    let base = super::iana_wall(zone, first.as_millisecond())
        .ok_or_else(|| CoreError::Other("the event's time zone is out of range".into()))?;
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
    for ((from, to, dst, month, _), dates) in groups {
        let sample =
            dates.partition_point(|d| d.year() < 9599)..dates.partition_point(|d| d.year() < 9999);
        let mut tail = dates.len();
        let rule = (dates[0].year() <= 9599)
            .then(|| annual_rule(month, &dates[sample]))
            .flatten()
            .filter(|rule| {
                let mut probe = vec!["BEGIN:VTIMEZONE".into(), "TZID:probe".into()];
                observance(&mut probe, from, to, dst, &dates[..1], Some(rule.clone()));
                probe.push("END:VTIMEZONE".into());
                let mut obs = CalendarParts {
                    properties: vec![],
                    components: vec![Component {
                        kind: "VTIMEZONE".into(),
                        lines: probe,
                    }],
                }
                .zones()
                .remove("probe")
                .unwrap()
                .remove(0);
                obs.start = None;
                let mut at = 0;
                let mut last_mismatch = dates[0].year() - 1;
                for year in dates[0].year()..=9998 {
                    let actual = dates.get(at).copied().filter(|d| d.year() == year);
                    if actual.is_some() {
                        at += 1;
                    }
                    if actual != obs.yearly(year) {
                        last_mismatch = year;
                    }
                }
                tail = dates.partition_point(|d| d.year() <= last_mismatch);
                // Include a full Gregorian cycle, even for rules which skip
                // some years (e.g. Cairo's Friday between Oct 26 and Nov 1).
                last_mismatch < 9599
                    && tail < dates.len()
                    && dates.get(at).is_none_or(|d| d.year() > 9998)
            });
        let explicit_end = if rule.is_some() { tail } else { dates.len() };
        explicit
            .entry((from, to, dst))
            .or_default()
            .extend_from_slice(&dates[..explicit_end]);
        if let Some(rule) = rule {
            observance(
                &mut lines,
                from,
                to,
                dst,
                &dates[tail..tail + 1],
                Some(rule),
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

/// Infer only a rule that reproduces every transition in the suffix.
/// A seven-day window also handles POSIX rules such as Friday /24 (Saturday).
fn annual_rule(month: u32, dates: &[NaiveDateTime]) -> Option<String> {
    let first = dates.first()?;
    let rule = format!("FREQ=YEARLY;BYMONTH={month}");
    let every_year = dates
        .windows(2)
        .all(|pair| pair[0].year() + 1 == pair[1].year());
    if every_year && dates.iter().all(|d| d.day() == first.day()) {
        return Some(format!("{rule};BYMONTHDAY={}", first.day()));
    }
    if !dates.iter().all(|d| d.weekday() == first.weekday()) {
        return None;
    }
    let day =
        ["MO", "TU", "WE", "TH", "FR", "SA", "SU"][first.weekday().num_days_from_monday() as usize];
    for nth in [-1, 1, 2, 3, 4, 5].into_iter().filter(|_| every_year) {
        if dates
            .iter()
            .all(|d| super::nth_weekday(d.year(), month, d.weekday(), nth) == Some(d.date()))
        {
            return Some(format!("{rule};BYDAY={nth}{day}"));
        }
    }
    for negative in [false, true] {
        let days = dates
            .iter()
            .map(|d| {
                if negative {
                    let end = d
                        .with_day(28)
                        .unwrap()
                        .checked_add_signed(Duration::days(4))
                        .unwrap()
                        .with_day(1)
                        .unwrap();
                    d.date().signed_duration_since(end.date()).num_days() as i32
                } else {
                    d.day() as i32
                }
            })
            .collect::<Vec<_>>();
        let min = *days.iter().min()?;
        let max = *days.iter().max()?;
        if max - min <= 6 {
            let days = (min..=max)
                .map(|d| d.to_string())
                .collect::<Vec<_>>()
                .join(",");
            return Some(format!("{rule};BYDAY={day};BYMONTHDAY={days}"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn start(year: i32) -> i64 {
        Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn configured_iana_or_system_file_keeps_a_portable_zone_name() {
        if matches!(
            std::env::var("TZ").as_deref(),
            Ok("UTC" | "Europe/Copenhagen" | ":/etc/localtime")
        ) {
            let (id, zone) = local_zone().unwrap();
            assert!(!id.starts_with('/'));
            assert_eq!(
                zone.to_offset(jiff::Timestamp::from_millisecond(start(2026)).unwrap()),
                jiff::tz::db()
                    .get(&id)
                    .unwrap()
                    .to_offset(jiff::Timestamp::from_millisecond(start(2026)).unwrap())
            );
        }
    }

    #[test]
    fn definitions_start_near_the_event_not_at_year_one() {
        let zone = jiff::tz::db().get("Europe/Copenhagen").unwrap();
        for year in [1900, 2026] {
            let definition = definition("Europe/Copenhagen", &zone, start(year)).unwrap();
            let parts = CalendarParts {
                properties: vec![],
                components: vec![definition],
            };
            let raw = parts.render();
            assert!(!raw.contains("DTSTART:0001"));
            assert!(raw.len() < 8 * 1024);
            assert_eq!(
                super::super::zone_wall(&parts.zones()["Europe/Copenhagen"], start(year)),
                super::super::iana_wall(&zone, start(year))
            );
        }
    }

    #[test]
    fn embedded_definitions_match_bundled_tzdb_including_far_future() {
        for id in [
            "Europe/Copenhagen",
            "Australia/Lord_Howe",
            "Asia/Kathmandu",
            "Africa/Casablanca",
            "Pacific/Apia",
            "America/Santiago",
            "Asia/Gaza",
            "Asia/Hebron",
            "Africa/Cairo",
            "Asia/Jerusalem",
            "America/Nuuk",
            "America/Scoresbysund",
        ] {
            let zone = jiff::tz::db().get(id).unwrap();
            let definition = definition(id, &zone, start(2026)).unwrap();
            let calendar = CalendarParts {
                properties: vec![],
                components: vec![definition],
            };
            let zones = calendar.zones();
            let observances = zones.get(id).unwrap();
            assert!(
                calendar.render().len() < 8 * 1024,
                "{id}: {} bytes",
                calendar.render().len()
            );
            for year in [2026, 2027, 2100, 2400, 9998] {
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
            components: vec![definition("half", &zone, start(2026)).unwrap()],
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
