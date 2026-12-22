//! Exchange events as the iCalendar the app keeps, checked line by line
//! and against the app's own expansion of their series, and the sync of an
//! account's calendars against the fake mailbox.

use super::*;
use crate::calendar::IcsEvent;
use crate::exchange::calendar::{Attendee, Occurrence};
use crate::exchange::test_mailbox::{Item as Mail, Mailbox, ROOT, meeting_id, zone_by_rules};
use crate::exchange::test_server::{CERT, FakeExchange, Setup};
use crate::exchange::{Credentials, Endpoint};
use crate::net::proxy::Owner;
use chrono::NaiveDate;
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;

fn ms(text: &str) -> i64 {
    crate::exchange::mail::date_ms(text).unwrap()
}

fn address(name: &str, email: &str) -> Address {
    Address {
        name: Some(name.into()),
        email: email.into(),
    }
}

/// The user's addresses: the account's, and one they send from too.
fn own() -> OwnAddresses {
    let mut own = OwnAddresses::default();
    own.insert("me.alias@example.test".into());
    own
}

fn ics_of(item: &CalendarItem, exceptions: Vec<(&str, CalendarItem)>) -> String {
    let own = own();
    let me = Me {
        email: "me@example.test",
        own: &own,
    };
    let exceptions = exceptions
        .into_iter()
        .map(|(id, exception)| (id.to_owned(), exception))
        .collect();
    icalendar(item, &exceptions, &me).unwrap()
}

/// The lines of `ics`, unfolded.
fn lines(ics: &str) -> Vec<String> {
    ics.replace("\r\n ", "")
        .replace("\r\n\t", "")
        .lines()
        .map(str::to_owned)
        .collect()
}

fn has_line(ics: &str, line: &str) -> bool {
    lines(ics).iter().any(|known| known == line)
}

/// The events of `ics`, the series first.
fn parsed(ics: &str) -> Vec<IcsEvent> {
    let mut events = parse_ics_on(ics, false);
    events.sort_by_key(|event| event.recurrence_id_ms.is_some());
    events
}

