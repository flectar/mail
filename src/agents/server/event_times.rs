//! When an event is, as agents ask for it and as they are told. An all-day
//! event has days instead of times, the same ones in every time zone. The core
//! gives them as midnights in UTC, the end on the day after the last one, as
//! RFC 5545 does (3.6.1).

use super::{Failure, date};
use chrono::{
    DateTime, Datelike, Days, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Utc,
};
use flectar_mail_core::models::CalendarEvent;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// How long an event without an end shows in the calendar.
const NO_END_MS: i64 = 30 * 60 * 1000;

/// The time an agent asks about, and the days of the user's calendar in it.
pub(super) struct Asked {
    start: i64,
    /// Exclusive.
    end: i64,
    first_day: NaiveDate,
    last_day: NaiveDate,
}

impl Asked {
    /// From `start` to `end`, by default today and the six days after it.
    pub(super) fn new<Z: TimeZone>(
        start: Option<&str>,
        end: Option<&str>,
        zone: &Z,
        now: DateTime<Utc>,
    ) -> Result<Self, Failure> {
        let start = match start {
            Some(text) => parse_time(text, zone)?,
            None => start_of(now.with_timezone(zone).date_naive(), zone),
        };
        let end = match end {
            Some(text) => parse_time(text, zone)?,
            // The same time of day, also when the clocks change in between.
            None => instant(start.with_timezone(zone).naive_local() + Days::new(7), zone),
        };
        if end <= start {
            return Err(Failure::Failed("end must come after start.".into()));
        }
        if end - start > TimeDelta::days(366) {
            return Err(Failure::Failed("Ask for a year of events at most.".into()));
        }
        Ok(Self {
            start: start.timestamp_millis(),
            end: end.timestamp_millis(),
            first_day: start.with_timezone(zone).date_naive(),
            last_day: (end - TimeDelta::milliseconds(1))
                .with_timezone(zone)
                .date_naive(),
        })
    }

    /// The range to read events for. The midnights of all-day events are up
    /// to 14 hours from the user's.
    pub(super) fn range_to_read(&self) -> (i64, i64) {
        (self.start - DAY_MS, self.end + DAY_MS)
    }

    /// Whether the event is in this time, as the calendar shows it.
    pub(super) fn holds(&self, event: &CalendarEvent) -> bool {
        match days(event) {
            Some((first, last)) => first <= self.last_day && last >= self.first_day,
            None => event.starts_at < self.end && end_of(event) > self.start,
        }
    }
}

/// The first and the last day of an all-day event.
fn days(event: &CalendarEvent) -> Option<(NaiveDate, NaiveDate)> {
    let day = |ms| Some(DateTime::from_timestamp_millis(ms)?.date_naive());
    event
        .all_day
        .then(|| Some((day(event.starts_at)?, day(end_of(event) - 1)?)))?
}

/// The end the calendar gives an event, which one without a length has too.
fn end_of(event: &CalendarEvent) -> i64 {
    event
        .ends_at
        .filter(|end| *end > event.starts_at)
        .unwrap_or_else(|| event.starts_at.saturating_add(NO_END_MS))
}

/// Where the event goes in a list by time. All-day events come before the
/// others of their first day.
pub(super) fn order<Z: TimeZone>(event: &CalendarEvent, zone: &Z) -> (i64, bool, i64) {
    let start = days(event).map_or(event.starts_at, |(first, _)| {
        start_of(first, zone).timestamp_millis()
    });
    (start, !event.all_day, event.id)
}

/// The start of an event and its end if it has one: the first and the last day
/// of an all-day event, and times with their offset of any other.
pub(super) fn start_and_end(event: &CalendarEvent) -> (String, Option<String>) {
    match days(event) {
        Some((first, last)) => (first.to_string(), Some(last.to_string())),
        None => (date(event.starts_at), event.ends_at.map(date)),
    }
}

/// The same in words.
pub(super) fn when(event: &CalendarEvent) -> String {
    let all_day = if event.all_day { ", all day" } else { "" };
    match start_and_end(event) {
        (start, Some(end)) if !event.all_day || end != start => {
            format!("When: {start} to {end}{all_day}")
        }
        (start, _) => format!("When: {start}{all_day}"),
    }
}

/// A date, which means its start in the user's time zone, or a date and time
/// with its offset.
fn parse_time<Z: TimeZone>(text: &str, zone: &Z) -> Result<DateTime<Utc>, Failure> {
    let text = text.trim();
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Ok(time.to_utc());
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        // As in RFC 3339, and far from the first and last day there can be.
        .filter(|day| (0..=9999).contains(&day.year()))
        .map(|day| start_of(day, zone))
        .ok_or_else(|| {
            Failure::Failed(format!(
                "{text} isn't a date like 2026-11-20 or a time like 2026-11-20T09:30:00+01:00."
            ))
        })
}

