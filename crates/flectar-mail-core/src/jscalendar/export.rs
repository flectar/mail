//! JSCalendar to iCalendar (section 3 of the mapping).
//!
//! A member converts to its iCalendar property only when the importer reads
//! the same value back from it. What can't convert that way travels in a
//! JSPROP line (section 4.2.5), which sets a member only where the import
//! leaves it unset, so no property may give a member a value of its own.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};

use jiff::civil::{DateTime, Time};
use jiff::tz::TimeZone;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value};

use super::ical::{self, Component};
use super::jcal;
use super::time::{self, Clock, Duration};
use super::{
    Error, Event, PRODID, from_icalendar, normalize, normalize_main, occurrence_base,
    patchable_in_override, uuid5,
};
use crate::carddav::vcard::unescape;
use crate::jsconvert::line::{Line, Param, text};
use crate::jsconvert::{is_id, patch};

/// Converts an event to the iCalendar object that [`from_icalendar`] reads
/// back as the same event: its VEVENT, a VEVENT for each override that
/// changes its occurrence, and the VTIMEZONEs these name. Fails for an
/// object that is no Event, and for an event without a uid or a start,
/// which every VEVENT needs.
pub fn to_icalendar(event: &Event) -> Result<String, Error> {
    if event
        .get("@type")
        .is_some_and(|kind| kind.as_str() != Some("Event"))
    {
        return Err(Error::new("not an Event"));
    }
    if !string(event, "uid").is_some_and(|uid| !uid.is_empty() && text_ok(uid)) {
        return Err(Error::new("no uid"));
    }
    if string(event, "start").and_then(time::parse_local).is_none() {
        return Err(Error::new("no start"));
    }
    let expected = normalize(event);
    let mut input = expected.clone();
    let mut round = 1;
    loop {
        let (calendar, stuck) = convert(&expected, &input)?;
        // What JSPROPs can't complete in the import without them may still
        // come out right with them, which leaves nothing to fall back for.
        if stuck.is_empty() || round == ROUNDS || reads_back(&calendar, &expected) {
            return Ok(ical::write(&calendar));
        }
        // A member that JSPROPs can't complete travels whole in one.
        let mut withheld = false;
        for path in &stuck {
            withheld |= withhold(&mut input, path);
        }
        if !withheld {
            return Ok(ical::write(&calendar));
        }
        round += 1;
    }
}

/// Whether the importer reads `calendar` back as `expected`, a normalized
/// event.
fn reads_back(calendar: &Component, expected: &Map<String, Value>) -> bool {
    reimport(calendar).is_ok_and(|event| normalize(&event) == *expected)
}

/// How many times [`to_icalendar`] writes an event at most, each time
/// leaving more of what JSPROPs can't complete to JSPROPs alone.
const ROUNDS: usize = 8;

/// The paths of `event` that its first write leaves to the fallback.
#[cfg(test)]
pub(super) fn stuck(event: &Event) -> Vec<Vec<String>> {
    let expected = normalize(event);
    convert(&expected, &expected).unwrap().1
}

/// The iCalendar object that the writer makes of `input`, with the
/// JSPROPs that complete it to `expected`, and the paths that JSPROPs
/// can't complete.
fn convert(
    expected: &Map<String, Value>,
    input: &Map<String, Value>,
) -> Result<(Component, Vec<Vec<String>>), Error> {
    let mut writer = Writer::new(input);
    let (main, overrides) = writer.series(input);
    // What the lines of the main VEVENT lose, outside the overrides.
    let first = reimport(&writer.calendar(&main, &overrides, &[], false))?;
    let (mut jsprops, mut stuck) = missing(expected, &first, |path| {
        path.first()
            .is_some_and(|first| first != "recurrenceOverrides")
    });
    // What the overrides lose. The importer computes them against the
    // main with its JSPROPs set, so this needs those first.
    if expected.contains_key("recurrenceOverrides") {
        let second = reimport(&writer.calendar(&main, &overrides, &jsprops, false))?;
        let (more, more_stuck) = missing(expected, &second, |path| {
            path.first()
                .is_some_and(|first| first == "recurrenceOverrides")
        });
        jsprops.extend(more);
        stuck.extend(more_stuck);
    }
    Ok((writer.calendar(&main, &overrides, &jsprops, true), stuck))
}

/// Takes the member at `path` out of what the writer writes, so that a
/// JSPROP sets it whole: for a path into an override, the override. Once
/// the writer lacks it, the nearest member above it that the writer has,
/// and once it lacks all of those, the lines and components that the
/// `iCalendar` member keeps, which are then what sets it. Whether there
/// was anything to take.
fn withhold(input: &mut Map<String, Value>, path: &[String]) -> bool {
    let path = match path {
        [overrides, _, ..] if overrides == "recurrenceOverrides" => &path[..2],
        // Without its UID, a VEVENT converts to nothing.
        [uid] if uid == "uid" => return false,
        _ => path,
    };
    (1..=path.len())
        .rev()
        .any(|len| remove(input, &path[..len]))
        || ["properties", "components"]
            .into_iter()
            .any(|kept| remove(input, &["iCalendar".to_owned(), kept.to_owned()]))
}

/// Removes the member at `path` from `object`. Whether it was there.
fn remove(object: &mut Map<String, Value>, path: &[String]) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let mut node = object;
    for token in parents {
        match node.get_mut(token) {
            Some(Value::Object(child)) => node = child,
            _ => return false,
        }
    }
    node.remove(last).is_some()
}

/// The event that the importer reads from `calendar`.
fn reimport(calendar: &Component) -> Result<Map<String, Value>, Error> {
    from_icalendar(&ical::write(calendar))?
        .into_iter()
        .next()
        .ok_or_else(|| Error::new("no event written"))
}

/// Patches as JSPROPs carry them: the path of a member and its value.
type Patches = Vec<(Vec<String>, Value)>;

/// The JSPROP patches that set what `expected` has and the import `raw`
/// lacks, and the paths where that takes more than JSPROPs can do: a
/// JSPROP sets a member that `raw` doesn't have, below members that it
/// has, and doesn't remove any. `keep` picks the paths.
fn missing(
    expected: &Map<String, Value>,
    raw: &Map<String, Value>,
    keep: impl Fn(&[String]) -> bool,
) -> (Patches, Vec<Vec<String>>) {
    let expected = Value::Object(expected.clone());
    let mut patches = Vec::new();
    let mut stuck = Vec::new();
    for (path, value) in patch::diff(&expected, &Value::Object(normalize(raw))) {
        if !keep(&path) {
            continue;
        }
        if value.is_null() {
            // A member that the import has extra, or a null pointer of an
            // override that it lacks: no JSPROP removes a member or sets a
            // null value.
            stuck.push(path);
        } else {
            patches.push((path, value));
        }
    }
    let mut jsprops = Vec::new();
    for (path, value) in patch::writable_patches(patches, &expected) {
        // No JSPTR names a top-level member without a name: it can't
        // start with "/" (section 4.2.5).
        if value.is_null() || path.first().is_some_and(String::is_empty) {
            continue;
        }
        if settable(raw, &path) && !overlaps(raw, &path) {
            jsprops.push((path, value));
        } else {
            stuck.push(path);
        }
    }
    (jsprops, stuck)
}

/// The JSPROPs that complete the import `raw` of one occurrence, which
/// has no overrides, to `expected`.
fn missing_in_occurrence(expected: &Map<String, Value>, raw: &Map<String, Value>) -> Patches {
    let mut actual = raw.clone();
    actual.remove("@type");
    actual.remove("version");
    normalize_main(&mut actual);
    let expected = Value::Object(expected.clone());
    let patches: Vec<_> = patch::diff(&expected, &Value::Object(actual))
        .into_iter()
        .filter(|(path, value)| !value.is_null() && patchable_in_override(path))
        .collect();
    patch::writable_patches(patches, &expected)
        .into_iter()
        .filter(|(path, value)| {
            !value.is_null() && !path.first().is_some_and(String::is_empty) && settable(raw, path)
        })
        .collect()
}

/// Whether a JSPROP can set `path` in `target`: its member is missing and
/// every member above it is an object.
fn settable(target: &Map<String, Value>, path: &[String]) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let mut node = target;
    for token in parents {
        match node.get(token) {
            Some(Value::Object(child)) => node = child,
            _ => return false,
        }
    }
    !node.contains_key(last)
}