/// The parts of the RRULE of the event in `ics`, past those of its time
/// zone.
fn rule_parts(ics: &str) -> BTreeMap<String, String> {
    let line = lines(ics)
        .into_iter()
        .skip_while(|line| line.as_str() != "BEGIN:VEVENT")
        .find(|line| line.starts_with("RRULE:"))
        .unwrap();
    line["RRULE:".len()..]
        .split(';')
        .filter_map(|part| part.split_once('='))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// When the occurrences of the series in `ics` start from `from` up to
/// `to`, as the app expands it, in UTC.
fn starts(ics: &str, from: &str, to: &str) -> Vec<String> {
    let series = parsed(ics).remove(0);
    let duration = series.ends_at_ms.unwrap_or(series.starts_at_ms) - series.starts_at_ms;
    crate::caldav::rrule::expand(
        series.rrule.as_deref().unwrap(),
        series.starts_at_ms,
        duration,
        series.all_day,
        Some(ics),
        ms(from),
        ms(to),
    )
    .unwrap()
    .into_iter()
    .map(|occurrence| {
        chrono::DateTime::from_timestamp_millis(occurrence.start)
            .unwrap()
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
    .collect()
}

/// A meeting Ana organizes on 23 December 2026 from 10:00 to 11:30 in
/// Berlin, which the user accepted under the other address they have.
fn meeting() -> CalendarItem {
    CalendarItem {
        id: "e-1".into(),
        key: Some("k1".into()),
        kind: ItemType::Single,
        global_object_id: Some(meeting_id(None)),
        subject: Some("Plan".into()),
        body: Some("Line one\r\nLine two\r\n".into()),
        location: Some("Room 4".into()),
        categories: vec!["Team".into()],
        sensitivity: Sensitivity::Private,
        reminder: Some(15),
        start_ms: Some(ms("2026-12-23T09:00:00Z")),
        end_ms: Some(ms("2026-12-23T10:30:00Z")),
        time_zone: Some("W. Europe Standard Time".into()),
        free: true,
        meeting: true,
        my_response: Some(Response::Accept),
        organizer: Some(address("Ana Silva", "ana@example.test")),
        attendees: vec![
            Attendee {
                address: address("Me", "Me.Alias@example.test"),
                role: Role::Required,
                response: Some(Response::Unknown),
            },
            Attendee {
                address: address("Bo", "bo@example.test"),
                role: Role::Optional,
                response: Some(Response::Decline),
            },
            Attendee {
                address: address("Room 4", "room4@example.test"),
                role: Role::Resource,
                response: Some(Response::Accept),
            },
        ],
        sequence: Some(3),
        ..CalendarItem::default()
    }
}

#[test]
fn a_meeting_keeps_its_zone_its_people_and_what_it_says() {
    let ics = ics_of(&meeting(), Vec::new());
    let uid = crate::graphcal::hex(&meeting_id(None));
    for line in [
        format!("UID:{uid}"),
        "DTSTART;TZID=Europe/Berlin:20261223T100000".to_owned(),
        "SUMMARY:Plan".to_owned(),
        "LOCATION:Room 4".to_owned(),
        r"DESCRIPTION:Line one\nLine two".to_owned(),
        "CATEGORIES:Team".to_owned(),
        "CLASS:PRIVATE".to_owned(),
        "TRANSP:TRANSPARENT".to_owned(),
        "SEQUENCE:3".to_owned(),
        "TRIGGER:-PT15M".to_owned(),
    ] {
        assert!(has_line(&ics, &line), "{line} in\n{ics}");
    }
    let event = parsed(&ics).remove(0);
    assert_eq!(event.uid, uid);
    assert_eq!(event.tzid.as_deref(), Some("Europe/Berlin"));
    assert_eq!(event.starts_at_ms, ms("2026-12-23T09:00:00Z"));
    assert_eq!(event.ends_at_ms, Some(ms("2026-12-23T10:30:00Z")));
    assert!(!event.all_day);
    assert_eq!(event.organizer.as_deref(), Some("ana@example.test"));
    assert_eq!(event.organizer_name.as_deref(), Some("Ana Silva"));
    let guest = |email: &str| {
        event
            .attendees
            .iter()
            .find(|attendee| attendee.email.eq_ignore_ascii_case(email))
            .unwrap_or_else(|| panic!("{email} in {ics}"))
    };
    // The user's answer is Exchange's; others' only where it knows them.
    let me = guest("me.alias@example.test");
    assert_eq!(me.partstat.as_deref(), Some("ACCEPTED"));
    // Required, the default role, goes unsaid.
    assert_eq!(me.role, None);
    let bo = guest("bo@example.test");
    assert_eq!(bo.partstat.as_deref(), Some("DECLINED"));
    assert_eq!(bo.role.as_deref(), Some("OPT-PARTICIPANT"));
    let room = guest("room4@example.test");
    assert_eq!(room.cutype.as_deref(), Some("RESOURCE"));
    assert_eq!(room.role.as_deref(), Some("NON-PARTICIPANT"));
    // Ana organizes it: she is no guest of her own.
    assert_eq!(event.attendees.len(), 3, "{ics}");
}

#[test]
fn the_user_answers_a_meeting_whose_guest_list_lacks_them() {
    let item = CalendarItem {
        my_response: Some(Response::Tentative),
        attendees: vec![Attendee {
            address: address("Bo", "bo@example.test"),
            role: Role::Required,
            response: Some(Response::Unknown),
        }],
        ..meeting()
    };
    let event = parsed(&ics_of(&item, Vec::new())).remove(0);
    let me = event
        .attendees
        .iter()
        .find(|attendee| attendee.email.eq_ignore_ascii_case("me@example.test"))
        .unwrap();
    assert_eq!(me.partstat.as_deref(), Some("TENTATIVE"));
    let bo = event
        .attendees
        .iter()
        .find(|attendee| attendee.email == "bo@example.test")
        .unwrap();
    assert_eq!(bo.partstat, None);

    // Their own meeting has them as its organizer alone.
    let organized = CalendarItem {
        my_response: Some(Response::Organizer),
        organizer: Some(address("Me", "me@example.test")),
        ..item.clone()
    };
    let event = parsed(&ics_of(&organized, Vec::new())).remove(0);
    assert_eq!(event.organizer.as_deref(), Some("me@example.test"));
    assert_eq!(event.attendees.len(), 1);

    // An appointment of their own is no meeting at all.
    let appointment = CalendarItem {
        meeting: false,
        ..organized
    };
    let ics = ics_of(&appointment, Vec::new());
    let event = parsed(&ics).remove(0);
    assert_eq!(event.organizer, None, "{ics}");
    assert!(event.attendees.is_empty(), "{ics}");
}

#[test]
fn an_all_day_event_keeps_its_days_wherever_it_was_made() {
    // Made in Berlin, in a zone this app finds no name for.
    let item = CalendarItem {
        all_day: true,
        start_ms: Some(ms("2026-12-23T23:00:00Z")),
        end_ms: Some(ms("2026-12-25T23:00:00Z")),
        time_zone: Some("Nowhere Standard Time".into()),
        reminder: None,
        ..meeting()
    };
    let ics = ics_of(&item, Vec::new());
    assert!(has_line(&ics, "DTSTART;VALUE=DATE:20261224"), "{ics}");
    let event = parsed(&ics).remove(0);
    assert!(event.all_day);
    assert_eq!(
        event.ends_at_ms.unwrap() - event.starts_at_ms,
        2 * 86_400_000
    );

    // Made in New York, whose zone has its name.
    let item = CalendarItem {
        start_ms: Some(ms("2026-12-24T05:00:00Z")),
        end_ms: Some(ms("2026-12-25T05:00:00Z")),
        time_zone: Some("Eastern Standard Time".into()),
        ..item
    };
    let ics = ics_of(&item, Vec::new());
    assert!(has_line(&ics, "DTSTART;VALUE=DATE:20261224"), "{ics}");
    let event = parsed(&ics).remove(0);
    // A date without an end lasts the day (RFC 5545 section 3.6.1).
    assert_eq!(event.ends_at_ms, None, "{ics}");
}

#[test]
fn an_event_in_a_zone_without_a_name_keeps_its_times_in_utc() {
    let item = CalendarItem {
        time_zone: Some("Nowhere Standard Time".into()),
        ..meeting()
    };
    let ics = ics_of(&item, Vec::new());
    assert!(has_line(&ics, "DTSTART:20261223T090000Z"), "{ics}");
    assert_eq!(parsed(&ics)[0].starts_at_ms, ms("2026-12-23T09:00:00Z"));
}

#[test]
fn the_uid_is_the_one_invitations_carry() {
    let from_outside = CalendarItem {
        global_object_id: Some(meeting_id(Some("abc-123@example.com"))),
        ..meeting()
    };
    assert_eq!(uid(&from_outside), "abc-123@example.com");
    let made_here = meeting();
    assert_eq!(uid(&made_here), crate::graphcal::hex(&meeting_id(None)));
    assert!(uid(&made_here).starts_with("040000008200E00074C5B7101A82E008"));
    let without = CalendarItem {
        global_object_id: None,
        uid: Some("plain-uid".into()),
        ..meeting()
    };
    assert_eq!(uid(&without), "plain-uid");
    let bare = CalendarItem {
        uid: None,
        ..without
    };
    assert_eq!(uid(&bare), "e-1");
}

/// The series of meetings every other Monday and Wednesday at 10:00 in
/// Berlin from 7 December 2026 to 1 February 2027, with its occurrence on
/// 9 December moved to noon and the one on 21 December deleted.
fn series() -> CalendarItem {
    CalendarItem {
        kind: ItemType::RecurringMaster,
        subject: Some("Weekly sync".into()),
        start_ms: Some(ms("2026-12-07T09:00:00Z")),
        end_ms: Some(ms("2026-12-07T09:30:00Z")),
        sensitivity: Sensitivity::Normal,
        free: false,
        recurrence: Some(Recurrence {
            pattern: Pattern::Weekly {
                interval: 2,
                days: vec![Day::Monday, Day::Wednesday],
                first_day: Some(Day::Sunday),
            },
            end: End::On(NaiveDate::from_ymd_opt(2027, 2, 1).unwrap()),
        }),
        modified: vec![Occurrence {
            id: "e-1-x".into(),
            start_ms: Some(ms("2026-12-09T11:00:00Z")),
            end_ms: Some(ms("2026-12-09T11:30:00Z")),
            original_start_ms: ms("2026-12-09T09:00:00Z"),
        }],
        deleted: vec![ms("2026-12-21T09:00:00Z")],
        ..meeting()
    }
}

/// The occurrence on 9 December, moved, renamed, and declined.
fn moved() -> CalendarItem {
    CalendarItem {
        id: "e-1-x".into(),
        kind: ItemType::Exception,
        subject: Some("Weekly sync, later".into()),
        start_ms: Some(ms("2026-12-09T11:00:00Z")),
        end_ms: Some(ms("2026-12-09T11:30:00Z")),
        original_start_ms: Some(ms("2026-12-09T09:00:00Z")),
        my_response: Some(Response::Decline),
        recurrence: None,
        modified: Vec::new(),
        deleted: Vec::new(),
        ..series()
    }
}

#[test]
fn a_series_keeps_its_pattern_and_its_occurrences_changed_on_their_own() {
    let ics = ics_of(&series(), vec![("e-1-x", moved())]);
    assert_eq!(
        rule_parts(&ics),
        BTreeMap::from(
            [
                ("FREQ", "WEEKLY"),
                ("INTERVAL", "2"),
                ("BYDAY", "MO,WE"),
                ("WKST", "SU"),
                // The end of the last day in Berlin.
                ("UNTIL", "20270201T225959Z"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
        )
    );
    assert!(
        has_line(&ics, "EXDATE;TZID=Europe/Berlin:20261221T100000"),
        "{ics}"
    );
    let events = parsed(&ics);
    assert_eq!(events.len(), 2, "{ics}");
    let occurrence = &events[1];
    assert_eq!(
        occurrence.recurrence_id_ms,
        Some(ms("2026-12-09T09:00:00Z"))
    );
    assert_eq!(occurrence.starts_at_ms, ms("2026-12-09T11:00:00Z"));
    assert_eq!(occurrence.summary.as_deref(), Some("Weekly sync, later"));
    let me = occurrence
        .attendees
        .iter()
        .find(|attendee| attendee.email.eq_ignore_ascii_case("me.alias@example.test"))
        .unwrap();
    assert_eq!(me.partstat.as_deref(), Some("DECLINED"));

    assert_eq!(
        starts(&ics, "2026-12-01T00:00:00Z", "2027-03-01T00:00:00Z"),
        [
            "2026-12-07 09:00",
            "2026-12-09 11:00",
            "2026-12-23 09:00",
            "2027-01-04 09:00",
            "2027-01-06 09:00",
            "2027-01-18 09:00",
            "2027-01-20 09:00",
            "2027-02-01 09:00",
        ]
    );
}

#[test]
fn an_occurrence_that_changed_nothing_shown_is_as_the_rule_makes_it() {
    let unchanged = CalendarItem {
        subject: Some("Weekly sync".into()),
        start_ms: Some(ms("2026-12-09T09:00:00Z")),
        end_ms: Some(ms("2026-12-09T09:30:00Z")),
        my_response: Some(Response::Accept),
        ..moved()
    };
    let item = CalendarItem {
        deleted: Vec::new(),
        ..series()
    };
    let ics = ics_of(&item, vec![("e-1-x", unchanged)]);
    assert_eq!(parsed(&ics).len(), 1, "{ics}");
    assert!(!ics.contains("RECURRENCE-ID"), "{ics}");
}

/// A series at 10:00 in Berlin, from `start`, on `pattern`.
fn repeating(start: &str, pattern: Pattern) -> CalendarItem {
    CalendarItem {
        kind: ItemType::RecurringMaster,
        start_ms: Some(ms(start)),
        end_ms: Some(ms(start) + 3_600_000),
        meeting: false,
        recurrence: Some(Recurrence {
            pattern,
            end: End::Never,
        }),
        ..meeting()
    }
}

fn days(ics: &str, from: &str, to: &str) -> Vec<String> {
    starts(ics, from, to)
        .into_iter()
        .map(|start| start[..10].to_owned())
        .collect()
}

#[test]
fn days_past_the_end_of_a_month_fall_on_its_last() {
    let monthly = |day| {
        ics_of(
            &repeating(
                &format!("2027-01-{day}T09:00:00Z"),
                Pattern::AbsoluteMonthly { interval: 1, day },
            ),
            Vec::new(),
        )
    };
    let (from, to) = ("2027-01-01T00:00:00Z", "2027-05-01T00:00:00Z");
    assert_eq!(
        days(&monthly(30), from, to),
        ["2027-01-30", "2027-02-28", "2027-03-30", "2027-04-30"]
    );
    assert_eq!(
        days(&monthly(31), from, to),
        ["2027-01-31", "2027-02-28", "2027-03-31", "2027-04-30"]
    );
    let leap_day = ics_of(
        &repeating(
            "2028-02-29T09:00:00Z",
            Pattern::AbsoluteYearly { month: 2, day: 29 },
        ),
        Vec::new(),
    );
    assert_eq!(
        days(&leap_day, "2028-01-01T00:00:00Z", "2029-06-01T00:00:00Z"),
        ["2028-02-29", "2029-02-28"]
    );
    // The app expands about 18 months at a time.
    assert_eq!(
        days(&leap_day, "2029-06-01T00:00:00Z", "2030-06-01T00:00:00Z"),
        ["2030-02-28"]
    );
}

#[test]
fn the_nth_day_of_a_month_is_counted_as_exchange_counts_it() {
    let last_weekday = ics_of(
        &repeating(
            "2027-01-29T09:00:00Z",
            Pattern::RelativeMonthly {
                interval: 1,
                days: Days::Weekday,
                index: Index::Last,
            },
        ),
        Vec::new(),
    );
    assert_eq!(
        days(
            &last_weekday,
            "2027-01-01T00:00:00Z",
            "2027-05-01T00:00:00Z"
        ),
        ["2027-01-29", "2027-02-26", "2027-03-31", "2027-04-30"]
    );
    let second_sunday_of_march = ics_of(
        &repeating(
            "2027-03-14T09:00:00Z",
            Pattern::RelativeYearly {
                month: 3,
                days: Days::One(Day::Sunday),
                index: Index::Second,
            },
        ),
        Vec::new(),
    );
    assert_eq!(
        days(
            &second_sunday_of_march,
            "2027-01-01T00:00:00Z",
            "2029-01-01T00:00:00Z"
        ),
        ["2027-03-14", "2028-03-12"]
    );
    let first_weekend_day = ics_of(
        &repeating(
            "2027-01-02T09:00:00Z",
            Pattern::RelativeMonthly {
                interval: 2,
                days: Days::WeekendDay,
                index: Index::First,
            },
        ),
        Vec::new(),
    );
    assert_eq!(
        days(
            &first_weekend_day,
            "2027-01-01T00:00:00Z",
            "2027-06-01T00:00:00Z"
        ),
        ["2027-01-02", "2027-03-06", "2027-05-01"]
    );
}

#[test]
fn a_series_counted_or_ended_stops_where_exchange_stops_it() {
    let counted = CalendarItem {
        recurrence: Some(Recurrence {
            pattern: Pattern::Daily { interval: 3 },
            end: End::After(3),
        }),
        ..repeating("2027-01-04T09:00:00Z", Pattern::Daily { interval: 3 })
    };
    let ics = ics_of(&counted, Vec::new());
    assert_eq!(rule_parts(&ics).get("COUNT").map(String::as_str), Some("3"));
    assert_eq!(
        days(&ics, "2027-01-01T00:00:00Z", "2027-02-01T00:00:00Z"),
        ["2027-01-04", "2027-01-07", "2027-01-10"]
    );
    let all_day = CalendarItem {
        all_day: true,
        start_ms: Some(ms("2027-01-03T23:00:00Z")),
        end_ms: Some(ms("2027-01-04T23:00:00Z")),
        recurrence: Some(Recurrence {
            pattern: Pattern::Weekly {
                interval: 1,
                days: vec![Day::Monday],
                first_day: Some(Day::Monday),
            },
            end: End::On(NaiveDate::from_ymd_opt(2027, 1, 18).unwrap()),
        }),
        ..counted
    };
    let ics = ics_of(&all_day, Vec::new());
    let parts = rule_parts(&ics);
    assert_eq!(parts.get("UNTIL").map(String::as_str), Some("20270118"));
    // A week of one counts as Exchange counts it, whatever day starts it.
    assert_eq!(parts.get("WKST"), None);
    assert_eq!(
        days(&ics, "2027-01-01T00:00:00Z", "2027-02-01T00:00:00Z"),
        ["2027-01-04", "2027-01-11", "2027-01-18"]
    );
}

#[test]
fn an_occurrence_given_hours_in_an_all_day_series_stays_on_its_days() {
    // All day on Mondays in Berlin, with the second one from 14:00 to
    // 15:00, and the third moved to the night from Tuesday to Wednesday.
    let original = |day: &str| ms(&format!("2027-01-{day}T23:00:00Z"));
    let given = |id: &str, day: &str, start: &str, end: &str| CalendarItem {
        id: id.into(),
        kind: ItemType::Exception,
        subject: Some("Checkup".into()),
        start_ms: Some(ms(start)),
        end_ms: Some(ms(end)),
        original_start_ms: Some(original(day)),
        meeting: false,
        ..meeting()
    };
    let afternoon = given(
        "e-1-a",
        "10",
        "2027-01-11T13:00:00Z",
        "2027-01-11T14:00:00Z",
    );
    let night = given(
        "e-1-n",
        "17",
        "2027-01-19T21:00:00Z",
        "2027-01-20T01:00:00Z",
    );
    let item = CalendarItem {
        all_day: true,
        end_ms: Some(original("04")),
        modified: [(&afternoon, "10"), (&night, "17")]
            .map(|(exception, day)| Occurrence {
                id: exception.id.clone(),
                start_ms: exception.start_ms,
                end_ms: exception.end_ms,
                original_start_ms: original(day),
            })
            .to_vec(),
        ..repeating(
            "2027-01-03T23:00:00Z",
            Pattern::Weekly {
                interval: 1,
                days: vec![Day::Monday],
                first_day: None,
            },
        )
    };
    let ics = ics_of(&item, vec![("e-1-a", afternoon), ("e-1-n", night)]);
    assert_eq!(
        days(&ics, "2027-01-01T00:00:00Z", "2027-02-01T00:00:00Z"),
        ["2027-01-04", "2027-01-11", "2027-01-19", "2027-01-25"]
    );
    let night = parsed(&ics).pop().unwrap();
    assert!(night.all_day, "{ics}");
    assert_eq!(
        night.ends_at_ms,
        Some(night.starts_at_ms + 2 * 86_400_000),
        "{ics}"
    );
}

async fn start(mailbox: &Mailbox) -> (FakeExchange, Client) {
    let server = FakeExchange::start(Setup {
        answer: mailbox.answer(),
        ..Setup::ntlm()
    })
    .await;
    let client = Client::new(
        &Endpoint {
            url: server.url(),
            trusted_certificate_pem: CERT.into(),
            owner: Owner::App,
        },
        Credentials {
            user: "EXAMPLE\\ana".into(),
            password: "s3cret".into(),
        },
    )
    .unwrap();
    (server, client)
}

/// An event of its own at `start`, an hour long, as GetItem answers.
fn single(subject: &str, start: &str) -> String {
    let end = chrono::DateTime::from_timestamp_millis(ms(start) + 3_600_000)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    format!(
        concat!(
            "<t:Subject>{subject}</t:Subject>",
            "<t:Start>{start}</t:Start><t:End>{end}</t:End>",
            "<t:IsAllDayEvent>false</t:IsAllDayEvent>",
            "<t:CalendarItemType>Single</t:CalendarItemType>",
            "<t:StartTimeZoneId>W. Europe Standard Time</t:StartTimeZoneId>",
        ),
        subject = subject,
        start = start,
        end = end,
    )
}

/// A daily series from 4 January 2027 with its occurrence on 5 January
/// moved, which GetItem answers for as `e-2-x`.
fn daily() -> (String, String) {
    let master = concat!(
        "<t:Subject>Standup</t:Subject>",
        "<t:Start>2027-01-04T08:00:00Z</t:Start><t:End>2027-01-04T08:15:00Z</t:End>",
        "<t:IsAllDayEvent>false</t:IsAllDayEvent>",
        "<t:CalendarItemType>RecurringMaster</t:CalendarItemType>",
        "<t:Recurrence><t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>",
        "<t:NumberedRecurrence><t:StartDate>2027-01-04+01:00</t:StartDate>",
        "<t:NumberOfOccurrences>5</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>",
        "<t:ModifiedOccurrences><t:Occurrence><t:ItemId Id=\"e-2-x\" ChangeKey=\"x1\"/>",
        "<t:Start>2027-01-05T09:00:00Z</t:Start><t:End>2027-01-05T09:15:00Z</t:End>",
        "<t:OriginalStart>2027-01-05T08:00:00Z</t:OriginalStart></t:Occurrence></t:ModifiedOccurrences>",
        "<t:StartTimeZoneId>W. Europe Standard Time</t:StartTimeZoneId>",
    );
    let exception = concat!(
        "<t:Subject>Standup, later</t:Subject>",
        "<t:Start>2027-01-05T09:00:00Z</t:Start><t:End>2027-01-05T09:15:00Z</t:End>",
        "<t:OriginalStart>2027-01-05T08:00:00Z</t:OriginalStart>",
        "<t:IsAllDayEvent>false</t:IsAllDayEvent>",
        "<t:CalendarItemType>Exception</t:CalendarItemType>",
        "<t:StartTimeZoneId>W. Europe Standard Time</t:StartTimeZoneId>",
    );
    (master.to_owned(), exception.to_owned())
}

/// An event from `start` to `end` in the zone `zone`, which Exchange knows
/// by its rules alone, as GetItem answers for one a phone made.
fn made_on_a_phone(start: &str, end: &str, more: &str, zone: &str) -> String {
    format!(
        concat!(
            "<t:Subject>Walk</t:Subject><t:Start>{start}</t:Start><t:End>{end}</t:End>",
            "{more}{zone}<t:StartTimeZoneId>Customized Time Zone</t:StartTimeZoneId>",
        ),
        start = start,
        end = end,
        more = more,
        zone = zone,
    )
}

#[tokio::test]
async fn events_in_zones_known_by_their_rules_keep_their_days() {
    let tokyo = zone_by_rules("-PT9H", None);
    let berlin = zone_by_rules(
        "-PT1H",
        Some(("-PT2H", [(3, -1, "PT2H"), (10, -1, "PT3H")])),
    );
    let auckland = zone_by_rules(
        "-PT12H",
        Some(("-PT13H", [(9, -1, "PT2H"), (4, 1, "PT3H")])),
    );
    let mondays = concat!(
        "<t:CalendarItemType>RecurringMaster</t:CalendarItemType><t:Recurrence>",
        "<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday</t:DaysOfWeek>",
        "</t:WeeklyRecurrence><t:NoEndRecurrence/></t:Recurrence>",
    );
    let mailbox = Mailbox::new();
    for (id, properties) in [
        // Mondays at 8:00 in Tokyo, which are Sundays in UTC.
        (
            "tokyo",
            made_on_a_phone(
                "2027-01-03T23:00:00Z",
                "2027-01-04T00:00:00Z",
                mondays,
                &tokyo,
            ),
        ),
        // Mondays at 10:00 in Berlin, as daylight saving time starts.
        (
            "berlin",
            made_on_a_phone(
                "2027-03-22T09:00:00Z",
                "2027-03-22T10:00:00Z",
                mondays,
                &berlin,
            ),
        ),
        // 4 January in New Zealand, 13 hours before UTC.
        (
            "auckland",
            made_on_a_phone(
                "2027-01-03T11:00:00Z",
                "2027-01-04T11:00:00Z",
                "<t:IsAllDayEvent>true</t:IsAllDayEvent>",
                &auckland,
            ),
        ),
        // One of its own, whose times say when it is.
        (
            "once",
            made_on_a_phone("2027-01-04T09:00:00Z", "2027-01-04T10:00:00Z", "", &berlin),
        ),
        ("named", daily().0),
    ] {
        mailbox.add_item(Mail::event(id, "f-calendar", &properties));
    }
    let (_server, client) = start(&mailbox).await;
    let own = OwnAddresses::default();
    let me = Me {
        email: "me@example.test",
        own: &own,
    };
    let hrefs = ["tokyo", "berlin", "auckland", "once", "named"].map(str::to_owned);
    let (read, gone) = read_events(&client, &hrefs, &me).await.unwrap();
    assert!(gone.is_empty());
    let ics = |href: &str| {
        read.iter()
            .find(|event| event.href == href)
            .map(|event| event.ics.as_str())
            .unwrap()
    };
    assert_eq!(
        starts(ics("tokyo"), "2027-01-01T00:00:00Z", "2027-01-18T00:00:00Z"),
        ["2027-01-03 23:00", "2027-01-10 23:00", "2027-01-17 23:00"]
    );
    assert_eq!(
        starts(
            ics("berlin"),
            "2027-03-20T00:00:00Z",
            "2027-04-10T00:00:00Z"
        ),
        ["2027-03-22 09:00", "2027-03-29 08:00", "2027-04-05 08:00"]
    );
    let all_day = ics("auckland");
    assert!(
        has_line(all_day, "DTSTART;VALUE=DATE:20270104"),
        "{all_day}"
    );
    let once = ics("once");
    assert!(has_line(once, "DTSTART:20270104T090000Z"), "{once}");

    // One request more reads the rules, of the events that need them.
    let mut requests = mailbox.requests("GetItem");
    requests.retain(|request| request.contains(r#""calendar:StartTimeZone""#));
    assert_eq!(requests.len(), 1);
    for (href, asked) in [
        ("tokyo", true),
        ("berlin", true),
        ("auckland", true),
        ("once", false),
        ("named", false),
    ] {
        assert_eq!(
            requests[0].contains(&format!(r#"Id="{href}""#)),
            asked,
            "{href} in {}",
            requests[0]
        );
    }
}

/// The calendar store, with the account's Exchange connection.
async fn store() -> (tempfile::TempDir, Db, ConnectionConfig) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
    let connection = db
        .write(|conn| {
            assert_eq!(
                make(conn, 1, "https://mail.example.test/EWS/Exchange.asmx")?,
                Kept::Made
            );
            Ok(
                repo::caldav::provider_connection(conn, 1, CalendarConnectionKind::Exchange)?
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    (dir, db, connection)
}

/// The summary, rule and etag of each event stored for `href`.
async fn stored(db: &Db, href: &str) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let href = href.to_owned();
    db.read(move |conn| {
        Ok(conn
            .query_row(
                "SELECT summary, rrule, etag FROM calendar_events WHERE caldav_href = ?1",
                [href],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    })
    .await
    .unwrap()
}

async fn calendars(db: &Db, connection_id: i64) -> Vec<Calendar> {
    db.read(move |conn| repo::caldav::connection_calendars(conn, connection_id))
        .await
        .unwrap()
}

#[tokio::test]
async fn the_calendars_sync_their_events_then_what_changes() {
    let mailbox = Mailbox::new();
    mailbox.add_folder_as("f-team", ROOT, "Team", "CalendarFolder", "IPF.Appointment");
    mailbox.add_item(Mail::event(
        "e-1",
        "f-calendar",
        &single("Plan", "2027-01-04T10:00:00Z"),
    ));
    let (master, exception) = daily();
    mailbox.add_item(Mail::event("e-2", "f-calendar", &master));
    // Occurrences are no items of their folder; GetItem reads them alone.
    mailbox.add_item(Mail::event("e-2-x", "occurrences", &exception));
    mailbox.add_item(Mail::event(
        "e-3",
        "f-team",
        &single("Trip", "2027-01-08T07:00:00Z"),
    ));
    let (_server, client) = start(&mailbox).await;
    let (_dir, db, connection) = store().await;
    let own = OwnAddresses::default();
    let me = Me {
        email: "me@example.test",
        own: &own,
    };

    let (synced, listed) = sync_connection(&db, &client, &connection, &me, false)
        .await
        .unwrap();
    assert!(listed, "none were known");
    assert!(synced.changed);
    assert_eq!(synced.calendar_error, None);
    // What was there before is no news.
    assert!(synced.new_events.is_empty());
    let found = calendars(&db, connection.id).await;
    let names: Vec<_> = found
        .iter()
        .map(|calendar| (calendar.display_name.as_deref(), calendar.read_only))
        .collect();
    assert_eq!(names, [(Some("Calendar"), true), (Some("Team"), true)]);
    assert_eq!(
        stored(&db, "e-1").await,
        Some((Some("Plan".into()), None, Some("k1".into())))
    );
    let (summary, rule, _) = stored(&db, "e-2").await.unwrap();
    assert_eq!(summary.as_deref(), Some("Standup"));
    assert!(rule.unwrap().contains("COUNT=5"));
    assert_eq!(stored(&db, "e-2-x").await, None);
    assert_eq!(stored(&db, "e-3").await.unwrap().0.as_deref(), Some("Trip"));
    let raw: String = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT ical_raw FROM calendar_events WHERE caldav_href = 'e-2'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(raw.contains(r"SUMMARY:Standup\, later"), "{raw}");

    // Nothing changed: nothing is read again.
    let reads = mailbox.requests("GetItem").len();
    let (synced, listed) = sync_connection(&db, &client, &connection, &me, false)
        .await
        .unwrap();
    assert!(!listed && !synced.changed);
    assert_eq!(mailbox.requests("GetItem").len(), reads);

    mailbox.change_item("e-1", |item| {
        item.properties = Some(single("Plan B", "2027-01-04T10:00:00Z"));
    });
    mailbox.add_item(Mail::event(
        "e-4",
        "f-calendar",
        &single("Lunch", "2027-01-06T11:00:00Z"),
    ));
    mailbox.delete_item("e-2");
    let (synced, _) = sync_connection(&db, &client, &connection, &me, false)
        .await
        .unwrap();
    assert!(synced.changed);
    let news: Vec<_> = synced
        .new_events
        .iter()
        .map(|event| event.summary.as_deref())
        .collect();
    assert_eq!(news, [Some("Lunch")]);
    assert_eq!(
        stored(&db, "e-1").await,
        Some((Some("Plan B".into()), None, Some("k2".into())))
    );
    assert_eq!(stored(&db, "e-2").await, None);
    let asked = mailbox.requests("GetItem")[reads..].concat();
    assert!(asked.contains(r#"Id="e-1""#) && asked.contains(r#"Id="e-4""#));
    assert!(!asked.contains(r#"Id="e-3""#), "{asked}");

    // States Exchange no longer takes have the calendars listed whole again,
    // which finds what went meanwhile without reading the rest again.
    mailbox.forget_states();
    mailbox.delete_item("e-1");
    let reads = mailbox.requests("GetItem").len();
    let (synced, _) = sync_connection(&db, &client, &connection, &me, false)
        .await
        .unwrap();
    assert!(synced.changed);
    assert!(synced.new_events.is_empty());
    assert_eq!(stored(&db, "e-1").await, None);
    assert!(stored(&db, "e-4").await.is_some());
    assert_eq!(mailbox.requests("GetItem").len(), reads);

    // A calendar deleted on the server goes here too.
    mailbox.delete_folder("f-team");
    let (synced, _) = sync_connection(&db, &client, &connection, &me, false)
        .await
        .unwrap();
    assert!(synced.changed);
    assert_eq!(calendars(&db, connection.id).await.len(), 1);
    assert_eq!(stored(&db, "e-3").await, None);
}

#[tokio::test]
async fn a_busy_server_is_asked_nothing_more_until_the_next_sync() {
    let mailbox = Mailbox::new();
    mailbox.add_folder_as("f-team", ROOT, "Team", "CalendarFolder", "IPF.Appointment");
    let (_server, client) = start(&mailbox).await;
    let (_dir, db, connection) = store().await;
    let own = OwnAddresses::default();
    let me = Me {
        email: "me@example.test",
        own: &own,
    };
    mailbox.refuse("SyncFolderItems", "ErrorServerBusy");
    let error = sync_connection(&db, &client, &connection, &me, false)
        .await
        .expect_err("a busy server");
    assert!(matches!(error, CoreError::RateLimited { .. }), "{error}");
    assert_eq!(calendars(&db, connection.id).await.len(), 2);
    assert_eq!(mailbox.requests("SyncFolderItems").len(), 1);
}

#[tokio::test]
async fn a_new_listing_keeps_calendars_the_user_paused() {
    let mailbox = Mailbox::new();
    mailbox.add_folder_as("f-team", ROOT, "Team", "CalendarFolder", "IPF.Appointment");
    mailbox.add_item(Mail::event(
        "e-3",
        "f-team",
        &single("Trip", "2027-01-08T07:00:00Z"),
    ));
    let (_server, client) = start(&mailbox).await;
    let (_dir, db, connection) = store().await;
    let own = OwnAddresses::default();
    let me = Me {
        email: "me@example.test",
        own: &own,
    };
    sync_connection(&db, &client, &connection, &me, false)
        .await
        .unwrap();
    let team = calendars(&db, connection.id).await.remove(1);
    db.write(move |conn| repo::caldav::set_calendar_enabled(conn, team.id, false))
        .await
        .unwrap();

    mailbox.change_folder("f-team", |folder| folder.name = "Team trips".into());
    let (synced, listed) = sync_connection(&db, &client, &connection, &me, true)
        .await
        .unwrap();
    assert!(listed && synced.changed);
    let team = calendars(&db, connection.id).await.remove(1);
    assert_eq!(team.display_name.as_deref(), Some("Team trips"));
    assert!(!team.enabled);
}

#[tokio::test]
async fn the_connection_comes_once_and_stays_as_the_user_left_it() {
    let (_dir, db, connection) = store().await;
    let kept = |db: &Db| {
        let db = db.clone();
        async move {
            db.write(|conn| make(conn, 1, "https://mail.example.test/EWS/Exchange.asmx"))
                .await
                .unwrap()
        }
    };
    assert_eq!(kept(&db).await, Kept::AsWas);
    let id = connection.id;
    db.write(move |conn| {
        repo::caldav::set_connection_error(conn, id, Some(CoreError::NeedsReauth.code()))
    })
    .await
    .unwrap();
    assert_eq!(kept(&db).await, Kept::SignedOut);
    // Paused, it stays so, whatever its last sign-in did.
    db.write(move |conn| {
        repo::caldav::set_connection_enabled(conn, id, false)?;
        repo::caldav::set_connection_error(conn, id, Some(CoreError::NeedsReauth.code()))
    })
    .await
    .unwrap();
    assert_eq!(kept(&db).await, Kept::AsWas);
    let connections = db
        .read(|conn| repo::caldav::account_connections(conn, 1))
        .await
        .unwrap();
    assert_eq!(connections.len(), 1);
    assert!(!connections[0].enabled);
}
