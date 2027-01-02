//! A calendar published as a file, taken apart into the events the calendar
//! store keeps. The file comes from the web, so how much it may leave here
//! has a limit.

use std::collections::{BTreeSet, HashMap, hash_map::Entry};
use std::sync::LazyLock;

use sha2::{Digest, Sha256};

use super::{
    CalendarParts, Component, EventKey, IcsEvent, line_tzid, parse_duration, parse_ics,
    property_is, split_prop, unescape,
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
    /// What a subscription knows each of `events` by, in their order.
    pub(crate) keys: Vec<String>,
}

/// Keep the published UID and the start together even if the rendered UID
/// changes. Neither unfolded property can contain a literal line break.
fn resource(uid: &str, start: &str) -> String {
    format!("{uid}\n{start}")
}

/// The start that the property `name` of `component` gives, with the time zone
/// it is in: the same hour in another zone is another start.
fn start_of(component: &Component, name: &str) -> Option<String> {
    component.own_lines().find_map(|line| {
        let (key, _, value) = split_prop(line)?;
        (key == name).then(|| in_zone(value.trim(), line_tzid(line).as_deref()))
    })
}

/// `text`, which ends in a start, with the `zone` of that after it. Dates and
/// times in UTC are the same in every zone.
fn in_zone(text: &str, zone: Option<&str>) -> String {
    static LOCAL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?:\A|\n)[0-9]{8}T[0-9]{6}\z").unwrap());
    match zone {
        Some(zone) if LOCAL.is_match(text) => format!("{text}\n{zone}"),
        _ => text.to_owned(),
    }
}

/// The key of a stored event, given one that may be from before the time zone
/// was part of it. Its `copy` still says which one that is. The copy of a lone
/// occurrence has only the zone it starts in, which is that of its series
/// unless someone moved it to another.
pub(crate) fn zoned_key(key: &str, copy: &str) -> String {
    let parts = CalendarParts::parse(copy);
    let zone = parts
        .components
        .iter()
        .find(|component| component.kind == "VEVENT")
        .and_then(|event| {
            let start = event
                .own_lines()
                .find(|line| property_is(line, &["DTSTART"]))?;
            line_tzid(start)
        });
    in_zone(key, zone.as_deref())
}

/// Only an unshared master still has its published UID in the rendered copy.
pub(crate) fn single(key: &str, uid: &str) -> bool {
    key.strip_prefix(uid)
        .is_some_and(|rest| rest.starts_with('\n'))
}

/// Older subscriptions used the rendered UID as their key. A final date can
/// be literal, a shared master's DTSTART or a detached occurrence's original
/// RECURRENCE-ID, even after it moved. Reject ambiguous rows without trying
/// to recover the published UID from them.
pub(crate) fn legacy_key(uid: &str, copy: &str) -> Option<String> {
    static DATED: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"/[0-9]{8}(?:T[0-9]{6}Z?)?\z").unwrap());
    if DATED.is_match(uid) {
        return None;
    }
    let parts = CalendarParts::parse(copy);
    let master = parts.components.iter().find(|c| c.kind == "VEVENT")?;
    let start = start_of(master, "DTSTART")?;
    Some(resource(uid, &start))
}

