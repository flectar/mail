//! A calendar published as a file, taken apart into the events the calendar
//! store keeps. The file comes from the web, so how much it may leave here
//! has a limit.

use std::collections::{BTreeSet, HashMap, hash_map::Entry};

use sha2::{Digest, Sha256};

use super::{
    CalendarParts, Component, IcsEvent, line_tzid, parse_duration, parse_ics, property_is,
    split_prop, unescape,
};
use crate::error::{CoreError, Result};

const MAX_EVENTS: usize = 20_000;
/// What the copies of the events may take together. Each copy repeats the
/// time zones its event uses, so a short file can grow to any size.
const MAX_COPIES_BYTES: usize = 64 * 1024 * 1024;

pub(crate) struct CalendarFile {
    /// What the file calls itself (RFC 7986 section 5.1, or X-WR-CALNAME).
    pub(crate) name: Option<String>,
    /// How long it asks to be left before it is read again (RFC 7986 section
    /// 5.7, or the X-PUBLISHED-TTL of Outlook and older programs), in ms.
    pub(crate) refresh_ms: Option<i64>,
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
        return Err(CoreError::NotACalendar);
    }
    let file = CalendarParts::parse(text);
    let value = |names: &[&str]| {
        names.iter().find_map(|name| {
            file.properties.iter().find_map(|line| {
                let (key, _, value) = split_prop(line)?;
                (key == *name && !value.trim().is_empty()).then(|| value.trim().to_owned())
            })
        })
    };
    let name = value(&["NAME", "X-WR-CALNAME"]).map(|name| unescape(&name));
    let refresh_ms = value(&["REFRESH-INTERVAL", "X-PUBLISHED-TTL"])
        .and_then(|interval| parse_duration(&interval));
    // Whether descriptions are HTML goes by who wrote the file.
    let prod_id =
        value(&["PRODID"]).unwrap_or_else(|| "-//FlectarMail//FlectarMail Calendar//EN".to_owned());
    let mut zones: HashMap<String, Component> = HashMap::new();
    let mut occurrences: Vec<(String, Component)> = Vec::new();
    let mut grouped: Vec<Vec<Component>> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for mut component in file.components {
        match component.kind.as_str() {
            "VTIMEZONE" => {
                if let Some(id) = CalendarParts::zone_id(&component) {
                    zones.insert(id, component);
                }
            }
            "VEVENT" => {
                let uid = uid(&mut component);
                if own_value(&component, "RECURRENCE-ID").is_some() {
                    occurrences.push((uid, component));
                } else if let Entry::Vacant(place) = places.entry(uid) {
                    place.insert(grouped.len());
                    grouped.push(vec![component]);
                }
            }
            _ => {}
        }
    }
    for (uid, mut occurrence) in occurrences {
        match places.get(&uid) {
            Some(&place) => grouped[place].push(occurrence),
            None => {
                stand_alone(&mut occurrence, &uid);
                grouped.push(vec![occurrence]);
            }
        }
    }
    if grouped.len() > MAX_EVENTS {
        return Err(too_large());
    }
    let mut copies = Vec::with_capacity(grouped.len());
    let mut bytes = 0;
    for components in grouped {
        let copy = calendar_of(components, &zones, &prod_id);
        bytes += copy.len();
        if bytes > MAX_COPIES_BYTES {
            return Err(too_large());
        }
        copies.push(copy);
    }
    let events = copies
        .into_iter()
        .filter_map(|copy| {
            let mut parsed = parse_ics(&copy);
            let series = parsed
                .iter()
                .position(|event| event.recurrence_id_ms.is_none())?;
            Some((parsed.swap_remove(series), copy))
        })
        .collect();
    Ok(CalendarFile {
        name,
        refresh_ms,
        events,
    })
}

pub(crate) fn too_large() -> CoreError {
    CoreError::Other("the calendar is too large".into())
}

/// A calendar of the one event that `components` make up.
fn calendar_of(
    components: Vec<Component>,
    zones: &HashMap<String, Component>,
    prod_id: &str,
) -> String {
    // In order, so that the same event always reads the same.
    let used: BTreeSet<String> = components
        .iter()
        .flat_map(|component| &component.lines)
        .filter_map(|line| line_tzid(line))
        .collect();
    let zones = used.iter().filter_map(|id| zones.get(id)).cloned();
    CalendarParts {
        properties: vec![format!("PRODID:{prod_id}"), "VERSION:2.0".into()],
        components: zones.chain(components).collect(),
    }
    .render()
}

fn own_value(component: &Component, name: &str) -> Option<String> {
    component.own_lines().find_map(|line| {
        let (key, _, value) = split_prop(line)?;
        (key == name).then(|| value.trim().to_owned())
    })
}

/// The event's UID. One without it gets one made of what it says, so that it
/// has the same in the next copy of the file.
fn uid(component: &mut Component) -> String {
    own_value(component, "UID").unwrap_or_else(|| {
        let made = digest(component.lines.iter().map(String::as_str));
        component.lines.insert(1, format!("UID:{made}"));
        made
    })
}

