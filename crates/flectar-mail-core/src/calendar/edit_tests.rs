use std::borrow::Cow;

use super::*;

const MADRID: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\n\
    BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nDTSTART:19700329T020000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n\
    BEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nDTSTART:19701025T030000\r\n\
    RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";

/// A server's calendar with Madrid's time zone and an event of `lines`,
/// followed by `rest`, such as occurrences changed apart from the series.
fn calendar(lines: &str, rest: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nPRODID:-//Example Corp//Calendar//EN\r\nVERSION:2.0\r\n{MADRID}\
         BEGIN:VEVENT\r\nUID:a@example.com\r\n{lines}END:VEVENT\r\n{rest}END:VCALENDAR\r\n"
    )
}

/// [`calendar`] as Google Calendar writes it, which keeps a formatted
/// description as HTML in DESCRIPTION.
fn google_calendar(lines: &str, rest: &str) -> String {
    calendar(lines, rest).replace(
        "PRODID:-//Example Corp//Calendar//EN",
        "PRODID:-//Google Inc//Google Calendar 70.9054//EN",
    )
}

fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap()
        .timestamp_millis()
}

/// An edit of `event` that changes nothing: its fields as they read.
fn unchanged(event: &IcsEvent) -> EventEdit<'_> {
    EventEdit {
        uid: &event.uid,
        sequence: event.sequence,
        stamp_ms: at(2026, 12, 1, 0, 0),
        starts_at: event.starts_at_ms,
        ends_at: event.ends_at_ms,
        all_day: event.all_day,
        summary: event.summary.as_deref(),
        location: event.location.as_deref(),
        description: event.description.as_deref(),
        url: event.url.as_deref(),
        join_url: event.join_url.as_deref(),
        status: event.status.as_deref(),
        rrule: event.rrule.as_deref(),
        organizer: event.organizer.as_deref(),
        client_schedules: false,
        attendees: event
            .attendees
            .iter()
            .map(|attendee| EditAttendee {
                email: &attendee.email,
                name: attendee.name.as_deref(),
                partstat: attendee.partstat.as_deref(),
            })
            .collect(),
        google: false,
    }
}

fn event_of(raw: &str) -> IcsEvent {
    parse_ics(raw)
        .into_iter()
        .find(|event| event.recurrence_id_ms.is_none())
        .unwrap()
}

/// The content lines of a calendar, unfolded.
fn lines(calendar: &str) -> Vec<String> {
    crate::calendar::unfold(calendar)
        .into_iter()
        .map(Cow::into_owned)
        .collect()
}

/// The lines only `a` has, in its order.
fn only_in<'a>(a: &'a [String], b: &[String]) -> Vec<&'a str> {
    a.iter()
        .filter(|line| !b.contains(line))
        .map(String::as_str)
        .collect()
}

#[test]
fn an_edit_rewrites_only_what_changed() {
    let raw = calendar(
        "DTSTAMP:20261101T080000Z\r\nSEQUENCE:2\r\n\
         DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n\
         SUMMARY;LANGUAGE=es:Revisión\r\nCATEGORIES:Work,Planning\r\nCLASS:PRIVATE\r\n\
         X-MOZ-GENERATION:3\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\n\
         ATTENDEE;CN=\"Doe, Bob\";ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:bob@example.com\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n",
        "",
    );
    let event = event_of(&raw);

    let same = edited(&raw, &unchanged(&event)).unwrap();
    assert_eq!(
        only_in(&lines(&raw), &lines(&same)),
        ["DTSTAMP:20261101T080000Z"]
    );
    assert_eq!(
        only_in(&lines(&same), &lines(&raw)),
        ["DTSTAMP:20261201T000000Z"]
    );

    let mut edit = unchanged(&event);
    edit.sequence = 3;
    edit.location = Some("Room 4");
    let out = edited(&raw, &edit).unwrap();
    assert_eq!(
        only_in(&lines(&raw), &lines(&out)),
        ["DTSTAMP:20261101T080000Z", "SEQUENCE:2"]
    );
    // A new property comes before the alarms.
    assert_eq!(
        only_in(&lines(&out), &lines(&raw)),
        ["DTSTAMP:20261201T000000Z", "SEQUENCE:3", "LOCATION:Room 4"]
    );
    let out = lines(&out);
    let location = out.iter().position(|line| line == "LOCATION:Room 4");
    let alarm = out.iter().position(|line| line == "BEGIN:VALARM");
    assert!(location < alarm, "{out:?}");
}

#[test]
fn a_moved_event_stays_in_its_time_zone() {
    let raw = calendar(
        "DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n",
        "",
    );
    let event = event_of(&raw);
    // Madrid is an hour ahead of UTC in winter and two in summer.
    for (starts_at, ends_at, start, end) in [
        (
            at(2026, 11, 3, 8, 0),
            at(2026, 11, 3, 9, 30),
            "DTSTART;TZID=Europe/Madrid:20261103T090000",
            "DTEND;TZID=Europe/Madrid:20261103T103000",
        ),
        (
            at(2026, 7, 6, 8, 30),
            at(2026, 7, 6, 10, 0),
            "DTSTART;TZID=Europe/Madrid:20260706T103000",
            "DTEND;TZID=Europe/Madrid:20260706T120000",
        ),
    ] {
        let mut edit = unchanged(&event);
        edit.starts_at = starts_at;
        edit.ends_at = Some(ends_at);
        let out = edited(&raw, &edit).unwrap();
        let written = lines(&out);
        assert!(written.iter().any(|line| line == start), "{out}");
        assert!(written.iter().any(|line| line == end), "{out}");
        let back = event_of(&out);
        assert_eq!(
            (back.starts_at_ms, back.ends_at_ms),
            (starts_at, Some(ends_at))
        );
    }
}

#[test]
fn a_time_the_calendar_cannot_place_is_written_in_utc() {
    // UTC stays UTC, and a zone the calendar doesn't define becomes it.
    for start in [
        "DTSTART:20261102T090000Z",
        "DTSTART;TZID=Mars/Olympus:20261102T100000",
    ] {
        let raw = calendar(&format!("{start}\r\n"), "");
        let event = event_of(&raw);
        let mut edit = unchanged(&event);
        edit.starts_at = at(2026, 12, 7, 11, 0);
        let out = lines(&edited(&raw, &edit).unwrap());
        assert!(
            out.iter().any(|line| line == "DTSTART:20261207T110000Z"),
            "{out:?}"
        );
        assert!(!out.iter().any(|line| line.contains("Mars")), "{out:?}");
    }
}

#[test]
fn occurrences_take_the_names_their_series_gives_them() {
    let raw = calendar(
        "DTSTART;TZID=Europe/Madrid:20270105T100000\r\nRRULE:FREQ=WEEKLY\r\n\
         EXDATE;TZID=Europe/Madrid:20270119T110000,20270706T100000\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20270112T100000Z\r\n\
         DTSTART:20270112T100000Z\r\nDTEND:20270112T110000Z\r\nSUMMARY:Other\r\nEND:VEVENT\r\n",
    );
    // An hour late in winter only.
    let summer = at(2027, 3, 28, 0, 0);
    let off = |name| if name < summer { 3_600_000 } else { 0 };
    let out = renamed_occurrences(&raw, "a@example.com", off).unwrap();
    let expected = raw
        .replace(
            "20270119T110000,20270706T100000",
            "20270119T100000,20270706T100000",
        )
        .replace("DTEND:20270112T110000Z", "DTEND:20270112T100000Z")
        .replace(
            "RECURRENCE-ID:20270112T100000Z",
            "RECURRENCE-ID:20270112T090000Z",
        )
        .replace("DTSTART:20270112T100000Z", "DTSTART:20270112T090000Z");
    assert_eq!(lines(&out), lines(&expected));
    let same = renamed_occurrences(&raw, "a@example.com", |_| 0).unwrap();
    assert_eq!(lines(&same), lines(&raw));
}

#[test]
fn a_moved_event_stays_in_the_windows_time_zone_it_names() {
    let raw = calendar("DTSTART;TZID=Pacific Standard Time:20270105T100000\r\n", "");
    let event = event_of(&raw);
    assert_eq!(event.starts_at_ms, at(2027, 1, 5, 18, 0));
    let mut edit = unchanged(&event);
    edit.starts_at = at(2027, 7, 6, 18, 0);
    let out = edited(&raw, &edit).unwrap();
    let start = "DTSTART;TZID=Pacific Standard Time:20270706T110000";
    assert!(lines(&out).iter().any(|line| line == start), "{out}");
    assert_eq!(event_of(&out).starts_at_ms, edit.starts_at);
}

#[test]
fn a_length_given_as_a_duration_stays_one() {
    let raw = calendar("DTSTART:20261102T090000Z\r\nDURATION:PT1H\r\n", "");
    let event = event_of(&raw);

    // Moved, as long as before.
    let mut edit = unchanged(&event);
    edit.starts_at = at(2026, 11, 2, 11, 0);
    edit.ends_at = Some(at(2026, 11, 2, 12, 0));
    let out = lines(&edited(&raw, &edit).unwrap());
    assert!(out.iter().any(|line| line == "DURATION:PT1H"), "{out:?}");
    assert!(!out.iter().any(|line| line.starts_with("DTEND")), "{out:?}");

    // Longer.
    edit.ends_at = Some(at(2026, 11, 2, 12, 30));
    let out = edited(&raw, &edit).unwrap();
    assert!(
        lines(&out).iter().any(|line| line == "DURATION:PT1H30M"),
        "{out}"
    );
    assert_eq!(event_of(&out).ends_at_ms, edit.ends_at);
}

#[test]
fn an_end_the_copy_lacked_is_written_like_its_start() {
    let raw = calendar("DTSTART;TZID=Europe/Madrid:20261102T100000\r\n", "");
    let event = event_of(&raw);
    let same = lines(&edited(&raw, &unchanged(&event)).unwrap());
    assert!(
        !same.iter().any(|line| line.starts_with("DTEND")),
        "{same:?}"
    );

    let mut edit = unchanged(&event);
    edit.ends_at = Some(event.starts_at_ms + 3_600_000);
    let out = lines(&edited(&raw, &edit).unwrap());
    assert!(
        out.iter()
            .any(|line| line == "DTEND;TZID=Europe/Madrid:20261102T110000"),
        "{out:?}"
    );
}

