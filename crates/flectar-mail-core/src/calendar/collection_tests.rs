use super::*;

const LEAGUE: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n\
METHOD:PUBLISH\r\nX-WR-CALNAME:The league\\, home games\r\n\
BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
BEGIN:VEVENT\r\nUID:training@example.com\r\nDTSTAMP:20261101T080000Z\r\n\
DTSTART;TZID=Europe/Madrid:20261102T100000\r\nRRULE:FREQ=WEEKLY\r\n\
SUMMARY:Training\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:final@example.com\r\nDTSTAMP:20261101T080000Z\r\n\
DTSTART;VALUE=DATE:20270601\r\nSUMMARY:Final\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:training@example.com\r\nDTSTAMP:20261101T080000Z\r\n\
RECURRENCE-ID;TZID=Europe/Madrid:20261109T100000\r\n\
DTSTART;TZID=Europe/Madrid:20261109T120000\r\nSUMMARY:Training, later\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";

fn file(events: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n{events}END:VCALENDAR\r\n")
}

fn event(uid: &str, more: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:20270601T090000Z\r\nSUMMARY:{uid}\r\n{more}END:VEVENT\r\n"
    )
}

/// The titles of what `text` has, and how many events can't be read.
fn titles(text: &str) -> (Vec<String>, usize) {
    let file = read(text.as_bytes());
    let titles = file
        .events
        .into_iter()
        .map(|(event, _)| event.summary.unwrap_or_default())
        .collect();
    (titles, file.unreadable)
}

#[test]
fn a_file_comes_apart_into_its_events() {
    let file = read(format!("\u{feff}{LEAGUE}").as_bytes());
    let [(training, series), (last, single)] = &file.events[..] else {
        panic!("{} events", file.events.len());
    };
    assert_eq!(file.unreadable, 0);
    assert_eq!(training.summary.as_deref(), Some("Training"));
    assert_eq!(training.rrule.as_deref(), Some("FREQ=WEEKLY"));
    assert_eq!(parse_ics(series).len(), 2, "{series}");
    assert!(series.contains("BEGIN:VTIMEZONE"));
    assert_eq!(last.summary.as_deref(), Some("Final"));
    assert!(last.all_day);
    for left_out in ["VTIMEZONE", "METHOD", "X-WR-CALNAME", "Training"] {
        assert!(!single.contains(left_out), "{left_out}");
    }
}

#[test]
fn an_event_without_a_uid_keeps_the_one_made_for_it() {
    let nameless = LEAGUE.replace("UID:final@example.com\r\n", "");
    let uid = |text: &str| read(text.as_bytes()).events[1].0.uid.clone();
    assert!(!uid(&nameless).is_empty());
    let later = nameless.replace("20261101T080000Z", "20261224T080000Z");
    assert_eq!(uid(&nameless), uid(&later));
    assert_ne!(uid(&nameless), uid(&nameless.replace("Final", "Cup final")));
}

#[test]
fn a_page_is_not_a_calendar() {
    assert_eq!(titles("<!DOCTYPE html><title>Sign in</title>"), (vec![], 0));
}

/// As Google Calendar exports one: its HTML is in DESCRIPTION, and only the
/// PRODID says so.
#[test]
fn a_file_of_googles_reads_as_text() {
    let google = file(&event(
        "plan",
        "DESCRIPTION:<b>Bring</b> the plans<br>and tea\r\n",
    ));
    let description = |text: &str| {
        let file = read(text.as_bytes());
        file.events[0].0.description.clone().unwrap_or_default()
    };
    assert!(
        description(&google).contains("<b>"),
        "another's stays as it is"
    );
    let google = google.replace(
        "-//Example//EN",
        "-//Google Inc//Google Calendar 70.9054//EN",
    );
    assert_eq!(description(&google), "Bring the plans\nand tea");
}

