//! Events made or edited on this device as the CalendarEvent objects and
//! PatchObjects that upload them (draft-ietf-jmap-calendars section 5.9,
//! RFC 8620 section 5.3), and their merge with what the server changed
//! meanwhile.
//!
//! The app keeps every event as iCalendar, so an edit is the difference
//! between the event its edited copy reads as and the event the copy it was
//! written over reads as, both read through [`from_icalendar_for_jmap`] in
//! the form [`normalize`] gives. What the server changed since is the same
//! difference to the copy the server has now. Edits of members the server
//! left alone go onto the server's own event, so what it keeps that
//! iCalendar doesn't show stays as it is. Objects differ member by member
//! and arrays as a whole, as a PatchObject can't point into an array, and
//! each occurrence changed apart differs by the members its patch sets.

use super::import::from_icalendar_for_jmap;
use super::{Error, Event, MAPS, VERSION, normalize};
use crate::jsconvert::patch;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// The members of a CalendarEvent that JMAP adds to the JSCalendar Event it
/// is (draft section 5), and those Cyrus adds, which an upload never sets.
const JMAP_MEMBERS: [&str; 14] = [
    "id",
    "baseEventId",
    "calendarIds",
    "isDraft",
    "isOrigin",
    "useDefaultAlerts",
    "utcStart",
    "utcEnd",
    "mayInviteSelf",
    "mayInviteOthers",
    "hideAttendees",
    "x-href",
    "blobId",
    "debugBlobId",
];

/// The members an upload leaves to the server: `method`, which no
/// CalendarEvent has; the product, creation time, last update and
/// sequence, which the server sets as the event's origin (draft section
/// 5.9); and [`ICALENDAR`].
const SERVER_MEMBERS: [&str; 6] = [
    "method", "prodId", "created", "updated", "sequence", ICALENDAR,
];

/// The member of the mapping (its section 5.1) that keeps what iCalendar
/// has and JSCalendar doesn't, such as an alarm's DESCRIPTION. Stalwart
/// ignores it and Cyrus refuses it, in the event and in the objects that
/// may carry one.
const ICALENDAR: &str = "iCalendar";

/// The maps of an event whose objects may carry an `iCalendar` member of
/// their own: alerts, locations and participants (mapping section 5.1).
const WITH_ICALENDAR: [&str; 3] = ["alerts", "locations", "participants"];

/// The members of an event that are the user's own in a shared calendar
/// (draft section 5.4), the only ones the user may change in an event whose
/// server isn't its origin.
const PER_USER: [&str; 5] = [
    "keywords",
    "color",
    "freeBusyStatus",
    "useDefaultAlerts",
    "alerts",
];

/// The members of a participant that change as they answer.
const ANSWER: [&str; 5] = [
    "participationComment",
    "participationStatus",
    "scheduleSequence",
    "scheduleStatus",
    "scheduleUpdated",
];

/// The members that say when a series' occurrences come, by which those
/// changed apart are known.
const TIMING: [&str; 5] = [
    "excludedRecurrenceRules",
    "recurrenceRule",
    "recurrenceRules",
    "start",
    "timeZone",
];

const OVERRIDES: &str = "recurrenceOverrides";

/// The path of a member and its new value, none when it's gone. In the
/// patch of an occurrence a member may be set to null.
type Change = (Vec<String>, Option<Value>);

/// The event `uid` itself that the iCalendar `ical` holds, apart from its
/// occurrences, without what an upload leaves out.
fn event_of(ical: &str, uid: &str) -> Result<Event, Error> {
    let mut event = from_icalendar_for_jmap(ical)?
        .into_iter()
        .find(|event| {
            event.get("uid").and_then(Value::as_str) == Some(uid)
                && event.get("recurrenceId").is_none_or(Value::is_null)
        })
        .ok_or_else(|| Error::new("the copy doesn't hold the event itself"))?;
    strip(&mut event);
    Ok(event)
}

