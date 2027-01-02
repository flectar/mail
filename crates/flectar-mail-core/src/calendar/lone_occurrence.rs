//! An occurrence of a repeating event that a calendar has without its
//! series, as when the user was invited to it alone. iCalendar names it by
//! the UID of the series and by when that has it start (RECURRENCE-ID), so
//! several of one series share their UID. A calendar on Exchange has each as
//! an event of its own, known by the series and the day there ([MS-OXOCAL]
//! 2.2.1.27). So does this app, by an id made of both ([`own`]), and as an
//! event that doesn't repeat, which it is to the user. Only its organizer
//! hears of it as the occurrence they know ([`as_invited`]).

use chrono::{DateTime, NaiveDate, TimeDelta};
use jiff::tz::TimeZone;

use super::{
    CalendarParts, Component, IcsEvent, iana_wall, line_tzid, property_is, resolve_dt, split_value,
    windows_zones,
};

/// What its RECURRENCE-ID is called in the event of its own, which would
/// else be a change to a series that isn't there.
const KEPT: &str = "X-FLECTAR-RECURRENCE-ID";

/// The least time from an occurrence of a daily series to the next, when
/// clocks go forward.
const NEXT_MS: u64 = 23 * 3_600_000;

/// The id of the occurrence that the series `series` has on `day`.
pub(crate) fn id(series: &str, day: NaiveDate) -> String {
    format!("{series}/{}", day.format("%Y%m%d"))
}

/// The UID of the series and the day that `id` is made of.
pub(crate) fn parts(id: &str) -> Option<(&str, NaiveDate)> {
    let (series, day) = id.rsplit_once('/')?;
    Some((series, written_day(day)?))
}

/// The day a date or a time gives, as it is written.
fn written_day(value: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value.trim().get(..8)?, "%Y%m%d").ok()
}

/// What `events` say of the event `uid`: the whole event, or its first
/// occurrence when they have occurrences of it alone.
pub(crate) fn about<'a>(
    events: impl IntoIterator<Item = &'a IcsEvent>,
    uid: &str,
) -> Option<&'a IcsEvent> {
    events
        .into_iter()
        .filter(|event| event.uid == uid)
        .min_by_key(|event| (event.recurrence_id_ms.is_some(), event.recurrence_id_ms))
}

/// An occurrence as a message names it, by its RECURRENCE-ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Named {
    /// When the series has it start, at midnight UTC for a date.
    at: i64,
    /// The day that gives, as it is written.
    day: NaiveDate,
    form: Form,
}

/// How a RECURRENCE-ID is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Date,
    Utc,
    /// On the clock of a time zone.
    Local,
}

impl Named {
    /// The occurrence that `event` is of its series, unless it is the
    /// series.
    pub(crate) fn of(event: &IcsEvent) -> Option<Self> {
        Self::written(event.recurrence_id.as_deref()?, event.recurrence_id_ms?)
    }

    fn written(value: &str, at: i64) -> Option<Self> {
        let value = value.trim();
        let form = match value.contains('T') {
            false => Form::Date,
            true if value.ends_with('Z') => Form::Utc,
            true => Form::Local,
        };
        let day = written_day(value)?;
        Some(Self { at, day, form })
    }
}

/// An occurrence that a calendar has as an event of its own.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Kept {
    /// The day that the series has it on, there.
    day: NaiveDate,
    start: Start,
}

/// When the series has an occurrence start, as far as its calendar knows.
#[derive(Debug, Clone, PartialEq)]
enum Start {
    /// It lasts whole days.
    Midnight,
    Utc(i64),
    /// In the time zone of the series.
    Zoned(i64, TimeZone),
    /// On a clock this app doesn't know.
    Unknown,
}

/// What shows that two names mean the same occurrence, the surer first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Same {
    Start,
    Day,
}

impl Kept {
    /// The occurrence that `calendar` has as an event of its own by `id`.
    pub(crate) fn of(id: &str, calendar: &str) -> Option<Self> {
        let (_, day) = parts(id)?;
        let calendar = CalendarParts::parse(calendar);
        let line = calendar
            .components
            .iter()
            .filter(|component| component.kind == "VEVENT")
            .find_map(|event| line_of(event, KEPT))?;
        let named = named_in(line, &calendar)?;
        let zone = line_tzid(line).and_then(|id| windows_zones::clock(&id).ok());
        let start = match (named.form, zone) {
            (Form::Date, _) => Start::Midnight,
            (Form::Utc, _) => Start::Utc(named.at),
            (Form::Local, Some(zone)) => Start::Zoned(named.at, zone),
            (Form::Local, None) => Start::Unknown,
        };
        Some(Self { day, start })
    }

