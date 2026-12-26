//! JSCalendar events (version 2.0, draft-ietf-calext-jscalendarbis) and
//! their conversion from and to iCalendar (RFC 5545), following
//! draft-ietf-calext-jscalendar-icalendar ("the mapping" below), for JMAP
//! for Calendars (draft-ietf-jmap-calendars).
//!
//! The app keeps every event as iCalendar. A JMAP server sends JSCalendar
//! Events, so [`to_icalendar`] turns an Event into the iCalendar document
//! the app stores, and [`from_icalendar`] reads it back.
//! `from_icalendar(&to_icalendar(event)?)?` gives the same event again:
//! members that iCalendar has no property for travel in JSPROP lines (the
//! mapping's section 4.2.5), and iCalendar data that JSCalendar has no
//! member for travels in the `iCalendar` member (section 5.1).
//!
//! Servers implement earlier drafts than the latest, and this module
//! writes what they accept:
//! - Participants carry the `roles` set of earlier drafts (owner, chair,
//!   required, optional, informational), which Stalwart and Cyrus both
//!   write. Cyrus refuses the newer `role` and `isOwner`. Both are read.
//! - Map keys follow the mapping's section 2.1.4: a JSID wins, otherwise
//!   the UUIDv5 of the property value, as both servers make them.
//!
//! Where the mapping leaves a choice, this module chooses as follows:
//! - A DTEND of DATE-TIME values becomes the exact duration between the
//!   two, in hours, minutes and seconds, as RFC 5545 gives every
//!   occurrence that duration (section 3.8.5.3). `duration` becomes a
//!   DTEND only when the `iCalendar` member says it was one (figures 39
//!   and 40) or the end has a time zone of its own, otherwise a DURATION,
//!   as both servers do.
//! - Without expanding the rule, the key of an override that changes
//!   something is taken to be an occurrence the rule makes, unless the
//!   `iCalendar` member marks it as an RDATE, as both servers do.
//! - Participant descriptions and links travel in JSPROP lines rather
//!   than in PARTICIPANT components, which RFC 9073 requires a
//!   PARTICIPANT-TYPE for that JSCalendar has no member for.
//!
//! An event from a JMAP server carries members that only JMAP defines,
//! such as `id`, `calendarIds` or `utcStart`; [`to_icalendar`] keeps them
//! like any other member, so take them out first.

pub mod alerts;
pub mod changes;
mod export;
mod ical;
mod import;
mod jcal;
mod time;

#[cfg(test)]
mod tests;

use serde_json::{Map, Value};

pub use export::to_icalendar;
pub use import::from_icalendar;

/// A JSCalendar Event as a JSON object.
pub type Event = Map<String, Value>;

/// The JSCalendar version this module writes.
pub const VERSION: &str = "2.0";

/// The PRODID of the iCalendar objects this module writes, the app's own.
/// It says only that this module wrote the object, so it converts to no
/// `prodId`.
pub(crate) const PRODID: &str = "-//FlectarMail//FlectarMail Calendar//EN";

