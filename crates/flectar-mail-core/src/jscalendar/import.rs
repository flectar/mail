//! iCalendar to JSCalendar (section 2 of the mapping).

use std::collections::{HashMap, HashSet};

use jiff::civil::{DateTime, Time};
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::export::{status_ok, uri_ok};
use super::ical::{self, Component};
use super::jcal;
use super::time::{self, Clock, Duration, When, Zones};
use super::{Error, Event, PRODID, VERSION, occurrence_base, patchable_in_override, uuid5};
use crate::carddav::vcard::{split_escaped, unescape};
use crate::jsconvert::line::Line;
use crate::jsconvert::{is_id, patch};

/// Converts an iCalendar object to its events, as the mapping converts it
/// to the entries of a Group (section 2.1.3): one event per VEVENT
/// without RECURRENCE-ID, which holds the VEVENTs that override its
/// occurrences, and one per VEVENT that overrides an occurrence of a
/// series the object doesn't hold. A VEVENT without UID is skipped, as
/// every event needs one, and other components don't convert.
pub fn from_icalendar(input: &str) -> Result<Vec<Event>, Error> {
    let calendar = ical::parse(input)?;
    Ok(Import::new(input, &calendar).run(&calendar))
}

/// Reads an iCalendar object for JMAP uploads and comparisons. JMAP servers
/// may discard the iCalendar member, which is where X-ALT-DESC otherwise
/// travels, so send its consistent HTML as the event's HTML description.
pub(super) fn from_icalendar_for_jmap(input: &str) -> Result<Vec<Event>, Error> {
    let mut calendar = ical::parse(input)?;
    for component in &mut calendar.components {
        if component.name == "VEVENT" {
            promote_alternate_description(component);
        }
    }
    Ok(Import::new(input, &calendar).run(&calendar))
}

fn promote_alternate_description(component: &mut Component) {
    // A standard STYLED-DESCRIPTION keeps the mapping it already has.
    if component.property("STYLED-DESCRIPTION").is_some() {
        return;
    }
    // The editor opens the last formatted alternative.
    let Some(index) = component
        .properties
        .iter()
        .rposition(|line| line.name == "X-ALT-DESC")
    else {
        return;
    };
    let alternative = &component.properties[index];
    let is_html = alternative.param("FMTTYPE").is_none_or(|format| {
        format
            .text()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("text/html")
    });
    if !is_html || !matches!(alternative.value_type().as_deref(), None | Some("text")) {
        return;
    }
    let html = unescape(&alternative.value);
    if html.trim().is_empty()
        || html
            .chars()
            .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return;
    }
    // A stale alternative must not replace a newer plain description.
    if component.property("DESCRIPTION").is_some_and(|plain| {
        crate::mime::html_description(&html)
            .replace("\r\n", "\n")
            .trim()
            != unescape(&plain.value).replace("\r\n", "\n").trim()
    }) {
        return;
    }

    let alternative = &mut component.properties[index];
    alternative.name = "STYLED-DESCRIPTION".into();
    if !alternative.has_param("FMTTYPE") {
        alternative
            .params
            .push(crate::jsconvert::line::Param::new("FMTTYPE", "text/html"));
    }
    for line in &mut component.properties {
        if line.name == "DESCRIPTION" && !derived(line) {
            line.params.retain(|param| param.name != "DERIVED");
            line.params
                .push(crate::jsconvert::line::Param::new("DERIVED", "TRUE"));
        }
    }
}

/// The members of the `iCalendar` member (section 5.1) one component
/// collects: what didn't convert, and how what converted was written.
#[derive(Default)]
struct Leftovers {
    properties: Vec<Value>,
    components: Vec<Value>,
    converted: Map<String, Value>,
}

impl Leftovers {
    fn keep(&mut self, line: &Line) {
        self.properties.push(jcal::property(line));
    }

    /// Notes the parameters of `line` that the conversion to `path` didn't
    /// use, as figure 90 shows.
    fn params(&mut self, path: &str, line: &Line, used: &[&str]) {
        self.note(path, line, used, false);
    }

    /// Notes which property `path` converted from, with the parameters
    /// the conversion didn't use, as figures 39 and 40 show for DTEND.
    fn origin(&mut self, path: &str, line: &Line, used: &[&str]) {
        self.note(path, line, used, true);
    }

    fn note(&mut self, path: &str, line: &Line, used: &[&str], always: bool) {
        let unused: Vec<_> = line
            .params
            .iter()
            .filter(|param| param.name != "VALUE" && !used.contains(&param.name.as_str()))
            .cloned()
            .collect();
        if (unused.is_empty() && !always) || self.converted.contains_key(path) {
            return;
        }
        let mut property = Map::new();
        property.insert("@type".into(), "ICalProperty".into());
        property.insert("name".into(), line.name.to_ascii_lowercase().into());
        if !unused.is_empty() {
            property.insert(
                "parameters".into(),
                Value::Object(jcal::parameters(&unused)),
            );
        }
        self.converted
            .insert(path.to_owned(), Value::Object(property));
    }

    /// The `iCalendar` member of a component named `name`, `None` when
    /// there is nothing to keep.
    fn member(self, name: &str) -> Option<Value> {
        if self.properties.is_empty() && self.components.is_empty() && self.converted.is_empty() {
            return None;
        }
        let mut out = Map::new();
        out.insert("@type".into(), "ICalComponent".into());
        out.insert("name".into(), name.to_ascii_lowercase().into());
        if !self.converted.is_empty() {
            out.insert("convertedProperties".into(), Value::Object(self.converted));
        }
        if !self.properties.is_empty() {
            out.insert("properties".into(), Value::Array(self.properties));
        }
        if !self.components.is_empty() {
            out.insert("components".into(), Value::Array(self.components));
        }
        Some(Value::Object(out))
    }
}

/// A DATE or DATE-TIME value as JSCalendar has it.
#[derive(Clone)]
struct Local {
    wall: DateTime,
    /// The JSCalendar time zone; none for DATE and floating values.
    zone: Option<String>,
    /// The clock to compute instants with: none for DATE and floating
    /// values, and for a zone this build doesn't know.
    clock: Option<Clock>,
    date: bool,
}

impl Local {
    fn instant(&self) -> Option<jiff::Timestamp> {
        time::instant(self.wall, self.clock.as_ref())
    }
}

/// The local time of an event, which its recurrence ids, RDATEs, EXDATEs
/// and UNTIL convert to.
struct Target {
    clock: Option<Clock>,
    date: bool,
    /// The start's time of day, for a DATE value that should be a
    /// DATE-TIME.
    time: Time,
}

impl Target {
    fn of(start: Option<&Local>) -> Self {
        Self {
            clock: start.and_then(|start| start.clock.clone()),
            date: start.is_some_and(|start| start.date),
            time: start.map_or(Time::midnight(), |start| start.wall.time()),
        }
    }
}

/// One VEVENT converted, with what its series still needs.
struct Converted {
    event: Event,
    leftovers: Leftovers,
    jsprops: Vec<(Vec<String>, Value)>,
    start: Option<Local>,
    /// RDATE values: the key, and the duration of a PERIOD.
    rdates: Vec<(DateTime, Option<Duration>)>,
    exdates: Vec<DateTime>,
}

struct Import<'a> {
    zones: Zones<'a>,
    method: Option<String>,
    prod_id: Option<String>,
}

impl<'a> Import<'a> {
    fn new(input: &'a str, calendar: &Component) -> Self {
        let method = calendar
            .property("METHOD")
            .map(|line| unescape(&line.value).trim().to_ascii_lowercase())
            .filter(|method| !method.is_empty());
        // Our own PRODID says only that this module wrote the object.
        let prod_id = calendar
            .property("PRODID")
            .map(|line| unescape(&line.value))
            .filter(|prod_id| !prod_id.is_empty() && prod_id != PRODID);
        Self {
            zones: Zones::new(input),
            method,
            prod_id,
        }
    }

