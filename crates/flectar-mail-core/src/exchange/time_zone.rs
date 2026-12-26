//! The time zones of calendar items (#809).
//!
//! Exchange names most by their Windows ids, which CLDR's windowsZones
//! gives IANA names for. Others it knows by their rules alone: a phone
//! sends a zone over ActiveSync without an id ([MS-ASDTYPE] 2.7.6), and an
//! invitation from elsewhere brings one of its own ([MS-OXCICAL]
//! 2.1.3.1.1.19). Their events say something like "Customized Time Zone",
//! and are in the zone whose clock follows the same rules.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeDelta, Weekday};
use jiff::tz::TimeZone;
use jiff::{Span, SpanRelativeTo, Timestamp};

use super::xml::Element;
use crate::calendar::{local_zone, nth_weekday, windows_zones};

/// The zone that an id names, with its IANA name: a Windows id, as CLDR
/// maps it, or an IANA name, which an invitation from elsewhere may bring.
pub(crate) fn named(id: &str) -> Option<(String, TimeZone)> {
    let name = match id.trim() {
        // What Exchange calls the zone of an event made in UTC.
        "tzone://Microsoft/Utc" => "Etc/UTC",
        id => windows_zones::iana_name(id).unwrap_or(id),
    };
    let zone = jiff::tz::db().get(name).ok()?;
    Some((zone.iana_name()?.to_owned(), zone))
}

/// The rules of a time zone, as its definition gives them ([MS-OXWSGTZ]
/// 2.2.4.12): those from each date on, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZoneRules(Vec<(Option<NaiveDateTime>, Rule)>);

/// How a clock runs through the year.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    /// At one offset from UTC, in seconds.
    Fixed(i64),
    /// With two changes, to daylight saving time and back.
    Changing([Change; 2]),
}

/// A change of a clock that comes every year.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    month: u32,
    day: ChangeDay,
    /// When on that day, in seconds, as the clock says before the change.
    time: i64,
    /// The offset from UTC after it, in seconds.
    offset: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ChangeDay {
    OfMonth(u32),
    /// The nth of a day of the week in the month, from its end when
    /// negative ([MS-OXWSGTZ] 2.2.4.9).
    Nth(Weekday, i32),
}

impl ZoneRules {
    /// The rules of a TimeZoneDefinition, or none when it leaves them out
    /// or gives more changes a year than a time zone has.
    pub(super) fn of(definition: &Element) -> Option<Self> {
        let periods = definition.child("Periods")?;
        // Clients can leave two periods with one id, of which Exchange
        // takes the first.
        let offset = |change: &Element| {
            let to = change.text_of("To")?;
            let period = periods
                .children_named("Period")
                .find(|period| period.attribute("Id") == Some(to))?;
            // It counts from the zone's clock to UTC, as in PT5H for New
            // York.
            Some(-seconds(period.attribute("Bias")?)?)
        };
        let groups = definition.child("TransitionsGroups")?;
        let mut rules = Vec::new();
        for start in &definition.child("Transitions")?.children {
            let to = start.text_of("To")?;
            let group = groups
                .children_named("TransitionsGroup")
                .find(|group| group.attribute("Id") == Some(to))?;
            let rule = match group.children.as_slice() {
                [only] => Rule::Fixed(offset(only)?),
                [first, second] => Rule::Changing([
                    Change::of(first, offset(first)?)?,
                    Change::of(second, offset(second)?)?,
                ]),
                _ => return None,
            };
            let from = match start.text_of("DateTime") {
                Some(from) => {
                    Some(NaiveDateTime::parse_from_str(from.get(..19)?, "%Y-%m-%dT%H:%M:%S").ok()?)
                }
                None => None,
            };
            rules.push((from, rule));
        }
        rules.sort_by_key(|(from, _)| *from);
        (!rules.is_empty()).then_some(Self(rules))
    }

    /// The offset of the zone's clock from UTC, in seconds, at `utc`.
    fn offset_at(&self, utc: NaiveDateTime) -> Option<i64> {
        let (_, rule) = self
            .0
            .iter()
            .rfind(|(from, _)| from.is_none_or(|from| from <= utc))
            .or(self.0.first())?;
        let [first, second] = match rule {
            Rule::Fixed(offset) => return Some(*offset),
            Rule::Changing(changes) => changes,
        };
        (utc.year() - 1..=utc.year() + 1)
            .flat_map(|year| {
                [
                    (first.instant(year, second.offset), first.offset),
                    (second.instant(year, first.offset), second.offset),
                ]
            })
            .filter(|(instant, _)| instant.is_some_and(|instant| instant <= utc))
            .max_by_key(|(instant, _)| *instant)
            .map(|(_, offset)| offset)
    }

    /// The zone of an event that starts at `start_ms`, with its IANA name:
    /// the one whose clock follows these rules on most days from a year
    /// before to two years after, which is all of them unless a country
    /// changed its clocks since. This device's zone goes before the others
    /// that do as well, of which CLDR gives one for each Windows zone.
    /// Its clock always agrees when the event starts.
    pub(crate) fn zone(&self, start_ms: i64) -> Option<(String, TimeZone)> {
        const DAY_MS: i64 = 86_400_000;
        let sample = |day: i64| {
            let ms = start_ms + day * DAY_MS;
            let utc = DateTime::from_timestamp_millis(ms)?.naive_utc();
            Some((Timestamp::from_millisecond(ms).ok()?, self.offset_at(utc)?))
        };
        let start = sample(0)?;
        let days: Vec<_> = (-365..=730).filter_map(sample).collect();
        let differs = |zone: &TimeZone, (at, offset): (Timestamp, i64)| {
            i64::from(zone.to_offset(at).seconds()) != offset
        };
        let others = windows_zones::representatives()
            .filter_map(|name| Some((name.to_owned(), jiff::tz::db().get(name).ok()?)));
        local_zone()
            .into_iter()
            .chain(others)
            .filter(|(_, zone)| !differs(zone, start))
            .min_by_key(|(_, zone)| days.iter().filter(|day| differs(zone, **day)).count())
    }
}

impl Change {
    fn of(change: &Element, offset: i64) -> Option<Self> {
        let day = match change.text_of("DayOfWeek") {
            Some(day) => ChangeDay::Nth(
                day.parse().ok()?,
                change.text_of("Occurrence")?.parse().ok()?,
            ),
            None => ChangeDay::OfMonth(change.text_of("Day")?.parse().ok()?),
        };
        Some(Self {
            month: change.text_of("Month")?.parse().ok()?,
            day,
            time: seconds(change.text_of("TimeOffset")?)?,
            offset,
        })
    }

    /// When it comes in `year`, in UTC, on a clock at the offset `before`.
    fn instant(&self, year: i32, before: i64) -> Option<NaiveDateTime> {
        let date = match self.day {
            ChangeDay::OfMonth(day) => NaiveDate::from_ymd_opt(year, self.month, day)?,
            ChangeDay::Nth(day, nth) => nth_weekday(year, self.month, day, nth)?,
        };
        date.and_hms_opt(0, 0, 0)?
            .checked_add_signed(TimeDelta::try_seconds(self.time - before)?)
    }
}

/// The whole seconds of an xs:duration, such as `-PT1H`.
fn seconds(duration: &str) -> Option<i64> {
    let span: Span = duration.parse().ok()?;
    let duration = span.to_duration(SpanRelativeTo::days_are_24_hours()).ok()?;
    Some(duration.as_secs())
}

#[cfg(test)]
#[path = "time_zone_tests.rs"]
mod tests;