#[test]
fn an_all_day_event_is_written_in_dates() {
    let timed = calendar(
        "DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n",
        "",
    );
    let event = event_of(&timed);
    let mut edit = unchanged(&event);
    edit.all_day = true;
    edit.starts_at = at(2026, 11, 2, 0, 0);
    edit.ends_at = Some(at(2026, 11, 3, 0, 0));
    let out = lines(&edited(&timed, &edit).unwrap());
    for line in ["DTSTART;VALUE=DATE:20261102", "DTEND;VALUE=DATE:20261103"] {
        assert!(out.iter().any(|written| written == line), "{out:?}");
    }

    let all_day = calendar(
        "DTSTART;VALUE=DATE:20261102\r\nDTEND;VALUE=DATE:20261103\r\n",
        "",
    );
    let event = event_of(&all_day);
    let mut edit = unchanged(&event);
    edit.all_day = false;
    edit.starts_at = at(2026, 11, 2, 9, 0);
    edit.ends_at = Some(at(2026, 11, 2, 10, 0));
    let out = lines(&edited(&all_day, &edit).unwrap());
    for line in ["DTSTART:20261102T090000Z", "DTEND:20261102T100000Z"] {
        assert!(out.iter().any(|written| written == line), "{out:?}");
    }
}

#[test]
fn attendees_keep_what_the_server_wrote_about_them() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nRRULE:FREQ=WEEKLY\r\n\
         ORGANIZER;CN=Alice;SCHEDULE-AGENT=SERVER:mailto:alice@example.com\r\n\
         ATTENDEE;CN=\"Doe, Bob\";ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@example.com\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:mailto:carol@example.com\r\n\
         ATTENDEE;CUTYPE=ROOM:Room 4\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20261109T090000Z\r\n\
         DTSTART:20261109T100000Z\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\n\
         END:VEVENT\r\n",
    );
    let event = event_of(&raw);
    let mut edit = unchanged(&event);
    // The copy of an invitation, answered, with Carol taken off and Dave
    // added.
    edit.client_schedules = true;
    edit.attendees = vec![
        EditAttendee {
            email: "bob@example.com",
            name: Some("Doe, Bob"),
            partstat: Some("ACCEPTED"),
        },
        EditAttendee {
            email: "dave@example.com",
            name: Some("Dave"),
            partstat: None,
        },
    ];
    let out = lines(&edited(&raw, &edit).unwrap());
    let agent = "ORGANIZER;CN=Alice;SCHEDULE-AGENT=CLIENT:mailto:alice@example.com";
    assert_eq!(
        out.iter().filter(|line| *line == agent).count(),
        2,
        "{out:?}"
    );
    for line in [
        "ATTENDEE;CN=\"Doe, Bob\";ROLE=REQ-PARTICIPANT;RSVP=TRUE;PARTSTAT=ACCEPTED:mailto:bob@example.com",
        "ATTENDEE;CUTYPE=ROOM:Room 4",
        "ATTENDEE;CN=Dave;PARTSTAT=NEEDS-ACTION:mailto:dave@example.com",
        "RECURRENCE-ID:20261109T090000Z",
        "DTSTART:20261109T100000Z",
    ] {
        assert!(
            out.iter().any(|written| written == line),
            "{line} in {out:?}"
        );
    }
    assert!(!out.iter().any(|line| line.contains("carol")), "{out:?}");
}

#[test]
fn a_changed_text_takes_its_other_forms_along() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nDESCRIPTION:Agenda\r\n\
         X-ALT-DESC;FMTTYPE=text/html:<p>Agenda</p>\r\nLOCATION:Room 4\r\nGEO:40.4;-3.7\r\n\
         X-APPLE-STRUCTURED-LOCATION;VALUE=URI;X-TITLE=Room 4:geo:40.4,-3.7\r\n",
        "",
    );
    let event = event_of(&raw);

    let mut edit = unchanged(&event);
    edit.description = Some("One, two\nthree");
    let out = lines(&edited(&raw, &edit).unwrap());
    assert!(
        out.iter()
            .any(|line| line == "DESCRIPTION:One\\, two\\nthree"),
        "{out:?}"
    );
    assert!(
        !out.iter().any(|line| line.starts_with("X-ALT-DESC")),
        "{out:?}"
    );
    assert!(out.iter().any(|line| line.starts_with("GEO")), "{out:?}");

    let mut edit = unchanged(&event);
    edit.location = Some("Room 5");
    let out = lines(&edited(&raw, &edit).unwrap());
    assert!(out.iter().any(|line| line == "LOCATION:Room 5"), "{out:?}");
    assert!(
        out.iter().any(|line| line.starts_with("X-ALT-DESC")),
        "{out:?}"
    );
    assert!(
        !out.iter()
            .any(|line| line.starts_with("GEO") || line.starts_with("X-APPLE")),
        "{out:?}"
    );

    let mut edit = unchanged(&event);
    edit.location = None;
    let out = lines(&edited(&raw, &edit).unwrap());
    assert!(
        !out.iter().any(|line| line.starts_with("LOCATION")),
        "{out:?}"
    );
}

#[test]
fn only_the_event_itself_is_edited() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Weekly\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20261109T090000Z\r\n\
         DTSTART:20261109T100000Z\r\nSUMMARY:Weekly (moved)\r\nEND:VEVENT\r\n",
    );
    let event = event_of(&raw);
    let mut edit = unchanged(&event);
    edit.summary = Some("Planning");
    let out = lines(&edited(&raw, &edit).unwrap());
    for line in ["SUMMARY:Planning", "SUMMARY:Weekly (moved)"] {
        assert!(out.iter().any(|written| written == line), "{out:?}");
    }
    assert!(!out.iter().any(|line| line == "SUMMARY:Weekly"), "{out:?}");
}

#[test]
fn the_copy_on_the_server_is_no_scheduling_message() {
    let raw = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:a@example.com\r\n\
               DTSTART:20261102T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let out = lines(&edited(raw, &unchanged(&event_of(raw))).unwrap());
    assert_eq!(
        out[..3],
        [
            "BEGIN:VCALENDAR",
            "PRODID:-//FlectarMail//FlectarMail Calendar//EN",
            "VERSION:2.0"
        ]
    );
    assert!(
        !out.iter().any(|line| line.starts_with("METHOD")),
        "{out:?}"
    );
}

#[test]
fn a_copy_without_the_event_is_left_alone() {
    let occurrence = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a@example.com\r\n\
                      RECURRENCE-ID:20261109T090000Z\r\nDTSTART:20261109T100000Z\r\n\
                      END:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = parse_ics(occurrence).remove(0);
    assert!(edited(occurrence, &unchanged(&event)).is_none());

    let raw = calendar("DTSTART:20261102T090000Z\r\n", "");
    let event = event_of(&raw);
    let mut edit = unchanged(&event);
    edit.uid = "b@example.com";
    assert!(edited(&raw, &edit).is_none());
    assert!(edited("not a calendar", &unchanged(&event)).is_none());
}

#[test]
fn durations_are_written_in_exact_units() {
    assert_eq!(duration_value(5_400_000, false), "PT1H30M");
    assert_eq!(duration_value(3_605_000, false), "PT1H5S");
    assert_eq!(duration_value(0, false), "PT0S");
    assert_eq!(duration_value(2 * DAY_MS, true), "P2D");
}

/// The lead minutes of the alarms `raw`'s event reminds by, and how many
/// other alarms it has.
fn reminders_in(raw: &str) -> (Vec<i64>, usize) {
    let alarms = crate::calendar::alarms::parse(raw)
        .series
        .unwrap_or_default();
    let leads: Vec<i64> = alarms
        .iter()
        .filter_map(|alarm| alarm.lead_minutes())
        .collect();
    let others = alarms.len() - leads.len();
    (leads, others)
}

/// The VALARMs of a calendar, each as its lines joined.
fn alarm_blocks(raw: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<Vec<String>> = None;
    for line in lines(raw) {
        if line == "BEGIN:VALARM" {
            current = Some(Vec::new());
        } else if line == "END:VALARM" {
            blocks.extend(current.take().map(|block| block.join("|")));
        } else if let Some(block) = current.as_mut() {
            block.push(line);
        }
    }
    blocks
}

const SERVER_ALARMS: &str = "BEGIN:VALARM\r\nUID:quarter\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\n\
    TRIGGER:-PT15M\r\nACKNOWLEDGED:20261102T074600Z\r\nEND:VALARM\r\n\
    BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\n\
    BEGIN:VALARM\r\nACTION:EMAIL\r\nDESCRIPTION:Tomorrow\r\nSUMMARY:Tomorrow\r\n\
    ATTENDEE:mailto:me@example.com\r\nTRIGGER:-P1D\r\nEND:VALARM\r\n\
    BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Pack\r\n\
    TRIGGER;VALUE=DATE-TIME:20261101T180000Z\r\nEND:VALARM\r\n\
    BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Wrap up\r\nTRIGGER;RELATED=END:-PT5M\r\nEND:VALARM\r\n";

