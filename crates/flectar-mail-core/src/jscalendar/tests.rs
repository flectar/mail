//! The conversion against the figures of the mapping
//! (draft-ietf-calext-jscalendar-icalendar-32), against the events that
//! Stalwart and Cyrus make of the same iCalendar, and on generated events
//! and iCalendar objects.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::*;
use crate::carddav::vcard::unescape;
use crate::jsconvert::line::parse_line;
use crate::jsconvert::patch;

/// An iCalendar object with these lines inside its VCALENDAR.
fn calendar(lines: &[&str]) -> String {
    let mut out = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{PRODID}\r\n");
    for line in lines {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("END:VCALENDAR\r\n");
    out
}

/// The events of an iCalendar object with these lines, without their
/// `@type` and version.
fn import_all(lines: &[&str]) -> Vec<Value> {
    from_icalendar(&calendar(lines))
        .unwrap()
        .into_iter()
        .map(|mut event| {
            assert_eq!(event.remove("@type"), Some(json!("Event")));
            assert_eq!(event.remove("version"), Some(json!("2.0")));
            Value::Object(event)
        })
        .collect()
}

/// The event of one VEVENT with these lines.
fn import(lines: &[&str]) -> Value {
    let mut all = vec!["BEGIN:VEVENT"];
    all.extend_from_slice(lines);
    all.push("END:VEVENT");
    let mut events = import_all(&all);
    assert_eq!(events.len(), 1);
    events.remove(0)
}

fn event(value: &Value) -> &Event {
    value.as_object().unwrap()
}

/// Where two events differ once normalized, if they do.
fn difference(actual: &Value, expected: &Value) -> Option<String> {
    let actual = Value::Object(normalize(event(actual)));
    let expected = Value::Object(normalize(event(expected)));
    if actual == expected {
        return None;
    }
    let differences = patch::diff(&expected, &actual);
    let mut kinds: Vec<String> = differences.iter().map(|(path, _)| kind(path)).collect();
    kinds.sort();
    kinds.dedup();
    let paths: Vec<String> = differences
        .iter()
        .map(|(path, _)| patch::pointer(path))
        .collect();
    Some(format!(
        "differs at {kinds:?}\n{paths:?}\nexpected: {expected:#}\nactual: {actual:#}"
    ))
}

/// A path without its map keys: the kind of a difference there.
fn kind(path: &[String]) -> String {
    const MAPS: [&str; 10] = [
        "alerts",
        "categories",
        "keywords",
        "links",
        "locationTypes",
        "locations",
        "participants",
        "recurrenceOverrides",
        "relatedTo",
        "virtualLocations",
    ];
    let mut parts: Vec<&str> = Vec::new();
    let mut previous = "";
    for token in path {
        for part in token.split('/') {
            parts.push(if MAPS.contains(&previous) { "*" } else { part });
            previous = part;
        }
    }
    parts.join("/")
}

#[track_caller]
fn assert_same(actual: &Value, expected: &Value) {
    if let Some(difference) = difference(actual, expected) {
        panic!("{difference}");
    }
}

/// The iCalendar object of an event, or why the event doesn't come back
/// from it.
fn comes_back(value: &Value) -> Result<String, String> {
    let ics = to_icalendar(event(value)).map_err(|error| error.to_string())?;
    let back = from_icalendar(&ics).map_err(|error| format!("{error}\n{ics}"))?;
    let [back] = back.as_slice() else {
        return Err(format!("{} events\n{ics}", back.len()));
    };
    match difference(&Value::Object(back.clone()), value) {
        Some(difference) => Err(format!("{difference}\niCalendar:\n{ics}")),
        None => Ok(ics),
    }
}

/// The iCalendar object of an event, after checking that it gives the
/// event back without the fallback.
#[track_caller]
fn round_trip(value: &Value) -> String {
    let stuck = export::stuck(event(value));
    assert!(stuck.is_empty(), "left to the fallback: {stuck:?}");
    round_trip_any(value)
}

/// The same for an event that may need the fallback.
#[track_caller]
fn round_trip_any(value: &Value) -> String {
    comes_back(value).unwrap_or_else(|failure| panic!("{failure}"))
}

/// The unfolded content lines of an iCalendar object.
fn lines(ics: &str) -> Vec<String> {
    ics.replace("\r\n ", "")
        .split("\r\n")
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[track_caller]
fn assert_line(ics: &str, line: &str) {
    assert!(
        lines(ics).iter().any(|other| other == line),
        "no {line} in\n{ics}"
    );
}

#[track_caller]
fn assert_no_line(ics: &str, prefix: &str) {
    assert!(
        !lines(ics).iter().any(|line| line.starts_with(prefix)),
        "{prefix} in\n{ics}"
    );
}

/// The pointers and values of the JSPROPs of an iCalendar object.
fn jsprops(ics: &str) -> Vec<(String, Value)> {
    lines(ics)
        .iter()
        .filter(|line| line.starts_with("JSPROP"))
        .map(|line| {
            let line = parse_line(line).unwrap();
            let pointer = line.param("JSPTR").unwrap().text();
            (
                pointer,
                serde_json::from_str(&unescape(&line.value)).unwrap(),
            )
        })
        .collect()
}

#[track_caller]
fn assert_no_jsprops(ics: &str) {
    assert!(jsprops(ics).is_empty(), "JSPROPs in\n{ics}");
}

/// A local date and time `days` days after another.
fn days_after(start: &str, days: i64) -> String {
    let start = time::parse_local(start).unwrap();
    time::local_text(start.checked_add(jiff::Span::new().days(days)).unwrap())
}

// The mapping's figures, each converted both ways.

#[test]
fn figure_13_override_vevents_become_patches() {
    let events = import_all(&[
        "BEGIN:VEVENT",
        "UID:F4257E1D-5461-4EF6-840F-9DFC653EB559",
        "RRULE:FREQ=DAILY",
        "DTSTART;TZID=Europe/Berlin:20240101T140000",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:F4257E1D-5461-4EF6-840F-9DFC653EB559",
        "RECURRENCE-ID;TZID=Europe/Berlin:20240202T140000",
        "DTSTART;TZID=Europe/Berlin:20240202T160000",
        "END:VEVENT",
    ]);
    let expected = json!({
        "@type": "Event",
        "recurrenceOverrides": {
            "2024-02-02T14:00:00": { "start": "2024-02-02T16:00:00" }
        },
        "recurrenceRule": { "@type": "RecurrenceRule", "frequency": "daily" },
        "start": "2024-01-01T14:00:00",
        "timeZone": "Europe/Berlin",
        "uid": "F4257E1D-5461-4EF6-840F-9DFC653EB559"
    });
    assert_eq!(events.len(), 1);
    assert_same(&events[0], &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "RRULE:FREQ=DAILY");
    assert_line(&ics, "DTSTART;TZID=Europe/Berlin:20240101T140000");
    assert_line(&ics, "RECURRENCE-ID;TZID=Europe/Berlin:20240202T140000");
    assert_line(&ics, "DTSTART;TZID=Europe/Berlin:20240202T160000");
    assert_line(&ics, "TZID:Europe/Berlin");
    assert_no_jsprops(&ics);
}

#[test]
fn figure_14_instances_without_their_series_stay_events() {
    let events = import_all(&[
        "BEGIN:VEVENT",
        "UID:F4257E1D-5461-4EF6-840F-9DFC653EB559",
        "RECURRENCE-ID;TZID=Europe/Berlin:20240202T140000",
        "DTSTART;TZID=Europe/Berlin:20240202T160000",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:F4257E1D-5461-4EF6-840F-9DFC653EB559",
        "RECURRENCE-ID;TZID=Europe/Berlin:20240103T140000",
        "DTSTART;TZID=Europe/Berlin:20240103T170000",
        "END:VEVENT",
    ]);
    let expected = [
        json!({
            "@type": "Event",
            "recurrenceId": "2024-02-02T14:00:00",
            "recurrenceIdTimeZone": "Europe/Berlin",
            "start": "2024-02-02T16:00:00",
            "timeZone": "Europe/Berlin",
            "uid": "F4257E1D-5461-4EF6-840F-9DFC653EB559"
        }),
        json!({
            "@type": "Event",
            "recurrenceId": "2024-01-03T14:00:00",
            "recurrenceIdTimeZone": "Europe/Berlin",
            "start": "2024-01-03T17:00:00",
            "timeZone": "Europe/Berlin",
            "uid": "F4257E1D-5461-4EF6-840F-9DFC653EB559"
        }),
    ];
    assert_eq!(events.len(), 2);
    for (event, expected) in events.iter().zip(&expected) {
        assert_same(event, expected);
        assert_no_jsprops(&round_trip(expected));
    }
    let ics = round_trip(&expected[0]);
    assert_line(&ics, "RECURRENCE-ID;TZID=Europe/Berlin:20240202T140000");
    assert_line(&ics, "DTSTART;TZID=Europe/Berlin:20240202T160000");
}

#[test]
fn figure_24_attendee() {
    let imported = import(&[
        "UID:24@example.com",
        "DTSTART:20240101T090000",
        "ATTENDEE;RSVP=TRUE;PARTSTAT=TENTATIVE;CN=Henry Cabot:",
        " mailto:hcabot@example.com",
        "ORGANIZER:mailto:organizer@example.com",
    ]);
    let expected = json!({
        "uid": "24@example.com",
        "start": "2024-01-01T09:00:00",
        "participants": {
            "0b235cc4-f04d-5fc4-98a3-c066650b3fbf": {
                "@type": "Participant",
                "calendarAddress": "mailto:hcabot@example.com",
                "name": "Henry Cabot",
                "participationStatus": "tentative",
                "expectReply": true
            },
            "251d3e9f-d83f-534c-8c45-c2896c75670c": {
                "@type": "Participant",
                "calendarAddress": "mailto:organizer@example.com",
                "isOwner": true
            }
        },
        "organizerCalendarAddress": "mailto:organizer@example.com"
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "ORGANIZER:mailto:organizer@example.com");
    assert_line(
        &ics,
        "ATTENDEE;CN=Henry Cabot;PARTSTAT=TENTATIVE;RSVP=TRUE:mailto:hcabot@example.com",
    );
    assert_eq!(
        lines(&ics)
            .iter()
            .filter(|line| line.starts_with("ATTENDEE"))
            .count(),
        1
    );
    assert_no_jsprops(&ics);
}

#[test]
fn figure_26_owner_and_role() {
    let imported = import(&[
        "UID:26@example.com",
        "DTSTART:20240101T090000",
        "ATTENDEE;RSVP=TRUE:mailto:foo@example.com",
        "ATTENDEE;OWNER=TRUE;ROLE=CHAIR;RSVP=TRUE:mailto:bar@example.com",
        "ORGANIZER:mailto:organizer@example.com",
    ]);
    let expected = json!({
        "uid": "26@example.com",
        "start": "2024-01-01T09:00:00",
        "participants": {
            "59eb121c-e8f2-558a-9049-ef750a5976bd": {
                "@type": "Participant",
                "calendarAddress": "mailto:foo@example.com",
                "expectReply": true
            },
            "5b6f4fa0-3695-53a7-904b-d0a6f8bc326f": {
                "@type": "Participant",
                "calendarAddress": "mailto:bar@example.com",
                "expectReply": true,
                "isOwner": true,
                "role": "chair"
            }
        },
        "organizerCalendarAddress": "mailto:organizer@example.com"
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "ORGANIZER:mailto:organizer@example.com");
    assert_line(&ics, "ATTENDEE;RSVP=TRUE:mailto:foo@example.com");
    assert_line(
        &ics,
        "ATTENDEE;RSVP=TRUE;ROLE=CHAIR;OWNER=TRUE:mailto:bar@example.com",
    );
    assert_no_jsprops(&ics);
}

#[test]
fn figure_27_email_and_sent_by() {
    let imported = import(&[
        "UID:27@example.com",
        "DTSTART:20240101T090000",
        "ATTENDEE;EMAIL=jürgen@example.com;",
        " SENT-BY=\"mailto:sekret%C3%A4r@example.com\":",
        " mailto:juergen@example.com",
        "ORGANIZER:mailto:organizer@example.com",
    ]);
    let expected = json!({
        "uid": "27@example.com",
        "start": "2024-01-01T09:00:00",
        "participants": {
            "a13e7aa7-b1a7-56b4-91d6-e4d6f414a0e5": {
                "@type": "Participant",
                "calendarAddress": "mailto:juergen@example.com",
                "email": "jürgen@example.com",
                "sentBy": "sekretär@example.com"
            },
            "251d3e9f-d83f-534c-8c45-c2896c75670c": {
                "@type": "Participant",
                "calendarAddress": "mailto:organizer@example.com",
                "isOwner": true
            }
        },
        "organizerCalendarAddress": "mailto:organizer@example.com"
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(
        &ics,
        "ATTENDEE;EMAIL=jürgen@example.com;SENT-BY=\"mailto:sekret%C3%A4r@example.com\":mailto:juergen@example.com",
    );
    assert_no_jsprops(&ics);
}

#[test]
fn figure_38_an_end_in_another_time_zone() {
    let imported = import(&[
        "UID:38@example.com",
        "DTSTART;TZID=Europe/Berlin:20241017T130000",
        "DTEND;TZID=Asia/Bangkok:20241018T040000",
    ]);
    let expected = json!({
        "uid": "38@example.com",
        "start": "2024-10-17T13:00:00",
        "timeZone": "Europe/Berlin",
        "duration": "PT10H",
        "endTimeZone": "Asia/Bangkok"
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "DTEND;TZID=Asia/Bangkok:20241018T040000");
    assert_line(&ics, "TZID:Asia/Bangkok");
    assert_no_line(&ics, "DURATION");
    assert_no_jsprops(&ics);
}

#[test]
fn figure_39_an_end_in_the_same_time_zone() {
    let imported = import(&[
        "UID:39@example.com",
        "DTSTART;TZID=Australia/Melbourne:20241002T130000",
        "DTEND;TZID=Australia/Melbourne:20241002T140000",
    ]);
    let expected = json!({
        "uid": "39@example.com",
        "start": "2024-10-02T13:00:00",
        "timeZone": "Australia/Melbourne",
        "duration": "PT1H",
        "iCalendar": {
            "@type": "ICalComponent",
            "name": "vevent",
            "convertedProperties": {
                "duration": { "@type": "ICalProperty", "name": "dtend" }
            }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "DTEND;TZID=Australia/Melbourne:20241002T140000");
    assert_no_line(&ics, "DURATION");
    // Without the mark, the duration is a DURATION.
    let mut unmarked = expected.clone();
    unmarked.as_object_mut().unwrap().remove("iCalendar");
    let ics = round_trip(&unmarked);
    assert_line(&ics, "DURATION:PT1H");
    assert_no_line(&ics, "DTEND");
}

#[test]
fn figure_40_an_end_date() {
    let imported = import(&[
        "UID:40@example.com",
        "DTSTART;VALUE=DATE:20240102",
        "DTEND;VALUE=DATE:20240107",
    ]);
    let expected = json!({
        "uid": "40@example.com",
        "start": "2024-01-02T00:00:00",
        "duration": "P5D",
        "showWithoutTime": true,
        "iCalendar": {
            "@type": "ICalComponent",
            "name": "vevent",
            "convertedProperties": {
                "duration": { "@type": "ICalProperty", "name": "dtend" }
            }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "DTSTART;VALUE=DATE:20240102");
    assert_line(&ics, "DTEND;VALUE=DATE:20240107");
    assert_no_jsprops(&ics);
    // A day without DTEND or DURATION, as RFC 5545 reads a lone date.
    let ics = round_trip(&json!({
        "uid": "day@example.com",
        "start": "2024-01-02T00:00:00",
        "showWithoutTime": true,
        "duration": "P1D"
    }));
    assert_no_line(&ics, "DTEND");
    assert_no_line(&ics, "DURATION");
}

#[test]
fn ends_across_a_change_of_offset_take_the_exact_time() {
    // Berlin leaves summer time on 2024-10-27: the day has 25 hours.
    let imported = import(&[
        "UID:dst@example.com",
        "DTSTART;TZID=Europe/Berlin:20241026T120000",
        "DTEND;TZID=Europe/Berlin:20241027T120000",
    ]);
    assert_eq!(imported["duration"], "PT25H");
    let ics = round_trip(&imported);
    assert_line(&ics, "DTEND;TZID=Europe/Berlin:20241027T120000");
    // A nominal day stays one, whatever its length.
    let imported = import(&[
        "UID:dst@example.com",
        "DTSTART;TZID=Europe/Berlin:20241026T120000",
        "DURATION:P1D",
    ]);
    assert_eq!(imported["duration"], "P1D");
    assert_line(&round_trip(&imported), "DURATION:P1D");
}

#[test]
fn figure_49_location_and_geo() {
    let imported = import(&[
        "UID:49@example.com",
        "DTSTART:20240101T090000",
        "LOCATION;JSID=loc1:Taj Mahal",
        "GEO;JSID=loc1:27.175;78.041944",
    ]);
    // The mapping lets the importer mark the coordinates as GEO; this one
    // doesn't, as GEO is how they convert anyway.
    let expected = json!({
        "uid": "49@example.com",
        "start": "2024-01-01T09:00:00",
        "locations": {
            "loc1": {
                "@type": "Location",
                "name": "Taj Mahal",
                "coordinates": "geo:27.175,78.041944"
            }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "LOCATION;JSID=loc1:Taj Mahal");
    assert_line(&ics, "GEO:27.175;78.041944");
    assert_no_jsprops(&ics);
    let mut marked = expected.clone();
    marked["iCalendar"] = json!({
        "name": "vevent",
        "convertedProperties": { "locations/loc1/coordinates": { "name": "geo" } }
    });
    assert_line(&round_trip(&marked), "GEO:27.175;78.041944");
}

#[test]
fn figure_54_location() {
    let imported = import(&[
        "UID:54@example.com",
        "DTSTART:20240101T090000",
        "LOCATION:Conference Room - F123\\, Bldg. 002",
    ]);
    let expected = json!({
        "uid": "54@example.com",
        "start": "2024-01-01T09:00:00",
        "locations": {
            "adde7a5b-2fb5-52aa-b760-595ea9edb80a": {
                "@type": "Location",
                "name": "Conference Room - F123, Bldg. 002"
            }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "LOCATION:Conference Room - F123\\, Bldg. 002");
    assert_no_jsprops(&ics);
}

#[test]
fn figure_55_vlocations() {
    let imported = import(&[
        "UID:55@example.com",
        "DTSTART:20240101T090000",
        "LOCATION;DERIVED=TRUE:Fred's Bar",
        "BEGIN:VLOCATION",
        "JSID:loc1",
        "NAME:Fred's Bar",
        "LOCATION-TYPE:bar",
        "END:VLOCATION",
        "BEGIN:VLOCATION",
        "UID:6B1C3968-38D2-46AF-B436-BF3F72D459D4",
        "NAME:XYZ Parking",
        "LOCATION-TYPE:parking",
        "COORDINATES;VALUE=URI:geo:40.71427,-74.00597",
        "END:VLOCATION",
    ]);
    let expected = json!({
        "uid": "55@example.com",
        "start": "2024-01-01T09:00:00",
        "locations": {
            "loc1": {
                "@type": "Location",
                "name": "Fred's Bar",
                "locationTypes": { "bar": true }
            },
            "6B1C3968-38D2-46AF-B436-BF3F72D459D4": {
                "@type": "Location",
                "name": "XYZ Parking",
                "locationTypes": { "parking": true },
                "coordinates": "geo:40.71427,-74.00597"
            }
        },
        "mainLocationId": "loc1"
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "LOCATION;DERIVED=TRUE:Fred's Bar");
    assert_line(&ics, "UID:6B1C3968-38D2-46AF-B436-BF3F72D459D4");
    assert_line(&ics, "NAME:XYZ Parking");
    assert_line(&ics, "LOCATION-TYPE:parking");
    assert_line(&ics, "COORDINATES;VALUE=URI:geo:40.71427,-74.00597");
    assert_line(&ics, "LOCATION-TYPE:bar");
    assert_no_jsprops(&ics);
}

#[test]
fn figures_60_to_63_organizer() {
    let organizer = "251d3e9f-d83f-534c-8c45-c2896c75670c";
    let foo = "59eb121c-e8f2-558a-9049-ef750a5976bd";
    let cases = [
        // Figure 60: the organizer is an owner of its own.
        (
            vec![
                "ORGANIZER:mailto:organizer@example.com",
                "ATTENDEE;RSVP=TRUE:mailto:foo@example.com",
            ],
            json!({
                organizer: {
                    "calendarAddress": "mailto:organizer@example.com",
                    "isOwner": true
                },
                foo: {
                    "calendarAddress": "mailto:foo@example.com",
                    "expectReply": true
                }
            }),
        ),
        // Figure 61: it merges with its ATTENDEE.
        (
            vec![
                "ORGANIZER;CN=Jane Doe:mailto:organizer@example.com",
                "ATTENDEE;PARTSTAT=ACCEPTED;CN=Jane Doe:mailto:organizer@example.com",
                "ATTENDEE;RSVP=TRUE;PARTSTAT=TENTATIVE:mailto:foo@example.com",
            ],
            json!({
                organizer: {
                    "calendarAddress": "mailto:organizer@example.com",
                    "name": "Jane Doe",
                    "participationStatus": "accepted",
                    "isOwner": true
                },
                foo: {
                    "calendarAddress": "mailto:foo@example.com",
                    "expectReply": true,
                    "participationStatus": "tentative"
                }
            }),
        ),
        // Figure 62: a CN makes it convert beside another owner.
        (
            vec![
                "ORGANIZER;CN=Jane Doe:mailto:organizer@example.com",
                "ATTENDEE;OWNER=TRUE;RSVP=TRUE:mailto:foo@example.com",
            ],
            json!({
                organizer: {
                    "calendarAddress": "mailto:organizer@example.com",
                    "name": "Jane Doe",
                    "isOwner": true
                },
                foo: {
                    "calendarAddress": "mailto:foo@example.com",
                    "expectReply": true,
                    "isOwner": true
                }
            }),
        ),
        // Figure 63: without one, the other owner is enough.
        (
            vec![
                "ORGANIZER:mailto:organizer@example.com",
                "ATTENDEE;OWNER=TRUE;RSVP=TRUE:mailto:foo@example.com",
            ],
            json!({
                foo: {
                    "calendarAddress": "mailto:foo@example.com",
                    "expectReply": true,
                    "isOwner": true
                }
            }),
        ),
    ];
    for (properties, participants) in cases {
        let mut all = vec!["UID:60@example.com", "DTSTART:20240101T090000"];
        all.extend(properties.iter().copied());
        let expected = json!({
            "uid": "60@example.com",
            "start": "2024-01-01T09:00:00",
            "organizerCalendarAddress": "mailto:organizer@example.com",
            "participants": participants
        });
        assert_same(&import(&all), &expected);
        let ics = round_trip(&expected);
        for property in properties {
            let line = parse_line(property).unwrap();
            let written = lines(&ics)
                .into_iter()
                .filter_map(|other| parse_line(&other))
                .find(|other| other.name == line.name && other.value == line.value);
            let written = written.unwrap_or_else(|| panic!("no {property} in\n{ics}"));
            let mut expected_params: Vec<String> = line
                .params
                .iter()
                .map(|param| format!("{param:?}"))
                .collect();
            let mut params: Vec<String> = written
                .params
                .iter()
                .map(|param| format!("{param:?}"))
                .collect();
            expected_params.sort();
            params.sort();
            assert_eq!(params, expected_params, "{property} in\n{ics}");
        }
        assert_no_jsprops(&ics);
    }
}

#[test]
fn figure_66_rdate() {
    let imported = import(&[
        "UID:66@example.com",
        "DTSTART:20230101T130000Z",
        "RRULE:FREQ=MONTHLY",
        "RDATE:20230805T170000Z",
    ]);
    let expected = json!({
        "uid": "66@example.com",
        "start": "2023-01-01T13:00:00",
        "timeZone": "Etc/UTC",
        "recurrenceRule": { "@type": "RecurrenceRule", "frequency": "monthly" },
        "recurrenceOverrides": { "2023-08-05T17:00:00": {} }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "DTSTART:20230101T130000Z");
    assert_line(&ics, "RDATE:20230805T170000Z");
    assert_no_line(&ics, "BEGIN:VTIMEZONE");
    assert_no_jsprops(&ics);
}

#[test]
fn figure_67_rdate_period() {
    let imported = import(&[
        "UID:67@example.com",
        "DTSTART:20230101T130000Z",
        "DURATION:PT1H",
        "RRULE:FREQ=MONTHLY",
        "RDATE;VALUE=PERIOD:20231223T150000Z/PT2H",
    ]);
    let expected = json!({
        "uid": "67@example.com",
        "start": "2023-01-01T13:00:00",
        "duration": "PT1H",
        "timeZone": "Etc/UTC",
        "recurrenceRule": { "@type": "RecurrenceRule", "frequency": "monthly" },
        "recurrenceOverrides": { "2023-12-23T15:00:00": { "duration": "PT2H" } },
        "iCalendar": {
            "@type": "ICalComponent",
            "name": "vevent",
            "convertedProperties": {
                "recurrenceOverrides/2023-12-23T15:00:00": {
                    "@type": "ICalProperty",
                    "name": "rdate",
                    "valueType": "period"
                }
            }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "DURATION:PT1H");
    assert_line(&ics, "RDATE;VALUE=PERIOD:20231223T150000Z/PT2H");
    assert_no_line(&ics, "RECURRENCE-ID");
    assert_no_jsprops(&ics);
}

#[test]
fn figure_68_related_to() {
    let imported = import(&[
        "UID:68@example.com",
        "DTSTART:20240101T090000",
        "RELATED-TO;RELTYPE=CHILD:4E05861C-A0C9-46AC-9A66-760FC1E0E167",
        "RELATED-TO:4120A9B1-1133-4AC0-9185-C4C8396048ED",
    ]);
    let expected = json!({
        "uid": "68@example.com",
        "start": "2024-01-01T09:00:00",
        "relatedTo": {
            "4E05861C-A0C9-46AC-9A66-760FC1E0E167": {
                "@type": "Relation",
                "relation": { "child": true }
            },
            "4120A9B1-1133-4AC0-9185-C4C8396048ED": { "@type": "Relation" }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(
        &ics,
        "RELATED-TO;RELTYPE=CHILD:4E05861C-A0C9-46AC-9A66-760FC1E0E167",
    );
    assert_line(&ics, "RELATED-TO:4120A9B1-1133-4AC0-9185-C4C8396048ED");
    assert_no_jsprops(&ics);
}

#[test]
fn figure_69_alarms_related_by_uid() {
    let imported = import(&[
        "UID:69@example.com",
        "DTSTART:20210302T150000Z",
        "BEGIN:VALARM",
        "UID:8297C37D-BA2D-4476-91AE-C1EAA364F8E1",
        "JSID:alert1",
        "TRIGGER:-PT15M",
        "DESCRIPTION:Event reminder",
        "ACTION:DISPLAY",
        "ACKNOWLEDGED:20210302T151514Z",
        "END:VALARM",
        "BEGIN:VALARM",
        "UID:DE7B5C34-83FF-47FE-BE9E-FF41AE6DD097",
        "JSID:alert2",
        "TRIGGER;VALUE=DATE-TIME:20210302T152000Z",
        "RELATED-TO;RELTYPE=SNOOZE:8297C37D-BA2D-4476-91AE-C1EAA364F8E1",
        "DESCRIPTION:Event reminder",
        "ACTION:DISPLAY",
        "END:VALARM",
    ]);
    // The figure lists the kept properties the other way round; their
    // order means nothing (section 5.1).
    let expected = json!({
        "uid": "69@example.com",
        "start": "2021-03-02T15:00:00",
        "timeZone": "Etc/UTC",
        "alerts": {
            "alert1": {
                "@type": "Alert",
                "trigger": { "@type": "OffsetTrigger", "offset": "-PT15M" },
                "acknowledged": "2021-03-02T15:15:14Z",
                "iCalendar": {
                    "@type": "ICalComponent",
                    "name": "valarm",
                    "properties": [
                        ["uid", {}, "text", "8297C37D-BA2D-4476-91AE-C1EAA364F8E1"],
                        ["description", {}, "text", "Event reminder"]
                    ]
                }
            },
            "alert2": {
                "@type": "Alert",
                "trigger": { "@type": "AbsoluteTrigger", "when": "2021-03-02T15:20:00Z" },
                "relatedTo": {
                    "alert1": { "@type": "Relation", "relation": { "snooze": true } }
                },
                "iCalendar": {
                    "@type": "ICalComponent",
                    "name": "valarm",
                    "properties": [
                        ["uid", {}, "text", "DE7B5C34-83FF-47FE-BE9E-FF41AE6DD097"],
                        ["description", {}, "text", "Event reminder"]
                    ]
                }
            }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "JSID:alert1");
    assert_line(&ics, "UID:8297C37D-BA2D-4476-91AE-C1EAA364F8E1");
    assert_line(&ics, "ACKNOWLEDGED:20210302T151514Z");
    assert_line(&ics, "TRIGGER;VALUE=DATE-TIME:20210302T152000Z");
    assert_line(
        &ics,
        "RELATED-TO;RELTYPE=SNOOZE:8297C37D-BA2D-4476-91AE-C1EAA364F8E1",
    );
    assert_no_jsprops(&ics);
}

#[test]
fn alarms_without_uids_relate_by_their_keys() {
    let expected = json!({
        "uid": "alarms@example.com",
        "start": "2021-03-02T15:00:00",
        "timeZone": "Etc/UTC",
        "alerts": {
            "first": { "trigger": { "offset": "-PT15M" } },
            "snoozed": {
                "trigger": { "@type": "AbsoluteTrigger", "when": "2021-03-02T15:20:00Z" },
                "relatedTo": { "first": { "relation": { "snooze": true } } }
            }
        }
    });
    let ics = round_trip(&expected);
    assert_line(&ics, "TRIGGER:-PT15M");
    assert!(
        lines(&ics)
            .iter()
            .any(|line| line.starts_with("RELATED-TO;RELTYPE=SNOOZE:")),
        "{ics}"
    );
    // RFC 5545 asks a DISPLAY alarm for a DESCRIPTION.
    assert_line(&ics, "DESCRIPTION;DERIVED=TRUE:Reminder");
}

#[test]
fn figure_70_rrule() {
    let imported = import(&[
        "UID:70@example.com",
        "DTSTART;TZID=Europe/Berlin:20240101T010000",
        "RRULE:FREQ=YEARLY",
        " ;INTERVAL=2",
        " ;BYMONTH=1",
        " ;BYDAY=SU",
        " ;BYHOUR=8,9",
        " ;BYMINUTE=30",
        " ;UNTIL=20240930T120000Z",
    ]);
    let expected = json!({
        "uid": "70@example.com",
        "recurrenceRule": {
            "@type": "RecurrenceRule",
            "frequency": "yearly",
            "interval": 2,
            "byMonth": ["1"],
            "byDay": [{ "@type": "NDay", "day": "su" }],
            "byHour": [8, 9],
            "byMinute": [30],
            "until": "2024-09-30T14:00:00"
        },
        "start": "2024-01-01T01:00:00",
        "timeZone": "Europe/Berlin"
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    // The event's RRULE, after those of its VTIMEZONE.
    let rule = lines(&ics)
        .into_iter()
        .skip_while(|line| line != "BEGIN:VEVENT")
        .find(|line| line.starts_with("RRULE:"))
        .unwrap();
    let mut parts: Vec<&str> = rule["RRULE:".len()..].split(';').collect();
    parts.sort_unstable();
    assert_eq!(
        parts,
        [
            "BYDAY=SU",
            "BYHOUR=8,9",
            "BYMINUTE=30",
            "BYMONTH=1",
            "FREQ=YEARLY",
            "INTERVAL=2",
            "UNTIL=20240930T120000Z"
        ]
    );
    assert_no_jsprops(&ics);
}

#[test]
fn figures_86_to_89_jsprop() {
    // Figures 86 and 87: members of the event.
    let imported = import(&[
        "UID:86@example.com",
        "DTSTART:20240101T090000",
        "JSPROP;JSPTR=\"example.com:foo\":true",
        "JSPROP;JSPTR=\"example.com:bar\":{\"bar\":1234\\,\"baz\":\"bam\"}",
    ]);
    let expected = json!({
        "uid": "86@example.com",
        "start": "2024-01-01T09:00:00",
        "example.com:foo": true,
        "example.com:bar": { "bar": 1234, "baz": "bam" }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "JSPROP;JSPTR=\"example.com:foo\":true");
    assert_line(
        &ics,
        "JSPROP;JSPTR=\"example.com:bar\":{\"bar\":1234\\,\"baz\":\"bam\"}",
    );
    // Figure 88: within a VALARM, relative to the alert.
    let imported = import(&[
        "UID:88@example.com",
        "DTSTART:20240101T090000",
        "BEGIN:VALARM",
        "UID:DB7A8058-2212-46D9-87C2-867C7F65D625",
        "TRIGGER:-PT5M",
        "ACTION:DISPLAY",
        "DESCRIPTION;DERIVED=TRUE:Reminder",
        "JSPROP;JSPTR=\"example.com:foo\":\"bar\"",
        "END:VALARM",
    ]);
    let expected = json!({
        "uid": "88@example.com",
        "start": "2024-01-01T09:00:00",
        "alerts": {
            "DB7A8058-2212-46D9-87C2-867C7F65D625": {
                "@type": "Alert",
                "trigger": { "offset": "-PT5M" },
                "example.com:foo": "bar"
            }
        }
    });
    assert_same(&imported, &expected);
    round_trip(&expected);
    // Figure 89: within a link, relative to the event.
    let imported = import(&[
        "UID:89@example.com",
        "DTSTART:20240101T090000",
        "ATTACH;JSID=mylink1:https://www.rfc-editor.org/rfc/rfc8984.html",
        "JSPROP;JSPTR=\"links/mylink1/example.com:foo\":\"bar\"",
    ]);
    let expected = json!({
        "uid": "89@example.com",
        "start": "2024-01-01T09:00:00",
        "links": {
            "mylink1": {
                "@type": "Link",
                "href": "https://www.rfc-editor.org/rfc/rfc8984.html",
                "example.com:foo": "bar"
            }
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(
        &ics,
        "ATTACH;JSID=mylink1:https://www.rfc-editor.org/rfc/rfc8984.html",
    );
    assert_eq!(
        jsprops(&ics),
        [("links/mylink1/example.com:foo".to_owned(), json!("bar"))]
    );
}

#[test]
fn figure_90_what_doesnt_convert() {
    let imported = import(&[
        "UID:90@example.com",
        "DTSTART:20240101T090000",
        "SUMMARY;X-FOO=bar:test",
        "X-BAR:bam",
        "BEGIN:X-BAZ",
        "UID:507A08F9-81D8-4D16-9480-D6D75E977943",
        "END:X-BAZ",
    ]);
    let expected = json!({
        "@type": "Event",
        "uid": "90@example.com",
        "start": "2024-01-01T09:00:00",
        "title": "test",
        "iCalendar": {
            "@type": "ICalComponent",
            "name": "vevent",
            "convertedProperties": {
                "title": {
                    "@type": "ICalProperty",
                    "name": "summary",
                    "parameters": { "x-foo": "bar" }
                }
            },
            "properties": [["x-bar", {}, "unknown", "bam"]],
            "components": [
                [
                    "x-baz",
                    [["uid", {}, "text", "507A08F9-81D8-4D16-9480-D6D75E977943"]],
                    []
                ]
            ]
        }
    });
    assert_same(&imported, &expected);
    let ics = round_trip(&expected);
    assert_line(&ics, "SUMMARY;X-FOO=bar:test");
    assert_line(&ics, "X-BAR:bam");
    assert_line(&ics, "BEGIN:X-BAZ");
    assert_line(&ics, "UID:507A08F9-81D8-4D16-9480-D6D75E977943");
    assert_no_jsprops(&ics);
}

// Choices of this module.

#[test]
fn events_without_uid_or_start_have_no_icalendar() {
    let error = |value: Value| to_icalendar(event(&value)).unwrap_err().to_string();
    let start = "2024-01-01T09:00:00";
    assert_eq!(
        error(json!({ "@type": "Task", "uid": "a", "start": start })),
        "not an Event"
    );
    assert_eq!(error(json!({ "start": start })), "no uid");
    assert_eq!(error(json!({ "uid": "", "start": start })), "no uid");
    assert_eq!(error(json!({ "uid": "a\u{1}b", "start": start })), "no uid");
    assert_eq!(error(json!({ "uid": "a" })), "no start");
    assert_eq!(
        error(json!({ "uid": "a", "start": "2024-01-01" })),
        "no start"
    );
}

#[test]
fn html_descriptions_carry_a_plain_one() {
    let expected = json!({
        "uid": "html@example.com",
        "start": "2024-01-01T09:00:00",
        "description": "<p>Hello <b>you</b></p>",
        "descriptionContentType": "text/html"
    });
    let ics = round_trip(&expected);
    assert_line(
        &ics,
        "STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/html:<p>Hello <b>you</b></p>",
    );
    assert!(
        lines(&ics)
            .iter()
            .any(|line| line.starts_with("DESCRIPTION;DERIVED=TRUE:Hello")),
        "{ics}"
    );
    assert_no_jsprops(&ics);
    // Cyrus writes the styled one alone.
    let imported = import(&[
        "UID:html@example.com",
        "DTSTART:20240101T090000",
        "STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/html:<p>Hello <b>you</b></p>",
    ]);
    assert_same(&imported, &expected);
}

/// A description is plain text unless its type says otherwise (RFC 8984
/// section 4.2.3), so text that only looks like HTML reads as written,
/// whatever product the event names, and an HTML one reads as its text.
#[test]
fn a_description_reads_as_its_type_says() {
    let text = "Discuss the <b>literal</b> syntax\nUse &amp; here\n\
        https://example.com/r?id=1&notify=yes";
    let read = |event: &Value| {
        let ics = round_trip(event);
        let description = crate::calendar::parse_ics(&ics)
            .remove(0)
            .description
            .unwrap();
        let html = crate::calendar::editor::read(&ics, "plain@example.com", None).html;
        (description, html, ics)
    };
    for prod_id in [
        None,
        Some("-//Example//EN"),
        Some("-//Google Inc//Google Calendar 70.9054//EN"),
    ] {
        for content_type in [None, Some("text/plain")] {
            let mut event = json!({
                "uid": "plain@example.com",
                "start": "2024-01-01T09:00:00",
                "description": text,
            });
            if let Some(prod_id) = prod_id {
                event["prodId"] = prod_id.into();
            }
            if let Some(content_type) = content_type {
                event["descriptionContentType"] = content_type.into();
            }
            let (description, html, ics) = read(&event);
            assert_eq!(description, text, "{ics}");
            assert_eq!(html, None, "{ics}");
            // Read back for the server as it was.
            assert_same(
                &Value::Object(from_icalendar(&ics).unwrap().remove(0)),
                &event,
            );
        }
    }
    let html = json!({
        "uid": "plain@example.com",
        "start": "2024-01-01T09:00:00",
        "description": "<p>Use <b>this</b> &amp; that</p>",
        "descriptionContentType": "text/html",
    });
    let (description, formatted, ics) = read(&html);
    assert_eq!(description.trim_end(), "Use this & that", "{ics}");
    assert!(
        formatted.is_some_and(|html| html.contains("<b>this</b>")),
        "{ics}"
    );
}

#[test]
fn show_without_time_needs_a_time_without_zone() {
    let floating = json!({
        "uid": "swt@example.com",
        "start": "2024-01-01T09:00:00",
        "showWithoutTime": true
    });
    assert_line(
        &round_trip(&floating),
        "SHOW-WITHOUT-TIME;VALUE=BOOLEAN:TRUE",
    );
    let mut zoned = floating.clone();
    zoned["timeZone"] = json!("Europe/Berlin");
    let ics = round_trip(&zoned);
    assert_no_line(&ics, "SHOW-WITHOUT-TIME");
    assert_eq!(jsprops(&ics), [("showWithoutTime".to_owned(), json!(true))]);
}

#[test]
fn time_zones_convert_by_their_names() {
    // A name the database doesn't know yet stays, without a VTIMEZONE.
    let unknown = json!({
        "uid": "zone@example.com",
        "start": "2024-01-01T09:00:00",
        "timeZone": "Mars/Olympus_Mons"
    });
    let ics = round_trip(&unknown);
    assert_line(&ics, "DTSTART;TZID=Mars/Olympus_Mons:20240101T090000");
    assert_no_line(&ics, "BEGIN:VTIMEZONE");
    // A link names its zone, in any case.
    let imported = import(&[
        "UID:zone@example.com",
        "DTSTART;TZID=europe/berlin:20240101T090000",
    ]);
    assert_eq!(imported["timeZone"], "Europe/Berlin");
    // A zone that only its VTIMEZONE defines converts to UTC.
    let events = import_all(&[
        "BEGIN:VTIMEZONE",
        "TZID:Odd",
        "BEGIN:STANDARD",
        "DTSTART:19700101T000000",
        "TZOFFSETFROM:+0123",
        "TZOFFSETTO:+0123",
        "END:STANDARD",
        "END:VTIMEZONE",
        "BEGIN:VEVENT",
        "UID:odd@example.com",
        "DTSTART;TZID=Odd:20240101T120000",
        "END:VEVENT",
    ]);
    assert_same(
        &events[0],
        &json!({
            "uid": "odd@example.com",
            "start": "2024-01-01T10:37:00",
            "timeZone": "Etc/UTC"
        }),
    );
}

#[test]
fn override_keys_in_a_gap_name_the_time_after_it() {
    // RFC 5545 reads 02:30 on 2024-03-31 in Berlin, which the clock skips,
    // as 03:30 (section 3.3.5).
    let expected = json!({
        "uid": "gap@example.com",
        "start": "2024-03-30T02:30:00",
        "timeZone": "Europe/Berlin",
        "recurrenceRule": { "frequency": "daily", "count": 3 },
        "recurrenceOverrides": { "2024-03-31T02:30:00": { "title": "Moved" } }
    });
    let ics = round_trip(&expected);
    assert_line(&ics, "RECURRENCE-ID;TZID=Europe/Berlin:20240331T033000");
    let back = from_icalendar(&ics).unwrap();
    assert_eq!(
        back[0]["recurrenceOverrides"],
        json!({ "2024-03-31T03:30:00": { "title": "Moved" } })
    );
}

#[test]
fn members_jsprops_cant_complete_travel_whole() {
    // No JSPTR names a key with a control character, so the keywords
    // travel whole, without CATEGORIES.
    let expected = json!({
        "uid": "fallback@example.com",
        "start": "2024-01-01T09:00:00",
        "keywords": { "plain": true, "bell\u{7}": true }
    });
    assert_eq!(export::stuck(event(&expected)), [["keywords"]]);
    let ics = round_trip_any(&expected);
    assert_no_line(&ics, "CATEGORIES");
    assert_eq!(
        jsprops(&ics),
        [("keywords".to_owned(), expected["keywords"].clone())]
    );
}

#[test]
fn overrides_that_change_nothing_but_alerts_come_back() {
    // Stalwart drops such an override when JMAP sets it; this module
    // keeps what it's given.
    let expected = json!({
        "uid": "alerts@example.com",
        "start": "2024-01-01T09:00:00",
        "timeZone": "Europe/Berlin",
        "recurrenceRule": { "frequency": "weekly" },
        "alerts": { "a": { "trigger": { "offset": "-PT15M" } } },
        "recurrenceOverrides": {
            "2024-01-08T09:00:00": { "alerts/a/acknowledged": "2024-01-08T07:50:00Z" },
            "2024-01-15T09:00:00": { "alerts": null }
        }
    });
    round_trip(&expected);
}

/// The event of one VEVENT with these lines and the iCalendar object it
/// comes back from.
#[track_caller]
fn import_comes_back(lines: &[&str]) -> (Value, String) {
    let imported = import(lines);
    let ics = round_trip_any(&imported);
    (imported, ics)
}

#[test]
fn repeated_properties_come_back_in_order() {
    // RFC 5545 allows these once. The first converts where a line carries
    // it back, and the others stay as written.
    let (imported, ics) = import_comes_back(&[
        "UID:repeat@example.com",
        "DTSTART:20240101T090000Z",
        "STATUS:Work,Home",
        "STATUS:CONFIRMED",
        "ORGANIZER:",
        "ORGANIZER:mailto:organizer@example.com",
        "STYLED-DESCRIPTION;FMTTYPE=application/pdf;FMTTYPE=text/html:X",
    ]);
    assert_eq!(imported["status"], "work,home");
    assert_line(&ics, "STATUS:WORK\\,HOME");
    assert_line(&ics, "STATUS:CONFIRMED");
    // An empty ORGANIZER is no address, so neither converts.
    assert!(imported.get("organizerCalendarAddress").is_none());
    assert_line(&ics, "ORGANIZER:");
    assert_line(&ics, "ORGANIZER:mailto:organizer@example.com");
    // Of a parameter named twice, the first counts.
    assert!(imported.get("description").is_none());
    assert_line(&ics, "STYLED-DESCRIPTION;FMTTYPE=application/pdf:X");
}

#[test]
fn kept_lines_that_would_set_a_member_travel_in_a_jsprop() {
    // A title with a control character travels in a JSPROP, and the
    // SUMMARY kept after it would give the event its own title, so the
    // kept lines travel in a JSPROP too.
    let (imported, ics) = import_comes_back(&[
        "UID:kept@example.com",
        "DTSTART:20240101T090000Z",
        "SUMMARY:Bell\u{7}",
        "SUMMARY:Other",
    ]);
    assert_eq!(imported["title"], "Bell\u{7}");
    assert_no_line(&ics, "SUMMARY");
    // The same for a line that the iCalendar member of an event keeps.
    let expected = json!({
        "uid": "kept@example.com",
        "start": "2024-01-01T09:00:00",
        "iCalendar": { "properties": [["summary", {}, "text", "Kept"]] }
    });
    let ics = round_trip_any(&expected);
    assert_no_line(&ics, "SUMMARY");
}

#[test]
fn ends_in_zones_the_database_lacks_stay_dtends() {
    // The importer reads such an end on the start's clock and keeps the
    // name of its zone.
    let (imported, ics) = import_comes_back(&[
        "UID:end@example.com",
        "DTSTART:20240101T090000Z",
        "DTEND;TZID=Mars/Olympus_Mons:20240101T103000",
    ]);
    assert_eq!(imported["endTimeZone"], "Mars/Olympus_Mons");
    assert_eq!(imported["duration"], "PT1H30M");
    assert_line(&ics, "DTEND;TZID=Mars/Olympus_Mons:20240101T103000");
}

#[test]
fn second_jsids_stay_after_the_key() {
    // The first JSID of a component names its key, and another one stays
    // as written, after one that names the key.
    let alarm = "5f6e7d8c-1a2b-4c3d-8e9f-0a1b2c3d4e5f";
    let jsid = format!("JSID:{alarm}");
    let (imported, ics) = import_comes_back(&[
        "UID:jsid@example.com",
        "DTSTART:20240101T090000Z",
        "BEGIN:VLOCATION",
        "JSID:room",
        "JSID:other",
        "NAME:Room",
        "END:VLOCATION",
        "BEGIN:VALARM",
        &jsid,
        "JSID:other",
        "TRIGGER:-PT15M",
        "END:VALARM",
    ]);
    assert!(imported["locations"].get("room").is_some());
    assert!(imported["alerts"].get(alarm).is_some());
    let lines = lines(&ics);
    let position = |line: &str| lines.iter().position(|other| other == line).unwrap();
    assert!(position("JSID:room") < position("UID:room"));
    // A UUID key is the UID of its VALARM too.
    assert!(position(&jsid) < position(&format!("UID:{alarm}")));
    assert_eq!(lines.iter().filter(|line| *line == "JSID:other").count(), 2);
}

#[test]
fn floats_come_back_exactly() {
    // serde_json reads this float back as written only with its
    // float_roundtrip feature.
    let expected = json!({
        "uid": "float@example.com",
        "start": "2024-01-01T09:00:00",
        "example.com:ratio": -122.08293220240101_f64
    });
    let ics = round_trip(&expected);
    assert_eq!(
        jsprops(&ics),
        [(
            "example.com:ratio".to_owned(),
            expected["example.com:ratio"].clone()
        )]
    );
}

// The servers.

/// What Stalwart 1.3.0 and Cyrus 3.13.8 return over JMAP for the iCalendar
/// objects beside them, put there over CalDAV.
const STALWART: &str = include_str!("../../tests/fixtures/jscalendar/stalwart.json");
const CYRUS: &str = include_str!("../../tests/fixtures/jscalendar/cyrus.json");
const RICH: &str = include_str!("../../tests/fixtures/jscalendar/rich.ics");
const RICH_CYRUS: &str = include_str!("../../tests/fixtures/jscalendar/rich-cyrus.ics");
const ALLDAY: &str = include_str!("../../tests/fixtures/jscalendar/allday.ics");
const FLOATING: &str = include_str!("../../tests/fixtures/jscalendar/floating.ics");

/// The members of a CalendarEvent that only JMAP defines
/// (draft-ietf-jmap-calendars section 5), which aren't converted.
const JMAP_ONLY: [&str; 8] = [
    "id",
    "baseEventId",
    "calendarIds",
    "isDraft",
    "isOrigin",
    "useDefaultAlerts",
    "utcStart",
    "utcEnd",
];

fn server_events(json: &str) -> Vec<Value> {
    let Value::Array(events) = serde_json::from_str(json).unwrap() else {
        panic!("not a list of events");
    };
    events
        .into_iter()
        .map(|mut event| {
            for member in JMAP_ONLY {
                event.as_object_mut().unwrap().remove(member);
            }
            event
        })
        .collect()
}

/// What JMAP shows of an event: no `iCalendar` members, alerts without
/// the keys that each server makes its own way, and no `prodId` unless
/// `prod_id`.
fn shown(value: &Value, prod_id: bool) -> Value {
    fn hide(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.retain(|key, _| {
                    !patch::tokens(key)
                        .first()
                        .is_some_and(|first| first == "iCalendar")
                });
                map.values_mut().for_each(hide);
            }
            Value::Array(items) => items.iter_mut().for_each(hide),
            _ => {}
        }
    }
    let mut event = normalize(event(value));
    if !prod_id {
        event.remove("prodId");
    }
    let mut shown = Value::Object(event);
    hide(&mut shown);
    if let Some(Value::Object(alerts)) = shown.get_mut("alerts") {
        let mut list: Vec<Value> = std::mem::take(alerts)
            .into_iter()
            .map(|(_, alert)| alert)
            .collect();
        list.sort_by_key(|alert| alert.to_string());
        shown["alerts"] = Value::Array(list);
    }
    shown
}

#[test]
fn imports_match_what_stalwart_and_cyrus_make() {
    for (server, json, objects, prod_id) in [
        ("Stalwart", STALWART, [RICH, ALLDAY, FLOATING], false),
        ("Cyrus", CYRUS, [RICH_CYRUS, ALLDAY, FLOATING], true),
    ] {
        let events = server_events(json);
        assert_eq!(events.len(), objects.len());
        for (theirs, object) in events.iter().zip(objects) {
            let ours = from_icalendar(object).unwrap();
            assert_eq!(ours.len(), 1);
            let ours = shown(&Value::Object(ours[0].clone()), prod_id);
            let theirs = shown(theirs, prod_id);
            assert!(
                ours == theirs,
                "{server}\nours: {ours:#}\ntheirs: {theirs:#}"
            );
        }
    }
}

#[test]
fn events_from_stalwart_and_cyrus_come_back() {
    for json in [STALWART, CYRUS] {
        for event in server_events(json) {
            let ics = round_trip(&event);
            // Every member they have converts to its property.
            assert_no_jsprops(&ics);
        }
    }
}

#[test]
fn imports_of_the_server_objects_come_back() {
    for object in [RICH, RICH_CYRUS, ALLDAY, FLOATING] {
        for event in from_icalendar(object).unwrap() {
            let ics = round_trip(&Value::Object(event));
            assert_no_jsprops(&ics);
        }
    }
}

// Generated input.

/// A fixed-seed xorshift generator: the same input on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }

    /// A set of some of `items`.
    fn set(&mut self, items: &[&str]) -> Value {
        let mut set = Map::new();
        for _ in 0..=self.below(items.len()) {
            set.insert(self.pick(items).into(), true.into());
        }
        Value::Object(set)
    }
}

/// Texts that test the escapes of TEXT values, parameters and JSON.
const TEXTS: &[&str] = &[
    "Lunch",
    "a,b;c:d",
    "line\nbreak",
    "tab\there",
    "é😀",
    " spaced ",
    "back\\slash",
    "\"quoted\"",
    "^caret",
    "bell\u{7}",
    "",
];

const ZONES: &[&str] = &[
    "Etc/UTC",
    "Europe/Berlin",
    "America/New_York",
    "Australia/Lord_Howe",
    "Asia/Kolkata",
    "Pacific/Chatham",
    "europe/berlin",
    "US/Eastern",
    "UTC",
    "Mars/Olympus_Mons",
    "Local Zone",
    "",
];

const STARTS: &[&str] = &[
    "2024-01-01T09:00:00",
    "2024-01-01T00:00:00",
    // In a gap and in a fold of Berlin's clock, then of New York's.
    "2024-03-31T02:30:00",
    "2024-10-27T02:30:00",
    "2024-03-10T02:30:00",
    "2024-11-03T01:30:00",
    "2024-02-29T23:59:59",
    "1969-07-20T20:17:40",
    "2100-12-31T12:00:00",
];

const DURATIONS: &[&str] = &[
    "PT0S",
    "PT1H",
    "PT45M",
    "PT90M",
    "P1D",
    "P2D",
    "P1W",
    "P1DT2H",
    "PT36H",
    "P0D",
    "PT1H30M15S",
    "P2W",
];

const UTC_TIMES: &[&str] = &[
    "2024-01-01T09:00:00Z",
    "2021-03-02T15:15:14Z",
    "1970-01-01T00:00:00Z",
    "2024-01-01T09:00:00.5Z",
    "2024-13-01T00:00:00Z",
];

/// Keys, some of which no JSID can carry.
const KEYS: &[&str] = &[
    "k1",
    "k2",
    "a-b_c",
    "6B1C3968-38D2-46AF-B436-BF3F72D459D4",
    "x y",
    "a/b",
    "~0",
    "é",
];

const ADDRESSES: &[&str] = &[
    "mailto:a@example.com",
    "mailto:b@example.com",
    "mailto:j%C3%BCrgen@example.com",
    "https://example.com/p",
    "urn:uuid:5b6f4fa0-3695-53a7-904b-d0a6f8bc326f",
    "not a uri",
    "",
];

/// A key for a map member: the UUIDv5 of `value`, as the importer makes
/// it, or another.
fn key(random: &mut Random, value: &str) -> String {
    if random.chance(40) {
        uuid5(value)
    } else {
        random.pick(KEYS).to_owned()
    }
}

fn random_link(random: &mut Random) -> (String, Value) {
    let href = random.pick(&[
        "https://example.com/a.pdf",
        "data:text/plain;base64,SGk=",
        "data:image/png;base64,iVBORw0KGgo=",
        "cid:x@example.com",
        "mailto:x@example.com",
        "not a uri",
        "",
    ]);
    let mut link = Map::new();
    link.insert("href".into(), href.into());
    if random.chance(70) {
        let rel = random.pick(&["enclosure", "icon", "describedby", "alternate", "x-foo"]);
        link.insert("rel".into(), rel.into());
    }
    if random.chance(30) {
        let content_type = random.pick(&["application/pdf", "text/plain", "image/png", "a b"]);
        link.insert("contentType".into(), content_type.into());
    }
    if random.chance(20) {
        link.insert("title".into(), random.pick(TEXTS).into());
    }
    if random.chance(10) {
        link.insert("size".into(), random.pick(&[0, 10, -1]).into());
    }
    if random.chance(10) {
        let display = random.set(&["badge", "graphic", "fullsize", "thumbnail", "x"]);
        link.insert("display".into(), display);
    }
    (key(random, href), Value::Object(link))
}

fn random_links(random: &mut Random) -> Value {
    let mut links = Map::new();
    for _ in 0..=random.below(2) {
        let (key, link) = random_link(random);
        links.insert(key, link);
    }
    Value::Object(links)
}

fn random_locations(random: &mut Random, event: &mut Map<String, Value>) {
    let mut locations = Map::new();
    for _ in 0..=random.below(2) {
        let mut location = Map::new();
        let name = random.pick(TEXTS);
        if random.chance(80) {
            location.insert("name".into(), name.into());
        }
        if random.chance(30) {
            let coordinates = random.pick(&[
                "geo:27.175,78.041944",
                "geo:-1.5,2",
                "geo:1,2,3",
                "geo:x",
                "https://example.com/map",
            ]);
            location.insert("coordinates".into(), coordinates.into());
        }
        if random.chance(20) {
            let types = random.set(&["bar", "parking", "x y"]);
            location.insert("locationTypes".into(), types);
        }
        if random.chance(10) {
            location.insert("description".into(), random.pick(TEXTS).into());
        }
        if random.chance(10) {
            location.insert("timeZone".into(), random.pick(ZONES).into());
        }
        if random.chance(5) {
            location.insert("relativeTo".into(), random.pick(&["start", "end"]).into());
        }
        if random.chance(10) {
            location.insert("links".into(), random_links(random));
        }
        locations.insert(key(random, name), Value::Object(location));
    }
    let keys: Vec<String> = locations.keys().cloned().collect();
    event.insert("locations".into(), Value::Object(locations));
    if random.chance(30) {
        let main = if random.chance(80) {
            random.pick(&keys)
        } else {
            "elsewhere".to_owned()
        };
        event.insert("mainLocationId".into(), main.into());
    }
}

fn random_virtual_locations(random: &mut Random) -> Value {
    let mut virtual_locations = Map::new();
    for _ in 0..=random.below(1) {
        let uri = random.pick(&[
            "https://meet.example.com/a",
            "tel:+1-555-0100",
            "not a uri",
            "",
        ]);
        let mut virtual_location = Map::new();
        virtual_location.insert("uri".into(), uri.into());
        if random.chance(50) {
            virtual_location.insert("name".into(), random.pick(TEXTS).into());
        }
        if random.chance(40) {
            let features = random.set(&["video", "audio", "chat", "screen", "x"]);
            virtual_location.insert("features".into(), features);
        }
        if random.chance(10) {
            virtual_location.insert("description".into(), random.pick(TEXTS).into());
        }
        virtual_locations.insert(key(random, uri), Value::Object(virtual_location));
    }
    Value::Object(virtual_locations)
}

fn random_participants(random: &mut Random, event: &mut Map<String, Value>) {
    let mut participants = Map::new();
    let mut addresses = Vec::new();
    for _ in 0..=random.below(3) {
        let address = random.pick(ADDRESSES);
        let mut participant = Map::new();
        if !address.is_empty() || random.chance(50) {
            participant.insert("calendarAddress".into(), address.into());
            addresses.push(address);
        }
        if random.chance(50) {
            participant.insert("name".into(), random.pick(TEXTS).into());
        }
        if random.chance(15) {
            let email = random.pick(&["a@example.com", "jürgen@example.com", "x;y"]);
            participant.insert("email".into(), email.into());
        }
        if random.chance(10) {
            let sent_by = random.pick(&["s@example.com", "sekretär@example.com", "x?y"]);
            participant.insert("sentBy".into(), sent_by.into());
        }
        if random.chance(50) {
            let roles = random.set(&[
                "owner",
                "chair",
                "required",
                "optional",
                "informational",
                "attendee",
                "x",
            ]);
            participant.insert("roles".into(), roles);
        }
        if random.chance(5) {
            participant.insert("isOwner".into(), random.chance(50).into());
        }
        if random.chance(50) {
            let status = random.pick(&[
                "needs-action",
                "accepted",
                "declined",
                "tentative",
                "delegated",
                "x-foo",
            ]);
            participant.insert("participationStatus".into(), status.into());
        }
        if random.chance(40) {
            participant.insert("expectReply".into(), random.chance(70).into());
        }
        if random.chance(20) {
            let kind = random.pick(&[
                "individual",
                "group",
                "location",
                "resource",
                "room",
                "unknown",
                "x",
            ]);
            participant.insert("kind".into(), kind.into());
        }
        if random.chance(10) {
            participant.insert("description".into(), random.pick(TEXTS).into());
        }
        if random.chance(5) {
            participant.insert("language".into(), random.pick(&["de", "en-GB"]).into());
        }
        if random.chance(5) {
            participant.insert(
                "scheduleAgent".into(),
                random.pick(&["server", "client"]).into(),
            );
        }
        if random.chance(5) {
            participant.insert("links".into(), random_links(random));
        }
        participants.insert(key(random, address), Value::Object(participant));
    }
    let keys: Vec<String> = participants.keys().cloned().collect();
    for participant in participants.values_mut() {
        for member in ["delegatedTo", "delegatedFrom", "memberOf"] {
            if random.chance(10) {
                let mut set = Map::new();
                let other = if random.chance(80) {
                    random.pick(&keys)
                } else {
                    "nobody".to_owned()
                };
                set.insert(other, true.into());
                participant[member] = Value::Object(set);
            }
        }
        if random.chance(5) {
            participant["invitedBy"] = random.pick(&keys).into();
        }
    }
    event.insert("participants".into(), Value::Object(participants));
    if random.chance(70) {
        let organizer = if !addresses.is_empty() && random.chance(70) {
            random.pick(&addresses)
        } else {
            random.pick(ADDRESSES)
        };
        event.insert("organizerCalendarAddress".into(), organizer.into());
    }
}

fn random_alerts(random: &mut Random) -> Value {
    let mut alerts = Map::new();
    let count = 1 + random.below(2);
    let keys: Vec<String> = (0..count)
        .map(|_| {
            if random.chance(30) {
                uuid5(&random.below(1000).to_string())
            } else {
                random.pick(KEYS).to_owned()
            }
        })
        .collect();
    for key in &keys {
        let mut alert = Map::new();
        let trigger = match random.below(10) {
            0..=6 => {
                let mut trigger = Map::new();
                if random.chance(50) {
                    trigger.insert("@type".into(), "OffsetTrigger".into());
                }
                let offset = random.pick(&["-PT15M", "PT0S", "P1D", "-P1W", "PT1H30M"]);
                trigger.insert("offset".into(), offset.into());
                if random.chance(30) {
                    let relative_to = random.pick(&["start", "end"]);
                    trigger.insert("relativeTo".into(), relative_to.into());
                }
                Value::Object(trigger)
            }
            7 | 8 => json!({ "@type": "AbsoluteTrigger", "when": random.pick(UTC_TIMES) }),
            _ => json!({ "@type": "UnknownTrigger" }),
        };
        alert.insert("trigger".into(), trigger);
        if random.chance(20) {
            alert.insert("acknowledged".into(), random.pick(UTC_TIMES).into());
        }
        if random.chance(20) {
            alert.insert(
                "action".into(),
                random.pick(&["display", "email", "x"]).into(),
            );
        }
        if random.chance(15) {
            let relation = random.set(&["snooze", "parent", "x"]);
            alert.insert(
                "relatedTo".into(),
                json!({ random.pick(&keys): { "relation": relation } }),
            );
        }
        alerts.insert(key.clone(), Value::Object(alert));
    }
    Value::Object(alerts)
}

fn random_rule(random: &mut Random, start: &str) -> Value {
    let mut rule = Map::new();
    let frequency = random.pick(&[
        "yearly", "monthly", "weekly", "daily", "hourly", "minutely", "secondly", "x",
    ]);
    rule.insert("frequency".into(), frequency.into());
    if random.chance(30) {
        rule.insert("interval".into(), random.pick(&[1, 2, 0]).into());
    }
    if random.chance(30) {
        rule.insert("count".into(), random.pick(&[1, 5, 0]).into());
    } else if random.chance(30) {
        let until = random.pick(&[
            days_after(start, 30),
            "2024-03-31T02:30:00".to_owned(),
            "x".to_owned(),
        ]);
        rule.insert("until".into(), until.into());
    }
    if random.chance(20) {
        let mut day = Map::new();
        day.insert("day".into(), random.pick(&["mo", "su", "x"]).into());
        if random.chance(30) {
            day.insert("nthOfPeriod".into(), random.pick(&[1, -1, 53, 0]).into());
        }
        rule.insert("byDay".into(), json!([day]));
    }
    if random.chance(10) {
        rule.insert(
            "byMonth".into(),
            random.pick(&[json!(["1"]), json!(["2L"]), json!(["13"])]),
        );
    }
    for member in [
        "byMonthDay",
        "byYearDay",
        "byWeekNo",
        "byHour",
        "byMinute",
        "bySecond",
        "bySetPosition",
    ] {
        if random.chance(5) {
            rule.insert(
                member.into(),
                random.pick(&[json!([1]), json!([-1, 2]), json!([0])]),
            );
        }
    }
    if random.chance(10) {
        rule.insert(
            "firstDayOfWeek".into(),
            random.pick(&["mo", "su", "x"]).into(),
        );
    }
    if random.chance(5) {
        rule.insert(
            "rscale".into(),
            random.pick(&["gregorian", "hebrew", "x;y"]).into(),
        );
    }
    if random.chance(5) {
        rule.insert(
            "skip".into(),
            random.pick(&["omit", "backward", "forward"]).into(),
        );
    }
    Value::Object(rule)
}

fn random_overrides(random: &mut Random, event: &Map<String, Value>) -> Value {
    let start = event["start"].as_str().unwrap();
    let mut overrides = Map::new();
    for _ in 0..=random.below(2) {
        let key = match random.below(10) {
            0..=6 => days_after(start, 1 + random.below(5) as i64),
            7 => "2024-03-31T02:30:00".to_owned(),
            8 => start.to_owned(),
            _ => "x".to_owned(),
        };
        let mut patch = Map::new();
        match random.below(12) {
            0 => {
                patch.insert("excluded".into(), true.into());
            }
            1 => {}
            2 => {
                patch.insert("title".into(), random.pick(TEXTS).into());
            }
            3 => {
                let moved = time::parse_local(&key)
                    .map(|at| time::local_text(at.checked_add(jiff::Span::new().hours(1)).unwrap()))
                    .unwrap_or_else(|| key.clone());
                patch.insert("start".into(), moved.into());
            }
            4 => {
                patch.insert("duration".into(), random.pick(DURATIONS).into());
            }
            5 => {
                patch.insert("title".into(), Value::Null);
            }
            6 => {
                if let Some(Value::Object(participants)) = event.get("participants") {
                    let keys: Vec<&str> = participants.keys().map(String::as_str).collect();
                    let participant = random.pick(&keys);
                    patch.insert(
                        patch::pointer(&["participants", participant, "participationStatus"]),
                        "declined".into(),
                    );
                }
            }
            7 => {
                if let Some(Value::Object(locations)) = event.get("locations") {
                    let keys: Vec<&str> = locations.keys().map(String::as_str).collect();
                    let location = random.pick(&keys);
                    patch.insert(
                        patch::pointer(&["locations", location, "name"]),
                        "Hall".into(),
                    );
                }
            }
            8 => {
                patch.insert("alerts".into(), Value::Null);
            }
            9 => {
                patch.insert("keywords/x".into(), true.into());
            }
            10 => {
                patch.insert("description".into(), "Changed".into());
                patch.insert("title".into(), "Moved".into());
            }
            _ => {
                patch.insert("locations".into(), json!({ "new": { "name": "Hall" } }));
            }
        }
        overrides.insert(key, Value::Object(patch));
    }
    Value::Object(overrides)
}

/// An event of any shape the conversion meets, and of some it shouldn't.
fn random_event(random: &mut Random) -> Value {
    let mut event = Map::new();
    if random.chance(50) {
        event.insert("@type".into(), "Event".into());
    }
    let uid = random.pick(&[
        "F4257E1D-5461-4EF6-840F-9DFC653EB559",
        "uid@example.com",
        "a,b;c",
        "é x",
    ]);
    event.insert("uid".into(), uid.into());
    let date = random.chance(20);
    let start = if date {
        random.pick(&[
            "2024-01-01T00:00:00",
            "2024-02-29T00:00:00",
            "2024-03-31T00:00:00",
        ])
    } else {
        random.pick(STARTS)
    };
    event.insert("start".into(), start.into());
    if date || random.chance(10) {
        event.insert("showWithoutTime".into(), true.into());
    }
    if (!date && random.chance(75)) || random.chance(10) {
        event.insert("timeZone".into(), random.pick(ZONES).into());
    }
    if random.chance(70) {
        let duration = if date {
            random.pick(&["P1D", "P2D", "P1W", "PT0S", "PT12H"])
        } else {
            random.pick(DURATIONS)
        };
        event.insert("duration".into(), duration.into());
    }
    if random.chance(10) {
        event.insert("endTimeZone".into(), random.pick(ZONES).into());
    }
    if random.chance(60) {
        event.insert("title".into(), random.pick(TEXTS).into());
    }
    if random.chance(40) {
        event.insert("description".into(), random.pick(TEXTS).into());
    }
    if random.chance(15) {
        let content_type = random.pick(&[
            "text/html",
            "text/plain",
            "text/markdown",
            "application/rtf",
            "text/html; charset=utf-8",
        ]);
        event.insert("descriptionContentType".into(), content_type.into());
    }
    if random.chance(10) {
        event.insert("locale".into(), random.pick(&["en", "de-AT", "x y"]).into());
    }
    if random.chance(30) {
        event.insert("keywords".into(), random.set(TEXTS));
    }
    if random.chance(10) {
        let categories = random.set(&["http://example.com/cat", "urn:x", "a b"]);
        event.insert("categories".into(), categories);
    }
    if random.chance(20) {
        event.insert(
            "color".into(),
            random.pick(&["teal", "#ff0000", "a;b", ""]).into(),
        );
    }
    if random.chance(20) {
        let privacy = random.pick(&["public", "private", "secret", "x-confidential"]);
        event.insert("privacy".into(), privacy.into());
    }
    if random.chance(20) {
        let status = random.pick(&["free", "busy", "x"]);
        event.insert("freeBusyStatus".into(), status.into());
    }
    if random.chance(20) {
        let status = random.pick(&["confirmed", "cancelled", "tentative", "x"]);
        event.insert("status".into(), status.into());
    }
    if random.chance(20) {
        event.insert("priority".into(), random.pick(&[0, 1, 5, 9, 10, -1]).into());
    }
    if random.chance(20) {
        event.insert("sequence".into(), random.pick(&[0, 1, 7, -1]).into());
    }
    if random.chance(20) {
        event.insert("created".into(), random.pick(UTC_TIMES).into());
    }
    if random.chance(20) {
        event.insert("updated".into(), random.pick(UTC_TIMES).into());
    }
    if random.chance(10) {
        event.insert(
            "method".into(),
            random.pick(&["request", "reply", "x y"]).into(),
        );
    }
    if random.chance(10) {
        let prod_id = random.pick(&["-//Example//EN", PRODID, ""]);
        event.insert("prodId".into(), prod_id.into());
    }
    if random.chance(40) {
        random_locations(random, &mut event);
    }
    if random.chance(20) {
        event.insert("virtualLocations".into(), random_virtual_locations(random));
    }
    if random.chance(40) {
        random_participants(random, &mut event);
    }
    if random.chance(30) {
        event.insert("alerts".into(), random_alerts(random));
    }
    if random.chance(30) {
        event.insert("links".into(), random_links(random));
    }
    if random.chance(15) {
        let uid = random.pick(&["4E05861C-A0C9-46AC-9A66-760FC1E0E167", "a b", "x,y"]);
        let relation = random.set(&["child", "parent", "next", "first", "x"]);
        event.insert(
            "relatedTo".into(),
            json!({ uid: { "@type": "Relation", "relation": relation } }),
        );
    }
    let recurs = random.chance(30);
    if recurs {
        event.insert("recurrenceRule".into(), random_rule(random, start));
    }
    if random.chance(if recurs { 50 } else { 10 }) {
        let overrides = random_overrides(random, &event);
        event.insert("recurrenceOverrides".into(), overrides);
    } else if !recurs && random.chance(5) {
        event.insert("recurrenceId".into(), days_after(start, 7).into());
        if random.chance(50) {
            event.insert("recurrenceIdTimeZone".into(), random.pick(ZONES).into());
        }
    }
    if random.chance(10) {
        let value = random.pick(&[
            json!(true),
            json!(1234),
            json!("bar"),
            json!({ "a": [1, { "b": null }] }),
        ]);
        event.insert("example.com:foo".into(), value);
    }
    if random.chance(10) {
        let ical = random.pick(&[
            json!({ "name": "vevent", "properties": [["x-foo", {}, "text", "bar"]] }),
            json!({
                "name": "vevent",
                "convertedProperties": { "title": { "name": "summary", "parameters": { "x-a": "b" } } }
            }),
            json!({
                "name": "vevent",
                "components": [["x-baz", [["uid", {}, "text", "507A08F9-81D8-4D16-9480-D6D75E977943"]], []]]
            }),
            json!({ "name": "vevent", "convertedProperties": { "duration": { "name": "dtend" } } }),
            json!({
                "name": "vevent",
                "convertedProperties": { "description": { "name": "styled-description" } }
            }),
        ]);
        event.insert("iCalendar".into(), ical);
    }
    if random.chance(5) {
        let (member, value) = random.pick(&[
            ("title", json!(5)),
            ("priority", json!("high")),
            ("locations", json!("x")),
            ("participants", json!([])),
            ("recurrenceOverrides", json!(5)),
            ("keywords", json!({ "a": false })),
            ("alerts", json!({ "k1": 5 })),
        ]);
        event.insert(member.into(), value);
    }
    Value::Object(event)
}

/// One failure for each place where the events differ, at most `limit`.
fn report(failures: &[String], total: usize, limit: usize) -> String {
    let mut distinct: BTreeMap<&str, &String> = BTreeMap::new();
    for failure in failures {
        let first = failure.lines().next().unwrap_or_default();
        distinct.entry(first).or_insert(failure);
    }
    let shown: Vec<&str> = distinct
        .values()
        .take(limit)
        .map(|failure| failure.as_str())
        .collect();
    format!(
        "{} of {total} fail, in {} ways; some of them:\n\n{}",
        failures.len(),
        distinct.len(),
        shown.join("\n\n----\n\n")
    )
}

#[test]
fn generated_events_come_back() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let total = 4000;
    let mut failures = Vec::new();
    for _ in 0..total {
        let value = random_event(&mut random);
        if let Err(failure) = comes_back(&value) {
            failures.push(failure);
        }
    }
    assert!(failures.is_empty(), "{}", report(&failures, total, 8));
}

#[test]
fn generated_icalendar_comes_back() {
    let names = [
        "DTSTART",
        "DTEND",
        "DURATION",
        "SUMMARY",
        "DESCRIPTION",
        "STYLED-DESCRIPTION",
        "LOCATION",
        "GEO",
        "ATTENDEE",
        "ORGANIZER",
        "CATEGORIES",
        "CONCEPT",
        "CLASS",
        "COLOR",
        "CONFERENCE",
        "CREATED",
        "DTSTAMP",
        "LAST-MODIFIED",
        "PRIORITY",
        "SEQUENCE",
        "STATUS",
        "TRANSP",
        "SHOW-WITHOUT-TIME",
        "RRULE",
        "RDATE",
        "EXDATE",
        "RELATED-TO",
        "URL",
        "ATTACH",
        "IMAGE",
        "LINK",
        "JSPROP",
        "COMMENT",
        "CONTACT",
        "RESOURCES",
        "X-FOO",
        "X-ALT-DESC",
    ];
    let component_names = [
        "ACTION",
        "TRIGGER",
        "DESCRIPTION",
        "SUMMARY",
        "ACKNOWLEDGED",
        "RELATED-TO",
        "UID",
        "JSID",
        "JSPROP",
        "NAME",
        "COORDINATES",
        "GEO",
        "LOCATION-TYPE",
        "URL",
        "PARTICIPANT-TYPE",
        "CALENDAR-ADDRESS",
        "X-FOO",
    ];
    let params = [
        "TZID=Europe/Berlin",
        "TZID=W. Europe Standard Time",
        "TZID=Mars/Olympus_Mons",
        "TZID=\"Local, Zone\"",
        "VALUE=DATE",
        "VALUE=DATE-TIME",
        "VALUE=PERIOD",
        "VALUE=URI",
        "VALUE=BINARY",
        "VALUE=TEXT",
        "VALUE=BOOLEAN",
        "ENCODING=BASE64",
        "FMTTYPE=text/html",
        "FMTTYPE=application/pdf",
        "CN=Jane",
        "CN=\"Doe, Jane\"",
        "ROLE=CHAIR",
        "ROLE=OPT-PARTICIPANT",
        "ROLE=NON-PARTICIPANT",
        "PARTSTAT=ACCEPTED",
        "PARTSTAT=DELEGATED",
        "RSVP=TRUE",
        "RSVP=FALSE",
        "OWNER=TRUE",
        "CUTYPE=ROOM",
        "CUTYPE=GROUP",
        "EMAIL=a@example.com",
        "SENT-BY=\"mailto:s@example.com\"",
        "DELEGATED-TO=\"mailto:b@example.com\"",
        "MEMBER=\"mailto:g@example.com\"",
        "RELTYPE=CHILD",
        "RELTYPE=SNOOZE",
        "LINKREL=alternate",
        "LABEL=Join",
        "FEATURE=VIDEO,AUDIO",
        "FILENAME=a.pdf",
        "SIZE=10",
        "DISPLAY=BADGE",
        "LANGUAGE=de",
        "DERIVED=TRUE",
        "JSID=k1",
        "JSID=\"x y\"",
        "JSPTR=title",
        "JSPTR=\"locations/a/name\"",
        "JSPTR=\"example.com:x\"",
        "X-FOO=bar",
        "RELATED=END",
        "ALTREP=\"cid:x\"",
    ];
    let values = [
        "20240101T090000",
        "20240101T090000Z",
        "20240101",
        "20240331T023000",
        "PT1H",
        "P1D",
        "-PT15M",
        "FREQ=WEEKLY;COUNT=3",
        "FREQ=DAILY;UNTIL=20240110T000000Z",
        "FREQ=MONTHLY;BYDAY=-1SU;BYMONTHDAY=1,-1",
        "mailto:a@example.com",
        "mailto:b@example.com",
        "https://example.com/x",
        "geo:1,2",
        "37.386013;-122.082932",
        "TRUE",
        "PUBLIC",
        "CONFIDENTIAL",
        "X-SECRET",
        "TENTATIVE",
        "CANCELLED",
        "TRANSPARENT",
        "5",
        "10",
        "Work,Home",
        "\"x\"",
        "{\"a\":1}",
        "text\\, with\\; escapes\\n",
        "é😀",
        "",
        "20240101T090000/PT1H",
        "20240101T090000Z/20240101T100000Z",
        "aGk=",
    ];
    let line = |random: &mut Random, names: &[&str]| {
        let mut line = random.pick(names).to_owned();
        for _ in 0..random.below(3) {
            line.push(';');
            line.push_str(random.pick(&params));
        }
        line.push(':');
        for _ in 0..1 + random.below(2) {
            line.push_str(random.pick(&values));
        }
        line
    };
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    let total = 4000;
    let mut failures = Vec::new();
    for _ in 0..total {
        let mut input = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n");
        if random.chance(10) {
            input.push_str("METHOD:REQUEST\r\n");
        }
        if random.chance(20) {
            let rich = RICH.replace('\n', "\r\n");
            let start = rich.find("BEGIN:VTIMEZONE").unwrap();
            let end = rich.find("END:VTIMEZONE").unwrap() + "END:VTIMEZONE\r\n".len();
            input.push_str(&rich[start..end]);
        }
        input.push_str("BEGIN:VEVENT\r\nUID:generated@example.com\r\n");
        let start = random.pick(&[
            "DTSTART:20240101T090000",
            "DTSTART;TZID=Europe/Berlin:20240101T090000",
            "DTSTART;VALUE=DATE:20240101",
            "DTSTART:20240101T090000Z",
        ]);
        input.push_str(start);
        input.push_str("\r\n");
        for _ in 0..random.below(10) {
            input.push_str(&line(&mut random, &names));
            input.push_str("\r\n");
        }
        if random.chance(30) {
            let component = random.pick(&["VALARM", "VLOCATION", "PARTICIPANT", "X-BAZ"]);
            input.push_str(&format!("BEGIN:{component}\r\n"));
            for _ in 0..random.below(6) {
                input.push_str(&line(&mut random, &component_names));
                input.push_str("\r\n");
            }
            input.push_str(&format!("END:{component}\r\n"));
        }
        input.push_str("END:VEVENT\r\n");
        if random.chance(20) {
            input.push_str("BEGIN:VEVENT\r\nUID:generated@example.com\r\n");
            let recurrence_id = random.pick(&[
                "RECURRENCE-ID:20240108T090000",
                "RECURRENCE-ID;TZID=Europe/Berlin:20240108T090000",
                "RECURRENCE-ID;VALUE=DATE:20240108",
            ]);
            input.push_str(recurrence_id);
            input.push_str("\r\n");
            for _ in 0..random.below(6) {
                input.push_str(&line(&mut random, &names));
                input.push_str("\r\n");
            }
            input.push_str("END:VEVENT\r\n");
        }
        input.push_str("END:VCALENDAR\r\n");
        let Ok(events) = from_icalendar(&input) else {
            continue;
        };
        for event in events {
            let value = Value::Object(event);
            match comes_back(&value) {
                // A VEVENT needs a start.
                Err(failure) if failure == "no start" => {}
                Err(failure) => failures.push(format!("{failure}\ninput:\n{input}")),
                Ok(_) => {}
            }
        }
    }
    assert!(failures.is_empty(), "{}", report(&failures, total, 8));
}