/// Whether a JSPROP that adds a pointer to the patch of an override would
/// overlap a pointer the patch has, which JSCalendar forbids (section
/// 1.5.9).
fn overlaps(target: &Map<String, Value>, path: &[String]) -> bool {
    let [_, key, pointer] = path else {
        return false;
    };
    let Some(Value::Object(patch)) = target
        .get("recurrenceOverrides")
        .and_then(|overrides| overrides.get(key))
    else {
        return false;
    };
    let tokens = patch::tokens(pointer);
    patch.keys().any(|other| {
        let other = patch::tokens(other);
        let shorter = other.len().min(tokens.len());
        other[..shorter] == tokens[..shorter]
    })
}

/// Whether a TEXT value (RFC 5545 section 3.3.11) carries `value`
/// unchanged: escapes keep all but control characters other than line
/// feed and tab.
fn text_ok(value: &str) -> bool {
    !value
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
}

/// Whether a parameter value carries `value` unchanged: RFC 6868 keeps
/// line feeds and quotes, and drops the other control characters.
fn param_ok(value: &str) -> bool {
    text_ok(value)
}

/// Whether a URI or CAL-ADDRESS value carries `value` unchanged: these
/// have no escapes, so they can't hold control characters.
pub(super) fn uri_ok(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}

/// Whether an enumerated value survives being written in uppercase and
/// read back in lowercase, alone or in a list.
fn token_ok(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_ascii_uppercase() || ch == ',')
}

/// Whether a status survives being written as TEXT in uppercase and read
/// back trimmed and in lowercase (section 2.3.36).
pub(super) fn status_ok(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && text_ok(value)
        && !value.chars().any(|ch| ch.is_ascii_uppercase())
}

/// [`token_ok`] for a part of an RRULE value, which `;` and `=` delimit.
fn rule_token_ok(value: &str) -> bool {
    token_ok(value) && !value.contains([';', '='])
}

fn string<'a>(object: &'a Map<String, Value>, member: &str) -> Option<&'a str> {
    object.get(member).and_then(Value::as_str)
}

fn object<'a>(object: &'a Map<String, Value>, member: &str) -> Option<&'a Map<String, Value>> {
    object.get(member).and_then(Value::as_object)
}

/// The keys of a set: a `String[Boolean]` whose values are true.
fn set(object: &Map<String, Value>, member: &str) -> Vec<String> {
    self::object(object, member)
        .map(|set| {
            set.iter()
                .filter(|(_, value)| **value == Value::Bool(true))
                .map(|(key, _)| key.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// A UTCDateTime that a UTC DATE-TIME value carries exactly.
fn utc(value: Option<&str>) -> Option<DateTime> {
    let value = value?;
    let at = time::parse_utc(value)?;
    (time::utc_text(at) == value).then_some(at)
}

/// The property that the member at `path` converted from, as the
/// `iCalendar` member notes it (section 5.1).
fn origin<'a>(converted: Option<&'a Map<String, Value>>, path: &str) -> Option<&'a str> {
    converted?.get(path)?.as_object()?.get("name")?.as_str()
}

/// The participants that ATTENDEE lines carry: for each calendar address
/// that a content line can hold, the first participant that has it, if
/// its key can be a JSID. The importer merges the others into it.
pub(super) fn attendees(participants: &Map<String, Value>) -> Vec<(&String, &Map<String, Value>)> {
    let mut seen = HashSet::new();
    participants
        .iter()
        .filter_map(|(key, participant)| {
            let participant = participant.as_object()?;
            let address = string(participant, "calendarAddress")?;
            (is_id(key) && uri_ok(address) && seen.insert(address)).then_some((key, participant))
        })
        .collect()
}

pub(super) fn has_role(participant: &Map<String, Value>, role: &str) -> bool {
    object(participant, "roles").and_then(|roles| roles.get(role)) == Some(&Value::Bool(true))
}

/// What an address keeps unencoded in a mailto URI (RFC 6068 section 2),
/// so that "?" and "," are encoded, which the importer refuses.
const MAILTO: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b';')
    .remove(b':')
    .remove(b'@');

/// A SENT-BY value: the address as a mailto URI.
fn mailto(address: &str) -> Option<String> {
    (!address.is_empty()).then(|| format!("mailto:{}", utf8_percent_encode(address, MAILTO)))
}

/// Adds the parameters that `converted` notes for `path` (section 5.1) to
/// `line`, except those that the importer reads as part of the member.
fn noted(converted: Option<&Map<String, Value>>, path: &str, line: &mut Line, used: &[&str]) {
    let Some(params) = converted
        .and_then(|converted| converted.get(path))
        .and_then(|property| property.get("parameters"))
        .and_then(Value::as_object)
        .and_then(jcal::params_of)
    else {
        return;
    };
    for param in params {
        if used.contains(&param.name.as_str())
            || line.has_param(&param.name)
            || !param.values.iter().all(|value| param_ok(value))
        {
            continue;
        }
        line.params.push(param);
    }
}

/// The `iCalendar` member of an object (section 5.1).
struct Ical<'a> {
    converted: Option<&'a Map<String, Value>>,
    properties: Vec<Line>,
    components: Vec<Component>,
}

impl<'a> Ical<'a> {
    fn of(owner: &'a Map<String, Value>) -> Self {
        let ical = object(owner, "iCalendar");
        let list = |member: &str| -> Vec<Value> {
            ical.and_then(|ical| ical.get(member))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        Self {
            converted: ical.and_then(|ical| object(ical, "convertedProperties")),
            // A JSPROP line would set members of its own.
            properties: list("properties")
                .iter()
                .filter_map(jcal::line_of)
                .filter(|line| line.name != "JSPROP")
                .collect(),
            components: list("components")
                .iter()
                .filter_map(jcal::component_of)
                .collect(),
        }
    }

    fn keeps(&self, name: &str) -> bool {
        self.properties.iter().any(|line| line.name == name)
    }

    fn origin(&self, path: &str) -> Option<&str> {
        origin(self.converted, path)
    }

    fn notes(&self, path: &str) -> bool {
        self.converted
            .is_some_and(|converted| converted.contains_key(path))
    }
}

/// The form of the DATE and DATE-TIME values of one VEVENT (section 3.2).
enum Form {
    Date,
    Floating,
    Utc,
    /// TZID; the clock when the database has the zone.
    Zoned(String, Option<Clock>),
}

impl Form {
    fn of(event: &Map<String, Value>) -> Self {
        let zone = string(event, "timeZone");
        if event.get("showWithoutTime") == Some(&Value::Bool(true))
            && zone.is_none()
            && date_only(event)
        {
            return Self::Date;
        }
        match zone {
            Some("Etc/UTC") if only_utc(event) => Self::Utc,
            Some(name) if !name.is_empty() && name.trim() == name && param_ok(name) => {
                Self::Zoned(name.to_owned(), time::iana(name))
            }
            // A JSPROP carries a zone that no TZID can name.
            _ => Self::Floating,
        }
    }