/// Takes out what an upload leaves to the server or to JMAP, also from the
/// objects of the event that may carry an `iCalendar` member (see
/// [`WITH_ICALENDAR`]) and from the patches of occurrences.
fn strip(event: &mut Map<String, Value>) {
    let left_out =
        |member: &str| JMAP_MEMBERS.contains(&member) || SERVER_MEMBERS.contains(&member);
    event.retain(|member, _| !left_out(member.as_str()));
    for map in WITH_ICALENDAR {
        if let Some(objects) = event.get_mut(map) {
            strip_objects(objects);
        }
    }
    if let Some(Value::Object(overrides)) = event.get_mut(OVERRIDES) {
        for patch in overrides.values_mut() {
            if let Value::Object(patch) = patch {
                patch.retain(|pointer, _| {
                    let path = patch::tokens(pointer);
                    let nested = matches!(
                        path.as_slice(),
                        [map, _, member, ..]
                            if WITH_ICALENDAR.contains(&map.as_str()) && member == ICALENDAR
                    );
                    !nested && path.first().is_none_or(|first| !left_out(first.as_str()))
                });
                for (pointer, value) in patch.iter_mut() {
                    match patch::tokens(pointer).as_slice() {
                        [map] if WITH_ICALENDAR.contains(&map.as_str()) => strip_objects(value),
                        [map, _] if WITH_ICALENDAR.contains(&map.as_str()) => {
                            if let Value::Object(object) = value {
                                object.remove(ICALENDAR);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// Takes the `iCalendar` member out of each object of a map of them.
fn strip_objects(objects: &mut Value) {
    if let Value::Object(objects) = objects {
        for object in objects.values_mut() {
            if let Value::Object(object) = object {
                object.remove(ICALENDAR);
            }
        }
    }
}

/// The event `uid` of the iCalendar `ical`, to create on a server: what it
/// reads as, with the type and version the server needs (Cyrus refuses an
/// event without them), and without its calendars, which the caller names.
/// The server chooses the address its guests answer to (draft section
/// 5.9).
pub fn creation(ical: &str, uid: &str) -> Result<Event, Error> {
    let mut event = event_of(ical, uid)?;
    event.remove("organizerCalendarAddress");
    event.insert("@type".into(), "Event".into());
    event.insert("version".into(), VERSION.into());
    Ok(event)
}

/// Whether the server's copy `current` of an event reads otherwise than
/// `base`, the copy it was, as when the server changed an event that was
/// deleted here meanwhile.
pub fn changed(base: &str, current: &str) -> Result<bool, Error> {
    fn read(ical: &str) -> Result<Vec<Map<String, Value>>, Error> {
        let mut events = from_icalendar_for_jmap(ical)?
            .into_iter()
            .map(|mut event| {
                strip(&mut event);
                normalize(&event)
            })
            .collect::<Vec<_>>();
        events.sort_by_key(|event| {
            ["uid", "recurrenceId"].map(|member| {
                event
                    .get(member)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            })
        });
        Ok(events)
    }
    Ok(read(base)? != read(current)?)
}

/// What uploading an edit comes to (see [`edits`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    /// The PatchObject of the server's event, empty when the edit changes
    /// nothing the server has.
    Patch(Map<String, Value>),
    /// The server changed what the edit changes, and otherwise: its copy
    /// wins.
    Conflict,
}

/// The upload of the edit that `mine` holds of the copy `base` of the event
/// `uid`, onto `server`, the server's event, which reads as its copy
/// `current`. The edit goes onto what the server changed since `base`,
/// unless the server changed what it changes, and otherwise. A guest's
/// answer doesn't keep the guest on an event they were taken off here, and
/// a series that moved on one side conflicts with occurrences changed on
/// the other, as those are known by the times the series gave them.
///
/// Where the server's event lacks what holds an edited member, a map of the
/// event starts empty and an entry of one comes whole. An occurrence comes
/// whole, so that a member its patch sets to null does (draft section
/// 5.9.1).
pub fn edits(
    base: &str,
    mine: &str,
    current: &str,
    server: &Map<String, Value>,
    uid: &str,
) -> Result<Edit, Error> {
    let before = normalize(&event_of(base, uid)?);
    let mut after = normalize(&event_of(mine, uid)?);
    let now = normalize(&event_of(current, uid)?);
    keep_location_key(&before, &mut after);
    let mine = changes(&after, &before);
    let theirs = changes(&now, &before);
    let after = Value::Object(after);
    let mut pending: Vec<Vec<String>> = Vec::new();
    for (path, value) in mine {
        if find(&now, &path) == value.as_ref() {
            continue;
        }
        if theirs
            .iter()
            .any(|(other, _)| overlaps(&path, value.as_ref(), other))
        {
            return Ok(Edit::Conflict);
        }
        pending.push(path);
    }

    // The event as both sides made it, in the form the conversion gives.
    let mut both = now;
    for path in &pending {
        match occurrence_member(path) {
            Some((key, pointer)) => {
                let patch = occurrence(&mut both, key, &after);
                match find_in(&after, &[OVERRIDES, key, pointer]) {
                    Some(value) => patch.insert(pointer.to_owned(), value.clone()),
                    None => patch.remove(pointer),
                };
            }
            None => transplant(&mut both, path, &after),
        }
    }
    let both = Value::Object(both);

    // The same changes on the server's event.
    let mut target = server.clone();
    strip(&mut target);
    let mut merged = target.clone();
    for path in &pending {
        let path = match path.first() {
            Some(first) if first == OVERRIDES && path.len() > 2 => &path[..2],
            _ => &path[..],
        };
        transplant(&mut merged, path, &both);
    }
    if !target.contains_key("organizerCalendarAddress") {
        merged.remove("organizerCalendarAddress");
    }
    let dangling = match (merged.get("mainLocationId"), merged.get("locations")) {
        (Some(Value::String(main)), Some(Value::Object(locations))) => {
            !locations.contains_key(main)
        }
        (Some(_), _) => true,
        (None, _) => false,
    };
    if dangling {
        merged.remove("mainLocationId");
    }

    Ok(Edit::Patch(upload_patch(&target, &merged)))
}

/// The PatchObject that turns the server's event `server` into `changed`:
/// each member that differs, down to where both have it, and each
/// occurrence that differs whole, so that a member its patch sets to null
/// does (draft section 5.9.1).
pub(super) fn upload_patch(
    server: &Map<String, Value>,
    changed: &Map<String, Value>,
) -> Map<String, Value> {
    let changed = Value::Object(changed.clone());
    let mut out = Map::new();
    for (path, value) in patch::diff(&changed, &Value::Object(server.clone())) {
        let (path, value) = match path.first() {
            Some(first) if first == OVERRIDES && path.len() > 2 => {
                let path = path[..2].to_vec();
                let value = find_in(&changed, &path).cloned().unwrap_or(Value::Null);
                (path, value)
            }
            _ => (path, value),
        };
        out.insert(patch::pointer(&path), value);
    }
    out
}

/// The alerts of the event `uid` itself in the iCalendar `ical`, as an
/// upload sets them whole: null when it has none.
pub fn alerts_of(ical: &str, uid: &str) -> Result<Value, Error> {
    Ok(event_of(ical, uid)?.remove("alerts").unwrap_or(Value::Null))
}

/// Whether the PatchObject `patch` of the server's event `server` changes
/// only the members of an event that are the user's own (see
/// [`PER_USER`]), also in its occurrences (see [`changes_only`]).
pub fn per_user_only(patch: &Map<String, Value>, server: &Map<String, Value>) -> bool {
    changes_only(patch, server, |path| {
        path.first()
            .is_some_and(|first| PER_USER.contains(&first.as_str()))
    })
}

/// Whether the PatchObject `patch` of the server's event `server` changes
/// only what `allowed` admits, by the path of each member, in the event or
/// its occurrences. Occurrences may come whole in a patch, as the event's
/// map of them or one each (see [`edits`]), so they are told by what they
/// change of the server's.
fn changes_only(
    patch: &Map<String, Value>,
    server: &Map<String, Value>,
    allowed: impl Fn(&[String]) -> bool,
) -> bool {
    let empty = Map::new();
    let kept = server
        .get(OVERRIDES)
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    // Whether the occurrence `key` as `new` has it, none when it goes,
    // differs from the server's only in what is allowed.
    let changed_only = |key: &str, new: Option<&Value>| {
        let new = match new {
            Some(Value::Object(new)) => new,
            _ => return false,
        };
        let old = kept.get(key).and_then(Value::as_object).unwrap_or(&empty);
        new.keys()
            .chain(old.keys())
            .filter(|member| new.get(*member) != old.get(*member))
            .all(|member| allowed(&patch::tokens(member)))
    };
    patch.iter().all(|(pointer, value)| {
        let path = patch::tokens(pointer);
        match path.as_slice() {
            [first] if first == OVERRIDES => value.as_object().is_some_and(|overrides| {
                overrides
                    .keys()
                    .chain(kept.keys())
                    .all(|key| changed_only(key, overrides.get(key)))
            }),
            [first, key] if first == OVERRIDES => changed_only(key, Some(value)),
            [first, key, member, rest @ ..] if first == OVERRIDES => {
                kept.contains_key(key) && allowed(&[patch::tokens(member), rest.to_vec()].concat())
            }
            _ => allowed(&path),
        }
    })
}

/// Whether the PatchObject `patch` of the server's event `server` changes
/// only how the participant whose calendar address is the email `address`
/// answers (see [`ANSWER`]), in the event or its occurrences (see
/// [`changes_only`]): an answer to an invitation, which a guest may give
/// in an event whose server isn't its origin (draft section 5.9.2).
pub fn answer_only(patch: &Map<String, Value>, server: &Map<String, Value>, address: &str) -> bool {
    let theirs: Vec<&str> = server
        .get("participants")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, participant)| {
            participant
                .get("calendarAddress")
                .and_then(Value::as_str)
                .map(str::trim)
                .and_then(|uri| {
                    uri.get(..7)
                        .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
                        .map(|_| uri[7..].trim())
                })
                .is_some_and(|email| email.eq_ignore_ascii_case(address.trim()))
        })
        .map(|(id, _)| id.as_str())
        .collect();
    let answers = |path: &[String]| match path {
        [member, id, field] => {
            member == "participants"
                && theirs.contains(&id.as_str())
                && ANSWER.contains(&field.as_str())
        }
        _ => false,
    };
    !patch.is_empty() && changes_only(patch, server, answers)
}

/// The changes that turn `before` into `after`. A map of the event that
/// comes or goes whole changes by its entries, and so do the occurrences
/// changed apart, each by the members its patch sets.
fn changes(after: &Map<String, Value>, before: &Map<String, Value>) -> Vec<Change> {
    let mut out = Vec::new();
    let members: BTreeSet<&String> = after.keys().chain(before.keys()).collect();
    for member in members {
        let (new, old) = (after.get(member), before.get(member));
        if new == old {
            continue;
        }
        let maps = new.is_none_or(Value::is_object) && old.is_none_or(Value::is_object);
        if member == OVERRIDES && maps {
            occurrence_changes(new, old, &mut out);
        } else if let (Some(new @ Value::Object(_)), Some(old @ Value::Object(_))) = (new, old) {
            for (mut path, value) in patch::diff(new, old) {
                path.insert(0, member.clone());
                out.push((path, Some(value).filter(|value| !value.is_null())));
            }
        } else if maps && MAPS.contains(&member.as_str()) {
            let empty = Map::new();
            let new = new.and_then(Value::as_object).unwrap_or(&empty);
            let old = old.and_then(Value::as_object).unwrap_or(&empty);
            let keys: BTreeSet<&String> = new.keys().chain(old.keys()).collect();
            for key in keys {
                if new.get(key) != old.get(key) {
                    out.push((vec![member.clone(), key.clone()], new.get(key).cloned()));
                }
            }
        } else {
            out.push((vec![member.clone()], new.cloned()));
        }
    }
    out
}

/// The changes of the occurrences changed apart, `new` from `old`: an
/// occurrence by the members its patch sets, or whole when it comes or
/// goes.
fn occurrence_changes(new: Option<&Value>, old: Option<&Value>, out: &mut Vec<Change>) {
    let empty = Map::new();
    let new = new.and_then(Value::as_object).unwrap_or(&empty);
    let old = old.and_then(Value::as_object).unwrap_or(&empty);
    let keys: BTreeSet<&String> = new.keys().chain(old.keys()).collect();
    for key in keys {
        match (new.get(key), old.get(key)) {
            (a, b) if a == b => {}
            (Some(Value::Object(a)), Some(Value::Object(b))) => {
                let pointers: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
                for pointer in pointers {
                    if a.get(pointer) != b.get(pointer) {
                        let path = vec![OVERRIDES.to_owned(), key.clone(), pointer.clone()];
                        out.push((path, a.get(pointer).cloned()));
                    }
                }
            }
            (a, _) => out.push((vec![OVERRIDES.to_owned(), key.clone()], a.cloned())),
        }
    }
}

/// Whether the change of `mine` to `value` and a change of `theirs` can't
/// both be kept.
fn overlaps(mine: &[String], value: Option<&Value>, theirs: &[String]) -> bool {
    let (a, b) = (semantic(mine), semantic(theirs));
    if a.starts_with(&b) || b.starts_with(&a) {
        // A guest taken off here, who answered meanwhile.
        let answered = value.is_none()
            && a.len() >= 2
            && a[a.len() - 2] == "participants"
            && b.len() > a.len()
            && ANSWER.contains(&b[a.len()].as_str());
        return !answered;
    }
    let timing = |path: &[String]| {
        path.first()
            .is_some_and(|first| TIMING.contains(&first.as_str()))
    };
    let occurrence = |path: &[String]| path.first().is_some_and(|first| first == OVERRIDES);
    (timing(mine) && occurrence(theirs)) || (occurrence(mine) && timing(theirs))
}

/// A path with the pointer of a member an occurrence's patch sets as the
/// path it points at, so that paths in and out of patches compare.
fn semantic(path: &[String]) -> Vec<String> {
    match path {
        [first, key, pointer, rest @ ..] if first == OVERRIDES => {
            let mut out = vec![first.clone(), key.clone()];
            out.extend(patch::tokens(pointer));
            out.extend(rest.iter().cloned());
            out
        }
        _ => path.to_vec(),
    }
}

/// The occurrence and the member its patch sets that `path` names, if it
/// names one.
fn occurrence_member(path: &[String]) -> Option<(&str, &str)> {
    match path {
        [first, key, pointer] if first == OVERRIDES => Some((key.as_str(), pointer.as_str())),
        _ => None,
    }
}

/// The patch of the occurrence `key` of `event`, as `source` has it when
/// `event` has none.
fn occurrence<'a>(
    event: &'a mut Map<String, Value>,
    key: &str,
    source: &Value,
) -> &'a mut Map<String, Value> {
    let overrides = event
        .entry(OVERRIDES)
        .or_insert_with(|| Value::Object(Map::new()));
    if !overrides.is_object() {
        *overrides = Value::Object(Map::new());
    }
    let overrides = overrides.as_object_mut().expect("an object");
    let patch = overrides.entry(key).or_insert_with(|| {
        find_in(source, &[OVERRIDES, key])
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()))
    });
    if !patch.is_object() {
        *patch = Value::Object(Map::new());
    }
    patch.as_object_mut().expect("an object")
}

/// Sets the member at `path` of `target` as `source` has it, or takes it
/// out when `source` has none. Where `target` lacks what holds it, a map of
/// the event starts empty, and an entry of one or any other object comes
/// whole as `source` has it.
fn transplant(target: &mut Map<String, Value>, path: &[String], source: &Value) {
    let mut depth = 1;
    while depth < path.len() && matches!(find(target, &path[..depth]), Some(Value::Object(_))) {
        depth += 1;
    }
    let map = path[0] == OVERRIDES || MAPS.contains(&path[0].as_str());
    if depth == 1 && path.len() > 1 && map {
        target.insert(path[0].clone(), Value::Object(Map::new()));
        depth = 2;
    }
    let path = &path[..depth];
    let value = find_in(source, path).cloned();
    let (last, parents) = path.split_last().expect("a path names a member");
    let mut node = &mut *target;
    for token in parents {
        node = match node.get_mut(token) {
            Some(Value::Object(child)) => child,
            _ => return,
        };
    }
    match value {
        Some(value) => node.insert(last.clone(), value),
        None => node.remove(last),
    };
}

/// The member at `path` of `event`, if it has one.
fn find<'a>(event: &'a Map<String, Value>, path: &[String]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    rest.iter()
        .try_fold(event.get(first)?, |node, token| node.get(token))
}