#[test]
fn chosen_reminders_take_the_place_of_the_ones_a_person_chooses() {
    let raw = calendar(
        &format!("DTSTART;TZID=Europe/Madrid:20261102T090000\r\nSUMMARY:Review\r\n{SERVER_ALARMS}"),
        "",
    );
    let out = with_reminders(&raw, "a@example.com", &[15, 1440]).unwrap();
    let (before, after) = (alarm_blocks(&raw), alarm_blocks(&out));
    // The one still chosen stays as it was, dismissal and all; the ones
    // that go by a set time, the end or mail stay; the hour before goes.
    assert_eq!(
        after[..4],
        [&before[0], &before[2], &before[3], &before[4]].map(String::clone)
    );
    let added: Vec<&str> = after[4].split('|').collect();
    assert_eq!(added.len(), 4, "{added:?}");
    assert!(
        added[0].starts_with("UID:") && added[0].ends_with("@flectar-mail"),
        "{added:?}"
    );
    assert_eq!(
        added[1..],
        ["ACTION:DISPLAY", "DESCRIPTION:Reminder", "TRIGGER:-P1D"]
    );
    assert_eq!(after.len(), 5);
    assert_eq!(reminders_in(&out), (vec![15, 1440], 2));
    // Nothing else changed.
    let without_alarms = |raw: &str| {
        let mut depth = 0;
        lines(raw)
            .into_iter()
            .filter(|line| {
                if line == "BEGIN:VALARM" {
                    depth += 1;
                }
                let outside = depth == 0;
                if line == "END:VALARM" {
                    depth -= 1;
                }
                outside
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(without_alarms(&out), without_alarms(&raw));
}

#[test]
fn no_reminders_leaves_the_alarms_that_do_something_else() {
    let raw = calendar(&format!("DTSTART:20261102T090000Z\r\n{SERVER_ALARMS}"), "");
    let out = with_reminders(&raw, "a@example.com", &[]).unwrap();
    assert_eq!(reminders_in(&out), (Vec::new(), 2));
    assert_eq!(alarm_blocks(&out), alarm_blocks(&raw)[2..]);

    let only_reminders = calendar(
        "DTSTART:20261102T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\n\
         TRIGGER:-PT10M\r\nEND:VALARM\r\n",
        "",
    );
    let out = with_reminders(&only_reminders, "a@example.com", &[]).unwrap();
    assert!(alarm_blocks(&out).is_empty(), "{out}");
    assert_eq!(crate::calendar::alarms::parse(&out).series, None);
}

#[test]
fn a_reminder_takes_the_place_of_none() {
    let silenced = calendar(
        "DTSTART:20261102T090000Z\r\nBEGIN:VALARM\r\nACTION:NONE\r\n\
         TRIGGER;VALUE=DATE-TIME:19760401T005545Z\r\nEND:VALARM\r\n",
        "",
    );
    assert_eq!(with_reminders(&silenced, "a@example.com", &[]), None);
    let out = with_reminders(&silenced, "a@example.com", &[10]).unwrap();
    assert_eq!(alarm_blocks(&out).len(), 1);
    assert_eq!(reminders_in(&out), (vec![10], 0));
    assert!(!out.contains("ACTION:NONE"), "{out}");
}

#[test]
fn occurrences_changed_apart_get_the_reminders_too() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nRRULE:FREQ=WEEKLY\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20261109T090000Z\r\n\
         DTSTART:20261109T100000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\n\
         TRIGGER:-PT30M\r\nEND:VALARM\r\nEND:VEVENT\r\n",
    );
    let out = with_reminders(&raw, "a@example.com", &[5]).unwrap();
    let found = crate::calendar::alarms::parse(&out);
    let leads = |alarms: &[crate::calendar::alarms::Alarm]| {
        alarms
            .iter()
            .filter_map(|alarm| alarm.lead_minutes())
            .collect::<Vec<_>>()
    };
    assert_eq!(leads(found.series.as_deref().unwrap()), [5]);
    assert_eq!(found.occurrences.len(), 1);
    assert_eq!(leads(&found.occurrences[0].1), [5]);
    // The same new alarm in each, by its UID, as JSCalendar keeps one alert
    // of the series for its occurrences.
    let uids: Vec<String> = lines(&out)
        .into_iter()
        .filter(|line| line.starts_with("UID:") && line != "UID:a@example.com")
        .collect();
    assert_eq!(uids.len(), 2, "{out}");
    assert_eq!(uids[0], uids[1]);
}

#[test]
fn a_copy_that_reminds_so_already_is_left_alone() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nBEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT15M\r\n\
         END:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Now\r\n\
         TRIGGER;VALUE=DURATION:-PT0S\r\nEND:VALARM\r\n",
        "",
    );
    assert_eq!(with_reminders(&raw, "a@example.com", &[0, 15]), None);
    assert_eq!(with_reminders(&raw, "b@example.com", &[30]), None);
    assert_eq!(
        with_reminders("not a calendar", "a@example.com", &[30]),
        None
    );
}

#[test]
fn new_alarms_have_their_own_uids() {
    let raw = calendar("DTSTART:20261102T090000Z\r\n", "");
    let out = with_reminders(&raw, "a@example.com", &[5, 10, 60]).unwrap();
    let uids: std::collections::HashSet<String> = lines(&out)
        .into_iter()
        .filter(|line| line.starts_with("UID:") && line != "UID:a@example.com")
        .collect();
    assert_eq!(uids.len(), 3, "{out}");
    assert_eq!(reminders_in(&out), (vec![5, 10, 60], 0));
}

#[test]
fn lead_triggers_are_written_in_the_largest_whole_unit() {
    for (minutes, trigger) in [
        (0, "PT0S"),
        (5, "-PT5M"),
        (60, "-PT1H"),
        (90, "-PT90M"),
        (120, "-PT2H"),
        (1440, "-P1D"),
        (2880, "-P2D"),
        (10_080, "-P1W"),
        (11_520, "-P8D"),
    ] {
        assert_eq!(lead_trigger(minutes), trigger);
        assert_eq!(
            parse_duration(trigger),
            Some(-minutes * 60_000),
            "{trigger}"
        );
    }
}

/// A reminder of `occurrence` dismissed at `at`, or snoozed until `until`.
fn acknowledgement(occurrence: Option<i64>, at: i64, until: Option<i64>) -> Acknowledgement {
    Acknowledgement {
        occurrence,
        at,
        until,
    }
}

/// The lines of a calendar outside its VALARMs.
fn outside_alarms(raw: &str) -> Vec<String> {
    let mut depth = 0;
    lines(raw)
        .into_iter()
        .filter(|line| {
            if line == "BEGIN:VALARM" {
                depth += 1;
            }
            let outside = depth == 0;
            if line == "END:VALARM" {
                depth -= 1;
            }
            outside
        })
        .collect()
}

#[test]
fn a_dismissal_tells_other_devices_and_changes_nothing_else() {
    let raw = calendar(
        &format!(
            "DTSTART:20261102T090000Z\r\nSUMMARY:Review\r\nX-MOZ-SNOOZE-TIME:20261102T085000Z\r\n\
             {SERVER_ALARMS}BEGIN:VALARM\r\nUID:again\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\n\
             TRIGGER;VALUE=DATE-TIME:20261102T085000Z\r\nRELATED-TO;RELTYPE=SNOOZE:quarter\r\n\
             END:VALARM\r\n"
        ),
        "",
    );
    let now = at(2026, 11, 2, 8, 52);
    let out = acknowledged(&raw, "a@example.com", &acknowledgement(None, now, None)).unwrap();
    let (before, after) = (alarm_blocks(&raw), alarm_blocks(&out));
    // Each alarm that reminds is dismissed then, the one that sends mail
    // isn't, and the snooze is over.
    let dismissed = format!("ACKNOWLEDGED:{}", fmt_utc(now));
    assert_eq!(
        after,
        [
            before[0].replace("ACKNOWLEDGED:20261102T074600Z", &dismissed),
            format!("{}|{dismissed}", before[1]),
            before[2].clone(),
            format!("{}|{dismissed}", before[3]),
            format!("{}|{dismissed}", before[4]),
        ]
    );
    // Thunderbird's mark takes the place of its snooze, and nothing else
    // changed.
    let (outside_before, outside_after) = (outside_alarms(&raw), outside_alarms(&out));
    assert_eq!(
        only_in(&outside_after, &outside_before),
        [format!("X-MOZ-LASTACK:{}", fmt_utc(now))]
    );
    assert_eq!(
        only_in(&outside_before, &outside_after),
        ["X-MOZ-SNOOZE-TIME:20261102T085000Z"]
    );
    // Said once, it isn't said again, nor taken back by an older one.
    let again = |at| acknowledged(&out, "a@example.com", &acknowledgement(None, at, None));
    assert_eq!(again(now), None);
    assert_eq!(again(now - 60_000), None);
}