    fn run(mut self, calendar: &Component) -> Vec<Event> {
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<&Component>> = HashMap::new();
        for component in calendar.children("VEVENT") {
            let Some(uid) = component.property("UID").map(|line| unescape(&line.value)) else {
                continue;
            };
            groups
                .entry(uid.clone())
                .or_insert_with(|| {
                    order.push(uid);
                    Vec::new()
                })
                .push(component);
        }
        let mut events = Vec::new();
        for uid in order {
            let members = groups.remove(&uid).unwrap_or_default();
            let main = members
                .iter()
                .find(|component| component.property("RECURRENCE-ID").is_none())
                .copied();
            let instances: Vec<&Component> = members
                .iter()
                .filter(|component| component.property("RECURRENCE-ID").is_some())
                .copied()
                .collect();
            let recurs = main.is_some_and(|main| {
                main.property("RRULE").is_some() || main.property("RDATE").is_some()
            });
            match main {
                Some(main) if recurs => events.push(self.series(main, &instances)),
                Some(main) => {
                    events.push(self.series(main, &[]));
                    events.extend(
                        instances
                            .into_iter()
                            .map(|instance| self.instance(instance)),
                    );
                }
                None => {
                    events.extend(
                        instances
                            .into_iter()
                            .map(|instance| self.instance(instance)),
                    );
                }
            }
        }
        events
    }

    /// A main VEVENT and the VEVENTs that override its occurrences.
    fn series(&mut self, main: &Component, overrides: &[&Component]) -> Event {
        let mut converted = self.vevent(main, true);
        let target = Target::of(converted.start.as_ref());
        let has_rule = converted.event.contains_key("recurrenceRule");
        let mut patches: Map<String, Value> = Map::new();
        for (key, duration) in &converted.rdates {
            let key = time::local_text(*key);
            let patch = match duration {
                Some(duration) => json!({ "duration": duration.to_string() }),
                None => json!({}),
            };
            patches.insert(key, patch);
        }
        let excluded: HashSet<String> = converted
            .exdates
            .iter()
            .map(|key| time::local_text(*key))
            .collect();
        for key in &excluded {
            patches.insert(key.clone(), json!({ "excluded": true }));
        }
        let mut keyed: Vec<(String, &Component)> = Vec::new();
        for component in overrides {
            let Some(when) = component.property("RECURRENCE-ID").and_then(when) else {
                continue;
            };
            let Some(key) = self.key(&when, &target) else {
                continue;
            };
            let key = time::local_text(key);
            // EXDATE wins: the occurrence doesn't exist.
            if !excluded.contains(&key) && !keyed.iter().any(|(other, _)| *other == key) {
                keyed.push((key, component));
            }
        }
        // Mark the RDATEs that the overrides alone wouldn't bring back
        // (section 2.3.30).
        for (key, duration) in &converted.rdates {
            let key = time::local_text(*key);
            if excluded.contains(&key) {
                continue;
            }
            let overridden = keyed.iter().any(|(other, _)| *other == key);
            if duration.is_some() || (has_rule && overridden) {
                let mut mark = json!({ "@type": "ICalProperty", "name": "rdate" });
                if duration.is_some() {
                    mark["valueType"] = "period".into();
                }
                converted.leftovers.converted.insert(
                    format!("recurrenceOverrides/{}", patch::pointer(&[key])),
                    mark,
                );
            }
        }
        let leftovers = std::mem::take(&mut converted.leftovers);
        if let Some(member) = leftovers.member("vevent") {
            converted.event.insert("iCalendar".into(), member);
        }
        // JSPROPs within recurrenceOverrides need the overrides.
        let (later, now): (Vec<_>, Vec<_>) =
            converted.jsprops.into_iter().partition(|(path, _)| {
                path.first()
                    .is_some_and(|first| first == "recurrenceOverrides")
            });
        apply_jsprops(&mut converted.event, &now);
        for (key, component) in keyed {
            let mut occurrence = self.vevent(component, false);
            if let Some(member) = std::mem::take(&mut occurrence.leftovers).member("vevent") {
                occurrence.event.insert("iCalendar".into(), member);
            }
            apply_jsprops(&mut occurrence.event, &occurrence.jsprops);
            let base = occurrence_base(&converted.event, &key);
            let mut patch = Map::new();
            for (path, value) in patch::diff(&Value::Object(occurrence.event), &Value::Object(base))
            {
                if patchable_in_override(&path) {
                    patch.insert(patch::pointer(&path), value);
                }
            }
            patches.insert(key, Value::Object(patch));
        }
        if !patches.is_empty() {
            converted
                .event
                .insert("recurrenceOverrides".into(), Value::Object(patches));
        }
        apply_jsprops(&mut converted.event, &later);
        converted.event
    }

    /// A VEVENT that overrides an occurrence of a series the object
    /// doesn't hold (section 2.1.3).
    fn instance(&mut self, component: &Component) -> Event {
        let mut converted = self.vevent(component, false);
        if let Some(line) = component.property("RECURRENCE-ID")
            && let Some(when) = when(line)
        {
            let local = self.local(&when);
            converted
                .event
                .insert("recurrenceId".into(), time::local_text(local.wall).into());
            if let Some(zone) = local.zone {
                converted
                    .event
                    .insert("recurrenceIdTimeZone".into(), zone.into());
            }
        }
        if let Some(member) = std::mem::take(&mut converted.leftovers).member("vevent") {
            converted.event.insert("iCalendar".into(), member);
        }
        apply_jsprops(&mut converted.event, &converted.jsprops);
        converted.event
    }

    /// The JSCalendar form of a DATE or DATE-TIME value (sections 2.1.5
    /// and 2.1.6): an IANA zone as written, a Windows or global zone as
    /// the IANA zone it names, and a zone that only a VTIMEZONE defines as
    /// the IANA zone with the same rules or, without one, as UTC.
    fn local(&mut self, when: &When) -> Local {
        let floating = |wall: DateTime, date: bool| Local {
            wall,
            zone: None,
            clock: None,
            date,
        };
        match when {
            When::Date(date) => floating(date.at(0, 0, 0, 0), true),
            When::Floating(at) => floating(*at, false),
            When::Utc(at) => Local {
                wall: *at,
                zone: Some("Etc/UTC".into()),
                clock: Some(Clock::utc()),
                date: false,
            },
            When::Zoned(at, tzid) => match self.zones.clock(tzid, *at) {
                Some(clock @ Clock::Iana(..)) => Local {
                    wall: *at,
                    zone: Some(clock.time_zone().to_owned()),
                    clock: Some(clock),
                    date: false,
                },
                Some(clock @ Clock::Defined(_)) => Local {
                    wall: clock.converted(*at).unwrap_or(*at),
                    zone: Some("Etc/UTC".into()),
                    clock: Some(Clock::utc()),
                    date: false,
                },
                // A zone newer than this build keeps its name.
                None if time::iana_shaped(tzid.trim()) => Local {
                    wall: *at,
                    zone: Some(tzid.trim().to_owned()),
                    clock: None,
                    date: false,
                },
                None => floating(*at, false),
            },
        }
    }

    /// The UTCDateTime of a value that RFC 5545 asks to be UTC; other
    /// forms convert to UTC, floating ones as if they were.
    fn utc(&mut self, line: &Line) -> Option<String> {
        let when = when(line)?;
        let local = self.local(&when);
        let instant = local.instant()?;
        Some(time::utc_text(TimeZone::UTC.to_datetime(instant)))
    }