    fn clock(&self) -> Option<Clock> {
        match self {
            Self::Date | Self::Floating => None,
            Self::Utc => Some(Clock::utc()),
            Self::Zoned(_, clock) => clock.clone(),
        }
    }
}

/// Whether every LocalDateTime and Duration of an event has no time: its
/// start, duration, recurrence id, rule end, override keys and the starts
/// and durations its overrides set.
fn date_only(event: &Map<String, Value>) -> bool {
    let midnight = |value: Option<&str>| {
        value.is_none_or(|value| {
            time::parse_local(value).is_some_and(|at| at.time() == Time::midnight())
        })
    };
    let days = |value: Option<&str>| {
        value.is_none_or(|value| {
            Duration::parse(value)
                .is_some_and(|duration| duration.whole_days() && !duration.negative)
        })
    };
    midnight(string(event, "start"))
        && midnight(string(event, "recurrenceId"))
        && days(string(event, "duration"))
        && midnight(object(event, "recurrenceRule").and_then(|rule| string(rule, "until")))
        && object(event, "recurrenceOverrides").is_none_or(|patches| {
            patches.iter().all(|(key, patch)| {
                midnight(Some(key))
                    && patch.as_object().is_none_or(|patch| {
                        midnight(string(patch, "start")) && days(string(patch, "duration"))
                    })
            })
        })
}

/// Whether an event in Etc/UTC names no other zone (section 3.2).
fn only_utc(event: &Map<String, Value>) -> bool {
    let is_utc = |zone: Option<&str>| zone.is_none_or(|zone| zone == "Etc/UTC");
    is_utc(string(event, "endTimeZone"))
        && is_utc(string(event, "recurrenceIdTimeZone"))
        && object(event, "recurrenceOverrides").is_none_or(|patches| {
            patches.values().all(|patch| {
                patch.as_object().is_none_or(|patch| {
                    is_utc(string(patch, "timeZone")) && is_utc(string(patch, "endTimeZone"))
                })
            })
        })
}

/// The duration the importer reads from a DTEND at `end` for a start at
/// `start` (section 2.3.14): an end without a clock of its own is read in
/// the start's, and floating times as if in UTC.
fn dtend_duration(
    start: DateTime,
    start_clock: Option<&Clock>,
    end: DateTime,
    end_clock: Option<&Clock>,
) -> Option<Duration> {
    let begin = time::instant(start, start_clock)?;
    let end = match (start_clock, end_clock) {
        (Some(_), Some(clock)) | (Some(clock), None) => clock.instant(end)?,
        (None, _) => TimeZone::UTC.to_timestamp(end).ok()?,
    };
    time::exact(begin, end)
}

/// Whether the importer reads `duration` back as written.
fn same(read: Option<Duration>, duration: &Duration) -> bool {
    read.is_some_and(|read| read.to_string() == duration.to_string())
}

/// The end `duration` after `start` as a DTEND time in `end_zone`, with
/// the form to write it in, when the importer reads that duration back.
/// The importer reads an end in a zone that the database lacks on the
/// start's clock and keeps the zone's name, so such an end is written on
/// that clock.
fn zoned_end(
    start: DateTime,
    clock: &Clock,
    duration: &Duration,
    end_zone: &str,
) -> Option<(DateTime, Form)> {
    let end = time::add(start, Some(clock), duration)?;
    let (end, end_clock) = match time::iana(end_zone) {
        Some(end_clock) => (end_clock.wall(clock.instant(end)?)?, Some(end_clock)),
        None if time::iana_shaped(end_zone) => (end, None),
        None => return None,
    };
    if !same(
        dtend_duration(start, Some(clock), end, end_clock.as_ref()),
        duration,
    ) {
        return None;
    }
    let name = end_clock.as_ref().map_or(end_zone, Clock::time_zone);
    Some((end, Form::Zoned(name.to_owned(), end_clock)))
}

/// The keys of the alerts that other alerts relate to, whose VALARMs
/// therefore need a UID (section 3.1).
fn alert_targets(alerts: &Map<String, Value>) -> HashSet<&str> {
    alerts
        .values()
        .filter_map(Value::as_object)
        .filter_map(|alert| object(alert, "relatedTo"))
        .flat_map(|related| related.keys())
        .filter(|id| alerts.contains_key(*id))
        .map(String::as_str)
        .collect()
}

fn uuid_shaped(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The base64 data of a data: URL with the media type `content_type`,
/// which a BINARY value carries (section 2.3.3).
fn binary<'a>(href: &'a str, content_type: Option<&str>) -> Option<&'a str> {
    let (media_type, data) = href.strip_prefix("data:")?.rsplit_once(";base64,")?;
    (media_type == content_type.unwrap_or("")
        && param_ok(media_type)
        && !data.is_empty()
        && data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')))
    .then_some(data)
}

/// The GEO value of a geo: URI that converts back to it (section 2.3.19).
fn geo(coordinates: &str) -> Option<String> {
    let (latitude, longitude) = coordinates.strip_prefix("geo:")?.split_once(',')?;
    let number = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.'))
            && text.parse::<f64>().is_ok_and(f64::is_finite)
    };
    (number(latitude) && number(longitude)).then(|| format!("{latitude};{longitude}"))
}

fn weekday(day: &str) -> Option<&'static str> {
    Some(match day {
        "mo" => "MO",
        "tu" => "TU",
        "we" => "WE",
        "th" => "TH",
        "fr" => "FR",
        "sa" => "SA",
        "su" => "SU",
        _ => return None,
    })
}

/// A JSON value as a JSPROP writes it: JSON text (section 4.2.5) with
/// every control character escaped, as TEXT.
fn json_text(value: &Value) -> String {
    let mut json = String::new();
    // Only strings hold control characters, where JSON can escape any.
    for ch in value.to_string().chars() {
        if ch.is_control() {
            json.push_str(&format!("\\u{:04x}", u32::from(ch)));
        } else {
            json.push(ch);
        }
    }
    text(&json)
}

fn jsprop_line(path: &[String], value: &Value) -> Line {
    Line::new("JSPROP", json_text(value)).with("JSPTR", patch::jsptr(path))
}

struct Writer {
    /// The zones that TZID parameters name with a clock, with the earliest
    /// instant (in milliseconds since the epoch) each one names.
    zones: BTreeMap<String, i64>,
    method: Option<String>,
    prod_id: String,
}

impl Writer {
    fn new(event: &Map<String, Value>) -> Self {
        Self {
            zones: BTreeMap::new(),
            method: string(event, "method")
                .filter(|method| token_ok(method))
                .map(str::to_ascii_uppercase),
            prod_id: string(event, "prodId")
                .filter(|prod_id| !prod_id.is_empty() && text_ok(prod_id))
                .unwrap_or(PRODID)
                .to_owned(),
        }
    }

    /// The VCALENDAR: the main VEVENT with `jsprops` and the VEVENTs of
    /// the overrides, after the VTIMEZONEs if `zones`. The importer finds
    /// the zones by their names without them.
    fn calendar(
        &self,
        main: &Component,
        overrides: &[Component],
        jsprops: &[(Vec<String>, Value)],
        zones: bool,
    ) -> Component {
        let mut calendar = self.header();
        if zones {
            for (zone, start) in &self.zones {
                calendar.components.extend(vtimezone(zone, *start));
            }
        }
        let mut main = main.clone();
        main.properties
            .extend(jsprops.iter().map(|(path, value)| jsprop_line(path, value)));
        calendar.components.push(main);
        calendar.components.extend(overrides.iter().cloned());
        calendar
    }

    fn header(&self) -> Component {
        let mut calendar = Component::new("VCALENDAR");
        calendar.push(Line::new("VERSION", "2.0"));
        calendar.push(Line::new("PRODID", text(&self.prod_id)));
        if let Some(method) = &self.method {
            calendar.push(Line::new("METHOD", text(method)));
        }
        calendar
    }

    /// The main VEVENT and the VEVENTs of its overrides (section 3.2).
    fn series(&mut self, event: &Map<String, Value>) -> (Component, Vec<Component>) {
        let form = Form::of(event);
        let ical = Ical::of(event);
        let mut lines = Vec::new();
        let standalone = event.contains_key("recurrenceId");
        if standalone {
            lines.extend(self.recurrence_id(event, &form));
        }
        let rule = object(event, "recurrenceRule").and_then(|rule| self.rule(rule, &form));
        let has_rule = rule.is_some();
        if let Some(mut rule) = rule {
            noted(ical.converted, "recurrenceRule", &mut rule, &[]);
            lines.push(rule);
        }
        // The overrides of an occurrence on its own travel in a JSPROP.
        let patches = object(event, "recurrenceOverrides").filter(|_| !standalone);
        let mut exdates = Vec::new();
        let mut rdates = Vec::new();
        let mut periods = Vec::new();
        let mut overrides = Vec::new();
        for (key, patch) in patches.into_iter().flatten() {
            let (Some(wall), Some(patch)) = (time::parse_local(key), patch.as_object()) else {
                continue;
            };
            if patch.get("excluded") == Some(&Value::Bool(true)) {
                exdates.push(wall);
                continue;
            }
            if patch.is_empty() {
                rdates.push(wall);
                continue;
            }
            let mark = format!("recurrenceOverrides/{}", patch::pointer(&[key]));
            let marked = ical.origin(&mark) == Some("rdate");
            let period = marked
                && ical
                    .converted
                    .and_then(|converted| converted.get(&mark))
                    .and_then(|mark| mark.get("valueType"))
                    .and_then(Value::as_str)
                    == Some("period");
            if period
                && patch.len() == 1
                && !matches!(form, Form::Date)
                && let Some(duration) = string(patch, "duration")
                    .and_then(Duration::parse)
                    .filter(|duration| !duration.negative)
            {
                periods.push((wall, duration));
                continue;
            }
            // Without the rule, the override's occurrence needs an RDATE.
            if marked || !has_rule {
                rdates.push(wall);
            }
            if let Some(component) = self.occurrence(event, key, wall, &form) {
                overrides.push(component);
            }
        }
        if !rdates.is_empty() {
            lines.push(self.dates("RDATE", &rdates, &form));
        }
        if !periods.is_empty() {
            let values: Vec<String> = periods
                .iter()
                .map(|(wall, duration)| format!("{}/{duration}", self.value(*wall, &form)))
                .collect();
            let mut line = self.time_line("RDATE", periods[0].0, &form);
            line.value = values.join(",");
            line.params.push(Param::new("VALUE", "PERIOD"));
            lines.push(line);
        }
        if !exdates.is_empty() {
            lines.push(self.dates("EXDATE", &exdates, &form));
        }
        (self.vevent(event, &form, lines), overrides)
    }

