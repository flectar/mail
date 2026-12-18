//! Dates, times, durations and time zones, as iCalendar (RFC 5545 section
//! 3.3) and JSCalendar (version 2.0, section 1.5) write them.

use std::collections::HashMap;
use std::fmt;

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use crate::calendar::{DefinedZone, windows_zones};

/// A Duration or SignedDuration of JSCalendar (sections 1.5.6 and
/// 1.5.7), which iCalendar's DURATION writes alike, except that weeks
/// stand alone there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Duration {
    pub negative: bool,
    pub weeks: i64,
    pub days: i64,
    pub hours: i64,
    pub minutes: i64,
    pub seconds: i64,
}

impl Duration {
    /// Reads either form. Fractional seconds are not a duration of
    /// JSCalendar 2.0.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (negative, rest) = match text.as_bytes().first()? {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        let rest = rest.strip_prefix(['P', 'p'])?;
        let mut duration = Self {
            negative,
            ..Self::default()
        };
        let mut in_time = false;
        let mut number = String::new();
        let mut any = false;
        // Each designator once, in order.
        let mut last = 0u8;
        for ch in rest.chars() {
            if ch.is_ascii_digit() {
                number.push(ch);
                continue;
            }
            let designator = ch.to_ascii_uppercase();
            if designator == 'T' {
                if in_time || !number.is_empty() {
                    return None;
                }
                in_time = true;
                continue;
            }
            if number.is_empty() || number.len() > 12 {
                return None;
            }
            let value: i64 = number.parse().ok()?;
            number.clear();
            let rank = match (in_time, designator) {
                (false, 'W') => 1,
                (false, 'D') => 2,
                (true, 'H') => 3,
                (true, 'M') => 4,
                (true, 'S') => 5,
                _ => return None,
            };
            if rank <= last {
                return None;
            }
            last = rank;
            match rank {
                1 => duration.weeks = value,
                2 => duration.days = value,
                3 => duration.hours = value,
                4 => duration.minutes = value,
                _ => duration.seconds = value,
            }
            any = true;
        }
        if !number.is_empty() || !any || (in_time && last < 3) {
            return None;
        }
        Some(duration)
    }

    /// A duration of whole days and exact seconds.
    pub fn of(days: i64, seconds: i64) -> Self {
        let negative = days < 0 || (days == 0 && seconds < 0);
        let (days, seconds) = (days.abs(), seconds.abs());
        Self {
            negative,
            weeks: 0,
            days,
            hours: seconds / 3600,
            minutes: seconds / 60 % 60,
            seconds: seconds % 60,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.weeks == 0 && self.days == 0 && self.exact_seconds() == 0
    }

    /// The days of the duration, weeks included, which count on the
    /// calendar.
    pub fn nominal_days(&self) -> i64 {
        self.weeks * 7 + self.days
    }

    /// The hours, minutes and seconds of the duration, which count in
    /// absolute time.
    pub fn exact_seconds(&self) -> i64 {
        self.hours * 3600 + self.minutes * 60 + self.seconds
    }

    /// Whether the time is zero in the duration, as a DATE value needs.
    pub fn whole_days(&self) -> bool {
        self.exact_seconds() == 0
    }
}

/// The canonical form, which is valid in both iCalendar (RFC 5545 section
/// 3.3.6) and JSCalendar: whole weeks alone, otherwise days and time.
impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return f.write_str("PT0S");
        }
        if self.negative {
            f.write_str("-")?;
        }
        f.write_str("P")?;
        let days = self.nominal_days();
        if self.exact_seconds() == 0 && days % 7 == 0 {
            return write!(f, "{}W", days / 7);
        }
        if days > 0 {
            write!(f, "{days}D")?;
        }
        if self.exact_seconds() > 0 {
            f.write_str("T")?;
            if self.hours > 0 {
                write!(f, "{}H", self.hours)?;
            }
            if self.minutes > 0 {
                write!(f, "{}M", self.minutes)?;
            }
            if self.seconds > 0 {
                write!(f, "{}S", self.seconds)?;
            }
        }
        Ok(())
    }
}