pub(crate) fn read(text: &str) -> Result<CalendarFile> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let begins = |line: &str| line.eq_ignore_ascii_case("BEGIN:VCALENDAR");
    if !lines.next().is_some_and(begins) {
        return Err(CoreError::NotACalendar);
    }
    // The events after a break would count as taken out of the calendar.
    let whole = lines
        .rev()
        .find(|line| begins(line) || line.eq_ignore_ascii_case("END:VCALENDAR"))
        .is_some_and(|line| !begins(line));
    if !whole {
        return Err(CoreError::CalendarBreaksOff);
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
    let zone = value(&["X-WR-TIMEZONE"]).filter(|zone| {
        jiff::tz::db().get(zone).is_ok() || file.zones().contains_key(zone.as_str())
    });
    let mut zones: HashMap<String, Component> = HashMap::new();
    let mut occurrences: Vec<(String, Component)> = Vec::new();
    let mut masters: Vec<(String, String, Component)> = Vec::new();
    let mut starts: HashMap<String, BTreeSet<String>> = HashMap::new();
    for mut component in file.components {
        match component.kind.as_str() {
            "VTIMEZONE" => {
                if let Some(id) = CalendarParts::zone_id(&component) {
                    zones.insert(id, component);
                }
            }
            "VEVENT" => {
                let uid = uid(&mut component);
                if let Some(zone) = &zone {
                    place_in(&mut component, zone);
                }
                if own_value(&component, "RECURRENCE-ID").is_some() {
                    occurrences.push((uid, component));
                    continue;
                }
                let start = start_of(&component, "DTSTART").unwrap_or_default();
                starts.entry(uid.clone()).or_default().insert(start.clone());
                masters.push((uid, start, component));
            }
            _ => {}
        }
    }
    let mut events = Events::default();
    // Where the occurrences with a UID belong.
    let mut series: HashMap<String, (usize, String)> = HashMap::new();
    for (uid, start, mut component) in masters {
        // Some files give several events the same UID. Then each goes by its
        // start too, the first as well, so that it stays the same event when
        // another leaves the file.
        let shared = starts[&uid].len() > 1;
        let key = resource(&uid, &start);
        let own = if shared {
            // Reserve all published UIDs before assigning any generated one.
            let own = events.free_uid(&uid, &start, &key, |own| starts.contains_key(own));
            set_uid(&mut component, &own);
            own
        } else {
            uid.clone()
        };
        let repeats = ["RRULE", "RDATE"]
            .iter()
            .any(|name| own_value(&component, name).is_some());
        let place = events.put(own.clone(), key, component);
        if repeats || !shared {
            series.entry(uid).or_insert((place, own));
        }
    }
    for (uid, mut occurrence) in occurrences {
        match series.get(&uid) {
            Some((place, own)) => {
                if *own != uid {
                    set_uid(&mut occurrence, own);
                }
                events.grouped[*place].push(occurrence);
            }
            None => {
                let (own, key) = stand_alone(&mut occurrence, &uid, &events);
                events.put(own, key, occurrence);
            }
        }
    }
    let Events { grouped, keys, .. } = events;
    if grouped.len() > MAX_EVENTS {
        return Err(CoreError::CalendarTooLarge);
    }
    let mut copies = Vec::with_capacity(grouped.len());
    let mut bytes = 0;
    for components in grouped {
        let copy = calendar_of(components, &zones, &prod_id);
        bytes += copy.len();
        if bytes > MAX_COPIES_BYTES {
            return Err(CoreError::CalendarTooLarge);
        }
        copies.push(copy);
    }
    let (events, keys) = copies
        .into_iter()
        .zip(keys)
        .filter_map(|(copy, key)| {
            let mut parsed = parse_ics(&copy);
            let series = parsed
                .iter()
                .position(|event| event.recurrence_id_ms.is_none())?;
            Some(((parsed.swap_remove(series), copy), key))
        })
        .unzip();
    Ok(CalendarFile {
        name,
        refresh_ms,
        events,
        keys,
    })
}

/// The events of a file, each with its changed occurrences after it.
#[derive(Default)]
struct Events {
    grouped: Vec<Vec<Component>>,
    /// The key of each, in the same order.
    keys: Vec<String>,
    /// Where the event with a UID is.
    places: HashMap<String, usize>,
}

impl Events {
    /// Whether the event `uid` is here and known by another key than `key`.
    fn is_another(&self, uid: &str, key: &str) -> bool {
        self.places
            .get(uid)
            .is_some_and(|&place| self.keys[place] != key)
    }

    /// A UID for the event known by `key`, of the published `uid` and its
    /// `start`. The time zone is only in it when another event starts at the
    /// same hour: a file can have any number of those, so that trying one UID
    /// after another could take forever.
    fn free_uid(
        &self,
        uid: &str,
        start: &str,
        key: &str,
        reserved: impl Fn(&str) -> bool,
    ) -> String {
        let (written, zone) = start.split_once('\n').unwrap_or((start, ""));
        let mut own = format!("{uid}/{written}");
        while reserved(&own) {
            own.push('#');
        }
        if !zone.is_empty() && self.is_another(&own, key) {
            own = format!("{own}/{zone}");
        }
        while reserved(&own) || self.is_another(&own, key) {
            own.push('#');
        }
        own
    }

