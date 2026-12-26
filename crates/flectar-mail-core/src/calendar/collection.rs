//! A calendar file with any number of events, as an export has them, taken
//! apart into the events the calendar store keeps, and made from them.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use sha2::{Digest, Sha256};

use super::{
    CalendarParts, Component, EventKey, IcsEvent, combined, editor, escape, lone_occurrence, param,
    parse_ics, parse_lines, property_is, split_prop, taken_apart, unescape, unfold,
};

const PROD_ID: &str = "PRODID:-//FlectarMail//FlectarMail Calendar//EN";

#[derive(Debug, Default)]
pub(crate) struct CalendarFile {
    /// Each event with a calendar of it alone: its changed occurrences and
    /// the time zones they are in, without the people in it.
    pub(crate) events: Vec<(IcsEvent, String)>,
    /// How many events say nothing that a calendar can keep, such as when
    /// they are.
    pub(crate) unreadable: usize,
}

/// The events of a calendar file, in their order. One that can't be read
/// takes no other along. None when their calendars together are larger than
/// `most`, those that can't be read too: each has the time zones it names,
/// however many share one.
pub(crate) fn read_within(file: &[u8], most: usize) -> Option<CalendarFile> {
    // Without control characters every line reads the same from here on.
    // Files that were joined have their byte order marks inside.
    let text: String = crate::carddav::import::decode(file)
        .chars()
        .filter(|character| {
            matches!(character, '\n' | '\t')
                || !(character.is_control() || *character == '\u{feff}')
        })
        .collect();
    let (whole, mut unreadable) = whole_components(&text);
    let mut calendars = calendars(&whole);
    let parts = if calendars.len() > 1 {
        // Each has names for its time zones and a writer of its own.
        let calendars: Vec<String> = calendars
            .iter()
            .map(|calendar| plain_descriptions(&calendar.render(), false))
            .collect();
        CalendarParts::parse(&combined(calendars.iter().map(String::as_str))?)
    } else {
        calendars.pop().unwrap_or_default()
    };
    let mut events = Vec::new();
    let mut uids = HashSet::new();
    let (mut size, mut taken) = (0, 0);
    for (uid, copy) in taken_apart(parts) {
        let lines = copy.components.iter().flat_map(|part| &part.lines);
        taken += lines.map(String::len).sum::<usize>();
        if taken > most {
            return None;
        }
        let (copy, lost) = readable(copy);
        unreadable += lost;
        for (uid, copy) in whole_or_alone(uid, copy) {
            size += copy.len();
            if size > most {
                return None;
            }
            let event = parse_ics(&copy)
                .into_iter()
                .find(|event| event.uid == uid && event.recurrence_id_ms.is_none());
            match event {
                // The calendar doesn't show one that was cancelled.
                Some(event) if event.status.as_deref() == Some("CANCELLED") => {}
                Some(event) if uids.insert(uid) => events.push((event, copy)),
                _ => unreadable += 1,
            }
        }
    }
    Some(CalendarFile { events, unreadable })
}

#[cfg(test)]
pub(crate) fn read(file: &[u8]) -> CalendarFile {
    read_within(file, usize::MAX).unwrap()
}

/// The calendars in `text`, one after another (RFC 5545 section 3.4), with
/// what they say of themselves that tells how to read them.
fn calendars(text: &str) -> Vec<CalendarParts> {
    let mut each: Vec<String> = Vec::new();
    for line in text.split_inclusive("\r\n") {
        if each.is_empty() || line.trim().eq_ignore_ascii_case("BEGIN:VCALENDAR") {
            each.push(String::new());
        }
        if let Some(calendar) = each.last_mut() {
            calendar.push_str(line);
        }
    }
    each.iter()
        .map(|calendar| {
            let mut parts = CalendarParts::parse(calendar);
            // A calendar that calls its events off says so once for all of
            // them (RFC 5546 section 3.2.5).
            let cancels = parts.properties.iter().any(|line| {
                split_prop(line).is_some_and(|(key, _, value)| {
                    key == "METHOD" && value.trim().eq_ignore_ascii_case("CANCEL")
                })
            });
            let mut kept = [false; 3];
            parts.properties.retain(|line| {
                ["PRODID", "VERSION", "CALSCALE"]
                    .iter()
                    .position(|name| property_is(line, &[name]))
                    .is_some_and(|name| !std::mem::replace(&mut kept[name], true))
            });
            for event in &mut parts.components {
                if event.kind != "VEVENT" {
                    continue;
                }
                named(event);
                without_mail_alarms(event);
                if cancels {
                    event.lines.retain(|line| !property_is(line, &["STATUS"]));
                    event.lines.insert(1, "STATUS:CANCELLED".into());
                }
            }
            parts
        })
        .collect()
}

