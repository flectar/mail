//! A calendar file with any number of events, as an export has them, taken
//! apart into the events the calendar store keeps.

use std::collections::{HashMap, HashSet};

use sha2::{Digest, Sha256};

use super::{CalendarParts, Component, IcsEvent, line_tzid, parse_ics, property_is, split_prop};
use crate::error::{CoreError, Result};

pub(crate) struct CalendarFile {
    /// Each event with a calendar of it alone: its changed occurrences and
    /// the time zones they are in, but nothing the file says of itself.
    pub(crate) events: Vec<(IcsEvent, String)>,
}

pub(crate) fn read(text: &str) -> Result<CalendarFile> {
    let text = text.trim_start_matches('\u{feff}');
    let is_calendar = text
        .lines()
        .any(|line| line.trim_end().eq_ignore_ascii_case("BEGIN:VCALENDAR"));
    if !is_calendar {
        return Err(CoreError::Other("this isn't a calendar file".into()));
    }
    let file = CalendarParts::parse(text);
    let (zones, components): (Vec<_>, Vec<_>) = file
        .components
        .into_iter()
        .partition(|component| component.kind == "VTIMEZONE");
    let mut grouped: Vec<Vec<Component>> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for mut component in components {
        if component.kind != "VEVENT" {
            continue;
        }
        let place = *places.entry(uid(&mut component)).or_insert(grouped.len());
        if place == grouped.len() {
            grouped.push(Vec::new());
        }
        grouped[place].push(component);
    }
    let events = grouped
        .into_iter()
        .filter_map(|components| alone(components, &zones))
        .collect();
    Ok(CalendarFile { events })
}

/// The event `components` make up, and a calendar of it alone.
fn alone(components: Vec<Component>, zones: &[Component]) -> Option<(IcsEvent, String)> {
    let used: HashSet<String> = components
        .iter()
        .flat_map(|component| &component.lines)
        .filter_map(|line| line_tzid(line))
        .collect();
    let zones = zones
        .iter()
        .filter(|zone| CalendarParts::zone_id(zone).is_some_and(|id| used.contains(&id)))
        .cloned();
    let calendar = CalendarParts {
        properties: vec![
            "PRODID:-//FlectarMail//FlectarMail Calendar//EN".into(),
            "VERSION:2.0".into(),
        ],
        components: zones.chain(components).collect(),
    }
    .render();
    let mut events = parse_ics(&calendar);
    let series = events
        .iter()
        .position(|event| event.recurrence_id_ms.is_none())
        .unwrap_or(0);
    (series < events.len()).then(|| (events.swap_remove(series), calendar))
}

/// `calendar` without the guests and the organizer of its events, and
/// without the reminders that go out by mail, so that no server it goes up
/// to mails anyone.
pub(crate) fn without_people(calendar: &str) -> String {
    let mut parts = CalendarParts::parse(calendar);
    for component in &mut parts.components {
        let mut kept: Vec<String> = Vec::with_capacity(component.lines.len());
        // Where the VALARM being read begins.
        let mut alarm = None;
        for line in component.lines.drain(..) {
            if line.eq_ignore_ascii_case("BEGIN:VALARM") {
                alarm = Some(kept.len());
            }
            let ends = line.eq_ignore_ascii_case("END:VALARM");
            if alarm.is_some() || !property_is(&line, &["ATTENDEE", "ORGANIZER"]) {
                kept.push(line);
            }
            if ends && let Some(begin) = alarm.take() {
                let mails = kept[begin..].iter().any(|line| {
                    split_prop(line).is_some_and(|(key, _, value)| {
                        key == "ACTION" && value.trim().eq_ignore_ascii_case("EMAIL")
                    })
                });
                if mails {
                    kept.truncate(begin);
                }
            }
        }
        component.lines = kept;
    }
    parts.render()
}

/// The event's UID. One without it gets one made of what it says, so that it
/// has the same in the next copy of the file.
fn uid(component: &mut Component) -> String {
    let own = component.own_lines().find_map(|line| {
        let (key, _, value) = split_prop(line)?;
        (key == "UID").then(|| value.trim().to_owned())
    });
    own.unwrap_or_else(|| {
        let made = digest(component.lines.iter().map(String::as_str));
        component.lines.insert(1, format!("UID:{made}"));
        made
    })
}

/// A digest of an event's lines, the same for every copy that says the same:
/// a program may write a new DTSTAMP every time.
fn digest<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let mut digest = Sha256::new();
    for line in lines.filter(|line| !property_is(line, &["DTSTAMP"])) {
        digest.update(line);
        digest.update("\n");
    }
    format!("{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn a_file_comes_apart_into_its_events() {
        let file = read(&format!("\u{feff}{LEAGUE}")).unwrap();
        let [(training, series), (last, single)] = &file.events[..] else {
            panic!("{} events", file.events.len());
        };
        assert_eq!(training.summary.as_deref(), Some("Training"));
        assert_eq!(training.rrule.as_deref(), Some("FREQ=WEEKLY"));
        assert_eq!(super::super::parse_ics(series).len(), 2, "{series}");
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
        let uid = |text: &str| read(text).unwrap().events[1].0.uid.clone();
        assert!(!uid(&nameless).is_empty());
        let later = nameless.replace("20261101T080000Z", "20261224T080000Z");
        assert_eq!(uid(&nameless), uid(&later));
        assert_ne!(uid(&nameless), uid(&nameless.replace("Final", "Cup final")));
    }

    #[test]
    fn a_page_is_not_a_calendar() {
        assert!(read("<!DOCTYPE html><title>Sign in</title>").is_err());
    }
}