/// When a day starts, which is not at midnight where the clocks skip it.
fn start_of<Z: TimeZone>(day: NaiveDate, zone: &Z) -> DateTime<Utc> {
    instant(day.and_time(NaiveTime::MIN), zone)
}

/// The instant of a time on the user's clocks. One that they skip is as many
/// half hours later as it takes.
fn instant<Z: TimeZone>(time: NaiveDateTime, zone: &Z) -> DateTime<Utc> {
    (0..=48)
        .find_map(|halves| {
            zone.from_local_datetime(&(time + TimeDelta::minutes(30 * halves)))
                .earliest()
        })
        .map_or_else(|| time.and_utc(), |time| time.to_utc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, MappedLocalTime};

    const HOUR_MS: i64 = 60 * 60 * 1000;

    fn hours(hours: i32) -> FixedOffset {
        FixedOffset::east_opt(hours * 60 * 60).unwrap()
    }

    fn utc(text: &str) -> i64 {
        text.parse::<DateTime<Utc>>().unwrap().timestamp_millis()
    }

    fn event(starts_at: &str, ends_at: Option<&str>, all_day: bool) -> CalendarEvent {
        CalendarEvent {
            id: 7,
            account_id: 1,
            message_id: None,
            summary: None,
            location: None,
            organizer: None,
            description: None,
            attendees: Vec::new(),
            join_url: None,
            url: None,
            rsvp_status: None,
            is_local: false,
            editable: false,
            deletable: false,
            calendar_id: None,
            rrule: None,
            starts_at: utc(starts_at),
            ends_at: ends_at.map(utc),
            all_day,
            status: None,
            method: None,
            invited: false,
            answerable: false,
            removable: false,
            private: false,
            owner: None,
            recurrence_id: None,
        }
    }

    fn asked<Z: TimeZone>(start: &str, end: Option<&str>, zone: &Z) -> Asked {
        let now = "2026-12-31T12:00:00Z".parse().unwrap();
        Asked::new(Some(start), end, zone, now).ok().unwrap()
    }

    #[test]
    fn an_all_day_event_is_told_by_its_first_and_last_day() {
        let trip = event("2026-12-28T00:00:00Z", Some("2026-12-31T00:00:00Z"), true);
        assert_eq!(
            start_and_end(&trip),
            ("2026-12-28".into(), Some("2026-12-30".into()))
        );
        assert_eq!(when(&trip), "When: 2026-12-28 to 2026-12-30, all day");

        // Without an end it is one day long, as in RFC 5545.
        for end in [Some("2026-12-29T00:00:00Z"), None] {
            let day = event("2026-12-28T00:00:00Z", end, true);
            assert_eq!(
                start_and_end(&day),
                ("2026-12-28".into(), Some("2026-12-28".into()))
            );
            assert_eq!(when(&day), "When: 2026-12-28, all day");
        }
    }

    #[test]
    fn other_events_are_told_by_their_times() {
        let call = event("2026-12-28T09:00:00Z", Some("2026-12-28T10:00:00Z"), false);
        let (start, end) = (date(call.starts_at), date(call.starts_at + HOUR_MS));
        assert_eq!(when(&call), format!("When: {start} to {end}"));
        assert_eq!(start_and_end(&call), (start.clone(), Some(end)));

        let open = event("2026-12-28T09:00:00Z", None, false);
        assert_eq!(when(&open), format!("When: {start}"));
        assert_eq!(start_and_end(&open), (start, None));
    }

    #[test]
    fn all_day_events_are_on_the_same_days_in_every_time_zone() {
        let trip = event("2026-12-28T00:00:00Z", Some("2026-12-31T00:00:00Z"), true);
        for zone in [-12, -5, 0, 1, 14].map(hours) {
            for (day, next, on_it) in [
                ("2026-12-27", "2026-12-28", false),
                ("2026-12-28", "2026-12-29", true),
                ("2026-12-30", "2026-12-31", true),
                ("2026-12-31", "2027-01-01", false),
            ] {
                let asked = asked(day, Some(next), &zone);
                assert_eq!(asked.holds(&trip), on_it, "{day} at {zone}");
                let (from, to) = asked.range_to_read();
                assert!(
                    !on_it || trip.starts_at < to && trip.ends_at.unwrap() > from,
                    "{day} at {zone} is not read"
                );
            }
        }
    }

    #[test]
    fn other_events_are_on_the_days_of_the_users_clocks() {
        let new_york = hours(-5);
        // From 22:00 on December 27 to midnight there.
        let late = event("2026-12-28T03:00:00Z", Some("2026-12-28T05:00:00Z"), false);
        assert!(asked("2026-12-27", Some("2026-12-28"), &new_york).holds(&late));
        assert!(!asked("2026-12-28", Some("2026-12-29"), &new_york).holds(&late));
        // Half an hour before midnight, without an end.
        let open = event("2026-12-28T04:30:00Z", None, false);
        assert!(asked("2026-12-27", Some("2026-12-28"), &new_york).holds(&open));
        assert!(!asked("2026-12-28", Some("2026-12-29"), &new_york).holds(&open));
        // A part of a day has the all-day events of that day.
        let day = event("2026-12-28T00:00:00Z", None, true);
        let evening = asked(
            "2026-12-28T20:00:00-05:00",
            Some("2026-12-29T00:00:00-05:00"),
            &new_york,
        );
        assert!(evening.holds(&day));
        assert!(!evening.holds(&late));
    }

    #[test]
    fn a_days_all_day_events_come_first() {
        for zone in [-5, 13].map(hours) {
            let midnight = start_of(NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(), &zone);
            let timed = |hours| CalendarEvent {
                starts_at: midnight.timestamp_millis() + hours * HOUR_MS,
                ..event("2026-12-28T00:00:00Z", None, false)
            };
            let all_day = event("2026-12-28T00:00:00Z", None, true);
            assert!(order(&timed(-1), &zone) < order(&all_day, &zone));
            assert!(order(&all_day, &zone) < order(&timed(0), &zone));
        }
    }

    #[test]
    fn dates_and_times_are_read_in_either_form() {
        let read = |text| parse_time(text, &hours(-5)).ok();
        let at = |text: &str| Some(text.parse::<DateTime<Utc>>().unwrap());
        assert_eq!(
            read("2026-11-20T09:30:00+01:00"),
            at("2026-11-20T08:30:00Z")
        );
        assert_eq!(read(" 2026-11-20 "), at("2026-11-20T05:00:00Z"));
        assert_eq!(read("next tuesday"), None);
        assert_eq!(read("+200000-01-01"), None);
    }

    /// Three hours behind UTC from midnight on September 6, 2026, and four
    /// before, as in Chile. That midnight is one o'clock at once.
    #[derive(Clone, Copy, Debug)]
    struct Chile;

    impl TimeZone for Chile {
        type Offset = FixedOffset;

        fn from_offset(_: &FixedOffset) -> Self {
            Self
        }

        fn offset_from_local_date(&self, day: &NaiveDate) -> MappedLocalTime<FixedOffset> {
            self.offset_from_local_datetime(&day.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(&self, at: &NaiveDateTime) -> MappedLocalTime<FixedOffset> {
            let midnight = NaiveDate::from_ymd_opt(2026, 9, 6)
                .unwrap()
                .and_time(NaiveTime::MIN);
            if *at < midnight {
                MappedLocalTime::Single(hours(-4))
            } else if *at < midnight + TimeDelta::hours(1) {
                MappedLocalTime::None
            } else {
                MappedLocalTime::Single(hours(-3))
            }
        }

        fn offset_from_utc_date(&self, day: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&day.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_datetime(&self, at: &NaiveDateTime) -> FixedOffset {
            let change = NaiveDate::from_ymd_opt(2026, 9, 6)
                .unwrap()
                .and_hms_opt(4, 0, 0);
            hours(if Some(*at) < change { -4 } else { -3 })
        }
    }

    #[test]
    fn a_change_of_the_clocks_adds_no_day_and_takes_none() {
        // The day itself starts at one o'clock.
        let sunday = asked("2026-09-06", Some("2026-09-07"), &Chile);
        assert_eq!(sunday.start, utc("2026-09-06T04:00:00Z"));
        assert_eq!(sunday.end, utc("2026-09-07T03:00:00Z"));
        // Seven days from September 3 end with the 9th.
        let week = asked("2026-09-03", None, &Chile);
        assert_eq!(week.end, utc("2026-09-10T03:00:00Z"));
        assert_eq!(week.last_day.to_string(), "2026-09-09");
    }

    #[test]
    fn the_next_seven_days_start_today() {
        // January 1 has begun in Tokyo, but not in New York.
        let now = "2026-12-31T18:00:00Z".parse().unwrap();
        for (zone, first, last) in [
            (hours(9), "2027-01-01", "2027-01-07"),
            (hours(-5), "2026-12-31", "2027-01-06"),
        ] {
            let week = Asked::new(None, None, &zone, now).ok().unwrap();
            assert_eq!(week.first_day.to_string(), first);
            assert_eq!(week.last_day.to_string(), last);
        }
    }
}