    /// Put the event `uid`, known by `key`, where it goes, which is returned.
    /// Of two versions of it, the newer stays.
    fn put(&mut self, uid: String, key: String, event: Component) -> usize {
        match self.places.entry(uid) {
            Entry::Vacant(place) => {
                self.grouped.push(vec![event]);
                self.keys.push(key);
                *place.insert(self.grouped.len() - 1)
            }
            Entry::Occupied(place) => {
                let there = &mut self.grouped[*place.get()];
                if !version(&there[0]).supersedes(&version(&event)) {
                    *there = vec![event];
                }
                *place.get()
            }
        }
    }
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
/// has the same in the next copy of the file. No event may have several
/// (RFC 5545 section 3.6.1), so only the first stays, and the event can't pass
/// for another one.
fn uid(component: &mut Component) -> String {
    let uids: Vec<String> = component
        .own_lines()
        .filter_map(split_prop)
        .filter(|(key, _, _)| key == "UID")
        .map(|(_, _, value)| value.trim().to_owned())
        .collect();
    let Some(uid) = uids.iter().find(|uid| !uid.is_empty()).or(uids.first()) else {
        let made = digest(component.lines.iter().map(String::as_str));
        component.lines.insert(1, format!("UID:{made}"));
        return made;
    };
    if uids.len() > 1 {
        set_uid(component, uid);
    }
    uid.clone()
}

/// Makes an occurrence of a series that isn't in the file, as when someone
/// was invited to it alone, an event of its own beside `events`, whose UID and
/// key it returns.
fn stand_alone(occurrence: &mut Component, series: &str, events: &Events) -> (String, String) {
    let start = start_of(occurrence, "RECURRENCE-ID").unwrap_or_default();
    occurrence
        .lines
        .retain(|line| !property_is(line, &["RECURRENCE-ID"]));
    // A master may already have the proposed UID. Versions of this same
    // occurrence still go together, even when its rendered UID must change.
    let key = format!("\noccurrence\n{series}\n{start}");
    let uid = events.free_uid(series, &start, &key, |_| false);
    set_uid(occurrence, &uid);
    (uid, key)
}

fn set_uid(component: &mut Component, uid: &str) {
    component.lines.retain(|line| !property_is(line, &["UID"]));
    component.lines.insert(1, format!("UID:{uid}"));
}

/// Which version of its event a component is. The time zones of the file only
/// matter for which occurrence it changes.
fn version(component: &Component) -> EventKey {
    CalendarParts::event_key(component, &HashMap::new()).unwrap_or_default()
}

/// Give the times that name no time zone the one the file says it is in
/// (X-WR-TIMEZONE). Without it they would be at the same hour wherever the
/// calendar is read (RFC 5545 section 3.3.5), which the start of a game isn't.
fn place_in(component: &mut Component, zone: &str) {
    let times = ["DTSTART", "DTEND", "RECURRENCE-ID", "EXDATE", "RDATE"];
    let mut depth = 0usize;
    for line in &mut component.lines {
        let Some((name, _, value)) = split_prop(line) else {
            continue;
        };
        match name.as_str() {
            "BEGIN" => depth += 1,
            "END" => depth = depth.saturating_sub(1),
            name if depth == 1
                && times.contains(&name)
                && value.contains('T')
                && !value.contains('Z')
                && line_tzid(line).is_none() =>
            {
                line.insert_str(name.len(), &format!(";TZID={zone}"));
            }
            _ => {}
        }
    }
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
        let occurrence = |day: u32, sequence: u32, summary: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:board@league.example\r\nSEQUENCE:{sequence}\r\n\
                 RECURRENCE-ID:202611{day}T100000Z\r\nDTSTART:202611{day}T110000Z\r\n\
                 SUMMARY:{summary}\r\nEND:VEVENT\r\n"
            )
        };
        // The first is there twice, the newer version before the older.
        let file = read(&format!(
            "BEGIN:VCALENDAR\r\n{}{}{}END:VCALENDAR\r\n",
            occurrence(10, 2, "Board 10"),
            occurrence(10, 1, "Board, planned"),
            occurrence(17, 0, "Board 17")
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
        for page in [page.to_owned(), format!("{page}<pre>\r\n{LEAGUE}</pre>")] {
            assert!(matches!(read(&page), Err(CoreError::NotACalendar)));
        }
    }

    #[test]
    fn a_calendar_may_be_empty_but_not_break_off() {
        let empty = read("\r\nBEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n").unwrap();
        assert!(empty.events.is_empty());
        let end = LEAGUE.rfind("END:VCALENDAR").unwrap();
        for broken in [&LEAGUE[..end], &LEAGUE[..end - 30]] {
            assert!(matches!(read(broken), Err(CoreError::CalendarBreaksOff)));
        }
        // Two calendars in a file are one here.
        assert!(read(&format!("{LEAGUE}{LEAGUE}")).is_ok());
        assert!(read(&format!("{LEAGUE}{}", &LEAGUE[..end])).is_err());
    }

    #[test]
    fn events_with_one_uid_are_told_apart_by_their_start() {
        let event = |start: &str, sequence: u32, summary: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:game\r\nDTSTART:{start}\r\nSEQUENCE:{sequence}\r\n\
                 SUMMARY:{summary}\r\nEND:VEVENT\r\n"
            )
        };
        let file = read(&format!(
            "BEGIN:VCALENDAR\r\n{}{}{}{}{}END:VCALENDAR\r\n",
            event("20270601T180000Z", 1, "First"),
            event("20270608T180000Z", 0, "Second"),
            event("20270601T180000Z", 2, "First, at home"),
            event("20270601T180000Z", 0, "First, planned"),
            event("20270608T180000Z", 1, "Second, away"),
        ))
        .unwrap();
        let events: Vec<_> = file
            .events
            .iter()
            .map(|(event, _)| (event.uid.as_str(), event.summary.as_deref().unwrap()))
            .collect();
        assert_eq!(
            events,
            [
                ("game/20270601T180000Z", "First, at home"),
                ("game/20270608T180000Z", "Second, away")
            ]
        );
        // The others stay who they are when the first is over.
        let uids = |events: &[String]| {
            let text = format!("BEGIN:VCALENDAR\r\n{}END:VCALENDAR\r\n", events.concat());
            let file = read(&text).unwrap();
            let uids = file.events.into_iter().map(|(event, _)| event.uid);
            uids.collect::<Vec<_>>()
        };
        let games = [
            event("20270601T180000Z", 0, "First"),
            event("20270608T180000Z", 0, "Second"),
            event("20270615T180000Z", 0, "Third"),
        ];
        assert_eq!(uids(&games)[1..], uids(&games[1..]));
    }

    #[test]
    fn an_occurrence_goes_to_the_series_among_events_with_its_uid() {
        let text = LEAGUE.replace("UID:final@league.example", "UID:training@league.example");
        let file = read(&text).unwrap();
        let [(training, series), (last, _)] = &file.events[..] else {
            panic!("{} events", file.events.len());
        };
        assert_eq!(training.uid, "training@league.example/20261102T100000");
        assert_eq!(last.uid, "training@league.example/20270601");
        let versions = parse_ics(series);
        assert_eq!(versions.len(), 2, "{series}");
        assert!(versions.iter().all(|version| version.uid == training.uid));
    }

    #[test]
    fn times_without_a_zone_are_in_that_of_the_file() {
        let file = |zone: &str| {
            let text = format!(
                "BEGIN:VCALENDAR\r\nX-WR-TIMEZONE:{zone}\r\nBEGIN:VEVENT\r\nUID:a\r\n\
                 DTSTART:20270601T180000\r\nDTEND:20270601T180000Z\r\nRRULE:FREQ=DAILY\r\n\
                 EXDATE:20270602T180000,20270603T180000\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\n\
                 UID:b\r\nDTSTART;VALUE=DATE:20270601\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            read(&text).unwrap().events
        };
        let events = file("Asia/Tokyo");
        let (event, copy) = &events[0];
        let start = super::super::parse_dt("20270601T090000Z").unwrap().0;
        assert_eq!(event.starts_at_ms, start);
        assert!(copy.contains("EXDATE;TZID=Asia/Tokyo:20270602T180000,20270603T180000"));
        assert!(copy.contains("DTEND:20270601T180000Z"));
        assert!(events[1].1.contains("DTSTART;VALUE=DATE:20270601"));
        assert!(!file("Nowhere/At all")[0].1.contains("TZID"));
    }

    #[test]
    fn many_events_at_one_hour_take_no_longer_to_tell_apart() {
        for start in ["DTSTART", "DTSTART:20270601T180000Z\r\nRECURRENCE-ID"] {
            let text: String = (0..MAX_EVENTS)
                .map(|zone| {
                    format!(
                        "BEGIN:VEVENT\r\nUID:game\r\n{start};TZID=Zone/{zone}:20270601T180000\r\n\
                         END:VEVENT\r\n"
                    )
                })
                .collect();
            let file = read(&format!("BEGIN:VCALENDAR\r\n{text}END:VCALENDAR\r\n")).unwrap();
            let uids: BTreeSet<_> = file.events.iter().map(|(event, _)| &event.uid).collect();
            assert_eq!(uids.len(), MAX_EVENTS);
            let longest = uids.iter().map(|uid| uid.len()).max().unwrap();
            assert!(longest < 50, "{longest}");
        }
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
            assert!(matches!(read(&text), Err(CoreError::CalendarTooLarge)));
        }
    }
}