#[test]
fn a_snooze_brings_the_reminder_back_by_an_alarm_of_its_own() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
         BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Now\r\nTRIGGER:PT0S\r\nEND:VALARM\r\n",
        "",
    );
    let (start, now) = (at(2026, 11, 2, 9, 0), at(2026, 11, 2, 8, 47));
    let until = now + 5 * 60_000;
    let snooze = |raw: &str, at, until| {
        acknowledged(raw, "a@example.com", &acknowledgement(None, at, until)).unwrap()
    };
    let out = snooze(&raw, now, Some(until));
    let blocks = alarm_blocks(&out);
    assert_eq!(blocks.len(), 4, "{out}");
    // Said again, as when its answer got lost, it changes nothing.
    assert_eq!(
        acknowledged(
            &out,
            "a@example.com",
            &acknowledgement(None, now, Some(until))
        ),
        None
    );
    // The alarm that went off last by then gets a UID, which the snooze
    // after it names.
    let quarter: Vec<&str> = blocks[0].split('|').collect();
    let uid = quarter[0].strip_prefix("UID:").unwrap();
    let snoozed: Vec<&str> = blocks[1].split('|').collect();
    assert!(snoozed[0].starts_with("UID:") && snoozed[0] != quarter[0]);
    assert_eq!(
        snoozed[1..],
        [
            "ACTION:DISPLAY",
            "DESCRIPTION:Soon",
            "TRIGGER;VALUE=DATE-TIME:20261102T085200Z",
            &format!("RELATED-TO;RELTYPE=SNOOZE:{uid}"),
        ]
    );
    // It reminds then, before the alarm at the start.
    let reminding = |raw: &str| {
        crate::calendar::alarms::parse(raw)
            .of(None, None)
            .unwrap()
            .into_iter()
            .filter_map(|alarm| {
                let first = alarm.first(start, start);
                (!alarm.acknowledged_after(first)).then_some(first)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(reminding(&out), [until, start]);

    // Snoozed again when it comes back: one snooze, the newer.
    let later = until + 5 * 60_000;
    let again = snooze(&out, until, Some(later));
    let blocks = alarm_blocks(&again);
    assert_eq!(blocks.len(), 4, "{again}");
    assert!(blocks[1].contains("TRIGGER;VALUE=DATE-TIME:20261102T085700Z"));
    assert_eq!(reminding(&again), [later, start]);
    // Dismissed: no snooze is left.
    let done = snooze(&again, later, None);
    assert_eq!(alarm_blocks(&done).len(), 3, "{done}");
    assert_eq!(reminding(&done), [start]);
}

#[test]
fn a_snooze_of_one_occurrence_of_a_series_goes_on_the_series_as_thunderbird_writes_it() {
    let (day_two, day_three) = (at(2026, 11, 2, 9, 0), at(2026, 11, 3, 9, 0));
    let snooze_of = |day: i64| format!("X-MOZ-SNOOZE-TIME-{}:", day * 1_000);
    let raw = calendar(
        &format!(
            "DTSTART:20261102T090000Z\r\nRRULE:FREQ=DAILY\r\n\
             {}20261102T085000Z\r\n{}20261103T085000Z\r\n\
             BEGIN:VALARM\r\nUID:quarter\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\n\
             TRIGGER:-PT15M\r\nEND:VALARM\r\n",
            snooze_of(day_two),
            snooze_of(day_three),
        ),
        "",
    );
    let acknowledge = |raw: &str, at, until| {
        acknowledged(
            raw,
            "a@example.com",
            &acknowledgement(Some(day_three), at, until),
        )
        .unwrap()
    };
    // The reminder of the occurrence, as a device reads the copy.
    let reminds = |raw: &str| {
        let alarm = crate::calendar::alarms::parse(raw)
            .of(Some(day_three), None)
            .unwrap()
            .remove(0);
        let first = alarm.first(day_three, day_three);
        (!alarm.acknowledged_after(first)).then_some(first)
    };
    let thunderbird = |raw: &str| {
        outside_alarms(raw)
            .into_iter()
            .filter(|line| line.starts_with("X-MOZ-"))
            .collect::<Vec<_>>()
    };

    let now = day_three - 13 * 60_000;
    let until = now + 5 * 60_000;
    let out = acknowledge(&raw, now, Some(until));
    // The series' alarms stay as they were; the snooze and the mark go on
    // the series, in place of Thunderbird's snooze of the occurrence.
    assert_eq!(alarm_blocks(&out), alarm_blocks(&raw));
    assert_eq!(
        thunderbird(&out),
        [
            format!("{}20261102T085000Z", snooze_of(day_two)),
            format!("X-MOZ-LASTACK:{}", fmt_utc(now)),
            format!("{}20261103T085200Z", snooze_of(day_three)),
        ]
    );
    assert_eq!(reminds(&out), Some(until));

    // Snoozed again, then dismissed: on the series' alarms, with nothing
    // left to bring it back.
    let later = until + 5 * 60_000;
    let again = acknowledge(&out, until, Some(later));
    assert_eq!(reminds(&again), Some(later));
    let done = acknowledge(&again, later, None);
    assert_eq!(
        alarm_blocks(&done),
        [format!(
            "{}|ACKNOWLEDGED:{}",
            alarm_blocks(&raw)[0],
            fmt_utc(later)
        )]
    );
    assert_eq!(
        thunderbird(&done),
        [
            format!("{}20261102T085000Z", snooze_of(day_two)),
            format!("X-MOZ-LASTACK:{}", fmt_utc(later)),
        ]
    );
    assert_eq!(reminds(&done), None);
}

#[test]
fn a_reminder_dismissed_or_snoozed_later_elsewhere_stays_so() {
    let (dismissed, marked) = (
        calendar(
            "DTSTART:20261102T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n\
             DESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\nACKNOWLEDGED:20261102T085000Z\r\n\
             END:VALARM\r\n",
            "",
        ),
        calendar(
            "DTSTART:20261102T090000Z\r\nX-MOZ-LASTACK:20261102T085000Z\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\n\
             END:VALARM\r\n",
            "",
        ),
    );
    let (before, after) = (at(2026, 11, 2, 8, 47), at(2026, 11, 2, 8, 51));
    for raw in [&dismissed, &marked] {
        for until in [None, Some(before + 5 * 60_000)] {
            let ack = |at| acknowledged(raw, "a@example.com", &acknowledgement(None, at, until));
            assert_eq!(ack(before), None, "{raw}");
            assert!(ack(after).is_some(), "{raw}");
        }
    }
}

#[test]
fn an_occurrence_changed_on_its_own_is_dismissed_and_snoozed_there() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nRRULE:FREQ=DAILY\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n\
         DESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20261103T090000Z\r\n\
         DTSTART:20261103T100000Z\r\nBEGIN:VALARM\r\nUID:moved\r\nACTION:DISPLAY\r\n\
         DESCRIPTION:Moved\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n",
    );
    let now = at(2026, 11, 3, 9, 47);
    let out = acknowledged(
        &raw,
        "a@example.com",
        &acknowledgement(Some(at(2026, 11, 3, 9, 0)), now, Some(now + 5 * 60_000)),
    )
    .unwrap();
    let blocks = alarm_blocks(&out);
    assert_eq!(blocks.len(), 3, "{out}");
    // The series' alarm stays as it was.
    assert_eq!(blocks[0], alarm_blocks(&raw)[0]);
    assert_eq!(
        blocks[1],
        format!(
            "UID:moved|ACTION:DISPLAY|DESCRIPTION:Moved|TRIGGER:-PT15M|ACKNOWLEDGED:{}",
            fmt_utc(now)
        )
    );
    assert!(
        blocks[2]
            .ends_with("TRIGGER;VALUE=DATE-TIME:20261103T095200Z|RELATED-TO;RELTYPE=SNOOZE:moved"),
        "{}",
        blocks[2]
    );
    // Thunderbird's mark goes on the series, where it reads it.
    let all = lines(&out);
    let occurrence = all
        .iter()
        .position(|line| line.starts_with("RECURRENCE-ID"))
        .unwrap();
    let marks: Vec<usize> = all
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("X-MOZ-LASTACK:"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(marks.len(), 1);
    assert!(marks[0] < occurrence);
}

#[test]
fn a_reminder_of_an_event_the_copy_lacks_changes_nothing() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\n\
         TRIGGER:-PT15M\r\nEND:VALARM\r\n",
        "",
    );
    let now = at(2026, 11, 2, 8, 50);
    assert_eq!(
        acknowledged(&raw, "b@example.com", &acknowledgement(None, now, None)),
        None
    );
    assert_eq!(
        acknowledged(
            "not a calendar",
            "a@example.com",
            &acknowledgement(None, now, None)
        ),
        None
    );
}

/// The VEVENT of its own that the occurrence `original` names has in `raw`.
fn occurrence_of(raw: &str, original: i64) -> IcsEvent {
    parse_ics(raw)
        .into_iter()
        .find(|event| event.is_occurrence(original))
        .unwrap()
}

/// When the occurrences of `raw`'s series start in November 2026.
fn november_starts(raw: &str) -> Vec<i64> {
    let series = event_of(raw);
    let length = series.ends_at_ms.unwrap() - series.starts_at_ms;
    crate::caldav::rrule::expand(
        series.rrule.as_deref().unwrap(),
        series.starts_at_ms,
        length,
        series.all_day,
        Some(raw),
        at(2026, 11, 1, 0, 0),
        at(2026, 12, 1, 0, 0),
    )
    .unwrap()
    .into_iter()
    .map(|occurrence| occurrence.start)
    .collect()
}

#[test]
fn one_occurrence_changes_in_a_vevent_of_its_own() {
    // A weekly meeting at 10:00 in Madrid, an hour ahead of UTC in winter.
    let raw = calendar(
        "DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n\
         RRULE:FREQ=WEEKLY\r\nSUMMARY:Planning\r\nLOCATION:Room 1\r\nSEQUENCE:2\r\n\
         ORGANIZER:mailto:me@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:sam@example.com\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n",
        "",
    );
    // Saved as it reads, an occurrence needs no VEVENT of its own.
    let original = at(2026, 11, 9, 9, 0);
    let mut edit = OccurrenceEdit {
        summary: Some("Planning"),
        location: Some("Room 1"),
        description: None,
        join_url: None,
        starts_at: Some(original),
        length: Some(3_600_000),
        stamp_ms: at(2026, 11, 1, 0, 0),
    };
    assert_eq!(
        occurrence_edited(&raw, "a@example.com", original, &edit).as_deref(),
        Some(raw.as_str())
    );
    // The second one moves to 11:30, lasts longer and takes another title.
    edit.summary = Some("Planning (long)");
    edit.starts_at = Some(at(2026, 11, 9, 10, 30));
    edit.length = Some(5_400_000);
    let out = occurrence_edited(&raw, "a@example.com", original, &edit).unwrap();
    // Made again, as when it is tried again, the change changes nothing.
    assert_eq!(
        occurrence_edited(&out, "a@example.com", original, &edit).as_deref(),
        Some(out.as_str())
    );
    let series = event_of(&out);
    assert_eq!(series.summary.as_deref(), Some("Planning"));
    assert_eq!(
        (series.starts_at_ms, series.sequence),
        (at(2026, 11, 2, 9, 0), 2)
    );
    let own = occurrence_of(&out, original);
    assert_eq!(own.summary.as_deref(), Some("Planning (long)"));
    assert_eq!(
        (own.starts_at_ms, own.ends_at_ms),
        (at(2026, 11, 9, 10, 30), Some(at(2026, 11, 9, 12, 0)))
    );
    assert_eq!(own.location.as_deref(), Some("Room 1"));
    assert_eq!((own.sequence, own.rrule.as_deref()), (3, None));
    // The guests keep their answers, and the reminder comes along.
    assert_eq!(own.attendees.len(), 1);
    assert_eq!(own.attendees[0].partstat.as_deref(), Some("ACCEPTED"));
    let written = lines(&out);
    assert!(
        written
            .iter()
            .any(|line| line == "RECURRENCE-ID:20261109T090000Z"),
        "{out}"
    );
    assert_eq!(
        written
            .iter()
            .filter(|line| *line == "BEGIN:VALARM")
            .count(),
        2,
        "{out}"
    );
    assert_eq!(
        november_starts(&out),
        [
            at(2026, 11, 2, 9, 0),
            at(2026, 11, 9, 10, 30),
            at(2026, 11, 16, 9, 0),
            at(2026, 11, 23, 9, 0),
            at(2026, 11, 30, 9, 0),
        ]
    );
}

#[test]
fn an_occurrence_keeps_what_it_did_not_change_as_the_series_has_it() {
    let raw = calendar(
        "DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n\
         RRULE:FREQ=WEEKLY\r\nSUMMARY:Planning\r\nLOCATION:Room 1\r\n",
        "",
    );
    let original = at(2026, 11, 9, 9, 0);
    let moved = OccurrenceEdit {
        summary: None,
        location: None,
        description: None,
        join_url: None,
        starts_at: Some(at(2026, 11, 9, 10, 0)),
        length: None,
        stamp_ms: at(2026, 11, 1, 0, 0),
    };
    // Moved alone while the series was renamed and got longer elsewhere:
    // the occurrence keeps its new time and takes the rest from the series.
    let renamed = raw
        .replace("SUMMARY:Planning", "SUMMARY:Review")
        .replace("20261102T110000", "20261102T113000");
    let out = occurrence_edited(&renamed, "a@example.com", original, &moved).unwrap();
    let own = occurrence_of(&out, original);
    assert_eq!(own.summary.as_deref(), Some("Review"));
    assert_eq!(own.location.as_deref(), Some("Room 1"));
    assert_eq!(
        (own.starts_at_ms, own.ends_at_ms),
        (at(2026, 11, 9, 10, 0), Some(at(2026, 11, 9, 11, 30)))
    );
    // An empty place removes its own.
    let cleared = OccurrenceEdit {
        location: Some(""),
        starts_at: None,
        ..moved
    };
    let out = occurrence_edited(&out, "a@example.com", original, &cleared).unwrap();
    let own = occurrence_of(&out, original);
    assert_eq!(own.location, None);
    assert_eq!(own.starts_at_ms, at(2026, 11, 9, 10, 0));
}