    /// The recurrence id that a RECURRENCE-ID, RDATE or EXDATE value
    /// stands for, in the series' time zone. A DATE value of a series
    /// with times takes the start's time of day, as RFC 5545 would need
    /// it written.
    fn key(&mut self, when: &When, target: &Target) -> Option<DateTime> {
        if let When::Date(date) = when {
            return Some(if target.date {
                date.at(0, 0, 0, 0)
            } else {
                date.to_datetime(target.time)
            });
        }
        let local = self.local(when);
        match (&local.clock, &target.clock) {
            (Some(clock), Some(target)) => target.wall(clock.instant(local.wall)?),
            _ => Some(local.wall),
        }
    }

    /// Converts one VEVENT. `main` says whether it can carry RDATE and
    /// EXDATE.
    fn vevent(&mut self, component: &Component, main: bool) -> Converted {
        let mut event = Map::new();
        event.insert("@type".into(), "Event".into());
        event.insert("version".into(), VERSION.into());
        if let Some(method) = &self.method {
            event.insert("method".into(), method.clone().into());
        }
        if let Some(prod_id) = &self.prod_id {
            event.insert("prodId".into(), prod_id.clone().into());
        }
        let mut left = Leftovers::default();
        let mut jsprops = Vec::new();
        let start = component
            .property("DTSTART")
            .and_then(when)
            .map(|when| self.local(&when));
        let target = Target::of(start.as_ref());
        let mut rdates = Vec::new();
        let mut exdates = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut participants = Participants::default();
        let mut links = Map::new();
        let mut virtual_locations = Map::new();
        let mut keywords = Map::new();
        let mut categories = Map::new();
        let mut related = Map::new();
        let has_vlocation = component.children("VLOCATION").next().is_some();
        let styled = styled_non_derived(component);
        let plain = component.all("DESCRIPTION").any(|line| !derived(line));
        let has_dtstamp = component.all("DTSTAMP").any(|line| !derived(line));
        let mut location: Option<(String, Map<String, Value>)> = None;
        let mut main_location = None;
        let mut geo: Option<(Line, String)> = None;
        for line in &component.properties {
            let name = line.name.as_str();
            // Most properties convert once; RFC 5545 allows them once.
            let first = seen.insert(name);
            match name {
                "UID" if first => {
                    event.insert("uid".into(), unescape(&line.value).into());
                    left.params("uid", line, &[]);
                }
                "DTSTART" if first => {
                    if let Some(start) = &start {
                        event.insert("start".into(), time::local_text(start.wall).into());
                        if let Some(zone) = &start.zone {
                            event.insert("timeZone".into(), zone.clone().into());
                        }
                        if start.date {
                            event.insert("showWithoutTime".into(), true.into());
                        }
                        left.params("start", line, &["TZID"]);
                    } else {
                        left.keep(line);
                    }
                }
                "DTEND" if first && !event.contains_key("duration") => {
                    match start.as_ref().and_then(|start| self.until(start, line)) {
                        Some((duration, end_zone)) => {
                            event.insert("duration".into(), duration.to_string().into());
                            // An end in another zone says by itself that it
                            // was a DTEND (section 2.3.14).
                            if let Some(zone) = end_zone {
                                event.insert("endTimeZone".into(), zone.into());
                                left.params("duration", line, &["TZID"]);
                            } else {
                                left.origin("duration", line, &["TZID"]);
                            }
                        }
                        None => left.keep(line),
                    }
                }
                "DURATION" if first && !event.contains_key("duration") => {
                    match time::Duration::parse(&line.value).filter(|duration| !duration.negative) {
                        Some(duration) => {
                            event.insert("duration".into(), duration.to_string().into());
                            left.params("duration", line, &[]);
                        }
                        None => left.keep(line),
                    }
                }
                "SUMMARY" if first => {
                    event.insert("title".into(), unescape(&line.value).into());
                    if let Some(language) = line.param("LANGUAGE") {
                        event.insert("locale".into(), language.text().into());
                    }
                    left.params("title", line, &["LANGUAGE"]);
                }
                "DESCRIPTION" if derived(line) && styled => {}
                "DESCRIPTION" if !styled && !event.contains_key("description") => {
                    event.insert("description".into(), unescape(&line.value).into());
                    left.params("description", line, &["DERIVED"]);
                }
                "STYLED-DESCRIPTION" if derived(line) && (plain || styled) => {}
                "STYLED-DESCRIPTION"
                    if converts_styled(line) && !event.contains_key("description") =>
                {
                    event.insert("description".into(), unescape(&line.value).into());
                    if let Some(format) = line.param("FMTTYPE") {
                        event.insert("descriptionContentType".into(), format.text().into());
                    }
                    left.params("description", line, &["FMTTYPE", "DERIVED"]);
                }
                "LOCATION" if first => {
                    let value = unescape(&line.value);
                    if derived(line) && has_vlocation {
                        main_location = Some(value);
                    } else {
                        let key = jsid(line).unwrap_or_else(|| uuid5(&line.value));
                        let mut object = Map::new();
                        object.insert("@type".into(), "Location".into());
                        object.insert("name".into(), value.into());
                        left.params(&path("locations", &key), line, &["JSID", "DERIVED"]);
                        location = Some((key, object));
                    }
                }
                "GEO" if first => {
                    if !(derived(line) && has_vlocation)
                        && let Some(uri) = geo_uri(&line.value)
                    {
                        geo = Some((line.clone(), uri));
                    } else if !derived(line) {
                        left.keep(line);
                    }
                }
                "ATTENDEE" => participants.attendee(line, &mut left),
                // An ORGANIZER that is no address, such as an empty one, stays
                // as written: no ORGANIZER would carry it back.
                "ORGANIZER" if first && uri_ok(&line.value) => {
                    event.insert("organizerCalendarAddress".into(), line.value.clone().into());
                    if let Some(sent_by) = line
                        .param("SENT-BY")
                        .and_then(|param| mailto(&param.text()))
                    {
                        event.insert("sentBy".into(), sent_by.into());
                    }
                    left.params(
                        "organizerCalendarAddress",
                        line,
                        &["JSID", "CN", "EMAIL", "SENT-BY"],
                    );
                    participants.organizer = Some(line.clone());
                }
                "CATEGORIES" => {
                    for value in split_escaped(&line.value, ',') {
                        let value = unescape(value);
                        if !value.is_empty() {
                            keywords.insert(value, true.into());
                        }
                    }
                    left.params("keywords", line, &[]);
                }
                "CONCEPT" => {
                    if !line.value.is_empty() {
                        categories.insert(line.value.clone(), true.into());
                    }
                    left.params("categories", line, &[]);
                }
                "CLASS" if first => {
                    let privacy = match unescape(&line.value).trim().to_ascii_uppercase().as_str() {
                        "PUBLIC" => "public",
                        "PRIVATE" => "private",
                        "CONFIDENTIAL" => "secret",
                        // An unknown class keeps the event private and
                        // travels as written (section 2.3.7).
                        _ => {
                            left.keep(line);
                            "private"
                        }
                    };
                    event.insert("privacy".into(), privacy.into());
                    left.params("privacy", line, &[]);
                }
                "COLOR" if first => {
                    event.insert("color".into(), unescape(&line.value).into());
                    left.params("color", line, &[]);
                }
                "CONFERENCE" if uri_typed(line, true) => {
                    let key = unique(
                        &virtual_locations,
                        jsid(line).unwrap_or_else(|| uuid5(&line.value)),
                    );
                    let mut object = Map::new();
                    object.insert("@type".into(), "VirtualLocation".into());
                    object.insert("uri".into(), line.value.clone().into());
                    if let Some(label) = line.param("LABEL") {
                        object.insert("name".into(), label.text().into());
                    }
                    let features: Map<String, Value> = line
                        .param("FEATURE")
                        .map(|param| {
                            param
                                .items()
                                .map(|item| (item.to_ascii_lowercase(), Value::Bool(true)))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !features.is_empty() {
                        object.insert("features".into(), Value::Object(features));
                    }
                    left.params(
                        &path("virtualLocations", &key),
                        line,
                        &["JSID", "FEATURE", "LABEL"],
                    );
                    virtual_locations.insert(key, Value::Object(object));
                }
                "CREATED" if first => match self.utc(line) {
                    Some(created) => {
                        event.insert("created".into(), created.into());
                        left.params("created", line, &["TZID"]);
                    }
                    None => left.keep(line),
                },
                "DTSTAMP" if derived(line) => {}
                "DTSTAMP" if first => match self.utc(line) {
                    Some(updated) => {
                        event.insert("updated".into(), updated.into());
                        left.params("updated", line, &["TZID"]);
                    }
                    None => left.keep(line),
                },
                // With a DTSTAMP, LAST-MODIFIED only says more under a
                // METHOD (section 2.3.21).
                "LAST-MODIFIED" if has_dtstamp => {
                    if self.method.is_some() {
                        left.keep(line);
                    }
                }
                "LAST-MODIFIED" if first => match self.utc(line) {
                    Some(updated) => {
                        event.insert("updated".into(), updated.into());
                    }
                    None => left.keep(line),
                },
                "PRIORITY" if first => match line.value.trim().parse::<u8>() {
                    Ok(priority) if priority <= 9 => {
                        event.insert("priority".into(), priority.into());
                        left.params("priority", line, &[]);
                    }
                    _ => left.keep(line),
                },
                "SEQUENCE" if first => match line.value.trim().parse::<u64>() {
                    Ok(sequence) => {
                        event.insert("sequence".into(), sequence.into());
                        left.params("sequence", line, &[]);
                    }
                    _ => left.keep(line),
                },
                "STATUS" if first => {
                    let status = unescape(&line.value).trim().to_ascii_lowercase();
                    // One that no STATUS would carry back, such as an empty
                    // one, stays as written.
                    if status_ok(&status) {
                        event.insert("status".into(), status.into());
                        left.params("status", line, &[]);
                    } else {
                        left.keep(line);
                    }
                }
                "TRANSP" if first => {
                    match unescape(&line.value).trim().to_ascii_uppercase().as_str() {
                        "OPAQUE" => {
                            event.insert("freeBusyStatus".into(), "busy".into());
                        }
                        "TRANSPARENT" => {
                            event.insert("freeBusyStatus".into(), "free".into());
                        }
                        _ => {
                            left.keep(line);
                            continue;
                        }
                    }
                    left.params("freeBusyStatus", line, &[]);
                }
                "SHOW-WITHOUT-TIME" if first => {
                    match line.value.trim().to_ascii_uppercase().as_str() {
                        // A DATE start already shows without time.
                        "TRUE" => {
                            event.insert("showWithoutTime".into(), true.into());
                        }
                        "FALSE" if !start.as_ref().is_some_and(|start| start.date) => {
                            event.insert("showWithoutTime".into(), false.into());
                        }
                        "FALSE" => {}
                        _ => left.keep(line),
                    }
                }
                "RRULE" if first => match self.rule(&line.value, &target) {
                    Some(rule) => {
                        event.insert("recurrenceRule".into(), Value::Object(rule));
                        left.params("recurrenceRule", line, &[]);
                    }
                    None => left.keep(line),
                },
                "RDATE" if main => {
                    let values = self.dates(line, &target, true);
                    if values.is_empty() {
                        left.keep(line);
                    }
                    rdates.extend(values);
                }
                "EXDATE" if main => {
                    let values = self.dates(line, &target, false);
                    if values.is_empty() {
                        left.keep(line);
                    }
                    exdates.extend(values.into_iter().map(|(key, _)| key));
                }
                // The series converts RECURRENCE-ID to its key or the
                // instance to recurrenceId; RANGE and others stay here.
                "RECURRENCE-ID" if first => left.params("recurrenceId", line, &["TZID"]),
                "RELATED-TO" => {
                    let id = unescape(&line.value);
                    if id.is_empty() {
                        left.keep(line);
                        continue;
                    }
                    relate(&mut related, id.clone(), line);
                    left.params(&path("relatedTo", &id), line, &["RELTYPE"]);
                }
                "URL" | "ATTACH" | "IMAGE" | "LINK" => match link(line) {
                    Some((default_key, object)) => {
                        let key = unique(&links, jsid(line).unwrap_or(default_key));
                        left.params(&path("links", &key), line, LINK_PARAMS);
                        links.insert(key, Value::Object(object));
                    }
                    None => left.keep(line),
                },
                "JSPROP" => {
                    if let Some(jsprop) = jsprop(line) {
                        jsprops.push(jsprop);
                    }
                }
                _ => left.keep(line),
            }
        }
        if let Some(start) = &start
            && start.date
            && !event.contains_key("duration")
        {
            event.insert("duration".into(), "P1D".into());
        }
        // Locations: LOCATION and GEO become one, each VLOCATION another.
        let mut locations = Map::new();
        match (location, geo) {
            (Some((key, mut object)), geo) => {
                if let Some((line, uri)) = geo {
                    object.insert("coordinates".into(), uri.into());
                    left.params(&path("locations", &key), &line, &["JSID", "DERIVED"]);
                }
                if has_vlocation {
                    event.insert("mainLocationId".into(), key.clone().into());
                }
                locations.insert(key, Value::Object(object));
            }
            (None, Some((line, uri))) => {
                let key = jsid(&line).unwrap_or_else(|| uuid5(&line.value));
                let mut object = Map::new();
                object.insert("@type".into(), "Location".into());
                object.insert("coordinates".into(), uri.into());
                left.params(&path("locations", &key), &line, &["JSID", "DERIVED"]);
                locations.insert(key, Value::Object(object));
            }
            (None, None) => {}
        }
        let mut alerts = Map::new();
        let alarm_ids = alarm_ids(component);
        for child in &component.components {
            match child.name.as_str() {
                "VALARM" => {
                    let (key, alert) = self.alarm(child, &alarm_ids);
                    let key = unique(&alerts, key);
                    alerts.insert(key, Value::Object(alert));
                }
                "VLOCATION" => {
                    let (key, object, name) = self.vlocation(child);
                    let key = unique(&locations, key);
                    if main_location.is_some() && main_location == name {
                        event.insert("mainLocationId".into(), key.clone().into());
                        main_location = None;
                    }
                    locations.insert(key, Value::Object(object));
                }
                "PARTICIPANT" => participants.component(self.participant(child)),
                _ => left.components.push(jcal::component(child)),
            }
        }
        participants.finish(&mut event);
        for (member, map) in [
            ("locations", locations),
            ("links", links),
            ("virtualLocations", virtual_locations),
            ("keywords", keywords),
            ("categories", categories),
            ("relatedTo", related),
            ("alerts", alerts),
        ] {
            if !map.is_empty() {
                event.insert(member.into(), Value::Object(map));
            }
        }
        Converted {
            event,
            leftovers: left,
            jsprops,
            start,
            rdates,
            exdates,
        }
    }

    /// The duration from `start` to a DTEND, and the end's time zone when
    /// it differs (section 2.3.14): the nominal days between DATE values,
    /// otherwise the exact time, which RFC 5545 gives every occurrence
    /// (section 3.8.5.3). An end without a zone of its own is read in the
    /// start's.
    fn until(&mut self, start: &Local, line: &Line) -> Option<(Duration, Option<String>)> {
        let end = self.local(&when(line)?);
        if start.date && end.date {
            let days = start.wall.date().duration_until(end.wall.date()).as_secs() / 86_400;
            return (days >= 0).then(|| (Duration::of(days, 0), None));
        }
        let begin = start.instant()?;
        let end_instant = match (&start.clock, &end.clock) {
            (Some(_), Some(clock)) | (Some(clock), None) => clock.instant(end.wall)?,
            (None, _) => TimeZone::UTC.to_timestamp(end.wall).ok()?,
        };
        let duration = time::exact(begin, end_instant)?;
        let end_zone = match (&start.zone, &end.zone) {
            (Some(start_zone), Some(end_zone)) if start_zone != end_zone => Some(end_zone.clone()),
            _ => None,
        };
        Some((duration, end_zone))
    }

    /// The values of an RDATE or EXDATE as recurrence ids, with the
    /// duration of each PERIOD.
    fn dates(
        &mut self,
        line: &Line,
        target: &Target,
        periods: bool,
    ) -> Vec<(DateTime, Option<Duration>)> {
        let tzid = line.param("TZID").map(|param| param.text());
        let value_type = line.value_type();
        let date = value_type.as_deref() == Some("date");
        let period = value_type.as_deref() == Some("period");
        let mut out = Vec::new();
        for value in line.value.split(',') {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            let (start, end) = match value.split_once('/') {
                Some((start, end)) if period || periods => (start, Some(end)),
                _ => (value, None),
            };
            let Some(when) = When::parse(start, tzid.as_deref(), date) else {
                continue;
            };
            let Some(key) = self.key(&when, target) else {
                continue;
            };
            let duration = match end {
                None => None,
                Some(end) if end.starts_with(['P', 'p', '+', '-']) => {
                    let Some(duration) = Duration::parse(end).filter(|d| !d.negative) else {
                        continue;
                    };
                    Some(duration)
                }
                Some(end) => {
                    let begin = self.local(&when).instant();
                    let end = When::parse(end, tzid.as_deref(), false)
                        .map(|end| self.local(&end))
                        .and_then(|end| end.instant());
                    let Some(duration) = begin
                        .zip(end)
                        .and_then(|(begin, end)| time::exact(begin, end))
                    else {
                        continue;
                    };
                    Some(duration)
                }
            };
            out.push((key, duration));
        }
        out
    }

    /// An RRULE value as a RecurrenceRule (section 2.3.33). `None` without
    /// a valid FREQ.
    fn rule(&mut self, value: &str, target: &Target) -> Option<Map<String, Value>> {
        let mut rule = Map::new();
        rule.insert("@type".into(), "RecurrenceRule".into());
        let mut frequency = None;
        for part in value.split(';') {
            let Some((name, values)) = part.split_once('=') else {
                continue;
            };
            let values = values.trim();
            let items = || {
                values
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
            };
            let member = match name.trim().to_ascii_uppercase().as_str() {
                "FREQ" => {
                    let freq = values.to_ascii_lowercase();
                    if matches!(
                        freq.as_str(),
                        "yearly"
                            | "monthly"
                            | "weekly"
                            | "daily"
                            | "hourly"
                            | "minutely"
                            | "secondly"
                    ) {
                        frequency = Some(freq);
                    }
                    continue;
                }
                "UNTIL" => {
                    let Some(until) = When::parse(values, None, false) else {
                        continue;
                    };
                    let wall = match until {
                        // A DATE ends a series of times at the end of that
                        // day, as clients read it.
                        When::Date(date) if !target.date => date.at(23, 59, 59, 0),
                        When::Date(date) => date.at(0, 0, 0, 0),
                        When::Utc(at) => match &target.clock {
                            Some(clock) => {
                                let Some(wall) = TimeZone::UTC
                                    .to_timestamp(at)
                                    .ok()
                                    .and_then(|instant| clock.wall(instant))
                                else {
                                    continue;
                                };
                                wall
                            }
                            None => at,
                        },
                        When::Floating(at) | When::Zoned(at, _) => at,
                    };
                    ("until", Value::String(time::local_text(wall)))
                }
                "COUNT" => match values.parse::<u64>() {
                    Ok(count) => ("count", count.into()),
                    Err(_) => continue,
                },
                "INTERVAL" => match values.parse::<u64>() {
                    Ok(interval) if interval > 0 => ("interval", interval.into()),
                    _ => continue,
                },
                "BYSECOND" => ("bySecond", unsigned(items())),
                "BYMINUTE" => ("byMinute", unsigned(items())),
                "BYHOUR" => ("byHour", unsigned(items())),
                "BYMONTHDAY" => ("byMonthDay", signed(items())),
                "BYYEARDAY" => ("byYearDay", signed(items())),
                "BYWEEKNO" => ("byWeekNo", signed(items())),
                "BYSETPOS" => ("bySetPosition", signed(items())),
                "BYMONTH" => (
                    "byMonth",
                    Value::Array(
                        items()
                            .filter(|item| {
                                let digits = item.strip_suffix(['L', 'l']).unwrap_or(item);
                                !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
                            })
                            .map(|item| Value::String(item.to_ascii_uppercase()))
                            .collect(),
                    ),
                ),
                "BYDAY" => ("byDay", Value::Array(items().filter_map(nday).collect())),
                "WKST" => match weekday(values) {
                    Some(day) => ("firstDayOfWeek", day.into()),
                    None => continue,
                },
                "RSCALE" if !values.is_empty() => ("rscale", values.to_ascii_lowercase().into()),
                "SKIP" if !values.is_empty() => ("skip", values.to_ascii_lowercase().into()),
                _ => continue,
            };
            if member.1.as_array().is_some_and(Vec::is_empty) {
                continue;
            }
            rule.insert(member.0.into(), member.1);
        }
        rule.insert("frequency".into(), frequency?.into());
        Some(rule)
    }

    /// A VALARM as an Alert (section 2.2.2), with its key.
    fn alarm(
        &mut self,
        component: &Component,
        ids: &HashMap<String, String>,
    ) -> (String, Map<String, Value>) {
        let mut alert = Map::new();
        alert.insert("@type".into(), "Alert".into());
        let mut left = Leftovers::default();
        let mut jsprops = Vec::new();
        let mut related = Map::new();
        let mut seen = HashSet::new();
        let key = component_key(component, None);
        for line in &component.properties {
            let first = seen.insert(line.name.as_str());
            match line.name.as_str() {
                "ACKNOWLEDGED" if first => match self.utc(line) {
                    Some(when) => {
                        alert.insert("acknowledged".into(), when.into());
                        left.params("acknowledged", line, &["TZID"]);
                    }
                    None => left.keep(line),
                },
                "ACTION" if first => {
                    match unescape(&line.value).trim().to_ascii_uppercase().as_str() {
                        "DISPLAY" => {
                            alert.insert("action".into(), "display".into());
                            left.params("action", line, &[]);
                        }
                        "EMAIL" => {
                            alert.insert("action".into(), "email".into());
                            left.params("action", line, &[]);
                        }
                        _ => left.keep(line),
                    }
                }
                "TRIGGER" if first => match self.trigger(line) {
                    Some(trigger) => {
                        alert.insert("trigger".into(), Value::Object(trigger));
                        left.params("trigger", line, &["RELATED", "TZID"]);
                    }
                    None => left.keep(line),
                },
                "RELATED-TO" => {
                    let value = unescape(&line.value);
                    if value.is_empty() {
                        left.keep(line);
                        continue;
                    }
                    // The UID of another VALARM names that alert.
                    let id = ids.get(&value).cloned().unwrap_or(value);
                    relate(&mut related, id.clone(), line);
                    left.params(&path("relatedTo", &id), line, &["RELTYPE"]);
                }
                "JSID" if first && is_id(&unescape(&line.value)) => {}
                "UID" if first && unescape(&line.value) == key => {}
                "DESCRIPTION" | "SUMMARY" if derived(line) => {}
                "JSPROP" => {
                    if let Some(jsprop) = jsprop(line) {
                        jsprops.push(jsprop);
                    }
                }
                _ => left.keep(line),
            }
        }
        for child in &component.components {
            left.components.push(jcal::component(child));
        }
        if !related.is_empty() {
            alert.insert("relatedTo".into(), Value::Object(related));
        }
        if let Some(member) = left.member("valarm") {
            alert.insert("iCalendar".into(), member);
        }
        apply_jsprops(&mut alert, &jsprops);
        (key, alert)
    }

    fn trigger(&mut self, line: &Line) -> Option<Map<String, Value>> {
        let mut trigger = Map::new();
        if line.value_type().as_deref() == Some("date-time") {
            trigger.insert("@type".into(), "AbsoluteTrigger".into());
            trigger.insert("when".into(), self.utc(line)?.into());
            return Some(trigger);
        }
        let offset = Duration::parse(&line.value)?;
        trigger.insert("@type".into(), "OffsetTrigger".into());
        trigger.insert("offset".into(), offset.to_string().into());
        if let Some(related) = line.param("RELATED") {
            match related.text().to_ascii_uppercase().as_str() {
                "END" => {
                    trigger.insert("relativeTo".into(), "end".into());
                }
                "START" => {
                    trigger.insert("relativeTo".into(), "start".into());
                }
                _ => return None,
            }
        }
        Some(trigger)
    }

    /// A VLOCATION as a Location (section 2.2.4), with its key and NAME.
    fn vlocation(&mut self, component: &Component) -> (String, Map<String, Value>, Option<String>) {
        let mut object = Map::new();
        object.insert("@type".into(), "Location".into());
        let mut left = Leftovers::default();
        let mut jsprops = Vec::new();
        let mut links = Map::new();
        let mut types = Map::new();
        let mut seen = HashSet::new();
        let mut name = None;
        let key = component_key(component, None);
        let has_coordinates = component.property("COORDINATES").is_some();
        for line in &component.properties {
            let first = seen.insert(line.name.as_str());
            match line.name.as_str() {
                "NAME" if first => {
                    let value = unescape(&line.value);
                    object.insert("name".into(), value.clone().into());
                    left.params("name", line, &[]);
                    name = Some(value);
                }
                "COORDINATES" if first && uri_typed(line, false) => {
                    object.insert("coordinates".into(), line.value.clone().into());
                    left.params("coordinates", line, &[]);
                }
                "GEO" if first && !has_coordinates => match geo_uri(&line.value) {
                    Some(uri) => {
                        object.insert("coordinates".into(), uri.into());
                        left.params("coordinates", line, &[]);
                    }
                    None => left.keep(line),
                },
                "LOCATION-TYPE" => {
                    for value in split_escaped(&line.value, ',') {
                        let value = unescape(value);
                        if !value.is_empty() {
                            types.insert(value, true.into());
                        }
                    }
                    left.params("locationTypes", line, &[]);
                }
                "URL" | "ATTACH" | "IMAGE" | "LINK" => match link(line) {
                    Some((default_key, link)) => {
                        let link_key = unique(&links, jsid(line).unwrap_or(default_key));
                        left.params(&path("links", &link_key), line, LINK_PARAMS);
                        links.insert(link_key, Value::Object(link));
                    }
                    None => left.keep(line),
                },
                "JSID" if first && is_id(&unescape(&line.value)) => {}
                "UID" if first && unescape(&line.value) == key => {}
                "JSPROP" => {
                    if let Some(jsprop) = jsprop(line) {
                        jsprops.push(jsprop);
                    }
                }
                _ => left.keep(line),
            }
        }
        for child in &component.components {
            left.components.push(jcal::component(child));
        }
        if !types.is_empty() {
            object.insert("locationTypes".into(), Value::Object(types));
        }
        if !links.is_empty() {
            object.insert("links".into(), Value::Object(links));
        }
        if let Some(member) = left.member("vlocation") {
            object.insert("iCalendar".into(), member);
        }
        apply_jsprops(&mut object, &jsprops);
        (key, object, name)
    }

    /// A PARTICIPANT as a Participant (section 2.2.1), with its key.
    fn participant(&mut self, component: &Component) -> (String, Map<String, Value>) {
        let mut object = Map::new();
        object.insert("@type".into(), "Participant".into());
        let mut left = Leftovers::default();
        let mut jsprops = Vec::new();
        let mut links = Map::new();
        let mut seen = HashSet::new();
        let address = component
            .property("CALENDAR-ADDRESS")
            .map(|line| line.value.clone());
        let key = component_key(component, address.as_deref());
        let styled = styled_non_derived(component);
        let plain = component.all("DESCRIPTION").any(|line| !derived(line));
        for line in &component.properties {
            let first = seen.insert(line.name.as_str());
            match line.name.as_str() {
                "CALENDAR-ADDRESS" if first => {
                    object.insert("calendarAddress".into(), line.value.clone().into());
                    left.params("calendarAddress", line, &[]);
                }
                "SUMMARY" if first => {
                    object.insert("name".into(), unescape(&line.value).into());
                    left.params("name", line, &[]);
                }
                "DESCRIPTION" if derived(line) && styled => {}
                "DESCRIPTION" if !styled && !object.contains_key("description") => {
                    object.insert("description".into(), unescape(&line.value).into());
                    left.params("description", line, &["DERIVED"]);
                }
                "STYLED-DESCRIPTION" if derived(line) && (plain || styled) => {}
                "STYLED-DESCRIPTION"
                    if converts_styled(line) && !object.contains_key("description") =>
                {
                    object.insert("description".into(), unescape(&line.value).into());
                    if let Some(format) = line.param("FMTTYPE") {
                        object.insert("descriptionContentType".into(), format.text().into());
                    }
                    left.params("description", line, &["FMTTYPE", "DERIVED"]);
                }
                "URL" | "ATTACH" | "LINK" => match link(line) {
                    Some((default_key, link)) => {
                        let link_key = unique(&links, jsid(line).unwrap_or(default_key));
                        left.params(&path("links", &link_key), line, LINK_PARAMS);
                        links.insert(link_key, Value::Object(link));
                    }
                    None => left.keep(line),
                },
                "JSID" if first && is_id(&unescape(&line.value)) => {}
                "UID" if first && unescape(&line.value) == key => {}
                "JSPROP" => {
                    if let Some(jsprop) = jsprop(line) {
                        jsprops.push(jsprop);
                    }
                }
                _ => left.keep(line),
            }
        }
        for child in &component.components {
            left.components.push(jcal::component(child));
        }
        if !links.is_empty() {
            object.insert("links".into(), Value::Object(links));
        }
        if let Some(member) = left.member("participant") {
            object.insert("iCalendar".into(), member);
        }
        apply_jsprops(&mut object, &jsprops);
        (key, object)
    }
}

/// The parameters that convert on ATTACH, IMAGE, LINK and URL.
const LINK_PARAMS: &[&str] = &[
    "JSID", "ENCODING", "FMTTYPE", "FILENAME", "SIZE", "DISPLAY", "LABEL", "LINKREL",
];

/// The parameters that convert on ATTENDEE (section 2.3.4).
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

/// The participants of one VEVENT: ATTENDEEs, PARTICIPANTs and the
/// ORGANIZER, one per calendar address (section 2.3.4).
#[derive(Default)]
struct Participants {
    map: Map<String, Value>,
    by_address: HashMap<String, String>,
    /// DELEGATED-FROM, DELEGATED-TO and MEMBER, which name participants by
    /// address, by the key of the participant they belong to.
    addresses: Vec<(String, &'static str, Vec<String>)>,
    organizer: Option<Line>,
    owner_attendee: bool,
}

impl Participants {
    fn attendee(&mut self, line: &Line, left: &mut Leftovers) {
        let address = line.value.clone();
        let key = match self.by_address.get(&address) {
            Some(key) => key.clone(),
            None => {
                let key = unique(&self.map, jsid(line).unwrap_or_else(|| uuid5(&line.value)));
                self.by_address.insert(address.clone(), key.clone());
                self.map
                    .insert(key.clone(), json!({ "@type": "Participant" }));
                key
            }
        };
        left.params(&path("participants", &key), line, ATTENDEE_PARAMS);
        let mut object = Map::new();
        object.insert("calendarAddress".into(), address.into());
        if let Some(name) = line.param("CN") {
            object.insert("name".into(), name.text().into());
        }
        if let Some(email) = line.param("EMAIL") {
            object.insert("email".into(), email.text().into());
        }
        if let Some(sent_by) = line
            .param("SENT-BY")
            .and_then(|param| mailto(&param.text()))
        {
            object.insert("sentBy".into(), sent_by.into());
        }
        if let Some(kind) = line.param("CUTYPE") {
            match kind.text().to_ascii_lowercase().as_str() {
                "unknown" | "" => {}
                "room" => {
                    object.insert("kind".into(), "location".into());
                }
                other => {
                    object.insert("kind".into(), other.into());
                }
            }
        }
        if let Some(status) = line.param("PARTSTAT") {
            let status = status.text().to_ascii_lowercase();
            if !status.is_empty() {
                object.insert("participationStatus".into(), status.into());
            }
        }
        if let Some(rsvp) = line.param("RSVP") {
            match rsvp.text().to_ascii_uppercase().as_str() {
                "TRUE" => {
                    object.insert("expectReply".into(), true.into());
                }
                "FALSE" => {
                    object.insert("expectReply".into(), false.into());
                }
                _ => {}
            }
        }
        let mut roles = Map::new();
        if let Some(role) = line.param("ROLE") {
            for item in role.items() {
                let role = match item.to_ascii_uppercase().as_str() {
                    "CHAIR" => "chair".to_owned(),
                    "REQ-PARTICIPANT" => "required".to_owned(),
                    "OPT-PARTICIPANT" => "optional".to_owned(),
                    "NON-PARTICIPANT" => "informational".to_owned(),
                    // Cyrus writes the owner role as ROLE=OWNER.
                    _ => item.to_ascii_lowercase(),
                };
                roles.insert(role, true.into());
            }
        }
        if line
            .param("OWNER")
            .is_some_and(|owner| owner.text().eq_ignore_ascii_case("TRUE"))
        {
            roles.insert("owner".into(), true.into());
            self.owner_attendee = true;
        }
        if !roles.is_empty() {
            object.insert("roles".into(), Value::Object(roles));
        }
        for (param, member) in [
            ("DELEGATED-FROM", "delegatedFrom"),
            ("DELEGATED-TO", "delegatedTo"),
            ("MEMBER", "memberOf"),
        ] {
            if let Some(param) = line.param(param) {
                let addresses: Vec<String> = param
                    .values
                    .iter()
                    .filter(|value| !value.is_empty())
                    .cloned()
                    .collect();
                if !addresses.is_empty() {
                    self.addresses.push((key.clone(), member, addresses));
                }
            }
        }
        self.merge(&key, object);
    }

    fn component(&mut self, (key, object): (String, Map<String, Value>)) {
        let address = object
            .get("calendarAddress")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let key = match address
            .as_ref()
            .and_then(|address| self.by_address.get(address))
        {
            Some(existing) => existing.clone(),
            None => {
                let key = unique(&self.map, key);
                if let Some(address) = address {
                    self.by_address.insert(address, key.clone());
                }
                self.map
                    .insert(key.clone(), json!({ "@type": "Participant" }));
                key
            }
        };
        self.merge(&key, object);
    }

    /// Sets the members that the participant doesn't have yet.
    fn merge(&mut self, key: &str, object: Map<String, Value>) {
        if let Some(Value::Object(participant)) = self.map.get_mut(key) {
            for (member, value) in object {
                match (participant.get_mut(&member), value) {
                    (Some(Value::Object(existing)), Value::Object(more)) if member == "roles" => {
                        existing.extend(more);
                    }
                    (Some(_), _) => {}
                    (None, value) => {
                        participant.insert(member, value);
                    }
                }
            }
        }
    }

    /// Adds the ORGANIZER (section 2.3.27), resolves the addresses of
    /// delegates and groups to keys, and sets `participants`.
    fn finish(mut self, event: &mut Map<String, Value>) {
        if let Some(line) = self.organizer.take() {
            let has_params = ["CN", "EMAIL", "SENT-BY"]
                .iter()
                .any(|param| line.has_param(param));
            if has_params || !self.owner_attendee {
                let address = line.value.clone();
                let key = match self.by_address.get(&address) {
                    Some(key) => key.clone(),
                    None => {
                        let key =
                            unique(&self.map, jsid(&line).unwrap_or_else(|| uuid5(&line.value)));
                        self.by_address.insert(address.clone(), key.clone());
                        self.map
                            .insert(key.clone(), json!({ "@type": "Participant" }));
                        key
                    }
                };
                let mut object = Map::new();
                object.insert("calendarAddress".into(), address.into());
                object.insert("roles".into(), json!({ "owner": true }));
                if let Some(name) = line.param("CN") {
                    object.insert("name".into(), name.text().into());
                }
                if let Some(email) = line.param("EMAIL") {
                    object.insert("email".into(), email.text().into());
                }
                if let Some(sent_by) = line
                    .param("SENT-BY")
                    .and_then(|param| mailto(&param.text()))
                {
                    object.insert("sentBy".into(), sent_by.into());
                }
                self.merge(&key, object);
            }
        }
        for (key, member, addresses) in std::mem::take(&mut self.addresses) {
            let ids: Map<String, Value> = addresses
                .iter()
                .map(|address| {
                    let id = self
                        .by_address
                        .get(address)
                        .cloned()
                        .unwrap_or_else(|| uuid5(address));
                    (id, Value::Bool(true))
                })
                .collect();
            if let Some(Value::Object(participant)) = self.map.get_mut(&key)
                && !participant.contains_key(member)
            {
                participant.insert(member.into(), Value::Object(ids));
            }
        }
        if !self.map.is_empty() {
            event.insert("participants".into(), Value::Object(self.map));
        }
    }
}

/// The DATE or DATE-TIME value of a property, with its TZID.
fn when(line: &Line) -> Option<When> {
    let tzid = line.param("TZID").map(|param| param.text());
    When::parse(
        &line.value,
        tzid.as_deref(),
        line.value_type().as_deref() == Some("date"),
    )
}

fn derived(line: &Line) -> bool {
    line.param("DERIVED")
        .is_some_and(|param| param.text().eq_ignore_ascii_case("TRUE"))
}

/// Whether a STYLED-DESCRIPTION converts (section 2.3.38): TEXT, of a
/// text/* type if any.
fn converts_styled(line: &Line) -> bool {
    line.name == "STYLED-DESCRIPTION"
        && matches!(line.value_type().as_deref(), None | Some("text"))
        && line.param("FMTTYPE").is_none_or(|format| {
            format
                .text()
                .trim()
                .to_ascii_lowercase()
                .starts_with("text/")
        })
}

fn styled_non_derived(component: &Component) -> bool {
    component
        .all("STYLED-DESCRIPTION")
        .any(|line| converts_styled(line) && !derived(line))
}

/// Whether a property's value is a URI: VALUE=URI, or no VALUE where the
/// property's type defaults to it.
fn uri_typed(line: &Line, required: bool) -> bool {
    match line.value_type().as_deref() {
        Some("uri") => true,
        None => !required,
        _ => false,
    }
}

/// The JSID parameter, if it's a valid Id.
fn jsid(line: &Line) -> Option<String> {
    line.param("JSID")
        .map(|param| param.text())
        .filter(|id| is_id(id))
}

/// The key of a VALARM, VLOCATION or PARTICIPANT: its JSID, then the UUIDv5
/// of its CALENDAR-ADDRESS, then its UID, then the UUIDv5 of its content.
fn component_key(component: &Component, address: Option<&str>) -> String {
    if let Some(id) = component
        .property("JSID")
        .map(|line| unescape(&line.value))
        .filter(|id| is_id(id))
    {
        return id;
    }
    if let Some(address) = address {
        return uuid5(address);
    }
    match component.property("UID") {
        // A UID that is no Id names the key through its UUIDv5.
        Some(line) => {
            let uid = unescape(&line.value);
            if is_id(&uid) { uid } else { uuid5(&line.value) }
        }
        None => uuid5(&ical::write(component)),
    }
}

/// The keys of the VALARMs of a component by their UID, for RELATED-TO.
fn alarm_ids(component: &Component) -> HashMap<String, String> {
    component
        .children("VALARM")
        .filter_map(|alarm| {
            let uid = alarm.property("UID").map(|line| unescape(&line.value))?;
            Some((uid, component_key(alarm, None)))
        })
        .collect()
}

/// `key`, or the first of `key-2`, `key-3`, ... that `map` doesn't have.
pub(super) fn unique(map: &Map<String, Value>, key: String) -> String {
    if !map.contains_key(&key) {
        return key;
    }
    (2..)
        .map(|n| format!("{key}-{n}"))
        .find(|candidate| !map.contains_key(candidate) && is_id(candidate))
        .unwrap_or(key)
}

fn path(member: &str, key: &str) -> String {
    patch::pointer(&[member, key])
}

/// Adds the relation types of a RELATED-TO (section 2.3.32).
fn relate(related: &mut Map<String, Value>, id: String, line: &Line) {
    let entry = related
        .entry(id)
        .or_insert_with(|| json!({ "@type": "Relation" }));
    let Some(relation) = line.param("RELTYPE") else {
        return;
    };
    let Value::Object(entry) = entry else {
        return;
    };
    let set = entry
        .entry("relation")
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(set) = set {
        for item in relation.items() {
            set.insert(item.to_ascii_lowercase(), true.into());
        }
    }
}

/// A Link from ATTACH, URL, IMAGE or LINK (sections 2.3.3, 2.3.20, 2.3.22
/// and 2.3.43), with the key its value gives. `None` for a value that
/// doesn't convert.
fn link(line: &Line) -> Option<(String, Map<String, Value>)> {
    let mut object = Map::new();
    object.insert("@type".into(), "Link".into());
    let value_type = line.value_type();
    let format = line.param("FMTTYPE").map(|param| param.text());
    let href = match (line.name.as_str(), value_type.as_deref()) {
        ("ATTACH" | "IMAGE", Some("binary")) => {
            let data: String = line
                .value
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            format!("data:{};base64,{data}", format.as_deref().unwrap_or(""))
        }
        ("LINK", Some("uri")) | ("URL" | "ATTACH" | "IMAGE", None | Some("uri")) => {
            line.value.clone()
        }
        _ => return None,
    };
    if href.is_empty() {
        return None;
    }
    object.insert("href".into(), href.into());
    let rel = match line.name.as_str() {
        "ATTACH" => Some("enclosure".to_owned()),
        "IMAGE" => Some("icon".to_owned()),
        "URL" => Some("describedby".to_owned()),
        _ => line.param("LINKREL").map(|param| param.text()),
    };
    if let Some(rel) = rel {
        object.insert("rel".into(), rel.into());
    }
    if let Some(format) = format {
        object.insert("contentType".into(), format.into());
    }
    let title = match line.name.as_str() {
        "LINK" => line.param("LABEL"),
        _ => line.param("FILENAME"),
    };
    if let Some(title) = title {
        object.insert("title".into(), title.text().into());
    }
    if let Some(size) = line
        .param("SIZE")
        .and_then(|param| param.text().trim().parse::<u64>().ok())
    {
        object.insert("size".into(), size.into());
    }
    if line.name == "IMAGE"
        && let Some(display) = line.param("DISPLAY")
    {
        let display: Map<String, Value> = display
            .items()
            .map(|item| (item.to_ascii_lowercase(), Value::Bool(true)))
            .collect();
        if !display.is_empty() {
            object.insert("display".into(), Value::Object(display));
        }
    }
    Some((uuid5(&line.value), object))
}

/// A GEO value ("37.386013;-122.082932") as a geo: URI (section 2.3.19).
fn geo_uri(value: &str) -> Option<String> {
    let (latitude, longitude) = value.split_once([';', ','])?;
    let number = |text: &str| -> Option<String> {
        let text = text.trim();
        text.parse::<f64>().ok().filter(|n| n.is_finite())?;
        Some(text.strip_prefix('+').unwrap_or(text).to_owned())
    };
    Some(format!("geo:{},{}", number(latitude)?, number(longitude)?))
}

/// The address of a mailto: SENT-BY (section 2.3.4), percent-decoded.
fn mailto(value: &str) -> Option<String> {
    let rest = value
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        .map(|_| &value[7..])?;
    if rest.is_empty() || rest.contains(['?', ',']) {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(rest)
        .decode_utf8()
        .ok()?
        .into_owned();
    (!decoded.is_empty()).then_some(decoded)
}

fn unsigned<'a>(items: impl Iterator<Item = &'a str>) -> Value {
    Value::Array(
        items
            .filter_map(|item| item.parse::<u64>().ok())
            .map(Value::from)
            .collect(),
    )
}

fn signed<'a>(items: impl Iterator<Item = &'a str>) -> Value {
    Value::Array(
        items
            .filter_map(|item| item.parse::<i64>().ok())
            .filter(|n| *n != 0)
            .map(Value::from)
            .collect(),
    )
}

fn weekday(value: &str) -> Option<&'static str> {
    Some(match value.trim().to_ascii_uppercase().as_str() {
        "MO" => "mo",
        "TU" => "tu",
        "WE" => "we",
        "TH" => "th",
        "FR" => "fr",
        "SA" => "sa",
        "SU" => "su",
        _ => return None,
    })
}

/// A BYDAY value ("-1SU") as an NDay.
fn nday(value: &str) -> Option<Value> {
    let split = value.len().checked_sub(2)?;
    if !value.is_char_boundary(split) {
        return None;
    }
    let (nth, day) = value.split_at(split);
    let day = weekday(day)?;
    let mut object = json!({ "@type": "NDay", "day": day });
    if !nth.is_empty() {
        let nth: i64 = nth.parse().ok().filter(|n: &i64| *n != 0)?;
        object["nthOfPeriod"] = nth.into();
    }
    Some(object)
}

/// The pointer and value of a JSPROP (section 4.2.5).
fn jsprop(line: &Line) -> Option<(Vec<String>, Value)> {
    let pointer = patch::tokens(&line.param("JSPTR")?.text());
    if pointer.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(&unescape(&line.value)).ok()?;
    (!value.is_null()).then_some((pointer, value))
}

/// Applies JSPROP patches as section 4.2.5 says: each sets a member that
/// isn't there yet, below members that are; any other is ignored.
pub(super) fn apply_jsprops(target: &mut Map<String, Value>, patches: &[(Vec<String>, Value)]) {
    let mut sorted: Vec<&(Vec<String>, Value)> = patches.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    'patches: for (path, value) in sorted {
        let Some((last, parents)) = path.split_last() else {
            continue;
        };
        let mut node = &mut *target;
        for token in parents {
            let Some(Value::Object(child)) = node.get_mut(token) else {
                continue 'patches;
            };
            node = child;
        }
        if !node.contains_key(last) && !value.is_null() {
            node.insert(last.clone(), value.clone());
        }
    }
}