fn two(value: &str) -> Option<i8> {
    (value.len() == 2 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn four(value: &str) -> Option<i16> {
    (value.len() == 4 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn date_time(date: Date, hour: i8, minute: i8, second: i8) -> Option<DateTime> {
    // A leap second names the last second of its minute.
    DateTime::new(
        date.year(),
        date.month(),
        date.day(),
        hour,
        minute,
        second.min(59),
        0,
    )
    .ok()
}

/// A LocalDateTime (section 1.5.5): "2006-01-02T15:04:05".
pub(super) fn parse_local(text: &str) -> Option<DateTime> {
    let bytes = text.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let date = Date::new(four(&text[..4])?, two(&text[5..7])?, two(&text[8..10])?).ok()?;
    date_time(
        date,
        two(&text[11..13])?,
        two(&text[14..16])?,
        two(&text[17..19])?,
    )
}

/// A UTCDateTime (section 1.5.4): "2010-10-10T10:10:10Z".
pub(super) fn parse_utc(text: &str) -> Option<DateTime> {
    parse_local(text.strip_suffix('Z')?)
}

pub(super) fn local_text(at: DateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        at.year(),
        at.month(),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

pub(super) fn utc_text(at: DateTime) -> String {
    format!("{}Z", local_text(at))
}

/// A DATE value (RFC 5545 section 3.3.4).
pub(super) fn ical_date(date: Date) -> String {
    format!("{:04}{:02}{:02}", date.year(), date.month(), date.day())
}

/// A DATE-TIME value with local time (RFC 5545 section 3.3.5, form #1
/// and #3).
pub(super) fn ical_local(at: DateTime) -> String {
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}",
        at.year(),
        at.month(),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// A DATE-TIME value with UTC time (form #2).
pub(super) fn ical_utc(at: DateTime) -> String {
    format!("{}Z", ical_local(at))
}

/// A DATE or DATE-TIME value of iCalendar.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum When {
    Date(Date),
    /// Form #1: floating.
    Floating(DateTime),
    /// Form #2: UTC.
    Utc(DateTime),
    /// Form #3: a wall clock in the zone that a TZID names.
    Zoned(DateTime, String),
}

impl When {
    /// One value: DATE when `date` (VALUE=DATE) or when it has no time.
    pub fn parse(text: &str, tzid: Option<&str>, date: bool) -> Option<Self> {
        let text = text.trim();
        let day = |text: &str| -> Option<Date> {
            Date::new(four(&text[..4])?, two(&text[4..6])?, two(&text[6..8])?).ok()
        };
        if text.len() == 8 && text.bytes().all(|b| b.is_ascii_digit()) {
            return day(text).map(Self::Date);
        }
        if date {
            return None;
        }
        let (body, utc) = match text.strip_suffix(['Z', 'z']) {
            Some(body) => (body, true),
            None => (text, false),
        };
        if body.len() != 15 || !body.is_char_boundary(8) || !body[8..].starts_with(['T', 't']) {
            return None;
        }
        let at = date_time(
            day(&body[..8])?,
            two(&body[9..11])?,
            two(&body[11..13])?,
            two(&body[13..15])?,
        )?;
        Some(match (utc, tzid) {
            (true, _) => Self::Utc(at),
            (false, Some(tzid)) if !tzid.trim().is_empty() => Self::Zoned(at, tzid.to_owned()),
            (false, _) => Self::Floating(at),
        })
    }
}

/// The clock that a JSCalendar time zone or an iCalendar TZID stands for.
#[derive(Debug, Clone)]
pub(super) enum Clock {
    /// A zone of the IANA Time Zone Database, by its name.
    Iana(String, TimeZone),
    /// A zone only a VTIMEZONE defines, which no IANA zone matches: its
    /// times convert to UTC.
    Defined(std::rc::Rc<DefinedZone>),
}

impl Clock {
    pub fn utc() -> Self {
        Self::Iana("Etc/UTC".into(), TimeZone::UTC)
    }

    /// The name JSCalendar gives the zone of a converted time, none when
    /// times are floating.
    pub fn time_zone(&self) -> &str {
        match self {
            Self::Iana(name, _) => name,
            Self::Defined(_) => "Etc/UTC",
        }
    }

    /// The instant of a wall clock: in a gap or a fold, the offset before
    /// the transition applies (section 1.5.5).
    pub fn instant(&self, wall: DateTime) -> Option<Timestamp> {
        match self {
            Self::Iana(_, zone) => zone.to_ambiguous_timestamp(wall).compatible().ok(),
            Self::Defined(zone) => {
                let naive = naive(wall)?;
                let offset = zone.offset_for(naive)?;
                Timestamp::from_second(utc_seconds(wall)? - i64::from(offset)).ok()
            }
        }
    }

    /// The wall clock of an instant.
    pub fn wall(&self, instant: Timestamp) -> Option<DateTime> {
        match self {
            Self::Iana(_, zone) => Some(instant.to_zoned_datetime(zone.clone()).datetime()),
            Self::Defined(zone) => {
                let utc = TimeZone::UTC.to_datetime(instant);
                let offset = zone.offset_at(naive(utc)?)?;
                utc.checked_add(SignedDuration::from_secs(offset.into()))
                    .ok()
            }
        }
    }

    /// The wall clock that this zone's `wall` reads as in the zone that
    /// times convert to: itself, or UTC for a zone only a VTIMEZONE
    /// defines.
    pub fn converted(&self, wall: DateTime) -> Option<DateTime> {
        match self {
            Self::Iana(..) => Some(wall),
            Self::Defined(_) => Some(TimeZone::UTC.to_datetime(self.instant(wall)?)),
        }
    }
}

fn naive(at: DateTime) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDate::from_ymd_opt(
        at.year().into(),
        u32::try_from(at.month()).ok()?,
        u32::try_from(at.day()).ok()?,
    )?
    .and_hms_opt(
        u32::try_from(at.hour()).ok()?,
        u32::try_from(at.minute()).ok()?,
        u32::try_from(at.second()).ok()?,
    )
}

/// Seconds since the epoch of a wall clock read as UTC.
fn utc_seconds(at: DateTime) -> Option<i64> {
    Some(TimeZone::UTC.to_timestamp(at).ok()?.as_second())
}

/// The IANA zone a name stands for, under the name the database gives it:
/// names match in any case, as the database's lookup does.
pub(super) fn iana(name: &str) -> Option<Clock> {
    let zone = jiff::tz::db().get(name).ok()?;
    let canonical = zone.iana_name()?.to_owned();
    Some(Clock::Iana(canonical, zone))
}

/// Whether a name has the shape of an IANA zone name, such as a zone
/// newer than this build's database.
pub(super) fn iana_shaped(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
        })
        && name.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
}

/// How many VTIMEZONEs of one object are compared with the IANA zones:
/// each comparison samples three years against every zone CLDR names.
const MAX_MATCHED: usize = 8;

/// The TZIDs of one iCalendar object and the clocks they stand for
/// (section 2.1.5 of the mapping).
pub(super) struct Zones<'a> {
    calendar: &'a str,
    resolved: HashMap<String, Option<Clock>>,
    matched: usize,
}

