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

/// This device's time zone, with its IANA name.
pub(crate) fn local_zone() -> Result<(String, jiff::tz::TimeZone)> {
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
                    .or_else(|| (id == "/etc/localtime").then(system_zone).flatten())
                    .ok_or_else(bad)?
            }
        }
        None => system_zone().ok_or_else(bad)?,
    };
    let zone = jiff::tz::db().get(&id).map_err(|_| bad())?;
    Ok((id, zone))
}

/// The IANA name of the time zone set in the system.
fn system_zone() -> Option<String> {
    let named = iana_time_zone::get_timezone().ok();
    #[cfg(windows)]
    let named = super::windows_zones::device_zone(named, windows_zone().as_deref());
    named
}

/// The name Windows has for the time zone set in it, such as "Romance
/// Standard Time", in any language.
#[cfg(windows)]
fn windows_zone() -> Option<String> {
    use windows_sys::Win32::System::Time::{
        DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, TIME_ZONE_ID_INVALID,
    };
    let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
    // SAFETY: `zone` is a live DYNAMIC_TIME_ZONE_INFORMATION to write to.
    if unsafe { GetDynamicTimeZoneInformation(&mut zone) } == TIME_ZONE_ID_INVALID {
        return None;
    }
    let name = zone.TimeZoneKeyName;
    let end = name.iter().position(|unit| *unit == 0)?;
    String::from_utf16(&name[..end])
        .ok()
        .filter(|name| !name.is_empty())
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

/// A time zone written after a time of day, as [`written_zone`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrittenZone {
    /// The zone's UTC offset at that time, in seconds.
    Offset(i32),
    /// An abbreviation that zones with different offsets write, such as
    /// "CST" for China and the American Central zone.
    Ambiguous,
}

/// The zone of a time written in text with this zone after it, such as
/// "CET", "EDT", "UTC+2" or "-0500", at `wall`, the time as written (#260).
/// None for a word that names no zone.
///
/// An abbreviation means one offset when every zone of the IANA database
/// that writes it then has that offset, or when the device's zone writes it:
/// "IST" is India's in India, and ambiguous elsewhere, as Ireland and Israel
/// write it too (https://data.iana.org/time-zones/theory.html#abbreviations).
/// One written in the wrong season, as "EDT" in January, keeps the offset it
/// names. "ET", "CT", "MT" and "PT", which US mail writes, are CLDR's short
/// names for the zones New York, Chicago, Denver and Los Angeles keep.
pub fn written_zone(name: &str, wall: NaiveDateTime) -> Option<WrittenZone> {
    let local = local_zone().ok().map(|(_, zone)| zone);
    written_zone_near(name, wall, local.as_ref())
}

fn written_zone_near(
    name: &str,
    wall: NaiveDateTime,
    local: Option<&jiff::tz::TimeZone>,
) -> Option<WrittenZone> {
    let name = name.trim();
    let upper = name.to_ascii_uppercase();
    let (base, rest) = match ["UTC", "GMT", "UT"]
        .into_iter()
        .find(|base| upper.starts_with(base))
    {
        Some(base) => (Some(base), &name[base.len()..]),
        None => (None, name),
    };
    if base.is_some() || rest.starts_with(['+', '-', '\u{2212}']) {
        if rest.is_empty() {
            return Some(WrittenZone::Offset(0));
        }
        return numeric_offset(rest).map(WrittenZone::Offset);
    }
    let golden = match name {
        "ET" => Some("America/New_York"),
        "CT" => Some("America/Chicago"),
        "MT" => Some("America/Denver"),
        "PT" => Some("America/Los_Angeles"),
        _ => None,
    };
    if let Some(id) = golden {
        let zone = jiff::tz::db().get(id).ok()?;
        return offset_at(&zone, civil(wall)?).map(|(offset, _)| WrittenZone::Offset(offset));
    }
    if !(2..=5).contains(&name.len()) || !name.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return None;
    }
    let seasons = [
        Some(wall),
        wall.checked_add_months(chrono::Months::new(6)),
        wall.checked_sub_months(chrono::Months::new(6)),
    ];
    for wall in seasons.into_iter().flatten() {
        let Some(at) = civil(wall) else {
            continue;
        };
        let writes = |zone: &jiff::tz::TimeZone| {
            offset_at(zone, at)
                .filter(|(_, abbreviation)| abbreviation == name)
                .map(|(offset, _)| offset)
        };
        if let Some(offset) = local.and_then(writes) {
            return Some(WrittenZone::Offset(offset));
        }
        let mut offsets = std::collections::BTreeSet::new();
        for id in jiff::tz::db().available() {
            if let Ok(zone) = jiff::tz::db().get(id.as_str())
                && let Some(offset) = writes(&zone)
            {
                offsets.insert(offset);
            }
        }
        match offsets.len() {
            0 => continue,
            1 => return offsets.pop_first().map(WrittenZone::Offset),
            _ => return Some(WrittenZone::Ambiguous),
        }
    }
    None
}