/// As Outlook exports one: time zones by names of its own, a formatted
/// description beside the text, and quoted parameters.
#[test]
fn a_file_of_outlooks_keeps_its_times_and_descriptions() {
    let outlook = "BEGIN:VCALENDAR\r\nPRODID:-//Microsoft Corporation//Outlook 16.0 MIMEDIR//EN\r\n\
VERSION:2.0\r\nMETHOD:PUBLISH\r\nX-CALSTART:20270601T070000Z\r\nX-WR-RELCALID:{0000}\r\n\
BEGIN:VTIMEZONE\r\nTZID:W. Europe Standard Time\r\n\
BEGIN:STANDARD\r\nDTSTART:16011028T030000\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\n\
TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\n\
BEGIN:DAYLIGHT\r\nDTSTART:16010325T020000\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\n\
TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\n\
BEGIN:VEVENT\r\nCLASS:PUBLIC\r\nCREATED:20270501T080000Z\r\n\
DTSTART;TZID=\"W. Europe Standard Time\":20270601T090000\r\n\
DTEND;TZID=\"W. Europe Standard Time\":20270601T100000\r\nPRIORITY:5\r\nSEQUENCE:0\r\n\
SUMMARY;LANGUAGE=de:Besprechung\r\nDESCRIPTION:Bitte p\u{fc}nktlich\\n\r\nTRANSP:OPAQUE\r\n\
UID:040000008200E00074C5B7101A82E008\r\nX-ALT-DESC;FMTTYPE=text/html:<p>Bitte p\u{fc}nktlich</p>\r\n\
X-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\nBEGIN:VALARM\r\nTRIGGER:-PT15M\r\nACTION:DISPLAY\r\n\
DESCRIPTION:Reminder\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let file = read(outlook.as_bytes());
    let (event, copy) = &file.events[0];
    assert_eq!((file.events.len(), file.unreadable), (1, 0));
    // 9:00 in summer there is 7:00 UTC.
    assert_eq!(event.starts_at_ms, 1_811_833_200_000);
    assert_eq!(event.summary.as_deref(), Some("Besprechung"));
    assert!(event.description.as_deref().unwrap().contains("pünktlich"));
    for kept in ["W. Europe Standard Time", "X-ALT-DESC", "TRIGGER:-PT15M"] {
        assert!(copy.contains(kept), "{copy}");
    }
    assert!(!copy.contains("X-CALSTART") && !copy.contains("METHOD"));
}

#[test]
fn a_broken_event_takes_no_other_along() {
    let broken = |broken: &str| {
        let whole = file(&format!(
            "{}{broken}{}",
            event("first", ""),
            event("last", "")
        ));
        titles(&whole)
    };
    let others = |lost| (vec!["first".to_owned(), "last".to_owned()], lost);
    let bad = event("bad", "");
    assert_eq!(broken(""), others(0));
    // A date that is none, and none at all.
    assert_eq!(
        broken(&bad.replace("20270601T090000Z", "tomorrow")),
        others(1)
    );
    assert_eq!(
        broken(&bad.replace("DTSTART:20270601T090000Z\r\n", "")),
        others(1)
    );
    // It doesn't come to its end, nor does something in it.
    assert_eq!(broken(&bad.replace("END:VEVENT\r\n", "")), others(1));
    let alarm = event("bad", "BEGIN:VALARM\r\nTRIGGER:-PT5M\r\n");
    assert_eq!(broken(&alarm), others(1));
    // Neither does a time zone.
    assert_eq!(broken("BEGIN:VTIMEZONE\r\nTZID:Nowhere\r\n"), others(0));
    // The file was cut off.
    let whole = file(&format!("{}{}", event("first", ""), event("last", "")));
    let cut = whole.find("SUMMARY:last").unwrap();
    assert_eq!(titles(&whole[..cut]), (vec!["first".to_owned()], 1));
    let ended = whole.replacen("SUMMARY:last\r\nEND:VEVENT\r\n", "", 1);
    assert_eq!(titles(&ended), (vec!["first".to_owned()], 1));
}

#[test]
fn an_occurrence_that_cannot_be_read_leaves_its_series() {
    let text = LEAGUE.replace("20261109T120000", "noon");
    let file = read(text.as_bytes());
    assert_eq!((file.events.len(), file.unreadable), (2, 1));
    assert_eq!(parse_ics(&file.events[0].1).len(), 1);
    assert!(!file.events[0].1.contains("noon"));
}

/// The user may have been invited to those alone.
#[test]
fn occurrences_without_their_series_are_events_of_their_own() {
    let on = |day: &str| {
        event("series", &format!("RECURRENCE-ID:{day}T090000Z\r\n"))
            .replace("20270601", day)
            .replace("SUMMARY:series", &format!("SUMMARY:{day}"))
    };
    let text = file(&format!(
        "{}{}{}",
        on("20270601"),
        on("20270608"),
        event("other", "")
    ));
    let days = ["20270601", "20270608", "other"].map(str::to_owned);
    assert_eq!(titles(&text), (days.into(), 0));
    let file = read(text.as_bytes());
    assert_ne!(file.events[0].0.uid, file.events[1].0.uid);
    assert_eq!(parse_ics(&file.events[1].1).len(), 1);
}