/// Makes an occurrence of a series that isn't in the file, as when someone
/// was invited to it alone, an event of its own.
fn stand_alone(occurrence: &mut Component, series: &str) {
    let Some(start) = own_value(occurrence, "RECURRENCE-ID") else {
        return;
    };
    occurrence
        .lines
        .retain(|line| !property_is(line, &["UID", "RECURRENCE-ID"]));
    occurrence.lines.insert(1, format!("UID:{series}/{start}"));
}

/// A digest of an event's lines, the same for every copy that says the same:
/// a server may write a new DTSTAMP every time.
pub(crate) fn digest<'a>(lines: impl Iterator<Item = &'a str>) -> String {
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
METHOD:PUBLISH\r\nX-WR-CALNAME:The league\\, home games\r\nX-PUBLISHED-TTL:PT1H\r\n\
BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
BEGIN:VEVENT\r\nUID:training@league.example\r\nDTSTAMP:20261101T080000Z\r\n\
DTSTART;TZID=Europe/Madrid:20261102T100000\r\nRRULE:FREQ=WEEKLY\r\n\
SUMMARY:Training\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:final@league.example\r\nDTSTAMP:20261101T080000Z\r\n\
DTSTART;VALUE=DATE:20270601\r\nSUMMARY:Final\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:training@league.example\r\nDTSTAMP:20261101T080000Z\r\n\
RECURRENCE-ID;TZID=Europe/Madrid:20261109T100000\r\n\
DTSTART;TZID=Europe/Madrid:20261109T120000\r\nSUMMARY:Training, later\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn a_file_comes_apart_into_its_events() {
        let file = read(&format!("\u{feff}{LEAGUE}")).unwrap();
        assert_eq!(file.name.as_deref(), Some("The league, home games"));
        let [(training, series), (last, single)] = &file.events[..] else {
            panic!("{} events", file.events.len());
        };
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
    fn a_file_says_how_often_to_read_it() {
        let hour = 3_600_000;
        assert_eq!(read(LEAGUE).unwrap().refresh_ms, Some(hour));
        // The property of the standard goes before the older one.
        let both = LEAGUE.replace(
            "END:VTIMEZONE\r\n",
            "END:VTIMEZONE\r\nREFRESH-INTERVAL;VALUE=DURATION:P1D\r\n",
        );
        assert_eq!(read(&both).unwrap().refresh_ms, Some(24 * hour));
        let neither = LEAGUE.replace("PT1H", "often");
        assert_eq!(read(&neither).unwrap().refresh_ms, None);
    }

    #[test]
    fn an_event_without_a_uid_keeps_the_one_made_for_it() {
        let nameless = LEAGUE.replace("UID:final@league.example\r\n", "");
        let uid = |text: &str| read(text).unwrap().events[1].0.uid.clone();
        assert!(!uid(&nameless).is_empty());
        let later = nameless.replace("20261101T080000Z", "20261224T080000Z");
        assert_eq!(uid(&nameless), uid(&later));
        assert_ne!(uid(&nameless), uid(&nameless.replace("Final", "Cup final")));
    }

    /// As the calendar of someone who was invited to two meetings of a
    /// series, but not to the series.
    #[test]
    fn occurrences_without_their_series_are_events_of_their_own() {
        let occurrence = |day: u32| {
            format!(
                "BEGIN:VEVENT\r\nUID:board@league.example\r\n\
                 RECURRENCE-ID:202611{day}T100000Z\r\nDTSTART:202611{day}T110000Z\r\n\
                 SUMMARY:Board {day}\r\nEND:VEVENT\r\n"
            )
        };
        let file = read(&format!(
            "BEGIN:VCALENDAR\r\n{}{}END:VCALENDAR\r\n",
            occurrence(10),
            occurrence(17)
        ))
        .unwrap();
        let summaries: Vec<_> = file
            .events
            .iter()
            .map(|(event, _)| event.summary.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(summaries, ["Board 10", "Board 17"]);
        assert_ne!(file.events[0].0.uid, file.events[1].0.uid);
    }

    #[test]
    fn a_page_is_not_a_calendar() {
        let page = "<!DOCTYPE html><title>Sign in</title>";
        assert!(matches!(read(page), Err(CoreError::NotACalendar)));
    }

    #[test]
    fn what_a_file_leaves_here_has_a_limit() {
        let event = |index: usize, zone: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:{index}\r\nDTSTART{zone}:20261102T100000\r\nEND:VEVENT\r\n"
            )
        };
        let many: String = (0..=MAX_EVENTS).map(|index| event(index, "")).collect();
        let many = format!("BEGIN:VCALENDAR\r\n{many}END:VCALENDAR\r\n");
        // Each event would take a copy of the large time zone.
        let repeated: String = (0..200).map(|index| event(index, ";TZID=Large")).collect();
        let repeated = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Large\r\n{}END:VTIMEZONE\r\n\
             {repeated}END:VCALENDAR\r\n",
            "X-FILLER:0123456789012345678901234567890123456789\r\n".repeat(10_000)
        );
        for text in [many, repeated] {
            assert_eq!(
                read(&text).err().map(|error| error.to_string()),
                Some(too_large().to_string())
            );
        }
    }
}