#[test]
fn an_occurrence_with_a_vevent_of_its_own_changes_there() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nDTEND:20261102T100000Z\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Weekly\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20261109T090000Z\r\n\
         DTSTART:20261109T100000Z\r\nDTEND:20261109T110000Z\r\nSUMMARY:Weekly (moved)\r\n\
         SEQUENCE:1\r\nATTENDEE;PARTSTAT=DECLINED:mailto:sam@example.com\r\n\
         X-SERVER-KEEPS:this\r\nEND:VEVENT\r\n",
    );
    let original = at(2026, 11, 9, 9, 0);
    let out = occurrence_edited(
        &raw,
        "a@example.com",
        original,
        &OccurrenceEdit {
            summary: None,
            location: None,
            description: None,
            join_url: None,
            starts_at: Some(at(2026, 11, 9, 11, 0)),
            length: None,
            stamp_ms: at(2026, 11, 1, 0, 0),
        },
    )
    .unwrap();
    let copies = parse_ics(&out)
        .into_iter()
        .filter(|event| event.is_occurrence(original))
        .count();
    assert_eq!(copies, 1, "{out}");
    let own = occurrence_of(&out, original);
    assert_eq!(
        (own.starts_at_ms, own.sequence),
        (at(2026, 11, 9, 11, 0), 2)
    );
    let written = lines(&out);
    for line in [
        "SUMMARY:Weekly (moved)",
        "X-SERVER-KEEPS:this",
        "ATTENDEE;PARTSTAT=DECLINED:mailto:sam@example.com",
        "DTSTART:20261109T110000Z",
    ] {
        assert!(written.iter().any(|written| written == line), "{out}");
    }
}

#[test]
fn an_occurrence_taken_out_is_left_out_of_the_series() {
    let raw = calendar(
        "DTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\n\
         RRULE:FREQ=WEEKLY\r\nSUMMARY:Planning\r\nSEQUENCE:2\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID;TZID=Europe/Madrid:20261116T100000\r\n\
         DTSTART;TZID=Europe/Madrid:20261116T120000\r\nDTEND;TZID=Europe/Madrid:20261116T130000\r\n\
         SUMMARY:Planning (moved)\r\nEND:VEVENT\r\n",
    );
    let stamp = at(2026, 11, 1, 0, 0);
    // The second occurrence, as the series has it.
    let out = without_occurrence(&raw, "a@example.com", at(2026, 11, 9, 9, 0), stamp).unwrap();
    let written = lines(&out);
    let exdate = written
        .iter()
        .position(|line| line == "EXDATE;TZID=Europe/Madrid:20261109T100000")
        .unwrap_or_else(|| panic!("{out}"));
    let alarm = written
        .iter()
        .position(|line| line == "BEGIN:VALARM")
        .unwrap();
    assert!(exdate < alarm, "{out}");
    assert_eq!(event_of(&out).sequence, 3);
    // The third, which has a VEVENT of its own.
    let third = at(2026, 11, 16, 9, 0);
    let out = without_occurrence(&out, "a@example.com", third, stamp).unwrap();
    let written = lines(&out);
    assert!(
        written
            .iter()
            .any(|line| line == "EXDATE;TZID=Europe/Madrid:20261116T100000"),
        "{out}"
    );
    assert!(
        !written.iter().any(|line| line.starts_with("RECURRENCE-ID")),
        "{out}"
    );
    assert_eq!(event_of(&out).sequence, 4);
    // Taking one out again changes nothing.
    assert_eq!(
        without_occurrence(&out, "a@example.com", third, stamp).as_deref(),
        Some(out.as_str())
    );
    assert_eq!(
        without_occurrence(&out, "b@example.com", third, stamp),
        None
    );
    assert_eq!(
        november_starts(&out),
        [
            at(2026, 11, 2, 9, 0),
            at(2026, 11, 23, 9, 0),
            at(2026, 11, 30, 9, 0),
        ]
    );
}

#[test]
fn an_all_day_occurrence_is_left_out_by_its_date() {
    let raw = calendar(
        "DTSTART;VALUE=DATE:20261102\r\nDTEND;VALUE=DATE:20261103\r\nRRULE:FREQ=WEEKLY\r\n",
        "",
    );
    let out = without_occurrence(&raw, "a@example.com", at(2026, 11, 9, 0, 0), 0).unwrap();
    assert!(
        lines(&out)
            .iter()
            .any(|line| line == "EXDATE;VALUE=DATE:20261109"),
        "{out}"
    );
}

/// A weekly meeting at 10:00 in Madrid from October 19, in summer time,
/// until December 7, past the change to winter time on October 25. Two
/// occurrences are left out, in either form, the one on November 16 has a
/// VEVENT of its own as the series has it but for its place, and the one on
/// November 23 was moved and renamed on its own.
fn planning_series() -> String {
    calendar(
        "DTSTART;TZID=Europe/Madrid:20261019T100000\r\nDTEND;TZID=Europe/Madrid:20261019T110000\r\n\
         RRULE:FREQ=WEEKLY;UNTIL=20261207T090000Z\r\nSUMMARY:Planning\r\n\
         EXDATE;TZID=Europe/Madrid:20261102T100000\r\nEXDATE:20261109T090000Z\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID;TZID=Europe/Madrid:20261116T100000\r\n\
         DTSTART;TZID=Europe/Madrid:20261116T100000\r\nDTEND;TZID=Europe/Madrid:20261116T110000\r\n\
         SUMMARY:Planning\r\nLOCATION:Room 2\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20261123T090000Z\r\n\
         DTSTART:20261123T110000Z\r\nDTEND:20261123T120000Z\r\nSUMMARY:Planning (moved)\r\n\
         END:VEVENT\r\n",
    )
}

#[test]
fn occurrences_follow_their_series_but_keep_their_own_changes() {
    let raw = planning_series();
    let event = event_of(&raw);
    // Every meeting moves to 10:30, 8:30 UTC in summer, and is renamed.
    let mut edit = unchanged(&event);
    edit.summary = Some("Review");
    edit.starts_at = at(2026, 10, 19, 8, 30);
    edit.ends_at = Some(at(2026, 10, 19, 9, 30));
    let out = edited(&raw, &edit).unwrap();
    let written = lines(&out);
    for line in [
        "DTSTART;TZID=Europe/Madrid:20261019T103000",
        "EXDATE;TZID=Europe/Madrid:20261102T103000",
        // 10:30 in Madrid is 9:30 UTC in winter.
        "EXDATE:20261109T093000Z",
        "RRULE:FREQ=WEEKLY;UNTIL=20261207T093000Z",
        "RECURRENCE-ID;TZID=Europe/Madrid:20261116T103000",
        "DTSTART;TZID=Europe/Madrid:20261116T103000",
        "DTEND;TZID=Europe/Madrid:20261116T113000",
        "LOCATION:Room 2",
        "RECURRENCE-ID:20261123T093000Z",
        // Moved on its own, it keeps its time and its title.
        "DTSTART:20261123T110000Z",
        "SUMMARY:Planning (moved)",
    ] {
        assert!(
            written.iter().any(|written| written == line),
            "{line} in {out}"
        );
    }
    let renamed = written
        .iter()
        .filter(|line| *line == "SUMMARY:Review")
        .count();
    assert_eq!(renamed, 2, "{out}");
    assert_eq!(
        november_starts(&out),
        [
            at(2026, 11, 16, 9, 30),
            at(2026, 11, 23, 11, 0),
            at(2026, 11, 30, 9, 30),
        ]
    );
}

#[test]
fn a_series_moves_its_dates_by_its_own_clock() {
    let raw = planning_series();
    let event = event_of(&raw);
    // A week later, after the change to winter time: 7 days on Madrid's
    // clock, which is 7 days and an hour in UTC.
    let mut edit = unchanged(&event);
    edit.starts_at = at(2026, 10, 26, 9, 0);
    edit.ends_at = Some(at(2026, 10, 26, 10, 0));
    let written = lines(&edited(&raw, &edit).unwrap());
    for line in [
        "EXDATE;TZID=Europe/Madrid:20261109T100000",
        "EXDATE:20261116T090000Z",
        "RECURRENCE-ID;TZID=Europe/Madrid:20261123T100000",
        "RECURRENCE-ID:20261130T090000Z",
        "RRULE:FREQ=WEEKLY;UNTIL=20261214T090000Z",
    ] {
        assert!(
            written.iter().any(|written| written == line),
            "{line} in {written:?}"
        );
    }
}

#[test]
fn an_all_day_series_moves_its_dates_by_days() {
    let raw = calendar(
        "DTSTART;VALUE=DATE:20261102\r\nDTEND;VALUE=DATE:20261103\r\nRRULE:FREQ=WEEKLY\r\n\
         EXDATE;VALUE=DATE:20261109\r\n",
        "",
    );
    let event = event_of(&raw);
    let mut edit = unchanged(&event);
    edit.starts_at = at(2026, 11, 3, 0, 0);
    edit.ends_at = Some(at(2026, 11, 4, 0, 0));
    let written = lines(&edited(&raw, &edit).unwrap());
    assert!(
        written
            .iter()
            .any(|line| line == "EXDATE;VALUE=DATE:20261110"),
        "{written:?}"
    );
}