/// The member at `path` of `root`, if it has one.
fn find_in<'a, S: AsRef<str>>(root: &'a Value, path: &[S]) -> Option<&'a Value> {
    path.iter()
        .try_fold(root, |node, token| node.get(token.as_ref()))
}

/// Keeps the key of the one location of an event that an edit here
/// replaced by another. The location's key comes from its LOCATION line,
/// which an edit writes anew, while the server may name the location
/// elsewhere, as by `mainLocationId`.
fn keep_location_key(before: &Map<String, Value>, after: &mut Map<String, Value>) {
    let (Some(Value::Object(old)), Some(Value::Object(new))) =
        (before.get("locations"), after.get("locations"))
    else {
        return;
    };
    let (Some(old_key), Some(new_key)) = (old.keys().next(), new.keys().next()) else {
        return;
    };
    if old.len() != 1 || new.len() != 1 || old_key == new_key {
        return;
    }
    let (old_key, new_key) = (old_key.clone(), new_key.clone());
    if let Some(Value::Object(locations)) = after.get_mut("locations")
        && let Some(location) = locations.remove(&new_key)
    {
        locations.insert(old_key.clone(), location);
    }
    if after.get("mainLocationId").and_then(Value::as_str) == Some(new_key.as_str()) {
        after.insert("mainLocationId".into(), old_key.into());
    }
}