/// As a folder's files put together: each event has the zone of its own
/// calendar, once, though all have one of that name.
#[test]
fn calendars_one_after_another_are_read_each_by_itself() {
    let office = |uid: &str, offset: &str, more: &str| {
        file(&format!(
            "BEGIN:VTIMEZONE\r\nTZID:Office\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
             TZOFFSETFROM:{offset}\r\nTZOFFSETTO:{offset}\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n{}",
            event(uid, more).replace(
                "DTSTART:20270601T090000Z",
                "DTSTART;TZID=Office:20270601T090000"
            )
        ))
    };
    let many: String = (0..2_000)
        .map(|n| format!("\u{feff}{}", office(&n.to_string(), "+0100", "")))
        .collect();
    let whole = read(many.as_bytes());
    assert_eq!((whole.events.len(), whole.unreadable), (2_000, 0));
    for (_, copy) in &whole.events {
        assert_eq!(copy.matches("BEGIN:VTIMEZONE").count(), 1, "{copy}");
    }

    let two = format!("{}{}", office("a", "+0100", ""), office("b", "+0500", ""));
    let hours: Vec<_> = read(two.as_bytes())
        .events
        .iter()
        .map(|(event, _)| event.starts_at_ms / 3_600_000 % 24)
        .collect();
    assert_eq!(hours, [8, 4]);

    // A series in one and its changed occurrence in another are one event,
    // and only Google's calendar has Google's HTML.
    let series = office("a", "+0100", "RRULE:FREQ=DAILY\r\nDESCRIPTION:<b>a</b>\r\n");
    let changed = office(
        "a",
        "+0100",
        "RECURRENCE-ID;TZID=Office:20270602T090000\r\n",
    );
    let google = file(&event("g", "DESCRIPTION:<b>g</b> and more\r\n")).replace(
        "-//Example//EN",
        "-//Google Inc//Google Calendar 70.9054//EN",
    );
    let read = read(format!("{series}{changed}{google}").as_bytes());
    assert_eq!((read.events.len(), read.unreadable), (2, 0));
    assert_eq!(parse_ics(&read.events[0].1).len(), 2);
    let texts = |n: usize| read.events[n].0.description.as_deref().unwrap_or_default();
    assert_eq!((texts(0), texts(1)), ("<b>a</b>", "g and more"));
}

#[test]
fn copies_that_grow_far_beyond_the_file_are_too_large() {
    let file = read(LEAGUE.as_bytes());
    let size = file.events.iter().map(|(_, copy)| copy.len()).sum();
    assert!(read_within(LEAGUE.as_bytes(), size).is_some());
    assert!(read_within(LEAGUE.as_bytes(), size - 1).is_none());
    // Nor may those be that say nothing a calendar can keep.
    let broken = LEAGUE.replace("DTSTART;", "X-START;");
    let file = read(broken.as_bytes());
    assert_eq!((file.events.len(), file.unreadable), (0, 3));
    assert!(read_within(broken.as_bytes(), 300).is_none());
}

/// It moves the dates after it too, which this app would leave.
#[test]
fn a_change_to_all_later_occurrences_counts_as_unreadable() {
    let text = LEAGUE.replace("RECURRENCE-ID;", "RECURRENCE-ID;RANGE=THISANDFUTURE;");
    let file = read(text.as_bytes());
    assert_eq!((file.events.len(), file.unreadable), (2, 1));
    assert_eq!(parse_ics(&file.events[0].1).len(), 1);
}

#[test]
fn an_event_may_start_when_1970_does() {
    let text = file(
        &event("birthday", "").replace("DTSTART:20270601T090000Z", "DTSTART;VALUE=DATE:19700101"),
    );
    assert_eq!(titles(&text), (vec!["birthday".to_owned()], 0));
}

#[test]
fn a_file_cut_off_inside_a_letter_keeps_the_others() {
    let text = file(&format!("{}{}", event("Für", ""), event("Später", "")));
    let cut = text.rfind('ä').unwrap() + 1;
    let file = read(&text.as_bytes()[..cut]);
    assert_eq!(file.events[0].0.summary.as_deref(), Some("Für"));
    assert_eq!(file.unreadable, 1);
}

#[test]
fn the_newest_of_two_versions_counts() {
    let old = event("plan", "SEQUENCE:1\r\n").replace("SUMMARY:plan", "SUMMARY:Old");
    let new = event("plan", "SEQUENCE:2\r\n").replace("SUMMARY:plan", "SUMMARY:New");
    for text in [format!("{old}{new}"), format!("{new}{old}")] {
        assert_eq!(titles(&file(&text)), (vec!["New".to_owned()], 0));
    }
}

#[test]
fn a_cancelled_event_stays_out() {
    let text = file(&format!(
        "{}{}",
        event("off", "STATUS:CANCELLED\r\n"),
        event("on", "")
    ));
    assert_eq!(titles(&text), (vec!["on".to_owned()], 0));
    // A calendar can say it for all it has.
    let off = file(&event("off", "STATUS:CONFIRMED\r\n"))
        .replace("VERSION:2.0", "VERSION:2.0\r\nMETHOD:CANCEL");
    let both = format!("{off}{}", file(&event("on", "")));
    assert_eq!(titles(&both), (vec!["on".to_owned()], 0));
}