#[test]
fn an_all_day_series_given_a_time_keeps_it_when_clocks_change() {
    // This device is in New York, whose summer time ends on 1 November,
    // between the second and the third Monday of the series. The third is
    // left out and the fourth was changed on its own.
    let _zone = crate::calendar::test_zone::set("America/New_York");
    let raw = calendar(
        "DTSTART;VALUE=DATE:20261019\r\nDTEND;VALUE=DATE:20261020\r\n\
         RRULE:FREQ=WEEKLY;COUNT=5\r\nEXDATE;VALUE=DATE:20261102\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID;VALUE=DATE:20261109\r\n\
         DTSTART;VALUE=DATE:20261109\r\nDTEND;VALUE=DATE:20261110\r\nSUMMARY:Own title\r\n\
         END:VEVENT\r\n",
    );
    let event = event_of(&raw);
    let mut edit = unchanged(&event);
    // 9:00 to 10:00 in New York's summer time.
    edit.all_day = false;
    edit.starts_at = at(2026, 10, 19, 13, 0);
    edit.ends_at = Some(at(2026, 10, 19, 14, 0));
    let timed = edited(&raw, &edit).unwrap();
    let written = lines(&timed);
    for line in [
        "TZID:America/New_York",
        "DTSTART;TZID=America/New_York:20261019T090000",
        "DTEND;TZID=America/New_York:20261019T100000",
        "EXDATE;TZID=America/New_York:20261102T090000",
        "RECURRENCE-ID;TZID=America/New_York:20261109T090000",
        "DTSTART;TZID=America/New_York:20261109T090000",
    ] {
        assert!(
            written.iter().any(|written| written == line),
            "{line} in {written:?}"
        );
    }
    // At 9:00 in New York each week, which is an hour later in UTC once
    // summer time is over, without the one left out.
    let series = event_of(&timed);
    let occurrences = crate::caldav::rrule::expand(
        series.rrule.as_deref().unwrap(),
        series.starts_at_ms,
        3_600_000,
        false,
        Some(&timed),
        series.starts_at_ms,
        at(2027, 1, 1, 0, 0),
    )
    .unwrap();
    assert_eq!(
        occurrences
            .iter()
            .map(|occurrence| occurrence.start)
            .collect::<Vec<_>>(),
        [
            at(2026, 10, 19, 13, 0),
            at(2026, 10, 26, 13, 0),
            at(2026, 11, 9, 14, 0),
            at(2026, 11, 16, 14, 0),
        ]
    );
    // Changes waiting to go up for an occurrence go where it went.
    let moved = moved_with_series(
        &raw,
        "a@example.com",
        event.starts_at_ms,
        edit.starts_at,
        false,
    );
    assert_eq!(moved(at(2026, 11, 16, 0, 0)), at(2026, 11, 16, 14, 0));
}

#[test]
fn an_event_that_does_not_repeat_moves_alone() {
    let raw = calendar(
        "DTSTART:20261102T090000Z\r\nDTEND:20261102T100000Z\r\nEXDATE:20261109T090000Z\r\n",
        "",
    );
    let event = event_of(&raw);
    let mut edit = unchanged(&event);
    edit.starts_at = at(2026, 11, 2, 10, 0);
    edit.ends_at = Some(at(2026, 11, 2, 11, 0));
    let written = lines(&edited(&raw, &edit).unwrap());
    assert!(
        written.iter().any(|line| line == "EXDATE:20261109T090000Z"),
        "{written:?}"
    );
}

#[test]
fn answers_taken_in_meanwhile_join_an_edit_and_other_changes_dont() {
    let was = calendar(
        "SEQUENCE:1\r\nDTSTART;TZID=Europe/Madrid:20261207T100000\r\n\
         DTEND;TZID=Europe/Madrid:20261207T110000\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Sync\r\n\
         ORGANIZER:mailto:me@example.com\r\n\
         ATTENDEE;CN=Ann;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\n\
         RECURRENCE-ID;TZID=Europe/Madrid:20261214T100000\r\nSEQUENCE:1\r\n\
         DTSTART;TZID=Europe/Madrid:20261214T120000\r\n\
         DTEND;TZID=Europe/Madrid:20261214T130000\r\nSUMMARY:Sync\r\n\
         ORGANIZER:mailto:me@example.com\r\n\
         ATTENDEE;CN=Ann;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\nEND:VEVENT\r\n",
    );
    // Ann answered both on the server meanwhile.
    let now = was.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=ACCEPTED");
    // Here the series moved an hour later, and its occurrence with it.
    let series = event_of(&was);
    let moved = edited(
        &was,
        &EventEdit {
            sequence: 2,
            starts_at: series.starts_at_ms + 3_600_000,
            ends_at: series.ends_at_ms.map(|end| end + 3_600_000),
            ..unchanged(&series)
        },
    )
    .unwrap();
    let merged = answered_meanwhile(&moved, &was, &now, "a@example.com").unwrap();
    assert_eq!(
        merged
            .matches("ATTENDEE;CN=Ann;PARTSTAT=ACCEPTED:mailto:ann@example.com")
            .count(),
        2,
        "{merged}"
    );
    assert!(
        merged.contains("DTSTART;TZID=Europe/Madrid:20261207T110000"),
        "{merged}"
    );
    assert!(
        merged.contains("RECURRENCE-ID;TZID=Europe/Madrid:20261214T110000"),
        "{merged}"
    );
    // A copy the edit hasn't changed yet is the server's.
    assert_eq!(
        answered_meanwhile(&was, &was, &now, "a@example.com").as_deref(),
        Some(now.as_str())
    );
    // Anything else changed there would be undone by the edit.
    for changed in [
        now.replace("SUMMARY:Sync", "SUMMARY:Sync (room 4)"),
        now.replace("RRULE:FREQ=WEEKLY", "RRULE:FREQ=WEEKLY;COUNT=4"),
        now.replace("SEQUENCE:1", "SEQUENCE:2"),
        now.replace(
            "ATTENDEE;CN=Ann;PARTSTAT=ACCEPTED:mailto:ann@example.com\r\nEND:VEVENT\r\nBEGIN",
            "ATTENDEE;CN=Ann;PARTSTAT=ACCEPTED:mailto:ann@example.com\r\n\
             ATTENDEE:mailto:bob@example.com\r\nEND:VEVENT\r\nBEGIN",
        ),
        now.replace(
            "RRULE:FREQ=WEEKLY\r\n",
            "RRULE:FREQ=WEEKLY\r\nEXDATE;TZID=Europe/Madrid:20261221T100000\r\n",
        ),
    ] {
        assert_ne!(changed, now);
        assert_eq!(
            answered_meanwhile(&moved, &was, &changed, "a@example.com"),
            None,
            "{changed}"
        );
    }
    // What another app changed there that this app doesn't read, too, over
    // a copy holding the edit. The server's own copy keeps it.
    let other_app = now.replacen("SUMMARY:Sync\r\n", "SUMMARY:Sync\r\nCATEGORIES:Work\r\n", 1);
    assert_ne!(other_app, now);
    assert_eq!(
        answered_meanwhile(&moved, &was, &other_app, "a@example.com"),
        None
    );
    assert_eq!(
        answered_meanwhile(&was, &was, &other_app, "a@example.com").as_deref(),
        Some(other_app.as_str())
    );
}