/// The calendar `copy` of the event `uid`, or one for each occurrence when
/// it has only those of a series (see [`lone_occurrence`]).
fn whole_or_alone(
    uid: String,
    mut copy: CalendarParts,
) -> Box<dyn Iterator<Item = (String, String)>> {
    let occurrence = |event: &Component| -> Option<Option<NaiveDate>> {
        event.own_lines().find_map(|line| {
            let (key, _, value) = split_prop(line)?;
            let day = || NaiveDate::parse_from_str(value.trim().get(..8)?, "%Y%m%d").ok();
            (key == "RECURRENCE-ID").then(day)
        })
    };
    let (events, zones): (Vec<_>, Vec<_>) = std::mem::take(&mut copy.components)
        .into_iter()
        .partition(|component| component.kind == "VEVENT");
    if events.iter().any(|event| occurrence(event).is_none()) {
        copy.components = zones.into_iter().chain(events).collect();
        return Box::new(std::iter::once((uid, copy.render())));
    }
    Box::new(events.into_iter().filter_map(move |event| {
        let id = lone_occurrence::id(&uid, occurrence(&event)??);
        copy.components = zones.iter().cloned().chain([event]).collect();
        let own = lone_occurrence::own(&copy.render(), &id);
        Some((id, own))
    }))
}

/// The calendar `text` without the components that don't come to their end,
/// and how many events were among those: a missing END would take in all
/// that follows.
fn whole_components(text: &str) -> (String, usize) {
    let mut whole = String::with_capacity(text.len());
    let mut broken = 0;
    // The component being read: its kind, where it begins in `whole`, and
    // the components open inside it.
    let mut open: Option<(String, usize, Vec<String>)> = None;
    for line in unfold(text) {
        let named = |edge: &str| {
            line.get(..edge.len())
                .filter(|start| start.eq_ignore_ascii_case(edge))
                .map(|_| line[edge.len()..].trim().to_ascii_uppercase())
        };
        let (begins, ends) = (named("BEGIN:"), named("END:"));
        // None of these is ever inside another component.
        let starts_anew = begins
            .as_deref()
            .is_some_and(|kind| matches!(kind, "VCALENDAR" | "VEVENT" | "VTIMEZONE"))
            || ends.as_deref() == Some("VCALENDAR");
        if starts_anew && let Some((kind, at, _)) = open.take() {
            whole.truncate(at);
            broken += usize::from(kind == "VEVENT");
        }
        let at = whole.len();
        whole.push_str(&line);
        whole.push_str("\r\n");
        let mut closed = false;
        if let Some((kind, begin, inside)) = &mut open {
            if let Some(begun) = begins {
                inside.push(begun);
            } else if let Some(ended) = ends {
                if inside.last() == Some(&ended) {
                    inside.pop();
                } else if ended == *kind {
                    if !inside.is_empty() {
                        whole.truncate(*begin);
                        broken += usize::from(ended == "VEVENT");
                    }
                    closed = true;
                }
            }
        } else if let Some(kind) = begins.filter(|kind| kind != "VCALENDAR") {
            open = Some((kind, at, Vec::new()));
        }
        if closed {
            open = None;
        }
    }
    if let Some((kind, at, _)) = open {
        whole.truncate(at);
        broken += usize::from(kind == "VEVENT");
    }
    (whole, broken)
}