#[test]
fn a_file_in_another_encoding_is_read() {
    let text = file(&event("a", "")).replace("SUMMARY:a", "SUMMARY:Für später");
    let told = |bytes: &[u8]| read(bytes).events[0].0.summary.clone();
    let expected = Some("Für später".to_owned());
    let old = encoding_rs::WINDOWS_1252.encode(&text).0;
    assert!(std::str::from_utf8(&old).is_err());
    assert_eq!(told(&old), expected);
    let mut wide = vec![0xff, 0xfe];
    wide.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(told(&wide), expected);
}

/// A line with a quote left open, and people in components of their own.
#[test]
fn no_one_the_file_names_is_left_however_it_is_written() {
    let text = file(&event(
        "party",
        "ORGANIZER;CN=\"Boss:mailto:boss@example.com\r\n\
         ATTENDEE;CN=Guest:mailto:guest@example.com\r\n\
         BEGIN:PARTICIPANT\r\nUID:p\r\nCALENDAR-ADDRESS:mailto:other@example.com\r\n\
         END:PARTICIPANT\r\n\
         BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT1H\r\nSUMMARY:By mail\r\nEND:VALARM\r\n\
         BEGIN:VALARM\r\nACT\u{1}ION:EMAIL\r\nTRIGGER:-PT2H\r\nSUMMARY:By mail\r\nEND:VALARM\r\n\
         BEGIN:VALARM\r\nAC\rTION:EMAIL\r\nTRIGGER:-PT3H\r\nSUMMARY:By mail\r\nEND:VALARM\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n",
    ));
    let file = read(text.as_bytes());
    let copy = &file.events[0].1;
    assert!(!copy.contains("@example.com"), "{copy}");
    assert!(!copy.contains("ACTION:EMAIL") && !copy.contains("By mail"));
    assert!(copy.contains("TRIGGER:-PT15M"));
}

/// A zone of one name with other rules keeps both events at their times.
#[test]
fn two_time_zones_of_one_name_stay_two() {
    let local = |uid: &str, zone: &str, offset: &str| {
        file(&format!(
            "BEGIN:VTIMEZONE\r\nTZID:{zone}\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
             TZOFFSETFROM:{offset}\r\nTZOFFSETTO:{offset}\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n{}",
            event(uid, "").replace(
                "DTSTART:20270601T090000Z",
                &format!("DTSTART;TZID={zone}:20270601T090000")
            )
        ))
    };
    // A calendar may have its time zones after its events.
    let zone_last = |calendar: String| {
        let (begin, rest) = calendar.split_once("BEGIN:VTIMEZONE").unwrap();
        let (zone, event) = rest.split_once("END:VTIMEZONE\r\n").unwrap();
        let event = event.replace("END:VCALENDAR\r\n", "");
        format!("{begin}{event}BEGIN:VTIMEZONE{zone}END:VTIMEZONE\r\nEND:VCALENDAR\r\n")
    };
    let starts = |zone: &str| {
        let copies = [
            local("a", zone, "+0100"),
            zone_last(local("b", zone, "+0500")),
            local("c", zone, "+0100"),
        ];
        let written = write(copies.iter().map(|copy| (copy.as_str(), false))).unwrap();
        let starts = parse_ics(&written)
            .iter()
            .map(|event| event.starts_at_ms / 3_600_000 % 24)
            .collect::<Vec<_>>();
        (starts, written.matches("BEGIN:VTIMEZONE").count(), written)
    };
    let (hours, zones, written) = starts("Office");
    assert_eq!((hours, zones), (vec![8, 4, 8], 2), "{written}");
    // A zone everyone knows is the same however a calendar writes its rules.
    assert_eq!(starts("Europe/Madrid").1, 1);
}

/// The file has one PRODID for the events of every calendar.
#[test]
fn googles_descriptions_go_out_as_text_beside_their_html() {
    let copy = file(&event("plan", "DESCRIPTION:<b>Bring</b> tea\r\n"));
    let written = write([(copy.as_str(), true)]).unwrap();
    assert!(written.contains("DESCRIPTION:Bring tea\r\n"), "{written}");
    assert!(written.contains("X-ALT-DESC;FMTTYPE=text/html:<b>Bring</b> tea"));
    let another = write([(copy.as_str(), false)]).unwrap();
    assert!(
        another.contains("DESCRIPTION:<b>Bring</b> tea"),
        "{another}"
    );
}