impl<'a> Zones<'a> {
    pub fn new(calendar: &'a str) -> Self {
        Self {
            calendar,
            resolved: HashMap::new(),
            matched: 0,
        }
    }

    /// The clock of a TZID: an IANA name as written; a Windows name as
    /// CLDR maps it; a global ID ("/vendor/.../Europe/Berlin") by its IANA
    /// tail; otherwise the IANA zone whose clock the VTIMEZONE matches
    /// for the next years, or the VTIMEZONE itself. `None` for a TZID that
    /// nothing defines.
    pub fn clock(&mut self, tzid: &str, near: DateTime) -> Option<Clock> {
        if let Some(clock) = self.resolved.get(tzid) {
            return clock.clone();
        }
        let clock = self.resolve(tzid, near);
        self.resolved.insert(tzid.to_owned(), clock.clone());
        clock
    }

    fn resolve(&mut self, tzid: &str, near: DateTime) -> Option<Clock> {
        let name = tzid.trim();
        if let Some(clock) = iana(name) {
            return Some(clock);
        }
        if let Some(clock) = windows_zones::iana_name(name).and_then(iana) {
            return Some(clock);
        }
        if name.starts_with('/') {
            let parts: Vec<&str> = name.split('/').filter(|part| !part.is_empty()).collect();
            for start in 0..parts.len() {
                if let Some(clock) = iana(&parts[start..].join("/")) {
                    return Some(clock);
                }
            }
        }
        let defined = DefinedZone::of(self.calendar, tzid)?;
        let matching = if self.matched < MAX_MATCHED {
            self.matched += 1;
            matching_iana(&defined, near)
        } else {
            None
        };
        Some(matching.unwrap_or_else(|| Clock::Defined(std::rc::Rc::new(defined))))
    }
}