    /// What shows that a message that names an occurrence of the same series
    /// `said` means this one.
    ///
    /// The day may be all they agree on, as Exchange may have kept no more:
    /// the one an invitation gives, as it is written there ([MS-OXCICAL]
    /// 2.1.3.1.1.20.26). A time in UTC may give that of the occurrence
    /// before or after, so its day is the one it is on for the series.
    pub(crate) fn same(&self, said: Named) -> Option<Same> {
        let day = match (said.form, &self.start) {
            (Form::Utc | Form::Local, Start::Utc(at) | Start::Zoned(at, _))
                if at.abs_diff(said.at) < 60_000 =>
            {
                return Some(Same::Start);
            }
            (Form::Date | Form::Local, _) => said.day,
            // Midnight in UTC is the nearest to that of nearly everyone.
            (Form::Utc, Start::Midnight) => DateTime::from_timestamp_millis(said.at)?
                .checked_add_signed(TimeDelta::hours(12))?
                .date_naive(),
            (Form::Utc, Start::Utc(at) | Start::Zoned(at, _))
                if at.abs_diff(said.at) >= NEXT_MS =>
            {
                return None;
            }
            (Form::Utc, Start::Utc(_)) => said.day,
            (Form::Utc, Start::Zoned(_, zone)) => iana_wall(zone, said.at)?.date(),
            (Form::Utc, Start::Unknown) => return None,
        };
        (day == self.day).then_some(Same::Day)
    }
}

/// The occurrence `invited`, as its organizer knows it, as an event of its
/// own by `id`.
pub(crate) fn own(invited: &str, id: &str) -> String {
    let mut calendar = CalendarParts::parse(invited);
    for event in events(&mut calendar) {
        rewrite(event, "UID", |_| format!("UID:{id}"));
        rewrite(event, "RECURRENCE-ID", |line| {
            format!("{KEPT}{}", &line["RECURRENCE-ID".len()..])
        });
    }
    calendar.render()
}

/// The occurrence that `calendar` has as an event of its own by `id`, as its
/// organizer knows it. The first of `invitations` to it says when the series
/// has it start, of which the calendar may know the day alone.
pub(crate) fn as_invited(calendar: &str, id: &str, invitations: &[String]) -> Option<String> {
    let (series, _) = parts(id)?;
    let kept = Kept::of(id, calendar)?;
    let said = invitations
        .iter()
        .find_map(|invitation| said_in(invitation, series, &kept));
    let mut calendar = CalendarParts::parse(calendar);
    for event in events(&mut calendar) {
        rewrite(event, "UID", |_| format!("UID:{series}"));
        rewrite(event, KEPT, |kept| match &said {
            Some((said, _)) => said.clone(),
            None => format!("RECURRENCE-ID{}", &kept[KEPT.len()..]),
        });
    }
    if let Some((_, Some(zone))) = said
        && zone_named(&calendar, CalendarParts::zone_id(&zone)).is_none()
    {
        calendar.components.insert(0, zone);
    }
    Some(calendar.render())
}

/// How `invitation` writes the RECURRENCE-ID of the occurrence `kept` of
/// `series`, with the time zone that is in, if it is to that occurrence.
fn said_in(invitation: &str, series: &str, kept: &Kept) -> Option<(String, Option<Component>)> {
    let invitation = CalendarParts::parse(invitation);
    let (_, line) = invitation
        .components
        .iter()
        .filter(|component| {
            component.kind == "VEVENT"
                && line_of(component, "UID")
                    .and_then(split_value)
                    .is_some_and(|(_, uid)| uid.trim() == series)
        })
        .filter_map(|event| {
            let line = line_of(event, "RECURRENCE-ID")?;
            Some((kept.same(named_in(line, &invitation)?)?, line))
        })
        .min_by_key(|(same, _)| *same)?;
    let zone = zone_named(&invitation, line_tzid(line)).cloned();
    Some((line.to_owned(), zone))
}

/// The time zone that `calendar` defines as `id`.
fn zone_named(calendar: &CalendarParts, id: Option<String>) -> Option<&Component> {
    let id = id?;
    calendar.components.iter().find(|component| {
        component.kind == "VTIMEZONE"
            && CalendarParts::zone_id(component).as_deref() == Some(id.as_str())
    })
}