/// Google Calendar's copies keep a formatted description as HTML in
/// DESCRIPTION (#1015).
#[test]
fn a_description_google_formatted_keeps_its_html_in_description() {
    use crate::calendar::editor::{EventEditorPatch, apply_edited, html_plain_text, read};
    let uid = "a@example.com";
    let description = |raw: &str| {
        lines(raw)
            .into_iter()
            .filter(|line| line.starts_with("DESCRIPTION"))
            .collect::<Vec<_>>()
    };
    let html_patch = |html: &str| EventEditorPatch {
        html: Some(html.into()),
        ..Default::default()
    };
    let google = google_calendar(
        "DTSTART:20261214T090000Z\r\nSUMMARY:Release\r\n\
         DESCRIPTION:<b>Agenda</b><br><ul><li>Deploy &amp\\; verify</li></ul>\
         Notes in <a href=\"https://example.com/doc\">the doc</a>\r\n",
        "",
    );
    let before = event_of(&google);
    assert_eq!(
        before.description.as_deref(),
        Some("Agenda\n• Deploy & verify\nNotes in the doc <https://example.com/doc>")
    );
    // The editor opens it formatted.
    assert!(
        read(&google, uid, None)
            .html
            .is_some_and(|html| html.contains("<b>Agenda</b>"))
    );

    // Untouched, it stays as the server wrote it while other fields change.
    let mut edit = unchanged(&before);
    edit.summary = Some("Release day");
    let renamed = edited(&google, &edit).unwrap();
    assert_eq!(description(&renamed), description(&google));
    let categorized = apply_edited(
        &google,
        &renamed,
        uid,
        None,
        &EventEditorPatch {
            categories: Some(vec!["Work".into()]),
            ..Default::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(description(&categorized), description(&google));

    // Edited, the editor's HTML goes back into DESCRIPTION, in what Google's
    // own editor writes.
    let html = "<div><b>Agenda</b> <i>now</i></div><div><br></div>\
        <ul><li>Deploy &amp; verify</li></ul><div align=\"center\" style=\"text-align:center\">\
        <span style=\"color:#f00\">Notes</span> in <a href=\"https://example.com/doc\">the doc</a></div>";
    let text = html_plain_text(html).trim().to_owned();
    let mut edit = unchanged(&before);
    edit.description = Some(&text);
    let plain = edited(&google, &edit).unwrap();
    let saved = apply_edited(&google, &plain, uid, None, &html_patch(html), true).unwrap();
    let written = "DESCRIPTION:<b>Agenda</b> <i>now</i><br><br><ul><li>Deploy &amp\\; verify</li></ul>\
        Notes in <a href=\"https://example.com/doc\">the doc</a>";
    assert_eq!(description(&saved), [written]);
    assert!(!saved.contains("X-ALT-DESC"));
    // It reads as the text saved with it, so the next save leaves it be.
    let after = event_of(&saved);
    assert_eq!(after.description.as_deref(), Some(text.as_str()));
    let resent = edited(&saved, &unchanged(&after)).unwrap();
    assert_eq!(description(&resent), description(&saved));

    // Bold taken off, the same text goes back as it reads.
    let bare = "<div>Agenda</div><ul><li>Deploy &amp; verify</li></ul>\
        <div>Notes in <a href=\"https://example.com/doc\">the doc</a></div>";
    let saved = apply_edited(&google, &google, uid, None, &html_patch(bare), true).unwrap();
    let written = "DESCRIPTION:Agenda<br><ul><li>Deploy &amp\\; verify</li></ul>\
        Notes in <a href=\"https://example.com/doc\">the doc</a>";
    assert_eq!(description(&saved), [written]);
    assert_eq!(event_of(&saved).description, before.description);

    // A plain description, "<" and all, stays plain, and its formatting
    // goes beside it, as RFC 5545 has it.
    let plain = calendar(
        "DTSTART:20261214T090000Z\r\nSUMMARY:Maths\r\nDESCRIPTION:a < b\r\n",
        "",
    );
    assert_eq!(event_of(&plain).description.as_deref(), Some("a < b"));
    assert_eq!(read(&plain, uid, None).html, None);
    let saved = apply_edited(
        &plain,
        &plain,
        uid,
        None,
        &html_patch("<div><b>a</b> &lt; b</div>"),
        true,
    )
    .unwrap();
    assert_eq!(description(&saved), ["DESCRIPTION:a < b"]);
    assert!(saved.contains("X-ALT-DESC;FMTTYPE=text/html:<div><b>a</b> &lt\\; b</div>"));
    assert_eq!(event_of(&saved).description.as_deref(), Some("a < b"));
}

/// HTML goes back into DESCRIPTION only on a Google calendar, and only when
/// it reads as the same text. Anything else gets the standard form.
#[test]
fn a_description_goes_back_as_html_only_where_it_keeps_its_text() {
    use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
    use crate::calendar::editor::{EventEditorPatch, apply_edited, html_plain_text};
    let uid = "a@example.com";
    let description = |raw: &str| {
        lines(raw)
            .into_iter()
            .filter(|line| line.starts_with("DESCRIPTION") || line.starts_with("X-ALT-DESC"))
            .collect::<Vec<_>>()
    };
    let html_patch = |html: &str| EventEditorPatch {
        html: Some(html.into()),
        ..Default::default()
    };
    let html_copy = google_calendar(
        "DTSTART:20261214T090000Z\r\nSUMMARY:Release\r\nDESCRIPTION:<b>Agenda</b><br>Deploy\r\n",
        "",
    );
    // An edit with the text written into the copy, as the editor saves it.
    let edited_with = |raw: &str, html: &str| {
        let text = html_plain_text(html).trim().to_owned();
        let before = event_of(raw);
        let mut edit = unchanged(&before);
        edit.description = Some(&text);
        (edited(raw, &edit).unwrap(), text.clone())
    };

    // Another server keeps the standard form, even for a copy Google wrote.
    let html = "<div><b>Agenda</b></div><div>Deploy now</div>";
    let (plain, text) = edited_with(&html_copy, html);
    let saved = apply_edited(&html_copy, &plain, uid, None, &html_patch(html), false).unwrap();
    assert_eq!(
        description(&saved),
        [
            "DESCRIPTION:Agenda\\nDeploy now".to_owned(),
            format!("X-ALT-DESC;FMTTYPE=text/html:{html}"),
        ]
    );
    assert_eq!(event_of(&saved).description.as_deref(), Some(text.as_str()));

    // HTML that wouldn't read the same in DESCRIPTION, as preformatted
    // lines, goes the standard way on Google too.
    let html = "<div>Agenda</div><pre>step one\nstep two</pre>";
    let (plain, text) = edited_with(&html_copy, html);
    assert_eq!(text, "Agenda\nstep one\nstep two");
    let saved = apply_edited(&html_copy, &plain, uid, None, &html_patch(html), true).unwrap();
    assert_eq!(
        description(&saved),
        [
            "DESCRIPTION:Agenda\\nstep one\\nstep two".to_owned(),
            "X-ALT-DESC;FMTTYPE=text/html:<div>Agenda</div><pre>step one\\nstep two</pre>"
                .to_owned(),
        ]
    );

    // Only the formatting changed on another server, so the text stays and
    // DESCRIPTION becomes the plain text beside the formatted copy.
    let html = "<div><b>Agenda</b></div><div>Deploy</div>";
    let saved = apply_edited(&html_copy, &html_copy, uid, None, &html_patch(html), false).unwrap();
    assert_eq!(
        description(&saved),
        [
            "DESCRIPTION:Agenda\\nDeploy".to_owned(),
            format!("X-ALT-DESC;FMTTYPE=text/html:{html}"),
        ]
    );
    assert_eq!(
        event_of(&saved).description.as_deref(),
        Some("Agenda\nDeploy")
    );

    // One occurrence edited on its own keeps the series' HTML form on Google.
    let series = google_calendar(
        "DTSTART:20261214T090000Z\r\nDTEND:20261214T100000Z\r\nSUMMARY:Release\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\nDESCRIPTION:<b>Agenda</b><br>Deploy\r\n",
        "",
    );
    let occurrence = at(2026, 12, 21, 9, 0);
    let html = "<div><b>Agenda</b> moved</div><div>Deploy</div>";
    let queued = QueuedOccurrence {
        event_id: 1,
        occurrence,
        at: at(2026, 12, 15, 0, 0),
        change: Some(OccurrenceChange {
            description: Some(html_plain_text(html).trim().to_owned()),
            editor: Some(html_patch(html)),
            ..Default::default()
        }),
        schedule: false,
    };
    let override_description = |raw: &str| {
        parse_ics(raw)
            .into_iter()
            .find(|event| event.recurrence_id_ms == Some(occurrence))
            .and_then(|event| event.description)
    };
    let on_google = queued.applied(&series, uid, true).unwrap();
    assert!(
        on_google.contains("DESCRIPTION:<b>Agenda</b> moved<br>Deploy\r\n"),
        "{on_google}"
    );
    assert!(!on_google.contains("X-ALT-DESC"));
    assert_eq!(
        override_description(&on_google).as_deref(),
        Some("Agenda moved\nDeploy")
    );
    let elsewhere = queued.applied(&series, uid, false).unwrap();
    assert!(
        elsewhere.contains("X-ALT-DESC;FMTTYPE=text/html:"),
        "{elsewhere}"
    );
    assert_eq!(
        override_description(&elsewhere).as_deref(),
        Some("Agenda moved\nDeploy")
    );
}

/// DESCRIPTION is plain text (RFC 5545 section 3.8.1.5). From any calendar
/// Google did not write, text that only looks like HTML stays as written
/// wherever the event is read, opened or edited.
#[test]
fn a_plain_description_keeps_its_markup_as_text() {
    use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
    use crate::calendar::editor::{EventEditorPatch, apply_edited, read};
    let uid = "a@example.com";
    let text = "Discuss the <b>literal</b> syntax\nUse &amp; here\n\
        Notes: https://example.com/r?id=1&notify=yes&lang=en";
    let written = "DESCRIPTION:Discuss the <b>literal</b> syntax\\nUse &amp\\; here\\n\
        Notes: https://example.com/r?id=1&notify=yes&lang=en\r\n";
    let description = |raw: &str| {
        lines(raw)
            .into_iter()
            .filter(|line| line.starts_with("DESCRIPTION") || line.starts_with("X-ALT-DESC"))
            .collect::<Vec<_>>()
    };
    let series = calendar(
        &format!(
            "DTSTART:20261214T090000Z\r\nDTEND:20261214T100000Z\r\nSUMMARY:Syntax\r\n\
             RRULE:FREQ=WEEKLY;COUNT=4\r\n{written}"
        ),
        "",
    );
    // As sync reads it, and again on the next sync.
    let before = event_of(&series);
    assert_eq!(before.description.as_deref(), Some(text));
    assert_eq!(event_of(&series).description, before.description);
    // The editor opens it as its text, not formatted.
    assert_eq!(read(&series, uid, None).html, None);

    // An edit of another field leaves it be.
    let mut edit = unchanged(&before);
    edit.summary = Some("Syntax, part 2");
    let renamed = edited(&series, &edit).unwrap();
    assert_eq!(description(&renamed), description(&series));
    assert_eq!(event_of(&renamed).description.as_deref(), Some(text));
    let categorized = apply_edited(
        &series,
        &renamed,
        uid,
        None,
        &EventEditorPatch {
            categories: Some(vec!["Work".into()]),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert_eq!(description(&categorized), description(&series));
    assert_eq!(event_of(&categorized).description.as_deref(), Some(text));

    // One occurrence renamed on its own, as a queued change is replayed on
    // a newer copy, keeps the series' description.
    let occurrence = at(2026, 12, 21, 9, 0);
    let queued = QueuedOccurrence {
        event_id: 1,
        occurrence,
        at: at(2026, 12, 15, 0, 0),
        change: Some(OccurrenceChange {
            summary: Some("Syntax, moved".into()),
            editor: Some(EventEditorPatch {
                categories: Some(vec!["Work".into()]),
                ..Default::default()
            }),
            ..Default::default()
        }),
        schedule: false,
    };
    for google in [false, true] {
        let replayed = queued.applied(&series, uid, google).unwrap();
        let own = parse_ics(&replayed)
            .into_iter()
            .find(|event| event.recurrence_id_ms == Some(occurrence))
            .unwrap();
        assert_eq!(own.summary.as_deref(), Some("Syntax, moved"));
        assert_eq!(own.description.as_deref(), Some(text));
        assert_eq!(event_of(&replayed).description.as_deref(), Some(text));
        assert!(!replayed.contains("X-ALT-DESC"), "{replayed}");
    }

    // The same text from Google reads as the HTML Google means by it.
    let google = google_calendar(
        "DTSTART:20261214T090000Z\r\n\
         DESCRIPTION:Discuss the <b>literal</b> syntax\\nUse &amp\\; here\r\n",
        "",
    );
    assert_eq!(
        event_of(&google).description.as_deref(),
        Some("Discuss the literal syntax\nUse & here")
    );
}

/// Markup typed into a description saved to a calendar Google did not
/// write is the text written, for the whole series and for one occurrence
/// with a description of its own.
#[test]
fn markup_typed_into_a_plain_description_is_kept_as_typed() {
    use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
    use crate::calendar::editor::{EventEditorPatch, apply_edited, read};
    let uid = "a@example.com";
    let typed = "Use <b>literal</b> &amp; here";
    let typed_line = "DESCRIPTION:Use <b>literal</b> &amp\\; here";
    let occurrence = at(2026, 12, 21, 9, 0);
    let series = calendar(
        "DTSTART:20261214T090000Z\r\nDTEND:20261214T100000Z\r\nSUMMARY:Syntax\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\nDESCRIPTION:Agenda\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\nRECURRENCE-ID:20261221T090000Z\r\n\
         DTSTART:20261221T090000Z\r\nDTEND:20261221T100000Z\r\nSUMMARY:Syntax\r\n\
         DESCRIPTION:Its own <i>notes</i>\r\nEND:VEVENT\r\n",
    );
    let own = |raw: &str| {
        parse_ics(raw)
            .into_iter()
            .find(|event| event.recurrence_id_ms == Some(occurrence))
            .unwrap()
    };
    assert_eq!(
        own(&series).description.as_deref(),
        Some("Its own <i>notes</i>")
    );
    let descriptions = |raw: &str| {
        lines(raw)
            .into_iter()
            .filter(|line| line.starts_with("DESCRIPTION"))
            .collect::<Vec<_>>()
    };

    // The whole series, as the event's form saves it.
    let before = event_of(&series);
    let mut edit = unchanged(&before);
    edit.description = Some(typed);
    let saved = edited(&series, &edit).unwrap();
    let saved = apply_edited(
        &series,
        &saved,
        uid,
        None,
        &EventEditorPatch {
            categories: Some(vec!["Work".into()]),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert_eq!(
        descriptions(&saved),
        [typed_line, "DESCRIPTION:Its own <i>notes</i>"]
    );
    assert_eq!(event_of(&saved).description.as_deref(), Some(typed));
    assert_eq!(read(&saved, uid, None).html, None);
    // Saved again unchanged, it stays.
    let again = edited(&saved, &unchanged(&event_of(&saved))).unwrap();
    assert_eq!(descriptions(&again), descriptions(&saved));

    // The occurrence with its own description, as its change is replayed.
    let queued = QueuedOccurrence {
        event_id: 1,
        occurrence,
        at: at(2026, 12, 15, 0, 0),
        change: Some(OccurrenceChange {
            description: Some(typed.into()),
            editor: Some(EventEditorPatch {
                categories: Some(vec!["Work".into()]),
                ..Default::default()
            }),
            ..Default::default()
        }),
        schedule: false,
    };
    let replayed = queued.applied(&series, uid, false).unwrap();
    assert_eq!(descriptions(&replayed), ["DESCRIPTION:Agenda", typed_line]);
    assert_eq!(own(&replayed).description.as_deref(), Some(typed));
    assert_eq!(event_of(&replayed).description.as_deref(), Some("Agenda"));
    assert_eq!(read(&replayed, uid, Some(occurrence)).html, None);
}

/// A calendar on Google reads its copies as Google writes them, whatever
/// PRODID they carry: sync, the editor, an unrelated edit, the write-back
/// and a replayed occurrence all take its DESCRIPTION for HTML.
#[test]
fn a_calendar_on_google_reads_its_copies_as_html_whatever_their_product() {
    use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
    use crate::calendar::editor::{EventEditorPatch, apply_edited, read, read_on};
    let uid = "a@example.com";
    // No PRODID of Google's.
    let copy = calendar(
        "DTSTART:20261214T090000Z\r\nDTEND:20261214T100000Z\r\nSUMMARY:Release\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\nDESCRIPTION:<b>Agenda</b><br>Deploy &amp\\; verify\r\n",
        "",
    );
    let html_line = "DESCRIPTION:<b>Agenda</b><br>Deploy &amp\\; verify";
    let description = |raw: &str| {
        lines(raw)
            .into_iter()
            .filter(|line| line.starts_with("DESCRIPTION") || line.starts_with("X-ALT-DESC"))
            .collect::<Vec<_>>()
    };
    // By its PRODID alone, plain text; on Google, HTML.
    assert_eq!(
        event_of(&copy).description.as_deref(),
        Some("<b>Agenda</b><br>Deploy &amp; verify")
    );
    let synced = crate::calendar::parse_ics_on(&copy, true).remove(0);
    assert_eq!(
        synced.description.as_deref(),
        Some("Agenda\nDeploy & verify")
    );
    assert_eq!(read(&copy, uid, None).html, None);
    assert!(
        read_on(&copy, uid, None, true)
            .html
            .is_some_and(|html| html.contains("<b>Agenda</b>"))
    );

    // Another field edited, with the description as the row keeps it.
    let mut edit = unchanged(&synced);
    edit.summary = Some("Release day");
    edit.google = true;
    let renamed = edited(&copy, &edit).unwrap();
    assert_eq!(description(&renamed), [html_line]);
    let categorized = apply_edited(
        &copy,
        &renamed,
        uid,
        None,
        &EventEditorPatch {
            categories: Some(vec!["Work".into()]),
            ..Default::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(description(&categorized), [html_line]);

    // Its formatting edited, it goes back as HTML in DESCRIPTION.
    let html = "<div><b>Agenda</b> now</div><div>Deploy &amp; verify</div>";
    let mut edit = unchanged(&synced);
    edit.description = Some("Agenda now\nDeploy & verify");
    edit.google = true;
    let rewritten = edited(&copy, &edit).unwrap();
    let saved = apply_edited(
        &copy,
        &rewritten,
        uid,
        None,
        &EventEditorPatch {
            html: Some(html.into()),
            ..Default::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(
        description(&saved),
        ["DESCRIPTION:<b>Agenda</b> now<br>Deploy &amp\\; verify"]
    );

    // One occurrence's change replayed keeps the series' form.
    let occurrence = at(2026, 12, 21, 9, 0);
    let html = "<div><b>Agenda</b> moved</div><div>Deploy &amp; verify</div>";
    let queued = QueuedOccurrence {
        event_id: 1,
        occurrence,
        at: at(2026, 12, 15, 0, 0),
        change: Some(OccurrenceChange {
            description: Some("Agenda moved\nDeploy & verify".into()),
            editor: Some(EventEditorPatch {
                html: Some(html.into()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        schedule: false,
    };
    let replayed = queued.applied(&copy, uid, true).unwrap();
    assert!(
        replayed.contains("DESCRIPTION:<b>Agenda</b> moved<br>Deploy &amp\\; verify\r\n"),
        "{replayed}"
    );
    assert!(!replayed.contains("X-ALT-DESC"), "{replayed}");
    let own = crate::calendar::parse_ics_on(&replayed, true)
        .into_iter()
        .find(|event| event.recurrence_id_ms == Some(occurrence))
        .unwrap();
    assert_eq!(
        own.description.as_deref(),
        Some("Agenda moved\nDeploy & verify")
    );
}

/// A date changed here that its series no longer has, as an event of its own
/// (see [`QueuedOccurrence::alone`](crate::caldav::task::QueuedOccurrence)).
#[test]
fn a_date_its_series_no_longer_has_stands_alone() {
    use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
    use crate::calendar::editor::{EventEditorPatch, read};
    let uid = "a@example.com";
    let changed = |occurrence, change| QueuedOccurrence {
        event_id: 1,
        occurrence,
        change: Some(change),
        at: at(2026, 12, 15, 0, 0),
        schedule: false,
    };
    // Mondays at 10:00 in Madrid moved to Tuesdays. The date of the 28th has
    // a text of its own, which stays with the series.
    let series = calendar(
        "DTSTART;TZID=Europe/Madrid:20261215T100000\r\n\
         DTEND;TZID=Europe/Madrid:20261215T113000\r\nSUMMARY:Release\r\n\
         RRULE:FREQ=WEEKLY\r\nEXDATE;TZID=Europe/Madrid:20261222T100000\r\n\
         LOCATION:Room 1\r\nX-NOTE:kept\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n\
         TRIGGER:-PT10M\r\nDESCRIPTION:Release\r\nEND:VALARM\r\n",
        "BEGIN:VEVENT\r\nUID:a@example.com\r\n\
         RECURRENCE-ID;TZID=Europe/Madrid:20261229T100000\r\n\
         DTSTART;TZID=Europe/Madrid:20261229T120000\r\nSUMMARY:Later\r\nEND:VEVENT\r\n",
    );
    let monday = at(2026, 12, 21, 9, 0);
    let alone = |queued: &QueuedOccurrence, raw: &str| {
        let raw = queued.alone(raw, uid, false)?;
        let events = parse_ics(&raw);
        assert_eq!(events.len(), 1, "{raw}");
        for word in ["RRULE:FREQ=WEEKLY", "EXDATE", "RECURRENCE-ID"] {
            assert!(!raw.contains(word), "{raw}");
        }
        Some((raw, events.into_iter().next().unwrap()))
    };

    // Only the time moves.
    let moved = changed(
        monday,
        OccurrenceChange {
            starts_at: Some(monday + 7_200_000),
            ..Default::default()
        },
    );
    let (raw, event) = alone(&moved, &series).unwrap();
    assert_eq!(event.starts_at_ms, monday + 7_200_000);
    assert_eq!(event.ends_at_ms, Some(monday + 7_200_000 + 5_400_000));
    assert_eq!(event.summary.as_deref(), Some("Release"));
    assert!(raw.contains("X-NOTE:kept") && raw.contains("TRIGGER:-PT10M"));

    // Texts, a length and what only the editor writes, on a date that the
    // series leaves out now.
    let left_out = at(2026, 12, 22, 9, 0);
    let written = changed(
        left_out,
        OccurrenceChange {
            summary: Some("Release party".into()),
            location: Some(String::new()),
            length: Some(3_600_000),
            editor: Some(EventEditorPatch {
                categories: Some(vec!["Fun".into()]),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let (raw, event) = alone(&written, &series).unwrap();
    assert_eq!(event.summary.as_deref(), Some("Release party"));
    assert_eq!(event.location, None);
    assert_eq!(
        (event.starts_at_ms, event.ends_at_ms),
        (left_out, Some(left_out + 3_600_000))
    );
    assert_eq!(read(&raw, uid, None).categories, ["Fun"]);

    // The series went to another time zone: the date is at the same moment.
    let elsewhere = series
        .replace("TZID=Europe/Madrid", "TZID=America/New_York")
        .replace("TZID:Europe/Madrid", "TZID:America/New_York");
    let (_, event) = alone(&moved, &elsewhere).unwrap();
    assert_eq!(event.starts_at_ms, monday + 7_200_000);

    // A whole day stays one. A series that turned into the other kind doesn't
    // say how long the date was, or on which day.
    let days = calendar(
        "DTSTART;VALUE=DATE:20261215\r\nDTEND;VALUE=DATE:20261216\r\nSUMMARY:Trip\r\n\
         RRULE:FREQ=WEEKLY\r\n",
        "",
    );
    let day = at(2026, 12, 21, 0, 0);
    let trip = changed(
        day,
        OccurrenceChange {
            summary: Some("Long trip".into()),
            whole_day: Some(true),
            ..Default::default()
        },
    );
    let (raw, event) = alone(&trip, &days).unwrap();
    assert!(event.all_day);
    assert_eq!(event.starts_at_ms, day);
    assert!(raw.contains("DTSTART;VALUE=DATE:20261221"), "{raw}");
    assert_eq!(trip.alone(&series, uid, false), None);
    assert_eq!(moved.alone(&days, uid, false), None);
    // For a change queued before that was noted, only its start can tell. One
    // at midnight UTC has a time in a series that has one, as at nine in Tokyo.
    let mut older = trip.clone();
    older.change.as_mut().unwrap().whole_day = None;
    assert_eq!(
        older.alone(&days, uid, false),
        trip.alone(&days, uid, false)
    );
    assert!(!alone(&older, &series).unwrap().1.all_day);

    // A deletion has nothing to keep, and a copy without the series nothing
    // to keep it from.
    let deleted = QueuedOccurrence {
        change: None,
        ..moved.clone()
    };
    assert_eq!(deleted.alone(&series, uid, false), None);
    assert_eq!(moved.alone(&series, "other@example.com", false), None);
}