    /// The VEVENT of the override at `key`, with JSPROPs for what its lines
    /// lose. `None` when its patch doesn't apply.
    fn occurrence(
        &mut self,
        main: &Map<String, Value>,
        key: &str,
        wall: DateTime,
        main_form: &Form,
    ) -> Option<Component> {
        let patch = object(object(main, "recurrenceOverrides")?, key)?;
        let mut occurrence = occurrence_base(main, key);
        let patches: Vec<(Vec<String>, Value)> = patch
            .iter()
            .map(|(pointer, value)| (patch::tokens(pointer), value.clone()))
            .collect();
        if !patch::apply(&mut occurrence, &patches) {
            return None;
        }
        normalize_main(&mut occurrence);
        let form = Form::of(&occurrence);
        let mut recurrence_id = self.time_line("RECURRENCE-ID", wall, main_form);
        noted(
            Ical::of(&occurrence).converted,
            "recurrenceId",
            &mut recurrence_id,
            &["TZID"],
        );
        let mut component = self.vevent(&occurrence, &form, vec![recurrence_id]);
        // The importer reads this VEVENT as the occurrence it overrides.
        let mut alone = self.header();
        alone.components.push(component.clone());
        let mut raw = from_icalendar(&ical::write(&alone))
            .ok()?
            .into_iter()
            .next()?;
        raw.remove("recurrenceId");
        raw.remove("recurrenceIdTimeZone");
        for (path, value) in missing_in_occurrence(&occurrence, &raw) {
            component.properties.push(jsprop_line(&path, &value));
        }
        Some(component)
    }

    /// A DATE or DATE-TIME value in `form`, noting the zone it names.
    fn value(&mut self, wall: DateTime, form: &Form) -> String {
        match form {
            Form::Date => time::ical_date(wall.date()),
            Form::Floating => time::ical_local(wall),
            Form::Utc => time::ical_utc(wall),
            Form::Zoned(zone, clock) => {
                if let Some(instant) = clock.as_ref().and_then(|clock| clock.instant(wall)) {
                    let ms = instant.as_millisecond();
                    let earliest = self.zones.entry(zone.clone()).or_insert(ms);
                    *earliest = (*earliest).min(ms);
                }
                time::ical_local(wall)
            }
        }
    }

    fn time_line(&mut self, name: &str, wall: DateTime, form: &Form) -> Line {
        let line = Line::new(name, self.value(wall, form));
        match form {
            Form::Date => line.with("VALUE", "DATE"),
            Form::Zoned(zone, _) => line.with("TZID", zone.clone()),
            Form::Floating | Form::Utc => line,
        }
    }

    fn dates(&mut self, name: &str, walls: &[DateTime], form: &Form) -> Line {
        let values: Vec<String> = walls.iter().map(|wall| self.value(*wall, form)).collect();
        let mut line = self.time_line(name, walls[0], form);
        line.value = values.join(",");
        line
    }

    /// The RECURRENCE-ID of an occurrence on its own, in the zone of its
    /// series (section 2.3.31).
    fn recurrence_id(&mut self, event: &Map<String, Value>, form: &Form) -> Option<Line> {
        let wall = time::parse_local(string(event, "recurrenceId")?)?;
        let form = match string(event, "recurrenceIdTimeZone") {
            None if matches!(form, Form::Date) => Form::Date,
            None => Form::Floating,
            Some("Etc/UTC") => Form::Utc,
            Some(zone) if !zone.is_empty() && zone.trim() == zone && param_ok(zone) => {
                Form::Zoned(zone.to_owned(), time::iana(zone))
            }
            Some(_) => return None,
        };
        let mut line = self.time_line("RECURRENCE-ID", wall, &form);
        noted(
            Ical::of(event).converted,
            "recurrenceId",
            &mut line,
            &["TZID"],
        );
        Some(line)
    }

    /// An RRULE (section 2.3.33). `None` when a part can't be written the
    /// way the importer reads it: the rule then travels whole in a JSPROP.
    fn rule(&mut self, rule: &Map<String, Value>, form: &Form) -> Option<Line> {
        let frequency = string(rule, "frequency")?;
        if !matches!(
            frequency,
            "yearly" | "monthly" | "weekly" | "daily" | "hourly" | "minutely" | "secondly"
        ) {
            return None;
        }
        let numbers = |value: &Value, signed: bool| -> Option<String> {
            let numbers = value
                .as_array()
                .filter(|items| !items.is_empty())?
                .iter()
                .map(|item| {
                    if signed {
                        item.as_i64().filter(|n| *n != 0).map(|n| n.to_string())
                    } else {
                        item.as_u64().map(|n| n.to_string())
                    }
                })
                .collect::<Option<Vec<_>>>()?;
            Some(numbers.join(","))
        };
        let mut parts = vec![format!("FREQ={}", frequency.to_ascii_uppercase())];
        for (member, value) in rule {
            let part = match member.as_str() {
                "frequency" => continue,
                "@type" if value.as_str() == Some("RecurrenceRule") => continue,
                "@type" => return None,
                "interval" => format!("INTERVAL={}", value.as_u64().filter(|n| *n > 0)?),
                "count" => format!("COUNT={}", value.as_u64()?),
                "until" => {
                    let until = time::parse_local(value.as_str()?)?;
                    let until = match form {
                        Form::Date => time::ical_date(until.date()),
                        // A zone this build doesn't know has no UTC.
                        Form::Floating | Form::Zoned(_, None) => time::ical_local(until),
                        Form::Utc => time::ical_utc(until),
                        Form::Zoned(_, Some(clock)) => {
                            time::ical_utc(TimeZone::UTC.to_datetime(clock.instant(until)?))
                        }
                    };
                    format!("UNTIL={until}")
                }
                "rscale" => format!(
                    "RSCALE={}",
                    value
                        .as_str()
                        .filter(|v| rule_token_ok(v))?
                        .to_ascii_uppercase()
                ),
                "skip" => format!(
                    "SKIP={}",
                    value
                        .as_str()
                        .filter(|v| rule_token_ok(v))?
                        .to_ascii_uppercase()
                ),
                "firstDayOfWeek" => format!("WKST={}", weekday(value.as_str()?)?),
                "byDay" => {
                    let days = value
                        .as_array()
                        .filter(|days| !days.is_empty())?
                        .iter()
                        .map(|day| {
                            let day = day.as_object()?;
                            let mut nth = String::new();
                            for (member, value) in day {
                                match member.as_str() {
                                    "day" => {}
                                    "nthOfPeriod" => {
                                        nth = value.as_i64().filter(|n| *n != 0)?.to_string();
                                    }
                                    "@type" if value.as_str() == Some("NDay") => {}
                                    _ => return None,
                                }
                            }
                            Some(format!("{nth}{}", weekday(string(day, "day")?)?))
                        })
                        .collect::<Option<Vec<_>>>()?;
                    format!("BYDAY={}", days.join(","))
                }
                "byMonthDay" => format!("BYMONTHDAY={}", numbers(value, true)?),
                "byYearDay" => format!("BYYEARDAY={}", numbers(value, true)?),
                "byWeekNo" => format!("BYWEEKNO={}", numbers(value, true)?),
                "bySetPosition" => format!("BYSETPOS={}", numbers(value, true)?),
                "byHour" => format!("BYHOUR={}", numbers(value, false)?),
                "byMinute" => format!("BYMINUTE={}", numbers(value, false)?),
                "bySecond" => format!("BYSECOND={}", numbers(value, false)?),
                "byMonth" => {
                    let months = value
                        .as_array()
                        .filter(|months| !months.is_empty())?
                        .iter()
                        .map(|month| {
                            let month = month.as_str()?;
                            let digits = month.strip_suffix('L').unwrap_or(month);
                            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                                .then(|| month.to_owned())
                        })
                        .collect::<Option<Vec<_>>>()?;
                    format!("BYMONTH={}", months.join(","))
                }
                // Other members travel in JSPROP lines of their own.
                _ => continue,
            };
            parts.push(part);
        }
        Some(Line::new("RRULE", parts.join(";")))
    }

