//! A calendar file with any number of events, as an export has them, taken
//! apart into the events the calendar store keeps, and made from them.

use sha2::{Digest, Sha256};

use super::{
    CalendarParts, Component, EventKey, IcsEvent, combined, editor, escape, parse_ics, property_is,
    split_prop, taken_apart, unescape, unfold,
};

const PROD_ID: &str = "PRODID:-//FlectarMail//FlectarMail Calendar//EN";

#[derive(Debug, Default)]
pub(crate) struct CalendarFile {
    /// Each event with a calendar of it alone: its changed occurrences and
    /// the time zones they are in, without the people in it.
    pub(crate) events: Vec<(IcsEvent, String)>,
    /// How many events say nothing that a calendar can keep, such as when
    /// they are, or are only an occurrence of a series the file doesn't have.
    pub(crate) unreadable: usize,
}

/// The events of a calendar file, in their order. One that can't be read
/// takes no other along.
pub(crate) fn read(file: &[u8]) -> CalendarFile {
    let text = crate::carddav::import::decode(file);
    let (whole, mut unreadable) = whole_components(text.trim_start_matches('\u{feff}'));
    let mut parts = CalendarParts::parse(&whole);
    // What the file says of itself is no event's, but its PRODID tells how
    // to read them.
    let mut kept = [false; 3];
    parts.properties.retain(|line| {
        ["PRODID", "VERSION", "CALSCALE"]
            .iter()
            .position(|name| property_is(line, &[name]))
            .is_some_and(|name| !std::mem::replace(&mut kept[name], true))
    });
    for component in &mut parts.components {
        if component.kind == "VEVENT" {
            named(component);
            without_mail_alarms(component);
        }
    }
    let mut events = Vec::new();
    for (uid, copy) in taken_apart(parts) {
        let (copy, lost) = readable(copy);
        unreadable += lost;
        let copy = copy.render();
        let event = parse_ics(&copy)
            .into_iter()
            .find(|event| event.uid == uid && event.recurrence_id_ms.is_none());
        match event {
            // The calendar doesn't show one that was cancelled.
            Some(event) if event.status.as_deref() == Some("CANCELLED") => {}
            Some(event) => events.push((event, copy)),
            None => unreadable += parse_ics(&copy).len(),
        }
    }
    CalendarFile { events, unreadable }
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
    let mut alone = CalendarParts {
        properties: copy.properties.clone(),
        components: components.clone(),
    };
    let mut unreadable = 0;
    let mut kept: Vec<(EventKey, Component)> = Vec::new();
    for event in events {
        alone.components.push(event);
        let read = parse_ics(&alone.render());
        let (Some(event), [read]) = (alone.components.pop(), &read[..]) else {
            unreadable += 1;
            continue;
        };
        let Some(key) = CalendarParts::event_key(&event, &zones)
            .filter(|_| read.recurrence_id.is_some() == read.recurrence_id_ms.is_some())
        else {
            unreadable += 1;
            continue;
        };
        match kept
            .iter_mut()
            .find(|(had, _)| had.recurrence_id_ms == key.recurrence_id_ms)
        {
            Some(had) if key.supersedes(&had.0) => *had = (key, event),
            Some(_) => {}
            None => kept.push((key, event)),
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