/// The namespace of the UUIDv5 keys the mapping suggests (section 2.1.4):
/// 7f1e1965-ae73-4454-b088-232c90730ce2.
const NAMESPACE: [u8; 16] = [
    0x7f, 0x1e, 0x19, 0x65, 0xae, 0x73, 0x44, 0x54, 0xb0, 0x88, 0x23, 0x2c, 0x90, 0x73, 0x0c, 0xe2,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<Error> for crate::error::CoreError {
    fn from(error: Error) -> Self {
        crate::error::CoreError::Jmap(format!("calendar event: {error}"))
    }
}

/// The UUIDv5 (RFC 9562 section 5.5) of `name` in the mapping's
/// namespace, which both servers use as the key of a participant, link,
/// location or virtual location converted from a property without JSID.
pub(crate) fn uuid5(name: &str) -> String {
    let mut context = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
    context.update(&NAMESPACE);
    context.update(name.as_bytes());
    let digest = context.finish();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The recurrence override pointers that JSCalendar forbids (section
/// 3.3.4): exact members, and first tokens.
const FORBIDDEN_IN_OVERRIDES: [&str; 10] = [
    "@type",
    "method",
    "organizerCalendarAddress",
    "privacy",
    "prodId",
    "recurrenceId",
    "recurrenceIdTimeZone",
    "sentBy",
    "uid",
    "version",
];

/// The members of an event that only its series has, which its
/// occurrences don't inherit.
const SERIES_ONLY: [&str; 4] = [
    "excluded",
    "recurrenceOverrides",
    "recurrenceRule",
    "recurrenceRules",
];

/// Whether a recurrence override may patch `path`.
fn patchable_in_override(path: &[String]) -> bool {
    match path {
        [] => false,
        [first, ..] if first == "recurrenceOverrides" || first == "recurrenceRule" => false,
        [first, ..] if first == "recurrenceRules" || first == "excluded" => false,
        [member] => !FORBIDDEN_IN_OVERRIDES.contains(&member.as_str()),
        [participants, _, member] => {
            !(participants == "participants" && member == "calendarAddress")
        }
        _ => true,
    }
}

/// An occurrence of the series `main` before the patch of its override
/// applies: it inherits every member but those of the series, and starts
/// at its recurrence id, `key` (JSCalendar 2.0 section 4.3.5).
fn occurrence_base(main: &Map<String, Value>, key: &str) -> Map<String, Value> {
    let mut base = main.clone();
    for member in SERIES_ONLY {
        base.remove(member);
    }
    base.insert("start".into(), key.into());
    // Nor does it inherit how those members converted.
    if let Some(Value::Object(ical)) = base.get_mut("iCalendar") {
        if let Some(Value::Object(converted)) = ical.get_mut("convertedProperties") {
            converted.retain(|path, _| {
                crate::jsconvert::patch::tokens(path)
                    .first()
                    .is_none_or(|first| !SERIES_ONLY.contains(&first.as_str()))
            });
            if converted.is_empty() {
                ical.remove("convertedProperties");
            }
        }
        if ical
            .keys()
            .all(|member| member == "@type" || member == "name")
        {
            base.remove("iCalendar");
        }
    }
    base
}

/// The types that an object's place implies (section 1.4.4), so they
/// carry no meaning there. The trigger's default type is OffsetTrigger.
const IMPLIED_TYPES: [&str; 12] = [
    "Alert",
    "ICalComponent",
    "ICalProperty",
    "Link",
    "Location",
    "NDay",
    "OffsetTrigger",
    "Participant",
    "RecurrenceRule",
    "Relation",
    "VirtualLocation",
    "TimeZone",
];

/// The members whose value is a set, a `String[Boolean]` whose values
/// are all true, or a map of objects: empty, they say nothing.
const MAPS: [&str; 15] = [
    "alerts",
    "categories",
    "delegatedFrom",
    "delegatedTo",
    "display",
    "features",
    "keywords",
    "links",
    "locationTypes",
    "locations",
    "memberOf",
    "participants",
    "relatedTo",
    "relation",
    "virtualLocations",
];

/// An event in the form [`from_icalendar`] gives for it, so two events
/// that mean the same compare equal: no implied `@type`, no version, no
/// members that only repeat a default, durations in one form, participant
/// roles as a `roles` set, time zones by the names the database gives
/// them, the owner an organizer implies, and each override patch as the
/// change it makes to the occurrence it patches.
fn normalize(event: &Event) -> Map<String, Value> {
    let mut root = event.clone();
    root.remove("@type");
    root.remove("version");
    let overrides = root.remove("recurrenceOverrides");
    normalize_main(&mut root);
    match overrides {
        Some(Value::Object(overrides)) => {
            let clock = root
                .get("timeZone")
                .and_then(Value::as_str)
                .and_then(time::iana);
            let mut patches = Map::new();
            for (key, patch) in overrides {
                // A recurrence id in a gap of its zone's clock names the
                // time after the gap, as the importer reads it back.
                let key = clock
                    .as_ref()
                    .and_then(|clock| {
                        let wall = time::parse_local(&key)?;
                        Some(time::local_text(clock.wall(clock.instant(wall)?)?))
                    })
                    .unwrap_or(key);
                if !patches.contains_key(&key) {
                    let patch = canonical_patch(&root, &key, patch);
                    patches.insert(key, patch);
                }
            }
            if !patches.is_empty() {
                root.insert("recurrenceOverrides".into(), Value::Object(patches));
            }
        }
        Some(other) => {
            root.insert("recurrenceOverrides".into(), other);
        }
        None => {}
    }
    root
}

/// An event or an occurrence without its overrides in that form.
fn normalize_main(event: &mut Map<String, Value>) {
    normalize_object(event, Kind::Event);
    for member in ["timeZone", "endTimeZone", "recurrenceIdTimeZone"] {
        if let Some(Value::String(name)) = event.get(member)
            && let Some(time::Clock::Iana(canonical, _)) = time::iana(name)
            && canonical != *name
        {
            event.insert(member.into(), canonical.into());
        }
    }
    // An end in the start's zone is no other zone.
    if event.get("endTimeZone").is_some() && event.get("endTimeZone") == event.get("timeZone") {
        event.remove("endTimeZone");
    }
    canonical_until(event);
    implied_organizer(event);
    // With one location, it is the main one.
    if let Some(Value::String(main)) = event.get("mainLocationId")
        && let Some(Value::Object(locations)) = event.get("locations")
        && locations.len() == 1
        && locations.contains_key(main)
    {
        event.remove("mainLocationId");
    }
}

/// The patch of an override as the change from the occurrence it patches
/// to the occurrence it makes, so that patches that make the same
/// occurrence compare equal. A patch that doesn't apply stays as it is.
fn canonical_patch(main: &Map<String, Value>, key: &str, patch: Value) -> Value {
    let Value::Object(mut patch) = patch else {
        return patch;
    };
    if patch.len() == 1 && patch.get("excluded") == Some(&Value::Bool(true)) {
        return Value::Object(patch);
    }
    let mut base = occurrence_base(main, key);
    let mut occurrence = base.clone();
    let patches: Vec<(Vec<String>, Value)> = patch
        .iter()
        .map(|(pointer, value)| (crate::jsconvert::patch::tokens(pointer), value.clone()))
        .collect();
    if !crate::jsconvert::patch::apply(&mut occurrence, &patches) {
        normalize_patch(&mut patch);
        return Value::Object(patch);
    }
    on_series_clock(&mut occurrence, &base);
    normalize_main(&mut occurrence);
    normalize_main(&mut base);
    let changes = crate::jsconvert::patch::diff(&Value::Object(occurrence), &Value::Object(base));
    Value::Object(
        changes
            .into_iter()
            .map(|(path, value)| (crate::jsconvert::patch::pointer(&path), value))
            .collect(),
    )
}

/// An occurrence that starts in UTC, `occurrence`, read on the clock of its
/// series, which `base` starts on: at the same instant, as a patch without
/// a zone sets it. So an occurrence written in UTC beside a series in a
/// zone, as RFC 5545 section 3.8.4.4 allows and this app writes those it
/// changes apart, reads as one the series' zone gives. One that starts in
/// another zone keeps it, as does a floating or all-day one, or one of a
/// series in a zone the database doesn't know.
fn on_series_clock(occurrence: &mut Map<String, Value>, base: &Map<String, Value>) {
    let clock = |event: &Map<String, Value>| {
        event
            .get("timeZone")
            .and_then(Value::as_str)
            .and_then(time::iana)
    };
    if occurrence.get("timeZone").and_then(Value::as_str) != Some("Etc/UTC") {
        return;
    }
    let (Some(own), Some(series)) = (clock(occurrence), clock(base)) else {
        return;
    };
    if own.time_zone() == series.time_zone()
        || occurrence.get("showWithoutTime") == Some(&Value::Bool(true))
    {
        return;
    }
    let Some(wall) = occurrence
        .get("start")
        .and_then(Value::as_str)
        .and_then(time::parse_local)
        .and_then(|start| own.instant(start))
        .and_then(|instant| series.wall(instant))
    else {
        return;
    };
    // An end in the start's zone stays in it.
    if occurrence
        .get("endTimeZone")
        .and_then(Value::as_str)
        .and_then(time::iana)
        .is_some_and(|end| end.time_zone() == own.time_zone())
    {
        occurrence.remove("endTimeZone");
    }
    occurrence.insert("start".into(), time::local_text(wall).into());
    occurrence.insert("timeZone".into(), series.time_zone().into());
}

/// The end of a rule as the importer reads it back from UTC: a wall clock
/// that the event's time zone skips or repeats reads as the one its instant
/// has.
fn canonical_until(event: &mut Map<String, Value>) {
    let Some(clock) = event
        .get("timeZone")
        .and_then(Value::as_str)
        .and_then(time::iana)
    else {
        return;
    };
    let Some(Value::Object(rule)) = event.get_mut("recurrenceRule") else {
        return;
    };
    if let Some(until) = rule
        .get("until")
        .and_then(Value::as_str)
        .and_then(time::parse_local)
        && let Some(back) = clock.instant(until).and_then(|instant| clock.wall(instant))
    {
        rule.insert("until".into(), time::local_text(back).into());
    }
}

/// The participant the ORGANIZER of an event converts to (section 2.3.27
/// of the mapping): when no participant that an ATTENDEE carries is an
/// owner, the organizer is, and becomes one if no participant has its
/// address.
fn implied_organizer(event: &mut Map<String, Value>) {
    let Some(organizer) = event
        .get("organizerCalendarAddress")
        .and_then(Value::as_str)
        .filter(|address| export::uri_ok(address))
        .map(str::to_owned)
    else {
        return;
    };
    let mut organizer_key = None;
    if let Some(Value::Object(participants)) = event.get("participants") {
        for (key, participant) in export::attendees(participants) {
            if participant.get("calendarAddress").and_then(Value::as_str)
                == Some(organizer.as_str())
            {
                organizer_key = Some(key.clone());
            } else if export::has_role(participant, "owner") {
                return;
            }
        }
    }
    let participants = event
        .entry("participants")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(participants) = participants else {
        return;
    };
    match organizer_key {
        Some(key) => {
            if let Some(Value::Object(participant)) = participants.get_mut(&key) {
                let roles = participant
                    .entry("roles")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(roles) = roles {
                    roles.insert("owner".into(), Value::Bool(true));
                }
            }
        }
        None => {
            let key = import::unique(participants, uuid5(&organizer));
            let mut participant = Map::new();
            participant.insert("calendarAddress".into(), organizer.into());
            participant.insert("roles".into(), serde_json::json!({ "owner": true }));
            participants.insert(key, Value::Object(participant));
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Event,
    Participant,
    Alert,
    Trigger,
    Link,
    Location,
    VirtualLocation,
    Rule,
    NDay,
    Relation,
    Other,
}

fn kind_of(member: &str) -> Kind {
    match member {
        "participants" => Kind::Participant,
        "alerts" => Kind::Alert,
        "links" => Kind::Link,
        "locations" => Kind::Location,
        "virtualLocations" => Kind::VirtualLocation,
        "relatedTo" => Kind::Relation,
        _ => Kind::Other,
    }
}

fn normalize_object(object: &mut Map<String, Value>, kind: Kind) {
    // A null member is one that isn't set.
    object.retain(|_, value| !value.is_null());
    let defaults: &[(&str, Value)] = &match kind {
        Kind::Event => vec![
            ("showWithoutTime", Value::Bool(false)),
            ("freeBusyStatus", "busy".into()),
            ("privacy", "public".into()),
            ("status", "confirmed".into()),
            ("priority", 0.into()),
            ("sequence", 0.into()),
            ("descriptionContentType", "text/plain".into()),
            ("excluded", Value::Bool(false)),
            // JSCalendar members that JMAP for Calendars defines (section
            // 5.1).
            ("mayInviteSelf", Value::Bool(false)),
            ("mayInviteOthers", Value::Bool(false)),
            ("hideAttendees", Value::Bool(false)),
        ],
        Kind::Participant => vec![
            ("participationStatus", "needs-action".into()),
            ("expectReply", Value::Bool(false)),
            ("descriptionContentType", "text/plain".into()),
        ],
        Kind::Alert => vec![("action", "display".into())],
        Kind::Trigger => vec![("relativeTo", "start".into())],
        Kind::Link => vec![("rel", "enclosure".into())],
        Kind::Rule => vec![
            ("interval", 1.into()),
            ("rscale", "gregorian".into()),
            ("skip", "omit".into()),
            ("firstDayOfWeek", "mo".into()),
            // A rule part without values limits nothing.
            ("byDay", Value::Array(Vec::new())),
            ("byHour", Value::Array(Vec::new())),
            ("byMinute", Value::Array(Vec::new())),
            ("byMonth", Value::Array(Vec::new())),
            ("byMonthDay", Value::Array(Vec::new())),
            ("bySecond", Value::Array(Vec::new())),
            ("bySetPosition", Value::Array(Vec::new())),
            ("byWeekNo", Value::Array(Vec::new())),
            ("byYearDay", Value::Array(Vec::new())),
        ],
        _ => Vec::new(),
    };
    if object
        .get("@type")
        .and_then(Value::as_str)
        .is_some_and(|name| IMPLIED_TYPES.contains(&name))
        && kind != Kind::Event
    {
        object.remove("@type");
    }
    for (member, default) in defaults {
        if object.get(*member) == Some(default) {
            object.remove(*member);
        }
    }
    for member in ["duration", "offset"] {
        if let Some(Value::String(text)) = object.get(member)
            && let Some(canonical) = time::Duration::parse(text).map(|d| d.to_string())
        {
            if member == "duration" && canonical == "PT0S" && kind == Kind::Event {
                object.remove(member);
            } else {
                object.insert(member.into(), canonical.into());
            }
        }
    }
    if kind == Kind::Participant {
        normalize_roles(object);
    }
    let members: Vec<String> = object.keys().cloned().collect();
    for member in members {
        // Vendor members are values, not objects this module knows.
        if member.contains(':') {
            continue;
        }
        if member == "iCalendar" {
            normalize_ical(object);
            continue;
        }
        let Some(child) = object.get_mut(&member) else {
            continue;
        };
        match (kind, member.as_str(), child) {
            (Kind::Event, "recurrenceOverrides", Value::Object(overrides)) => {
                for patch in overrides.values_mut() {
                    if let Value::Object(patch) = patch {
                        normalize_patch(patch);
                    }
                }
            }
            (Kind::Event, "recurrenceRule", Value::Object(rule)) => {
                normalize_object(rule, Kind::Rule);
            }
            (Kind::Rule, "byDay", Value::Array(days)) => {
                for day in days {
                    if let Value::Object(day) = day {
                        normalize_object(day, Kind::NDay);
                    }
                }
            }
            (Kind::Alert, "trigger", Value::Object(trigger)) => {
                normalize_object(trigger, Kind::Trigger);
            }
            (_, name, Value::Object(map)) if kind_of(name) != Kind::Other => {
                let child_kind = kind_of(name);
                for item in map.values_mut() {
                    if let Value::Object(item) = item {
                        normalize_object(item, child_kind);
                    }
                }
            }
            _ => {}
        }
        if MAPS.contains(&member.as_str())
            && object
                .get(&member)
                .and_then(Value::as_object)
                .is_some_and(Map::is_empty)
        {
            object.remove(&member);
        }
    }
    if object
        .get("recurrenceOverrides")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        object.remove("recurrenceOverrides");
    }
}

/// A recurrence override in the same form: the members it sets whole
/// normalize like an event's, and a patch below a member keeps its value.
fn normalize_patch(patch: &mut Map<String, Value>) {
    let keys: Vec<String> = patch.keys().cloned().collect();
    for key in keys {
        let path = crate::jsconvert::patch::tokens(&key);
        let Some(value) = patch.get_mut(&key) else {
            continue;
        };
        match path.as_slice() {
            [member] if member == "duration" => {
                if let Value::String(text) = value
                    && let Some(duration) = time::Duration::parse(text)
                {
                    *value = duration.to_string().into();
                }
            }
            [member] => {
                if let Value::Object(map) = value {
                    let kind = kind_of(member);
                    if kind != Kind::Other {
                        for item in map.values_mut() {
                            if let Value::Object(item) = item {
                                normalize_object(item, kind);
                            }
                        }
                    }
                }
            }
            [member, _] => {
                if let Value::Object(item) = value {
                    let kind = kind_of(member);
                    if kind != Kind::Other {
                        normalize_object(item, kind);
                    }
                }
            }
            _ => {}
        }
    }
    normalize_ical(patch);
}

/// The `iCalendar` member of `object` (section 5.1 of the mapping) in the
/// form the importer gives it: no implied types, names in lowercase as
/// jCal has them, a parameter with one value as a string, and nothing
/// when it keeps nothing.
fn normalize_ical(object: &mut Map<String, Value>) {
    let Some(Value::Object(ical)) = object.get_mut("iCalendar") else {
        return;
    };
    normalize_ical_component(ical);
    if ical.keys().all(|member| member == "name") {
        object.remove("iCalendar");
    }
}

fn normalize_ical_component(ical: &mut Map<String, Value>) {
    if ical.get("@type").and_then(Value::as_str) == Some("ICalComponent") {
        ical.remove("@type");
    }
    if let Some(Value::String(name)) = ical.get_mut("name") {
        *name = name.to_ascii_lowercase();
    }
    if let Some(Value::Object(converted)) = ical.get_mut("convertedProperties") {
        for property in converted.values_mut() {
            let Value::Object(property) = property else {
                continue;
            };
            if property.get("@type").and_then(Value::as_str) == Some("ICalProperty") {
                property.remove("@type");
            }
            for member in ["name", "valueType"] {
                if let Some(Value::String(text)) = property.get_mut(member) {
                    *text = text.to_ascii_lowercase();
                }
            }
            if let Some(Value::Object(parameters)) = property.get_mut("parameters") {
                normalize_jcal_parameters(parameters);
                if parameters.is_empty() {
                    property.remove("parameters");
                }
            }
        }
    }
    if let Some(Value::Array(properties)) = ical.get_mut("properties") {
        for property in properties.iter_mut() {
            normalize_jcal_property(property);
        }
    }
    if let Some(Value::Array(components)) = ical.get_mut("components") {
        for component in components.iter_mut() {
            normalize_jcal_component(component);
        }
    }
    for member in ["convertedProperties", "properties", "components"] {
        let empty = match ical.get(member) {
            Some(Value::Object(map)) => map.is_empty(),
            Some(Value::Array(list)) => list.is_empty(),
            _ => false,
        };
        if empty {
            ical.remove(member);
        }
    }
}

fn normalize_jcal_parameters(parameters: &mut Map<String, Value>) {
    let lowercase: Map<String, Value> = std::mem::take(parameters)
        .into_iter()
        .map(|(name, value)| {
            let value = match value {
                Value::Array(mut values) if values.len() == 1 => values.remove(0),
                value => value,
            };
            (name.to_ascii_lowercase(), value)
        })
        .collect();
    *parameters = lowercase;
}

fn normalize_jcal_property(property: &mut Value) {
    let Value::Array(items) = property else {
        return;
    };
    if let Some(Value::String(name)) = items.get_mut(0) {
        *name = name.to_ascii_lowercase();
    }
    if let Some(Value::Object(parameters)) = items.get_mut(1) {
        normalize_jcal_parameters(parameters);
    }
    if let Some(Value::String(kind)) = items.get_mut(2) {
        *kind = kind.to_ascii_lowercase();
    }
}

fn normalize_jcal_component(component: &mut Value) {
    let Value::Array(items) = component else {
        return;
    };
    if let Some(Value::String(name)) = items.get_mut(0) {
        *name = name.to_ascii_lowercase();
    }
    if let Some(Value::Array(properties)) = items.get_mut(1) {
        for property in properties.iter_mut() {
            normalize_jcal_property(property);
        }
    }
    if let Some(Value::Array(components)) = items.get_mut(2) {
        for component in components.iter_mut() {
            normalize_jcal_component(component);
        }
    }
}

/// The role of a participant in the `roles` set: the newer `role` and
/// `isOwner` members become roles, and "required" alone is the default
/// that an absent ROLE also means.
fn normalize_roles(participant: &mut Map<String, Value>) {
    let mut roles = match participant.remove("roles") {
        Some(Value::Object(roles)) => roles,
        Some(other) => {
            participant.insert("roles".into(), other);
            return;
        }
        None => Map::new(),
    };
    if let Some(Value::String(role)) = participant.get("role").cloned() {
        participant.remove("role");
        roles.insert(role, Value::Bool(true));
    }
    if let Some(Value::Bool(owner)) = participant.get("isOwner").cloned() {
        participant.remove("isOwner");
        if owner {
            roles.insert("owner".into(), Value::Bool(true));
        }
    }
    if roles.len() == 1 && roles.get("required") == Some(&Value::Bool(true)) {
        roles.clear();
    }
    if !roles.is_empty() {
        participant.insert("roles".into(), Value::Object(roles));
    }
}

#[cfg(test)]
mod uuid_tests {
    #[test]
    fn keys_are_the_uuids_both_servers_make() {
        // From draft-ietf-calext-jscalendar-icalendar-32 figures 24 and 54,
        // and from Stalwart and Cyrus reading the same iCalendar.
        assert_eq!(
            super::uuid5("mailto:hcabot@example.com"),
            "0b235cc4-f04d-5fc4-98a3-c066650b3fbf"
        );
        assert_eq!(
            super::uuid5("Conference Room - F123\\, Bldg. 002"),
            "adde7a5b-2fb5-52aa-b760-595ea9edb80a"
        );
        assert_eq!(
            super::uuid5("Room 4"),
            "e56905e5-04ec-59b4-84cc-c5bfd5503a33"
        );
    }
}