    /// One VEVENT: the properties of the event or occurrence, with `extra`
    /// (RRULE, RDATE and EXDATE, or RECURRENCE-ID) after its times.
    fn vevent(&mut self, event: &Map<String, Value>, form: &Form, extra: Vec<Line>) -> Component {
        let ical = Ical::of(event);
        let converted = ical.converted;
        let mut out = Component::new("VEVENT");
        if let Some(uid) = string(event, "uid").filter(|uid| text_ok(uid)) {
            let mut line = Line::new("UID", text(uid));
            noted(converted, "uid", &mut line, &[]);
            out.push(line);
        }
        self.stamps(event, &ical, &mut out);
        if let Some(start) = string(event, "start").and_then(time::parse_local) {
            let mut line = self.time_line("DTSTART", start, form);
            noted(converted, "start", &mut line, &["TZID"]);
            out.push(line);
            if let Some(mut line) = self.end(event, &ical, start, form) {
                noted(converted, "duration", &mut line, &["TZID"]);
                out.push(line);
            }
        }
        out.properties.extend(extra);
        if let Some(title) = string(event, "title").filter(|title| text_ok(title)) {
            let mut line = Line::new("SUMMARY", text(title));
            if let Some(locale) = string(event, "locale").filter(|locale| param_ok(locale)) {
                line.params.push(Param::new("LANGUAGE", locale));
            }
            noted(converted, "title", &mut line, &["LANGUAGE"]);
            out.push(line);
        }
        description(
            event,
            &ical,
            crate::calendar::from_google(&self.prod_id),
            &mut out,
        );
        let vlocations = locations(event, converted, &mut out);
        virtual_locations(event, converted, &mut out);
        participants(event, converted, &mut out);
        let keywords: Vec<String> = set(event, "keywords")
            .into_iter()
            .filter(|keyword| !keyword.is_empty() && text_ok(keyword))
            .map(|keyword| text(&keyword))
            .collect();
        if !keywords.is_empty() {
            let mut line = Line::new("CATEGORIES", keywords.join(","));
            noted(converted, "keywords", &mut line, &[]);
            out.push(line);
        }
        let concepts: Vec<String> = set(event, "categories")
            .into_iter()
            .filter(|category| uri_ok(category))
            .collect();
        for (index, category) in concepts.into_iter().enumerate() {
            let mut line = Line::new("CONCEPT", category);
            if index == 0 {
                noted(converted, "categories", &mut line, &[]);
            }
            out.push(line);
        }
        privacy(event, &ical, &mut out);
        if let Some(color) = string(event, "color").filter(|color| text_ok(color)) {
            let mut line = Line::new("COLOR", text(color));
            noted(converted, "color", &mut line, &[]);
            out.push(line);
        }
        if let Some(priority) = event
            .get("priority")
            .and_then(Value::as_u64)
            .filter(|priority| (1..=9).contains(priority))
        {
            let mut line = Line::new("PRIORITY", priority.to_string());
            noted(converted, "priority", &mut line, &[]);
            out.push(line);
        }
        if let Some(sequence) = event.get("sequence").and_then(Value::as_u64) {
            let mut line = Line::new("SEQUENCE", sequence.to_string());
            noted(converted, "sequence", &mut line, &[]);
            out.push(line);
        }
        if let Some(status) = string(event, "status").filter(|status| status_ok(status)) {
            let mut line = Line::new("STATUS", text(&status.to_ascii_uppercase()));
            noted(converted, "status", &mut line, &[]);
            out.push(line);
        }
        if string(event, "freeBusyStatus") == Some("free") {
            let mut line = Line::new("TRANSP", "TRANSPARENT");
            noted(converted, "freeBusyStatus", &mut line, &[]);
            out.push(line);
        }
        // A DATE start shows without time by itself, and a TZID one can't
        // say so (section 3.2).
        if event.get("showWithoutTime") == Some(&Value::Bool(true))
            && matches!(form, Form::Floating | Form::Utc)
        {
            out.push(Line::new("SHOW-WITHOUT-TIME", "TRUE").with("VALUE", "BOOLEAN"));
        }
        relations_to(event, converted, None, &mut out);
        if let Some(links) = object(event, "links") {
            links_to(links, converted, &mut out);
        }
        out.properties.extend(ical.properties.iter().cloned());
        out.components.extend(vlocations);
        if let Some(alerts) = object(event, "alerts") {
            let title = string(event, "title").filter(|title| !title.is_empty() && text_ok(title));
            let targets = alert_targets(alerts);
            let uids: HashMap<&str, String> = alerts
                .iter()
                .filter_map(|(key, alert)| {
                    let uid = alarm_uid(key, alert.as_object()?, &targets)?;
                    Some((key.as_str(), uid))
                })
                .collect();
            for (key, alert) in alerts {
                if let Some(component) = alert
                    .as_object()
                    .and_then(|alert| valarm(key, alert, &uids, title))
                {
                    out.components.push(component);
                }
            }
        }
        // Kept components that convert would come back as members.
        out.components
            .extend(ical.components.into_iter().filter(|component| {
                !matches!(
                    component.name.as_str(),
                    "VALARM" | "VLOCATION" | "PARTICIPANT"
                )
            }));
        out
    }

    /// DTSTAMP, LAST-MODIFIED and CREATED (sections 2.3.12, 2.3.15 and
    /// 2.3.21). Without `updated`, the DTSTAMP that RFC 5545 requires is
    /// marked as derived, so it converts to nothing.
    fn stamps(&self, event: &Map<String, Value>, ical: &Ical, out: &mut Component) {
        let created = utc(string(event, "created"));
        match utc(string(event, "updated")) {
            Some(updated) => {
                let mut line = Line::new("DTSTAMP", time::ical_utc(updated));
                noted(ical.converted, "updated", &mut line, &["TZID", "DERIVED"]);
                out.push(line);
                if self.method.is_none() && !ical.keeps("LAST-MODIFIED") {
                    out.push(Line::new("LAST-MODIFIED", time::ical_utc(updated)));
                }
            }
            None => {
                let stamp = created.map_or_else(|| "19700101T000000Z".to_owned(), time::ical_utc);
                out.push(Line::new("DTSTAMP", stamp).with("DERIVED", "TRUE"));
            }
        }
        if let Some(created) = created {
            let mut line = Line::new("CREATED", time::ical_utc(created));
            noted(ical.converted, "created", &mut line, &["TZID"]);
            out.push(line);
        }
    }

    /// DTEND or DURATION (section 3.2, remarks on Table 24): DTEND when the
    /// `iCalendar` member says the duration came from one or the end has a
    /// zone of its own, and the importer reads it back as the same
    /// duration; otherwise DURATION, unless the start alone implies it.
    fn end(
        &mut self,
        event: &Map<String, Value>,
        ical: &Ical,
        start: DateTime,
        form: &Form,
    ) -> Option<Line> {
        let duration = match string(event, "duration") {
            Some(text) => Duration::parse(text)?,
            None => Duration::default(),
        };
        if duration.negative {
            return None;
        }
        let dtend = ical.origin("duration") == Some("dtend");
        let noted = ical.notes("duration");
        if let Form::Date = form {
            let days = duration.nominal_days();
            // As the object had it, even on the start day, which RFC 5545
            // doesn't allow but the mark says it had.
            if dtend {
                let end = time::add(start, None, &duration)?;
                return Some(Line::new("DTEND", time::ical_date(end.date())).with("VALUE", "DATE"));
            }
            // A DATE start without an end lasts a day (section 2.3.16).
            if days == 1 && !noted {
                return None;
            }
            return Some(Line::new("DURATION", format!("P{days}D")));
        }
        let clock = form.clock();
        if let Some(end_zone) = string(event, "endTimeZone") {
            // Only a DTEND has a zone of its own.
            if let Some(clock) = &clock
                && let Some((end, end_form)) = zoned_end(start, clock, &duration, end_zone)
            {
                return Some(self.time_line("DTEND", end, &end_form));
            }
            return Some(Line::new("DURATION", duration.to_string()));
        }
        if dtend
            && let Some(end) = time::add(start, clock.as_ref(), &duration)
            && same(
                dtend_duration(start, clock.as_ref(), end, clock.as_ref()),
                &duration,
            )
        {
            return Some(self.time_line("DTEND", end, form));
        }
        if duration.is_zero() && !noted {
            return None;
        }
        Some(Line::new("DURATION", duration.to_string()))
    }
}