/// The calendar `copy` of one event with each of its versions that can be
/// read, the newest where it has two of one, and how many can't be.
fn readable(copy: CalendarParts) -> (CalendarParts, usize) {
    let zones = copy.zones();
    let (events, mut components): (Vec<_>, Vec<_>) = copy
        .components
        .into_iter()
        .partition(|component| component.kind == "VEVENT");
    let mut unreadable = 0;
    let mut kept: Vec<(EventKey, Component)> = Vec::new();
    // Where in `kept` each occurrence is, by its start in the series.
    let mut places: HashMap<Option<i64>, usize> = HashMap::new();
    for event in events {
        let lines: Vec<Cow<'_, str>> = event.lines.iter().map(|line| line.into()).collect();
        let read = parse_lines(&lines, false, &zones);
        let key = match &read[..] {
            [read] if read.recurrence_id.is_some() == read.recurrence_id_ms.is_some() => {
                CalendarParts::event_key(&event, &zones).filter(|_| !moves_the_rest(&event))
            }
            _ => None,
        };
        let Some(key) = key else {
            unreadable += 1;
            continue;
        };
        match places.get(&key.recurrence_id_ms) {
            Some(&place) if key.supersedes(&kept[place].0) => kept[place] = (key, event),
            Some(_) => {}
            None => {
                places.insert(key.recurrence_id_ms, kept.len());
                kept.push((key, event));
            }
        }
    }
    components.extend(kept.into_iter().map(|(_, event)| event));
    (
        CalendarParts {
            properties: copy.properties,
            components,
        },
        unreadable,
    )
}

/// Whether `event` changes an occurrence and all that follow (RFC 5545
/// section 3.2.13), which this app would take for that one alone.
fn moves_the_rest(event: &Component) -> bool {
    event.own_lines().any(|line| {
        split_prop(line).is_some_and(|(key, params, _)| {
            key == "RECURRENCE-ID"
                && param(&params, "RANGE")
                    .is_some_and(|range| range.eq_ignore_ascii_case("THISANDFUTURE"))
        })
    })
}

/// Leaves out the reminders of `event` that go out by mail, so that no
/// server it goes up to mails anyone.
fn without_mail_alarms(event: &mut Component) {
    let mut kept: Vec<String> = Vec::with_capacity(event.lines.len());
    // Where the VALARM being read begins.
    let mut alarm = None;
    for line in event.lines.drain(..) {
        let is = |edge: &str| line.trim().eq_ignore_ascii_case(edge);
        if is("BEGIN:VALARM") {
            alarm = Some(kept.len());
        }
        let ends = is("END:VALARM");
        kept.push(line);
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
    event.lines = kept;
}

/// Gives an event without a UID one made of what it says, so that it has the
/// same in the next copy of the file.
fn named(event: &mut Component) {
    let has_uid = event.own_lines().any(|line| {
        split_prop(line).is_some_and(|(key, _, value)| key == "UID" && !value.trim().is_empty())
    });
    if !has_uid {
        let made = digest(event.lines.iter().map(String::as_str));
        event.lines.retain(|line| !property_is(line, &["UID"]));
        event.lines.insert(1, format!("UID:{made}"));
    }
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

/// One calendar file of the events `copies`, each with whether it is from a
/// calendar on Google. None without any.
pub(crate) fn write<'a>(copies: impl IntoIterator<Item = (&'a str, bool)>) -> Option<String> {
    let copies: Vec<String> = copies
        .into_iter()
        .map(|(copy, on_google)| plain_descriptions(copy, on_google))
        .collect();
    combined(copies.iter().map(String::as_str))
}

/// The calendar `copy` as this app writes one: where Google has HTML in
/// DESCRIPTION, that has the text, and the HTML stands beside it. The file
/// has events from more than one calendar under one PRODID.
fn plain_descriptions(copy: &str, on_google: bool) -> String {
    let mut parts = CalendarParts::parse(copy);
    let google = parts.holds_google_html(on_google);
    parts.properties = vec![PROD_ID.into(), "VERSION:2.0".into()];
    for event in &mut parts.components {
        if !google || event.kind != "VEVENT" || editor::has_alternative(event) {
            continue;
        }
        let html = event.own_lines().find_map(|line| {
            let (key, _, value) = split_prop(line)?;
            (key == "DESCRIPTION").then(|| (line.to_owned(), unescape(value.trim())))
        });
        let Some((line, html)) = html.filter(|(_, value)| crate::mime::description_is_html(value))
        else {
            continue;
        };
        let text = super::description_text(html.clone(), true);
        if let Some(at) = event.lines.iter().position(|had| *had == line) {
            let html = super::raw_breaks_as_html(&html);
            event.lines[at] = format!("DESCRIPTION:{}", escape(&text));
            event.lines.insert(
                at + 1,
                format!("X-ALT-DESC;FMTTYPE=text/html:{}", escape(&html)),
            );
        }
    }
    parts.render()
}

#[cfg(test)]
#[path = "collection_tests.rs"]
mod tests;