fn civil(wall: NaiveDateTime) -> Option<jiff::civil::DateTime> {
    jiff::civil::DateTime::new(
        i16::try_from(wall.year()).ok()?,
        i8::try_from(wall.month()).ok()?,
        i8::try_from(wall.day()).ok()?,
        i8::try_from(wall.hour()).ok()?,
        i8::try_from(wall.minute()).ok()?,
        0,
        0,
    )
    .ok()
}

/// A zone's offset in seconds and its abbreviation at a wall time.
fn offset_at(zone: &jiff::tz::TimeZone, wall: jiff::civil::DateTime) -> Option<(i32, String)> {
    let at = zone.to_ambiguous_timestamp(wall).compatible().ok()?;
    let info = zone.to_offset_info(at);
    Some((info.offset().seconds(), info.abbreviation().to_owned()))
}

/// "+2", "+02", "+0200", "+02:00" or "-5:30" as seconds.
fn numeric_offset(text: &str) -> Option<i32> {
    let (sign, digits) = match text.chars().next()? {
        '+' => (1, &text[1..]),
        '-' => (-1, &text[1..]),
        '\u{2212}' => (-1, &text['\u{2212}'.len_utf8()..]),
        _ => return None,
    };
    let (hours, minutes) = match digits.split_once(':') {
        Some((hours, minutes)) => (hours, minutes),
        None if digits.len() > 2 => digits.split_at(digits.len() - 2),
        None => (digits, "0"),
    };
    let number = |text: &str, most: i32| {
        (!text.is_empty() && text.len() <= 2 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<i32>().ok())
            .flatten()
            .filter(|value| *value <= most)
    };
    let (hours, minutes) = (number(hours, 14)?, number(minutes, 59)?);
    Some(sign * (hours * 3600 + minutes * 60))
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
    let Ok(zone) = super::windows_zones::clock(id) else {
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

/// The VTIMEZONE that [`ensure`] adds for the bundled zone `id`, for events
/// from `start` (ms since the epoch) on, as unfolded content lines from
/// BEGIN to END. `None` for a zone the bundled database doesn't have.
pub(crate) fn vtimezone(id: &str, start: i64) -> Option<Vec<String>> {
    let zone = jiff::tz::db().get(id).ok()?;
    definition(id, &zone, start)
        .ok()
        .map(|component| component.lines)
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

    #[test]
    fn zones_written_after_a_time_give_their_offset_when_unambiguous() {
        use super::WrittenZone::{Ambiguous, Offset};
        let winter = chrono::NaiveDate::from_ymd_opt(2026, 12, 15)
            .unwrap()
            .and_hms_opt(15, 0, 0)
            .unwrap();
        let summer = chrono::NaiveDate::from_ymd_opt(2026, 7, 15)
            .unwrap()
            .and_hms_opt(15, 0, 0)
            .unwrap();
        let zone = |name, wall| super::written_zone_near(name, wall, None);
        assert_eq!(zone("UTC", winter), Some(Offset(0)));
        assert_eq!(zone("gmt", winter), Some(Offset(0)));
        assert_eq!(zone("UTC+2", winter), Some(Offset(7200)));
        assert_eq!(zone("GMT-05:00", winter), Some(Offset(-18_000)));
        assert_eq!(zone("+0530", winter), Some(Offset(19_800)));
        assert_eq!(zone("\u{2212}3", winter), Some(Offset(-10_800)));
        assert_eq!(zone("UTC+15", winter), None);
        assert_eq!(zone("CET", winter), Some(Offset(3600)));
        assert_eq!(zone("CEST", summer), Some(Offset(7200)));
        assert_eq!(zone("EST", winter), Some(Offset(-18_000)));
        assert_eq!(zone("EDT", summer), Some(Offset(-14_400)));
        // Written in the wrong season, the offset the abbreviation names.
        assert_eq!(zone("EDT", winter), Some(Offset(-14_400)));
        assert_eq!(zone("CEST", winter), Some(Offset(7200)));
        assert_eq!(zone("ET", winter), Some(Offset(-18_000)));
        assert_eq!(zone("ET", summer), Some(Offset(-14_400)));
        assert_eq!(zone("PT", summer), Some(Offset(-25_200)));
        // China and the American Central zone; India, Ireland and Israel.
        assert_eq!(zone("CST", winter), Some(Ambiguous));
        assert_eq!(zone("IST", summer), Some(Ambiguous));
        assert_eq!(zone("XYZ", winter), None);
        assert_eq!(zone("CEO", winter), None);
        assert_eq!(zone("Cet", winter), None);
        // The device's own zone settles an ambiguous abbreviation.
        let chicago = jiff::tz::db().get("America/Chicago").unwrap();
        let kolkata = jiff::tz::db().get("Asia/Kolkata").unwrap();
        let near = |name, wall, local| super::written_zone_near(name, wall, Some(local));
        assert_eq!(near("CST", winter, &chicago), Some(Offset(-21_600)));
        assert_eq!(near("IST", summer, &kolkata), Some(Offset(19_800)));
        assert_eq!(near("IST", summer, &chicago), Some(Ambiguous));
    }
}