/// The IANA zone whose offsets equal those a VTIMEZONE defines, from a
/// year before `near` to two years after it, sampled every day at noon
/// UTC and at every change of offset the definition makes.
fn matching_iana(defined: &DefinedZone, near: DateTime) -> Option<Clock> {
    let start = TimeZone::UTC.to_timestamp(near).ok()?;
    let day = SignedDuration::from_hours(24);
    let mut samples = Vec::new();
    let mut at = start.checked_sub(day * 365).ok()?;
    let end = start.checked_add(day * 730).ok()?;
    let offset_at = |instant: Timestamp| {
        naive(TimeZone::UTC.to_datetime(instant)).and_then(|utc| defined.offset_at(utc))
    };
    let mut previous = offset_at(at)?;
    while at < end {
        let offset = offset_at(at)?;
        samples.push((at, offset));
        if offset != previous {
            // Find the change to the hour within the last day.
            let mut hour = at.checked_sub(day).ok()?;
            while hour < at {
                if let Some(offset) = offset_at(hour) {
                    samples.push((hour, offset));
                }
                hour = hour.checked_add(SignedDuration::from_hours(1)).ok()?;
            }
            previous = offset;
        }
        at = at.checked_add(day).ok()?;
    }
    windows_zones::representatives().find_map(|name| {
        let Clock::Iana(name, zone) = iana(name)? else {
            return None;
        };
        samples
            .iter()
            .all(|(instant, offset)| zone.to_offset(*instant).seconds() == *offset)
            .then(|| Clock::Iana(name, zone))
    })
}

/// Adds a duration to a wall clock the way section 1.5.6 says: days on
/// the calendar, then time in absolute time. Floating times have no
/// zone, so all of it counts on the wall clock.
pub(super) fn add(wall: DateTime, clock: Option<&Clock>, duration: &Duration) -> Option<DateTime> {
    let sign = if duration.negative { -1 } else { 1 };
    let days = SignedDuration::from_hours(24 * sign * duration.nominal_days());
    let time = SignedDuration::from_secs(sign * duration.exact_seconds());
    if duration.negative {
        let moved = match clock {
            Some(clock) => clock.wall(clock.instant(wall)?.checked_add(time).ok()?)?,
            None => wall.checked_add(time).ok()?,
        };
        let date = moved.date().checked_add(days).ok()?;
        let result = date.to_datetime(moved.time());
        return match clock {
            Some(clock) => clock.wall(clock.instant(result)?),
            None => Some(result),
        };
    }
    let date = wall.date().checked_add(days).ok()?;
    let moved = date.to_datetime(wall.time());
    match clock {
        Some(clock) => clock.wall(clock.instant(moved)?.checked_add(time).ok()?),
        None => moved.checked_add(time).ok(),
    }
}

/// The exact duration from `start` to `end`, in hours, minutes and
/// seconds, which unlike days don't stretch when clocks change (RFC 5545
/// section 3.8.5.3). `None` when `end` comes before `start`.
pub(super) fn exact(start: Timestamp, end: Timestamp) -> Option<Duration> {
    let seconds = end.as_second().checked_sub(start.as_second())?;
    (seconds >= 0).then(|| Duration::of(0, seconds))
}

/// The instant of a floating or zoned wall clock, floating ones read as
/// UTC.
pub(super) fn instant(wall: DateTime, clock: Option<&Clock>) -> Option<Timestamp> {
    match clock {
        Some(clock) => clock.instant(wall),
        None => TimeZone::UTC.to_timestamp(wall).ok(),
    }
}