/// DESCRIPTION, or STYLED-DESCRIPTION with a plain DESCRIPTION derived from
/// it (section 3.2, remarks on Table 23). Under Google Calendar's PRODID
/// (`google`), whose DESCRIPTION readers take for HTML (see
/// [`crate::calendar::description_text`]), a description of the default
/// type says it is plain text (RFC 8984 section 4.2.3) as STYLED-DESCRIPTION.
fn description(event: &Map<String, Value>, ical: &Ical, google: bool, out: &mut Component) {
    let Some(description) = string(event, "description").filter(|text| text_ok(text)) else {
        return;
    };
    let format = string(event, "descriptionContentType").or(google.then_some("text/plain"));
    let styled = match format {
        None => ical.origin("description") == Some("styled-description"),
        Some(format) => param_ok(format) && format.trim().to_ascii_lowercase().starts_with("text/"),
    };
    if !styled {
        if format.is_none() {
            let mut line = Line::new("DESCRIPTION", text(description));
            noted(ical.converted, "description", &mut line, &["DERIVED"]);
            out.push(line);
        }
        // A type the importer reads no STYLED-DESCRIPTION of travels in a
        // JSPROP.
        return;
    }
    let mut line = Line::new("STYLED-DESCRIPTION", text(description)).with("VALUE", "TEXT");
    if let Some(format) = format {
        line.params.push(Param::new("FMTTYPE", format));
    }
    noted(
        ical.converted,
        "description",
        &mut line,
        &["FMTTYPE", "DERIVED"],
    );
    out.push(line);
    let essence = format
        .and_then(|format| format.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let plain = if essence == "text/html" {
        crate::mime::html_to_text(description)
    } else {
        description.to_owned()
    };
    let plain: String = plain
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
        .collect();
    out.push(Line::new("DESCRIPTION", text(&plain)).with("DERIVED", "TRUE"));
}

/// LOCATION, GEO and VLOCATION (section 3.5): the main location as
/// LOCATION and GEO when that is all it has, otherwise every location as
/// a VLOCATION, with LOCATION and GEO derived from the main one. Gives the
/// VLOCATIONs.
fn locations(
    event: &Map<String, Value>,
    converted: Option<&Map<String, Value>>,
    out: &mut Component,
) -> Vec<Component> {
    let Some(locations) = object(event, "locations") else {
        return Vec::new();
    };
    let main = match event.get("mainLocationId") {
        // With one location, it is the main one.
        None if locations.len() == 1 => locations.keys().next().map(String::as_str),
        None => None,
        // A main location that the event lacks leaves none main: no
        // LOCATION may name one.
        Some(key) => key.as_str().filter(|key| locations.contains_key(*key)),
    };
    // The main one first, so that the derived LOCATION names it.
    let mut order: Vec<(&String, &Value)> = locations.iter().collect();
    order.sort_by_key(|(key, _)| Some(key.as_str()) != main);
    let mut components = Vec::new();
    let mut names = Vec::new();
    for (key, location) in order {
        let Some(location) = location.as_object() else {
            continue;
        };
        if !is_id(key) {
            continue;
        }
        let is_main = Some(key.as_str()) == main;
        let name = string(location, "name").filter(|name| text_ok(name));
        let point = string(location, "coordinates").and_then(geo);
        let plain = location
            .keys()
            .all(|member| matches!(member.as_str(), "name" | "coordinates"))
            && location.get("name").is_none_or(|_| name.is_some())
            && location.get("coordinates").is_none_or(|_| point.is_some());
        if is_main && plain && (name.is_some() || point.is_some()) {
            let mut lines = Vec::new();
            if let Some(name) = name {
                lines.push(Line::new("LOCATION", text(name)));
            }
            if let Some(point) = &point {
                lines.push(Line::new("GEO", point.clone()));
            }
            // The importer keys the location by its first line.
            if *key != uuid5(&lines[0].value) {
                lines[0].params.push(Param::new("JSID", key.clone()));
            }
            let path = patch::pointer(&["locations", key.as_str()]);
            let noted_on = match origin(converted, &path) {
                Some("geo") => lines.len() - 1,
                _ => 0,
            };
            noted(converted, &path, &mut lines[noted_on], &["JSID", "DERIVED"]);
            out.properties.extend(lines);
            continue;
        }
        components.push(vlocation(key, location));
        if is_main {
            if let Some(name) = name {
                out.push(Line::new("LOCATION", text(name)).with("DERIVED", "TRUE"));
            }
            if let Some(point) = point {
                out.push(Line::new("GEO", point).with("DERIVED", "TRUE"));
            }
        } else if main.is_none()
            && let Some(name) = name.filter(|name| !name.is_empty())
        {
            names.push(name);
        }
    }
    // Without a main location, LOCATION names them all for readers that
    // don't know VLOCATION, unless the importer would take it for one.
    let joined = names.join(", ");
    if !joined.is_empty() && !names.contains(&joined.as_str()) {
        out.push(Line::new("LOCATION", text(&joined)).with("DERIVED", "TRUE"));
    }
    components
}

/// A VLOCATION (section 3.5, Table 27).
fn vlocation(key: &str, location: &Map<String, Value>) -> Component {
    let ical = Ical::of(location);
    let converted = ical.converted;
    let mut out = Component::new("VLOCATION");
    // RFC 9073 requires a UID: the key, unless the iCalendar member keeps
    // one. The importer takes the first JSID for the key, so one names it
    // ahead of any that the member keeps.
    if ical.keeps("UID") || ical.keeps("JSID") {
        out.push(Line::new("JSID", text(key)));
    }
    if !ical.keeps("UID") {
        out.push(Line::new("UID", text(key)));
    }
    if let Some(name) = string(location, "name").filter(|name| text_ok(name)) {
        let mut line = Line::new("NAME", text(name));
        noted(converted, "name", &mut line, &[]);
        out.push(line);
    }
    if let Some(coordinates) = string(location, "coordinates") {
        let point = match origin(converted, "coordinates") {
            Some("geo") => geo(coordinates),
            _ => None,
        };
        let line = match point {
            Some(point) => Some(Line::new("GEO", point)),
            // URI is its default type (RFC 9073 section 6.4), but a reader
            // that doesn't know the property would take it for TEXT.
            None => uri_ok(coordinates)
                .then(|| Line::new("COORDINATES", coordinates).with("VALUE", "URI")),
        };
        if let Some(mut line) = line {
            noted(converted, "coordinates", &mut line, &[]);
            out.push(line);
        }
    }
    let types: Vec<String> = set(location, "locationTypes")
        .into_iter()
        .filter(|kind| !kind.is_empty() && text_ok(kind))
        .map(|kind| text(&kind))
        .collect();
    if !types.is_empty() {
        let mut line = Line::new("LOCATION-TYPE", types.join(","));
        noted(converted, "locationTypes", &mut line, &[]);
        out.push(line);
    }
    if let Some(links) = object(location, "links") {
        links_to(links, converted, &mut out);
    }
    out.properties.extend(ical.properties);
    out.components.extend(ical.components);
    out
}

/// CONFERENCE (section 3.7).
fn virtual_locations(
    event: &Map<String, Value>,
    converted: Option<&Map<String, Value>>,
    out: &mut Component,
) {
    for (key, location) in object(event, "virtualLocations").into_iter().flatten() {
        let Some(location) = location.as_object() else {
            continue;
        };
        let Some(uri) = string(location, "uri").filter(|uri| uri_ok(uri)) else {
            continue;
        };
        if !is_id(key) {
            continue;
        }
        let mut line = Line::new("CONFERENCE", uri).with("VALUE", "URI");
        if *key != uuid5(uri) {
            line.params.push(Param::new("JSID", key.clone()));
        }
        let features: Vec<String> = set(location, "features")
            .into_iter()
            .filter(|feature| token_ok(feature))
            .map(|feature| feature.to_ascii_uppercase())
            .collect();
        if !features.is_empty() {
            line.params.push(Param {
                name: "FEATURE".into(),
                values: features,
            });
        }
        if let Some(name) = string(location, "name").filter(|name| param_ok(name)) {
            line.params.push(Param::new("LABEL", name));
        }
        noted(
            converted,
            &patch::pointer(&["virtualLocations", key.as_str()]),
            &mut line,
            &["JSID", "FEATURE", "LABEL"],
        );
        out.push(line);
    }
}

/// ORGANIZER and ATTENDEE (sections 2.3.4, 2.3.27 and 3.6).
fn participants(
    event: &Map<String, Value>,
    converted: Option<&Map<String, Value>>,
    out: &mut Component,
) {
    // An ORGANIZER would add a participant to participants that are no
    // map, so the address travels in a JSPROP with them.
    if event
        .get("participants")
        .is_some_and(|participants| !participants.is_object())
    {
        return;
    }
    let organizer = string(event, "organizerCalendarAddress").filter(|address| uri_ok(address));
    let empty = Map::new();
    let written = attendees(object(event, "participants").unwrap_or(&empty));
    let organizing = |participant: &Map<String, Value>| {
        organizer.is_some() && string(participant, "calendarAddress") == organizer
    };
    // The ORGANIZER converts to a participant when it has parameters or no
    // ATTENDEE is an owner (section 2.3.27).
    let mut converts = !written
        .iter()
        .any(|(_, participant)| !organizing(participant) && has_role(participant, "owner"));
    let mut organizer_only = false;
    if let Some(organizer) = organizer {
        let mut line = Line::new("ORGANIZER", organizer);
        if let Some((key, participant)) = written
            .iter()
            .find(|(_, participant)| organizing(participant))
            && has_role(participant, "owner")
        {
            if let Some(name) = string(participant, "name").filter(|name| param_ok(name)) {
                line.params.push(Param::new("CN", name));
                converts = true;
            }
            if let Some(email) = string(participant, "email").filter(|email| param_ok(email)) {
                line.params.push(Param::new("EMAIL", email));
                converts = true;
            }
            // SENT-BY sets the event's sentBy and the participant's.
            if let Some(sent_by) = string(participant, "sentBy")
                && string(event, "sentBy") == Some(sent_by)
                && let Some(uri) = mailto(sent_by)
            {
                line.params.push(Param::new("SENT-BY", uri));
                converts = true;
            }
            // What only an ATTENDEE says needs one.
            let attending = [
                "participationStatus",
                "expectReply",
                "kind",
                "delegatedTo",
                "delegatedFrom",
                "memberOf",
            ]
            .iter()
            .any(|member| participant.contains_key(*member));
            organizer_only = converts && set(participant, "roles") == ["owner"] && !attending;
            if organizer_only && **key != uuid5(organizer) {
                line.params.push(Param::new("JSID", (*key).clone()));
            }
        }
        noted(
            converted,
            "organizerCalendarAddress",
            &mut line,
            &["JSID", "CN", "EMAIL", "SENT-BY"],
        );
        out.push(line);
    }
    let addresses: HashMap<&str, &str> = written
        .iter()
        .filter_map(|(key, participant)| {
            Some((key.as_str(), string(participant, "calendarAddress")?))
        })
        .collect();
    for (key, participant) in &written {
        let is_organizer = organizing(participant);
        if is_organizer && organizer_only {
            continue;
        }
        // The ORGANIZER makes its participant an owner where it converts.
        let owner = has_role(participant, "owner") && !(is_organizer && converts);
        let mut line = attendee(key, participant, owner, &addresses);
        noted(
            converted,
            &patch::pointer(&["participants", key.as_str()]),
            &mut line,
            ATTENDEE_PARAMS,
        );
        out.push(line);
    }
}

/// The parameters of an ATTENDEE that convert to members.
const ATTENDEE_PARAMS: &[&str] = &[
    "JSID",
    "CN",
    "EMAIL",
    "SENT-BY",
    "CUTYPE",
    "PARTSTAT",
    "RSVP",
    "ROLE",
    "OWNER",
    "DELEGATED-FROM",
    "DELEGATED-TO",
    "MEMBER",
];

/// The parameters of an ATTACH, IMAGE, LINK or URL that convert to
/// members.
const LINK_PARAMS: &[&str] = &[
    "JSID", "ENCODING", "FMTTYPE", "FILENAME", "SIZE", "DISPLAY", "LABEL", "LINKREL",
];

/// An ATTENDEE (section 3.6, Table 28).
fn attendee(
    key: &str,
    participant: &Map<String, Value>,
    owner: bool,
    addresses: &HashMap<&str, &str>,
) -> Line {
    let address = string(participant, "calendarAddress").unwrap_or_default();
    let mut line = Line::new("ATTENDEE", address);
    if key != uuid5(address) {
        line.params.push(Param::new("JSID", key));
    }
    if let Some(name) = string(participant, "name").filter(|name| param_ok(name)) {
        line.params.push(Param::new("CN", name));
    }
    if let Some(email) = string(participant, "email").filter(|email| param_ok(email)) {
        line.params.push(Param::new("EMAIL", email));
    }
    if let Some(uri) = string(participant, "sentBy").and_then(mailto) {
        line.params.push(Param::new("SENT-BY", uri));
    }
    let kind = match string(participant, "kind") {
        Some("location") => Some("ROOM".to_owned()),
        // These read back as other kinds.
        Some("room" | "unknown") => None,
        Some(kind) if token_ok(kind) => Some(kind.to_ascii_uppercase()),
        _ => None,
    };
    if let Some(kind) = kind {
        line.params.push(Param::new("CUTYPE", kind));
    }
    if let Some(status) =
        string(participant, "participationStatus").filter(|status| token_ok(status))
    {
        line.params
            .push(Param::new("PARTSTAT", status.to_ascii_uppercase()));
    }
    if participant.get("expectReply") == Some(&Value::Bool(true)) {
        line.params.push(Param::new("RSVP", "TRUE"));
    }
    let roles: Vec<String> = set(participant, "roles")
        .into_iter()
        .filter_map(|role| match role.as_str() {
            // OWNER=TRUE says this one; the others read back as other roles.
            "owner" | "req-participant" | "opt-participant" | "non-participant" => None,
            "chair" => Some("CHAIR".to_owned()),
            "required" => Some("REQ-PARTICIPANT".to_owned()),
            "optional" => Some("OPT-PARTICIPANT".to_owned()),
            "informational" => Some("NON-PARTICIPANT".to_owned()),
            other if token_ok(other) => Some(other.to_ascii_uppercase()),
            _ => None,
        })
        .collect();
    if !roles.is_empty() {
        line.params.push(Param {
            name: "ROLE".into(),
            values: roles,
        });
    }
    if owner {
        line.params.push(Param::new("OWNER", "TRUE"));
    }
    // These name participants by address.
    for (member, name) in [
        ("delegatedFrom", "DELEGATED-FROM"),
        ("delegatedTo", "DELEGATED-TO"),
        ("memberOf", "MEMBER"),
    ] {
        let values: Vec<String> = set(participant, member)
            .iter()
            .filter_map(|id| addresses.get(id.as_str()))
            .map(|address| (*address).to_owned())
            .collect();
        if !values.is_empty() {
            line.params.push(Param {
                name: name.into(),
                values,
            });
        }
    }
    line
}

/// CLASS (section 2.3.7). An unknown class that the `iCalendar` member
/// keeps says "private" by itself.
fn privacy(event: &Map<String, Value>, ical: &Ical, out: &mut Component) {
    let kept = ical
        .properties
        .iter()
        .find(|line| line.name == "CLASS")
        .map(|line| unescape(&line.value).trim().to_ascii_uppercase());
    let class = match string(event, "privacy") {
        // Before a kept class, so that the importer reads this one.
        None | Some("public") => kept.is_some().then_some("PUBLIC"),
        Some("private") => match kept.as_deref() {
            None | Some("PUBLIC" | "PRIVATE" | "CONFIDENTIAL") => Some("PRIVATE"),
            Some(_) => None,
        },
        Some("secret") => Some("CONFIDENTIAL"),
        Some(_) => None,
    };
    if let Some(class) = class {
        let mut line = Line::new("CLASS", class);
        noted(ical.converted, "privacy", &mut line, &[]);
        out.push(line);
    }
}

/// RELATED-TO (section 2.3.32), one line per relation type. In a VALARM,
/// `uids` gives the UIDs of the VALARMs that alerts convert to.
fn relations_to(
    owner: &Map<String, Value>,
    converted: Option<&Map<String, Value>>,
    uids: Option<&HashMap<&str, String>>,
    out: &mut Component,
) {
    for (id, relation) in object(owner, "relatedTo").into_iter().flatten() {
        let value = uids.and_then(|uids| uids.get(id.as_str())).unwrap_or(id);
        if value.is_empty() || !text_ok(value) {
            continue;
        }
        let types: Vec<String> = relation
            .as_object()
            .map(|relation| set(relation, "relation"))
            .unwrap_or_default()
            .into_iter()
            .filter(|kind| token_ok(kind))
            .collect();
        let mut lines: Vec<Line> = if types.is_empty() {
            vec![Line::new("RELATED-TO", text(value))]
        } else {
            types
                .iter()
                .map(|kind| {
                    Line::new("RELATED-TO", text(value)).with("RELTYPE", kind.to_ascii_uppercase())
                })
                .collect()
        };
        noted(
            converted,
            &patch::pointer(&["relatedTo", id.as_str()]),
            &mut lines[0],
            &["RELTYPE"],
        );
        out.properties.extend(lines);
    }
}

/// ATTACH, IMAGE, URL and LINK (section 3.4): ATTACH for an enclosure,
/// IMAGE for an icon, URL for the first page that describes the object
/// and LINK for any other, or for one that the `iCalendar` member says
/// was a LINK.
fn links_to(
    links: &Map<String, Value>,
    converted: Option<&Map<String, Value>>,
    out: &mut Component,
) {
    let mut url = out.properties.iter().any(|line| line.name == "URL");
    for (key, link) in links {
        let Some(link) = link.as_object() else {
            continue;
        };
        let Some(href) = string(link, "href") else {
            continue;
        };
        if !is_id(key) {
            continue;
        }
        let path = patch::pointer(&["links", key.as_str()]);
        let rel = string(link, "rel").unwrap_or("enclosure");
        let content_type = string(link, "contentType");
        let name = match (origin(converted, &path), rel) {
            (Some("link"), _) => "LINK",
            // RFC 5545 allows one URL, but the importer reads each.
            (Some("url"), "describedby") => "URL",
            (_, "enclosure") => "ATTACH",
            (_, "icon") => "IMAGE",
            (_, "describedby") if !url => "URL",
            _ => "LINK",
        };
        let data = match name {
            "ATTACH" | "IMAGE" => binary(href, content_type),
            _ => None,
        };
        let mut line = match data {
            Some(data) => Line::new(name, data)
                .with("VALUE", "BINARY")
                .with("ENCODING", "BASE64"),
            None if uri_ok(href) => Line::new(name, href),
            None => continue,
        };
        if name == "LINK" {
            if !param_ok(rel) {
                continue;
            }
            line.params.push(Param::new("VALUE", "URI"));
            line.params.push(Param::new("LINKREL", rel));
        }
        if name == "URL" {
            url = true;
        }
        if *key != uuid5(&line.value) {
            line.params.push(Param::new("JSID", key.clone()));
        }
        // A URL carries its address only; the rest travels in JSPROPs.
        if name != "URL" {
            if let Some(format) = content_type.filter(|format| param_ok(format)) {
                line.params.push(Param::new("FMTTYPE", format));
            }
            if let Some(title) = string(link, "title").filter(|title| param_ok(title)) {
                let param = if name == "LINK" { "LABEL" } else { "FILENAME" };
                line.params.push(Param::new(param, title));
            }
            if let Some(size) = link.get("size").and_then(Value::as_u64) {
                line.params.push(Param::new("SIZE", size.to_string()));
            }
        }
        if name == "IMAGE" {
            let display: Vec<String> = set(link, "display")
                .into_iter()
                .filter(|item| token_ok(item))
                .map(|item| item.to_ascii_uppercase())
                .collect();
            if !display.is_empty() {
                line.params.push(Param {
                    name: "DISPLAY".into(),
                    values: display,
                });
            }
        }
        noted(converted, &path, &mut line, LINK_PARAMS);
        out.push(line);
    }
}

/// The UID of the VALARM of an alert: one the `iCalendar` member keeps,
/// otherwise its key when that is a UUID or other alerts relate to it.
fn alarm_uid(key: &str, alert: &Map<String, Value>, targets: &HashSet<&str>) -> Option<String> {
    Ical::of(alert)
        .properties
        .into_iter()
        .find(|line| line.name == "UID")
        .map(|line| unescape(&line.value))
        .or_else(|| (uuid_shaped(key) || targets.contains(key)).then(|| key.to_owned()))
}

/// A VALARM (section 3.1). `None` for an alert whose action or trigger
/// can't be written: it travels whole in a JSPROP.
fn valarm(
    key: &str,
    alert: &Map<String, Value>,
    uids: &HashMap<&str, String>,
    title: Option<&str>,
) -> Option<Component> {
    if !is_id(key) {
        return None;
    }
    let ical = Ical::of(alert);
    let converted = ical.converted;
    let action = match string(alert, "action") {
        // RFC 5545 requires an ACTION, which may be kept.
        None => (!ical.keeps("ACTION")).then_some("DISPLAY"),
        Some("display") => Some("DISPLAY"),
        Some("email") => Some("EMAIL"),
        Some(_) => return None,
    };
    let trigger = object(alert, "trigger")?;
    let mut trigger_line = match string(trigger, "@type") {
        None | Some("OffsetTrigger") => {
            let offset = Duration::parse(string(trigger, "offset")?)?;
            let line = Line::new("TRIGGER", offset.to_string());
            match string(trigger, "relativeTo") {
                Some("end") => line.with("RELATED", "END"),
                _ => line,
            }
        }
        Some("AbsoluteTrigger") => {
            let when = utc(string(trigger, "when"))?;
            Line::new("TRIGGER", time::ical_utc(when)).with("VALUE", "DATE-TIME")
        }
        Some(_) => return None,
    };
    let mut out = Component::new("VALARM");
    // The importer takes the first JSID for the key, then the UID, so a
    // JSID names it unless a UID the alert doesn't keep does and the alert
    // keeps no JSID that would come first.
    let uid = uids.get(key).filter(|_| !ical.keeps("UID"));
    if uid.is_none() || ical.keeps("JSID") {
        out.push(Line::new("JSID", text(key)));
    }
    if let Some(uid) = uid {
        out.push(Line::new("UID", text(uid)));
    }
    if let Some(action) = action {
        let mut line = Line::new("ACTION", action);
        noted(converted, "action", &mut line, &[]);
        out.push(line);
    }
    noted(
        converted,
        "trigger",
        &mut trigger_line,
        &["RELATED", "TZID"],
    );
    out.push(trigger_line);
    if let Some(when) = utc(string(alert, "acknowledged")) {
        let mut line = Line::new("ACKNOWLEDGED", time::ical_utc(when));
        noted(converted, "acknowledged", &mut line, &["TZID"]);
        out.push(line);
    }
    relations_to(alert, converted, Some(uids), &mut out);
    // RFC 5545 requires a DESCRIPTION, and a SUMMARY for email; derived,
    // they convert to nothing.
    let summary = title.unwrap_or("Reminder");
    if !ical.keeps("DESCRIPTION") {
        out.push(Line::new("DESCRIPTION", text(summary)).with("DERIVED", "TRUE"));
    }
    if action == Some("EMAIL") && !ical.keeps("SUMMARY") {
        out.push(Line::new("SUMMARY", text(summary)).with("DERIVED", "TRUE"));
    }
    out.properties.extend(ical.properties);
    out.components.extend(ical.components);
    Some(out)
}

/// The VTIMEZONE of a zone the database has, for times from `start` (ms
/// since the epoch) on. Making one walks the zone's rules for millennia,
/// so the last few made are kept: every start after the same transition
/// gets the same one.
fn vtimezone(zone: &str, start: i64) -> Option<Component> {
    type Made = (String, Option<i64>, Option<Component>);
    static RECENT: Mutex<VecDeque<Made>> = Mutex::new(VecDeque::new());
    const KEPT: usize = 16;
    let clock = jiff::tz::db().get(zone).ok()?;
    let at = jiff::Timestamp::from_millisecond(start).ok()?;
    let after = clock
        .preceding(at)
        .next()
        .map(|transition| transition.timestamp().as_millisecond());
    let found = |recent: &mut VecDeque<Made>| {
        let index = recent
            .iter()
            .position(|(name, from, _)| name == zone && *from == after)?;
        let made = recent.remove(index)?;
        let component = made.2.clone();
        recent.push_front(made);
        Some(component)
    };
    if let Some(component) = found(&mut RECENT.lock().unwrap_or_else(PoisonError::into_inner)) {
        return component;
    }
    let component = make_vtimezone(zone, start);
    let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
    if found(&mut recent).is_none() {
        recent.push_front((zone.to_owned(), after, component.clone()));
        recent.truncate(KEPT);
    }
    component
}

fn make_vtimezone(zone: &str, start: i64) -> Option<Component> {
    let lines = crate::calendar::vtimezone(zone, start)?;
    let calendar = ical::parse(&format!(
        "BEGIN:VCALENDAR\r\n{}\r\nEND:VCALENDAR\r\n",
        lines.join("\r\n")
    ))
    .ok()?;
    calendar
        .components
        .into_iter()
        .find(|component| component.name == "VTIMEZONE")
}