#[cfg(test)]
mod tests {
    use super::super::from_icalendar;
    use super::*;
    use serde_json::json;

    const UID: &str = "standup@example.com";

    /// An iCalendar object of the weekly standup, with `extra` lines in its
    /// series and `overrides` VEVENTs after it.
    fn standup(extra: &str, overrides: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Server//EN\r\n\
             BEGIN:VEVENT\r\nUID:{UID}\r\nDTSTAMP:20261201T090000Z\r\nSEQUENCE:2\r\n\
             DTSTART;TZID=Europe/Berlin:20261207T093000\r\nDURATION:PT15M\r\n\
             RRULE:FREQ=WEEKLY;BYDAY=MO\r\nSUMMARY:Standup\r\n{extra}END:VEVENT\r\n\
             {overrides}END:VCALENDAR\r\n"
        )
    }

    /// The standup's occurrence of `day` (as 20261214), moved to `start`
    /// (as 110000), with `extra` lines.
    fn moved(day: &str, start: &str, extra: &str) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:{UID}\r\nRECURRENCE-ID;TZID=Europe/Berlin:{day}T093000\r\n\
             DTSTAMP:20261218T120000Z\r\nDTSTART;TZID=Europe/Berlin:{day}T{start}\r\n\
             DURATION:PT15M\r\nSUMMARY:Standup\r\n{extra}END:VEVENT\r\n"
        )
    }

    /// The server's event of the copy `ical`: what it reads as, in a
    /// calendar, with what the server keeps that iCalendar doesn't show.
    fn served(ical: &str) -> Map<String, Value> {
        let mut event = from_icalendar(ical).unwrap().remove(0);
        event.insert("id".into(), "e1".into());
        event.insert("calendarIds".into(), json!({"c1": true}));
        event.insert("isOrigin".into(), true.into());
        event.insert("useDefaultAlerts".into(), false.into());
        event.insert("example.com:team".into(), "platform".into());
        event
    }

    fn patch_of(edit: Edit) -> Map<String, Value> {
        match edit {
            Edit::Patch(patch) => patch,
            Edit::Conflict => panic!("a conflict"),
        }
    }

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn key(value: &str) -> String {
        super::super::uuid5(value)
    }

    #[test]
    fn formatted_alternate_descriptions_reach_jmap_and_read_back() {
        let plain = standup("DESCRIPTION:Bring the numbers\r\n", "");
        for html in [
            "<div>Bring the <b>numbers</b></div>",
            "<blockquote>Bring the numbers</blockquote>",
        ] {
            let formatted =
                format!("DESCRIPTION:Bring the numbers\r\nX-ALT-DESC;FMTTYPE=text/html:{html}\r\n");
            let mine = standup(&formatted, &moved("20261214", "110000", &formatted));
            let created = creation(&mine, UID).unwrap();
            assert_eq!(created["description"], json!(html));
            assert_eq!(created["descriptionContentType"], json!("text/html"));
            assert!(!created.contains_key("iCalendar"));
            let overrides = created["recurrenceOverrides"].as_object().unwrap();
            for patch in overrides.values() {
                assert!(patch.get("description").is_none(), "{patch}");
                assert!(patch.get("descriptionContentType").is_none(), "{patch}");
            }

            let back = super::super::to_icalendar(&created).unwrap();
            let read = crate::calendar::editor::read(&back, UID, None)
                .html
                .unwrap();
            assert!(
                read.contains(if html.contains("<b>") {
                    "<b>numbers</b>"
                } else {
                    "blockquote"
                }),
                "{read}"
            );

            let patch = patch_of(edits(&plain, &mine, &plain, &served(&plain), UID).unwrap());
            assert_eq!(patch["description"], json!(html));
            assert_eq!(patch["descriptionContentType"], json!("text/html"));

            let server = created.clone();
            let removed = patch_of(edits(&back, &plain, &back, &server, UID).unwrap());
            assert_eq!(removed["description"], json!("Bring the numbers"));
            assert_eq!(removed["descriptionContentType"], Value::Null);
        }

        let stale = standup(
            "DESCRIPTION:Newer text\r\nX-ALT-DESC;FMTTYPE=text/html:<b>Old text</b>\r\n",
            "",
        );
        let created = creation(&stale, UID).unwrap();
        assert_eq!(created["description"], json!("Newer text"));
        assert!(!created.contains_key("descriptionContentType"));
    }

    /// Lists and links read as more than their words in plain text, and the
    /// server's copy still opens formatted.
    #[test]
    fn formatted_lists_and_links_read_back_formatted() {
        for html in [
            "<ul><li>Tea</li><li>Cake</li></ul>",
            "<ol><li>Tea</li><li>Cake</li></ol>",
            "<div>See <a href=\"https://example.com/plan\">the plan</a></div>",
        ] {
            let text = crate::calendar::editor::html_plain_text(html);
            let mine = standup(
                &format!(
                    "DESCRIPTION:{}\r\nX-ALT-DESC;FMTTYPE=text/html:{html}\r\n",
                    text.trim().replace('\n', "\\n")
                ),
                "",
            );
            let created = creation(&mine, UID).unwrap();
            assert_eq!(created["description"], json!(html));
            let back = super::super::to_icalendar(&created).unwrap();
            assert_eq!(
                crate::calendar::parse_ics(&back)[0].description.as_deref(),
                Some(text.trim()),
                "{back}"
            );
            assert!(
                crate::calendar::editor::read(&back, UID, None)
                    .html
                    .is_some(),
                "{back}"
            );
        }
    }

    /// A date with a description of its own says its type too, where the
    /// series has the other.
    #[test]
    fn a_date_keeps_the_type_of_its_own_description() {
        let bold = "DESCRIPTION:Bring tea\r\nX-ALT-DESC;FMTTYPE=text/html:<b>Bring tea</b>\r\n";
        let plain = "DESCRIPTION:Bring cake\r\n";
        for (series, date, description, kind) in [
            (bold, plain, "Bring cake", Value::Null),
            (plain, bold, "<b>Bring tea</b>", json!("text/html")),
        ] {
            let base = standup(series, "");
            let mine = standup(series, &moved("20261214", "093000", date));
            let server = creation(&base, UID).unwrap();
            let patch = patch_of(edits(&base, &mine, &base, &server, UID).unwrap());
            let changed = &patch["recurrenceOverrides"]["2026-12-14T09:30:00"];
            assert_eq!(changed["description"], json!(description), "{patch:?}");
            assert_eq!(changed.get("descriptionContentType"), Some(&kind));

            let mut now = server.clone();
            now.extend(patch);
            let back = super::super::to_icalendar(&now).unwrap();
            let at = crate::calendar::parse_ics(&back)
                .iter()
                .find_map(|event| event.recurrence_id_ms);
            assert!(at.is_some(), "{back}");
            let read = crate::calendar::editor::read(&back, UID, at);
            assert_eq!(read.html.is_some(), !kind.is_null(), "{back}");
        }
    }

    /// Formatting made here and text changed elsewhere are never mixed, and
    /// new plain text takes the type away with the old description.
    #[test]
    fn a_description_changed_on_both_sides_conflicts_whole() {
        let base = standup("DESCRIPTION:Bring tea\r\n", "");
        let mine = standup(
            "DESCRIPTION:Bring tea\r\nX-ALT-DESC;FMTTYPE=text/html:<b>Bring tea</b>\r\n",
            "",
        );
        let now = standup("DESCRIPTION:Bring cake\r\n", "");
        assert_eq!(
            edits(&base, &mine, &now, &served(&now), UID).unwrap(),
            Edit::Conflict
        );
        assert_eq!(
            edits(&mine, &now, &mine, &creation(&mine, UID).unwrap(), UID).unwrap(),
            Edit::Patch(object(json!({
                "description": "Bring cake",
                "descriptionContentType": null,
            })))
        );
    }

    #[test]
    fn an_edit_goes_up_as_the_members_it_changes() {
        let base = standup("", "");
        let mine = standup("LOCATION:Room 4\r\n", "")
            .replace("SUMMARY:Standup", "SUMMARY:Daily standup")
            .replace("DTSTAMP:20261201T090000Z", "DTSTAMP:20261218T120000Z")
            .replace("SEQUENCE:2", "SEQUENCE:3");
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        // The stamp and sequence are the server's to set.
        assert_eq!(
            patch,
            object(json!({
                "title": "Daily standup",
                "locations": {key("Room 4"): {"name": "Room 4"}},
            }))
        );
    }

    #[test]
    fn an_edit_that_changes_nothing_goes_up_as_nothing() {
        let base = standup("", "");
        let restamped = base.replace("DTSTAMP:20261201T090000Z", "DTSTAMP:20261218T120000Z");
        assert_eq!(
            edits(&base, &restamped, &base, &served(&base), UID).unwrap(),
            Edit::Patch(Map::new())
        );
        assert!(!changed(&base, &restamped).unwrap());
        assert!(changed(&base, &base.replace("SUMMARY:Standup", "SUMMARY:Retro")).unwrap());
    }

    #[test]
    fn edits_of_different_members_merge_with_the_servers() {
        let base = standup("", "");
        let mine = base.replace("SUMMARY:Standup", "SUMMARY:Daily standup");
        let current = standup("DESCRIPTION:Bring the numbers\r\n", "");
        let patch = patch_of(edits(&base, &mine, &current, &served(&current), UID).unwrap());
        assert_eq!(patch, object(json!({"title": "Daily standup"})));
    }

    #[test]
    fn a_member_both_changed_is_a_conflict_unless_alike() {
        let base = standup("", "");
        let mine = base.replace("SUMMARY:Standup", "SUMMARY:Daily standup");
        let current = base.replace("SUMMARY:Standup", "SUMMARY:Team standup");
        assert_eq!(
            edits(&base, &mine, &current, &served(&current), UID).unwrap(),
            Edit::Conflict
        );
        // The server made the same change already.
        assert_eq!(
            edits(&base, &mine, &mine, &served(&mine), UID).unwrap(),
            Edit::Patch(Map::new())
        );
    }

    #[test]
    fn guests_go_up_without_the_address_the_server_chooses() {
        let base = standup("", "");
        let mine = standup(
            "ORGANIZER:mailto:me@example.com\r\n\
             ATTENDEE;RSVP=TRUE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n",
            "",
        );
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "participants": {
                    key("mailto:me@example.com"): {
                        "calendarAddress": "mailto:me@example.com",
                        "roles": {"owner": true},
                    },
                    key("mailto:ann@example.com"): {
                        "calendarAddress": "mailto:ann@example.com",
                        "expectReply": true,
                    },
                },
            }))
        );
    }

    #[test]
    fn a_guest_changed_goes_up_alone() {
        let guests = "ORGANIZER:mailto:me@example.com\r\n\
             ATTENDEE;CN=Ann;PARTSTAT=ACCEPTED:mailto:ann@example.com\r\n\
             ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED:mailto:bob@example.com\r\n";
        let base = standup(guests, "");
        let mine = standup(&guests.replace("CN=Ann", "CN=Ann Lee"), "");
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        let ann = key("mailto:ann@example.com");
        assert_eq!(
            patch,
            object(json!({format!("participants/{ann}/name"): "Ann Lee"}))
        );
    }

    #[test]
    fn a_guest_taken_off_here_goes_though_they_answered() {
        let ann = "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n";
        let guests = format!(
            "ORGANIZER:mailto:me@example.com\r\n{ann}\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:bob@example.com\r\n"
        );
        let base = standup(&guests, "");
        let mine = standup(&guests.replace(ann, ""), "");
        let answered = guests.replace("NEEDS-ACTION:mailto:ann", "ACCEPTED:mailto:ann");
        let current = standup(&answered, "");
        let patch = patch_of(edits(&base, &mine, &current, &served(&current), UID).unwrap());
        let ann = key("mailto:ann@example.com");
        assert_eq!(patch, object(json!({format!("participants/{ann}"): null})));
        // Changed otherwise, the guest stays as the server has them.
        let renamed = current.replace("ACCEPTED:mailto:ann", "ACCEPTED;CN=Ann:mailto:ann");
        assert_eq!(
            edits(&base, &mine, &renamed, &served(&renamed), UID).unwrap(),
            Edit::Conflict
        );
    }

    #[test]
    fn an_occurrence_changed_goes_up_whole() {
        let base = standup("", "");
        let mine = standup("", &moved("20261214", "110000", ""));
        // The server has no occurrences changed apart yet: they come whole.
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides": {"2026-12-14T09:30:00": {"start": "2026-12-14T11:00:00"}},
            }))
        );
        // A member its patch sets to null goes in the whole occurrence.
        let base = standup("", &moved("20261214", "110000", "DESCRIPTION:Demo day\r\n"));
        let mine = standup(
            "DESCRIPTION:Bring the numbers\r\n",
            &moved("20261214", "110000", ""),
        );
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "description": "Bring the numbers",
                "recurrenceOverrides/2026-12-14T09:30:00": {
                    "start": "2026-12-14T11:00:00",
                    "description": null,
                },
            }))
        );
    }

    #[test]
    fn an_occurrence_written_in_utc_goes_up_on_the_series_clock() {
        // As this app writes an occurrence it changes apart, beside a series
        // in a zone (RFC 5545 section 3.8.4.4): 9:30 in Berlin is 8:30 UTC.
        let utc = |start: &str, summary: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:{UID}\r\nRECURRENCE-ID:20261214T083000Z\r\n\
                 DTSTAMP:20261218T120000Z\r\nDTSTART:20261214T{start}Z\r\n\
                 DURATION:PT15M\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n"
            )
        };
        let base = standup("", "");
        // Renamed, it goes up as its title alone.
        let mine = standup("", &utc("083000", "Retro"));
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides": {"2026-12-14T09:30:00": {"title": "Retro"}},
            }))
        );
        // Moved, its start goes up as the series' zone reads it.
        let mine = standup("", &utc("100000", "Standup"));
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides": {"2026-12-14T09:30:00": {"start": "2026-12-14T11:00:00"}},
            }))
        );
        // Written either way, the same occurrence is no change.
        let zoned = standup("", &moved("20261214", "110000", ""));
        assert!(!changed(&zoned, &mine).unwrap());
    }

    #[test]
    fn an_occurrence_in_a_zone_of_its_own_keeps_it() {
        // 9:30 in Berlin is 17:30 in Tokyo, where it moved to 18:00.
        let tokyo = |start: &str, summary: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:{UID}\r\nRECURRENCE-ID;TZID=Europe/Berlin:20261214T093000\r\n\
                 DTSTAMP:20261218T120000Z\r\nDTSTART;TZID=Asia/Tokyo:20261214T{start}\r\n\
                 DURATION:PT15M\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n"
            )
        };
        let base = standup("", &tokyo("180000", "Standup"));
        let mine = standup("", &tokyo("180000", "Retro"));
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides/2026-12-14T09:30:00": {
                    "start": "2026-12-14T18:00:00",
                    "timeZone": "Asia/Tokyo",
                    "title": "Retro",
                },
            }))
        );
        let mine = standup("", &tokyo("190000", "Standup"));
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides/2026-12-14T09:30:00": {
                    "start": "2026-12-14T19:00:00",
                    "timeZone": "Asia/Tokyo",
                },
            }))
        );
    }

    #[test]
    fn an_occurrence_deleted_goes_up_excluded() {
        let base = standup("", "");
        let mine = standup("EXDATE;TZID=Europe/Berlin:20261214T093000\r\n", "");
        let patch = patch_of(edits(&base, &mine, &base, &served(&base), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides": {"2026-12-14T09:30:00": {"excluded": true}},
            }))
        );
    }

    #[test]
    fn occurrences_merge_one_by_one() {
        let base = standup("", "");
        let mine = standup("", &moved("20261214", "110000", ""));
        let current = standup("", &moved("20261221", "100000", ""));
        let patch = patch_of(edits(&base, &mine, &current, &served(&current), UID).unwrap());
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides/2026-12-14T09:30:00": {"start": "2026-12-14T11:00:00"},
            }))
        );
        // A guest's answer for an occurrence changed here stays in it.
        let guests = "ORGANIZER:mailto:me@example.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n";
        let base = standup(guests, &moved("20261214", "110000", guests));
        let mine = standup(
            guests,
            &moved(
                "20261214",
                "110000",
                &format!("LOCATION:Room 4\r\n{guests}"),
            ),
        );
        let answered = guests.replace("NEEDS-ACTION", "ACCEPTED");
        let current = standup(guests, &moved("20261214", "110000", &answered));
        let patch = patch_of(edits(&base, &mine, &current, &served(&current), UID).unwrap());
        let ann = key("mailto:ann@example.com");
        assert_eq!(
            patch,
            object(json!({
                "recurrenceOverrides/2026-12-14T09:30:00": {
                    "start": "2026-12-14T11:00:00",
                    "locations": {key("Room 4"): {"name": "Room 4"}},
                    format!("participants/{ann}/participationStatus"): "accepted",
                },
            }))
        );
    }

    #[test]
    fn a_series_moved_on_one_side_conflicts_with_occurrences_changed_on_the_other() {
        let base = standup("", "");
        let mine = standup("", &moved("20261214", "110000", ""));
        let current = base.replace("20261207T093000", "20261207T100000");
        assert_eq!(
            edits(&base, &mine, &current, &served(&current), UID).unwrap(),
            Edit::Conflict
        );
        assert_eq!(
            edits(&base, &current, &mine, &served(&mine), UID).unwrap(),
            Edit::Conflict
        );
    }

    #[test]
    fn what_the_server_keeps_beside_the_copy_stays() {
        let base = standup("ATTENDEE;PARTSTAT=ACCEPTED:mailto:ann@example.com\r\n", "");
        let mine = base.replace("SUMMARY:Standup", "SUMMARY:Daily standup");
        let mut server = served(&base);
        server.insert("useDefaultAlerts".into(), true.into());
        if let Some(Value::Object(participants)) = server.get_mut("participants") {
            for participant in participants.values_mut() {
                participant["@type"] = "Participant".into();
            }
        }
        let patch = patch_of(edits(&base, &mine, &base, &server, UID).unwrap());
        assert_eq!(patch, object(json!({"title": "Daily standup"})));
    }

    #[test]
    fn a_location_edited_here_keeps_its_key() {
        let base = standup("LOCATION;JSID=loc1:Room 4\r\n", "");
        let mine = standup("LOCATION:Room 5\r\n", "");
        let mut server = served(&base);
        server.insert("mainLocationId".into(), "loc1".into());
        let patch = patch_of(edits(&base, &mine, &base, &server, UID).unwrap());
        assert_eq!(patch, object(json!({"locations/loc1/name": "Room 5"})));
    }

    #[test]
    fn a_new_event_goes_up_with_its_type_and_version() {
        let ical = standup(
            "ORGANIZER:mailto:me@example.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n",
            &moved("20261214", "110000", ""),
        );
        let event = creation(&ical, UID).unwrap();
        assert_eq!(event["@type"], "Event");
        assert_eq!(event["version"], "2.0");
        assert_eq!(event["uid"], UID);
        assert_eq!(event["title"], "Standup");
        assert_eq!(event["participants"].as_object().unwrap().len(), 2);
        for member in [
            "iCalendar",
            "prodId",
            "updated",
            "sequence",
            "method",
            "calendarIds",
            "organizerCalendarAddress",
        ] {
            assert!(!event.contains_key(member), "{member}");
        }
        let occurrence = event["recurrenceOverrides"]["2026-12-14T09:30:00"]
            .as_object()
            .unwrap();
        assert!(!occurrence.contains_key("updated"));
        assert!(creation(&ical, "other@example.com").is_err());
    }

    /// A reminder as this app writes one (see
    /// `crate::calendar::edit::with_reminders`), with a DESCRIPTION that
    /// JSCalendar keeps only in the alert's `iCalendar` member.
    fn reminder(uid: &str, description: &str) -> String {
        format!(
            "BEGIN:VALARM\r\nUID:{uid}\r\nACTION:DISPLAY\r\nDESCRIPTION:{description}\r\n\
             TRIGGER:-PT15M\r\nEND:VALARM\r\n"
        )
    }

    fn has_icalendar(value: &Value) -> bool {
        match value {
            Value::Object(object) => object
                .iter()
                .any(|(key, value)| key.contains(ICALENDAR) || has_icalendar(value)),
            Value::Array(values) => values.iter().any(has_icalendar),
            _ => false,
        }
    }

    #[test]
    fn reminders_go_up_without_what_only_icalendar_keeps() {
        const ALARM: &str = "1f0e6f4c-5b8e-4d7e-9c3a-2b6d8e9f0a1b";
        let alarm = reminder(ALARM, "Reminder");
        let ical = standup(&alarm, &moved("20261214", "110000", &alarm));
        let event = creation(&ical, UID).unwrap();
        assert!(!has_icalendar(&Value::Object(event.clone())), "{event:#?}");
        assert_eq!(event["alerts"][ALARM]["trigger"]["offset"], "-PT15M");

        // Added to the series and to an occurrence moved before.
        let base = standup("", &moved("20261214", "110000", ""));
        let patch = patch_of(edits(&base, &ical, &base, &served(&base), UID).unwrap());
        assert!(!has_icalendar(&Value::Object(patch.clone())), "{patch:#?}");
        assert!(patch.contains_key("alerts"), "{patch:#?}");

        // An occurrence whose reminder reads otherwise only in iCalendar
        // has nothing to change.
        let other = standup(
            &alarm,
            &moved("20261214", "110000", &reminder(ALARM, "Leave now")),
        );
        let patch = patch_of(edits(&ical, &other, &ical, &served(&ical), UID).unwrap());
        assert!(patch.is_empty(), "{patch:#?}");
    }

    #[test]
    fn per_user_changes_are_told_apart() {
        // A series whose occurrence of 14 December was moved, with alerts of
        // its own.
        let server = json!({
            "title": "Standup",
            "recurrenceOverrides": {"2026-12-14T09:30:00": {
                "start": "2026-12-14T11:00:00",
                "alerts": {"a2": {"trigger": {"offset": "-PT5M"}}},
            }},
        });
        let server = server.as_object().unwrap();
        let own = json!({
            "alerts": {"a1": {"trigger": {"offset": "-PT15M"}}},
            "keywords/work": true,
            "recurrenceOverrides/2026-12-14T09:30:00/alerts": null,
        });
        assert!(per_user_only(own.as_object().unwrap(), server));
        // An occurrence that comes whole is told by what it changes.
        for whole in [
            json!({"recurrenceOverrides/2026-12-14T09:30:00": {"start": "2026-12-14T11:00:00"}}),
            json!({"recurrenceOverrides": {"2026-12-14T09:30:00": {
                "start": "2026-12-14T11:00:00",
                "alerts": {"a2": {"trigger": {"offset": "-PT10M"}}},
            }}}),
        ] {
            assert!(per_user_only(whole.as_object().unwrap(), server), "{whole}");
        }
        for others in [
            json!({"title": "Mine now"}),
            json!({"recurrenceOverrides/2026-12-14T09:30:00": {"start": "2026-12-14T10:00:00"}}),
            json!({"recurrenceOverrides": {"2026-12-14T09:30:00": {"excluded": true}}}),
            json!({"recurrenceOverrides": {}}),
            json!({"recurrenceOverrides/2026-12-21T09:30:00/alerts": null}),
        ] {
            assert!(
                !per_user_only(others.as_object().unwrap(), server),
                "{others}"
            );
        }
    }

    #[test]
    fn answers_are_told_apart() {
        let server = json!({
            "participants": {
                "boss": {"calendarAddress": "mailto:boss@example.com", "roles": {"owner": true}},
                "me": {"calendarAddress": "MAILTO:Me@Example.com", "participationStatus": "needs-action"}
            },
            "recurrenceOverrides": {"2026-12-14T09:30:00": {"title": "Moved"}}
        });
        let server = server.as_object().unwrap();
        let only =
            |patch: &Value| answer_only(patch.as_object().unwrap(), server, " me@example.com ");
        for answer in [
            json!({"participants/me/participationStatus": "accepted"}),
            json!({
                "participants/me/participationStatus": "declined",
                "participants/me/scheduleSequence": 2
            }),
            // An occurrence the server changed apart, whole or by its
            // members, and one it didn't.
            json!({"recurrenceOverrides/2026-12-14T09:30:00": {
                "title": "Moved", "participants/me/participationStatus": "tentative"
            }}),
            json!({
                "recurrenceOverrides/2026-12-14T09:30:00/participants~1me~1participationStatus":
                    "tentative"
            }),
            json!({"recurrenceOverrides/2026-12-21T09:30:00": {
                "participants/me/participationStatus": "declined"
            }}),
            // The occurrences whole.
            json!({"recurrenceOverrides": {
                "2026-12-14T09:30:00": {"title": "Moved"},
                "2026-12-21T09:30:00": {"participants/me/participationStatus": "declined"}
            }}),
        ] {
            assert!(only(&answer), "{answer}");
        }
        for more in [
            json!({}),
            json!({"participants/boss/participationStatus": "declined"}),
            json!({"participants/me/participationStatus": "accepted", "title": "Mine"}),
            json!({"participants/me/roles": {"chair": true}}),
            json!({"participants/me": {"calendarAddress": "mailto:me@example.com"}}),
            // The server's change of the occurrence undone, the occurrence
            // gone, or one the server doesn't have changed by its members.
            json!({"recurrenceOverrides/2026-12-14T09:30:00": {
                "participants/me/participationStatus": "tentative"
            }}),
            json!({"recurrenceOverrides/2026-12-14T09:30:00": null}),
            json!({
                "recurrenceOverrides/2026-12-21T09:30:00/participants~1me~1participationStatus":
                    "declined"
            }),
            json!({"recurrenceOverrides": {
                "2026-12-21T09:30:00": {"participants/me/participationStatus": "declined"}
            }}),
        ] {
            assert!(!only(&more), "{more}");
        }
    }
}