/// The occurrence that `line`, a RECURRENCE-ID of `calendar`, names.
fn named_in(line: &str, calendar: &CalendarParts) -> Option<Named> {
    let (_, value) = split_value(line)?;
    let zones = calendar.zones();
    let (at, _) = resolve_dt(value, line_tzid(line).as_deref(), &zones)?;
    Named::written(value, at)
}

/// The property `name` of `event` itself.
fn line_of<'a>(event: &'a Component, name: &str) -> Option<&'a str> {
    event.own_lines().find(|line| property_is(line, &[name]))
}

fn events(calendar: &mut CalendarParts) -> impl Iterator<Item = &mut Component> {
    calendar
        .components
        .iter_mut()
        .filter(|component| component.kind == "VEVENT")
}

/// Rewrites the property `name` of `event`, which has its own before those
/// of its alarms.
fn rewrite(event: &mut Component, name: &str, rewritten: impl FnOnce(&str) -> String) {
    if let Some(line) = event
        .lines
        .iter_mut()
        .find(|line| property_is(line, &[name]))
    {
        *line = rewritten(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::{parse_dt, parse_ics};

    const SERIES: &str = "https://example.com/weekly";

    /// The occurrence of 16 November at 08:00 in Tokyo, moved to the 18th,
    /// as the calendar on Exchange has it for its organizer.
    const INVITED: &str = "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Asia/Tokyo\r\n\
        BEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0900\r\n\
        TZOFFSETTO:+0900\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\n\
        UID:https://example.com/weekly\r\n\
        RECURRENCE-ID;TZID=Asia/Tokyo:20261116T080000\r\n\
        DTSTART;TZID=Asia/Tokyo:20261118T140000\r\nSUMMARY:Weekly\r\n\
        BEGIN:VALARM\r\nUID:reminder\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    fn day(text: &str) -> NaiveDate {
        written_day(text).unwrap()
    }

    /// The occurrence that the RECURRENCE-ID `value` names, given after the
    /// name of the property.
    fn named(value: &str) -> Named {
        let line = format!("RECURRENCE-ID{value}");
        named_in(&line, &CalendarParts::parse("")).unwrap()
    }

    /// The occurrence that a calendar has on `on`, there at `value`, given
    /// after the name of the property.
    fn kept(on: &str, value: &str) -> Kept {
        let id = id(SERIES, day(on));
        let calendar = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{id}\r\n{KEPT}{value}\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        Kept::of(&id, &calendar).unwrap()
    }

    #[test]
    fn the_id_names_the_series_and_the_day() {
        let monday = id(SERIES, day("20261116"));
        assert_eq!(monday, "https://example.com/weekly/20261116");
        assert_eq!(parts(&monday), Some((SERIES, day("20261116"))));
        assert_eq!(parts(SERIES), None);
    }

    #[test]
    fn an_occurrence_is_an_event_of_its_own_but_to_its_organizer() {
        let id = id(SERIES, day("20261116"));
        let own = own(INVITED, &id);
        let event = parse_ics(&own).remove(0);
        assert_eq!(event.uid, id);
        assert_eq!((event.recurrence_id_ms, event.recurrence_id), (None, None));
        assert_eq!(
            Kept::of(&id, &own),
            Some(kept("20261116", ";TZID=Asia/Tokyo:20261116T080000"))
        );
        assert_eq!(as_invited(&own, &id, &[]).as_deref(), Some(INVITED));
    }

    #[test]
    fn the_invitation_says_when_the_series_has_it() {
        let id = id(SERIES, day("20261116"));
        let own = own(INVITED, &id);
        let invitation = |uid: &str, recurrence_id: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:Tokyo\r\n\
                 BEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0900\r\n\
                 TZOFFSETTO:+0900\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\n\
                 UID:{uid}\r\n{recurrence_id}\r\nDTSTART:20261116T000000Z\r\n\
                 SUMMARY:Another title\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let nine = "RECURRENCE-ID;TZID=Tokyo:20261116T090000";
        // Neither is to this occurrence.
        let others = [
            invitation("other@example.com", nine),
            invitation(SERIES, "RECURRENCE-ID;TZID=Tokyo:20261117T090000"),
        ];
        assert_eq!(as_invited(&own, &id, &others).as_deref(), Some(INVITED));
        let [first, second] = others;
        let invited = as_invited(&own, &id, &[first, second, invitation(SERIES, nine)]).unwrap();
        assert!(invited.contains(&format!("\r\n{nine}\r\n")), "{invited}");
        for zone in ["TZID:Tokyo", "TZID:Asia/Tokyo"] {
            assert_eq!(invited.matches(zone).count(), 1, "{zone} in {invited}");
        }
        let event = parse_ics(&invited).remove(0);
        assert_eq!(
            event.recurrence_id_ms,
            parse_dt("20261116T000000Z").map(|(at, _)| at)
        );
        // The calendar has the rest.
        assert_eq!(event.summary.as_deref(), Some("Weekly"));
        assert_eq!(
            event.starts_at_ms,
            parse_ics(INVITED).remove(0).starts_at_ms
        );
    }

    #[test]
    fn a_name_means_an_occurrence_by_its_start_or_its_day() {
        let start = Some(Same::Start);
        let on_its_day = Some(Same::Day);
        // At 09:00 in Sydney, which in UTC is on the day before.
        let sydney = kept("20261116", ";TZID=Australia/Sydney:20261116T090000");
        // At 16:00 in Los Angeles, which is midnight in UTC.
        let los_angeles = kept("20261116", ";TZID=America/Los_Angeles:20261116T160000");
        // The day before clocks go forward, 23 hours before the next one.
        let berlin = kept("20260328", ";TZID=Europe/Berlin:20260328T100000");
        let whole_day = kept("20261116", ";VALUE=DATE:20261116");
        let utc = kept("20261116", ":20261116T090000Z");
        let unknown = kept("20261116", ":20261116T090000");
        for (kept, name, same) in [
            (&sydney, ":20261115T220000Z", start),
            (&sydney, ";TZID=Asia/Tokyo:20261116T070000", start),
            // The series is at another time of that day.
            (&sydney, ":20261116T030000Z", on_its_day),
            (
                &sydney,
                ";TZID=Australia/Sydney:20261116T140000",
                on_its_day,
            ),
            (&sydney, ";VALUE=DATE:20261116", on_its_day),
            // The ones before and after.
            (&sydney, ":20261114T220000Z", None),
            (&sydney, ":20261116T220000Z", None),
            (&sydney, ";TZID=Australia/Sydney:20261117T090000", None),
            (&sydney, ";VALUE=DATE:20261117", None),
            (&los_angeles, ":20261117T000000Z", start),
            (&los_angeles, ";VALUE=DATE:20261116", on_its_day),
            (&los_angeles, ":20261116T000000Z", None),
            (&los_angeles, ":20261118T000000Z", None),
            (&los_angeles, ";VALUE=DATE:20261117", None),
            (&berlin, ":20260328T090000Z", start),
            (&berlin, ":20260329T080000Z", None),
            (&whole_day, ";VALUE=DATE:20261116", on_its_day),
            // Midnight in Berlin and in New York, and an hour of that day.
            (
                &whole_day,
                ";TZID=Europe/Berlin:20261116T000000",
                on_its_day,
            ),
            (&whole_day, ":20261115T230000Z", on_its_day),
            (&whole_day, ":20261116T050000Z", on_its_day),
            (
                &whole_day,
                ";TZID=Europe/Berlin:20261116T100000",
                on_its_day,
            ),
            (&whole_day, ":20261116T230000Z", None),
            (&whole_day, ";VALUE=DATE:20261117", None),
            (&utc, ":20261116T090000Z", start),
            (&utc, ":20261116T140000Z", on_its_day),
            (&utc, ":20261117T090000Z", None),
            // Only a day written on its own clock tells which this is.
            (&unknown, ";TZID=Asia/Tokyo:20261116T090000", on_its_day),
            (&unknown, ";VALUE=DATE:20261116", on_its_day),
            (&unknown, ":20261116T000000Z", None),
        ] {
            assert_eq!(kept.same(named(name)), same, "{name} and {kept:?}");
        }
    }

    #[test]
    fn a_kept_occurrence_is_in_the_zone_windows_names() {
        let kept = kept("20261116", ";TZID=Tokyo Standard Time:20261116T080000");
        // Still the 15th in UTC, where another hour may be meant.
        assert_eq!(kept.same(named(":20261115T230000Z")), Some(Same::Start));
        assert_eq!(kept.same(named(":20261115T220000Z")), Some(Same::Day));
    }
}
