//! Additional event-editor fields, stored in the event's lossless iCalendar
//! copy rather than a second metadata store. An absent patch field means keep
//! the server's value; an empty value explicitly removes it.
use super::{
    CalendarParts, Component, escape, occurrence_component, parse_ics, property_is, split_prop,
    unescape,
};
use crate::error::{CoreError, Result};
use chrono::{Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventEditorPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rrule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminders: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventEditorDetails {
    pub categories: Vec<String>,
    pub html: Option<String>,
    pub rrule: Option<String>,
    pub has_overrides: bool,
}

impl EventEditorPatch {
    pub fn is_empty(&self) -> bool {
        self.categories.is_none()
            && self.html.is_none()
            && self.rrule.is_none()
            && self.reminders.is_none()
    }

    pub(crate) fn then(self, later: Self) -> Self {
        Self {
            categories: later.categories.or(self.categories),
            html: later.html.or(self.html),
            rrule: later.rrule.or(self.rrule),
            reminders: later.reminders.or(self.reminders),
        }
    }

    pub(crate) fn validated(mut self) -> Result<Self> {
        if let Some(categories) = &mut self.categories {
            if categories.len() > 32
                || categories
                    .iter()
                    .any(|c| c.len() > 256 || c.chars().any(char::is_control))
            {
                return Err(CoreError::Other(
                    "choose at most 32 categories of up to 256 bytes".into(),
                ));
            }
            *categories = categories
                .iter()
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .collect();
            categories.sort();
            categories.dedup();
        }
        if let Some(html) = &mut self.html {
            if html.len() > 256 * 1024 {
                return Err(CoreError::Other(
                    "the event description is too large".into(),
                ));
            }
            *html = ammonia::Builder::default()
                .add_tags(["u", "s"])
                .add_generic_attributes(["style"])
                .attribute_filter(|_, name, value| {
                    if name == "style" {
                        let safe = value
                            .split(';')
                            .filter_map(|decl| {
                                let (name, value) = decl.split_once(':')?;
                                let name = name.trim().to_ascii_lowercase();
                                if !matches!(
                                    name.as_str(),
                                    "color"
                                        | "font-family"
                                        | "font-size"
                                        | "font-weight"
                                        | "font-style"
                                        | "text-decoration"
                                        | "text-align"
                                        | "background-color"
                                ) {
                                    return None;
                                }
                                value
                                    .chars()
                                    .all(|c| {
                                        c.is_ascii_alphanumeric()
                                            || matches!(
                                                c,
                                                '#' | '.' | ',' | '-' | '%' | ' ' | '\'' | '"'
                                            )
                                    })
                                    .then(|| format!("{name}:{}", value.trim()))
                            })
                            .collect::<Vec<_>>()
                            .join(";");
                        Some(std::borrow::Cow::Owned(safe))
                    } else {
                        Some(std::borrow::Cow::Borrowed(value))
                    }
                })
                .clean(html)
                .to_string();
        }
        if let Some(rule) = &mut self.rrule {
            *rule = rule.trim().to_ascii_uppercase();
            validate_rule(rule)?;
        }
        if let Some(reminders) = &mut self.reminders {
            if reminders.len() > 5
                || reminders
                    .iter()
                    .any(|m| !(0..=super::alarms::MAX_LEAD_MINUTES).contains(m))
            {
                return Err(CoreError::Other(
                    "choose at most five reminders within four weeks of the event".into(),
                ));
            }
            reminders.sort_unstable();
            reminders.dedup();
        }
        Ok(self)
    }
}

/// Validate the same recurrence subset the local expander understands.
pub fn validate_rule(rule: &str) -> Result<()> {
    if rule.is_empty() {
        return Ok(());
    }
    let bad = || CoreError::Other("invalid or unsupported repeating-event rule".into());
    if rule.len() > 1024 || !rule.is_ascii() || rule.chars().any(char::is_control) {
        return Err(bad());
    }
    let mut keys = std::collections::HashSet::new();
    for part in rule.split(';') {
        let (key, value) = part.split_once('=').ok_or_else(bad)?;
        if !keys.insert(key) {
            return Err(bad());
        }
        let valid = match key {
            "FREQ" => matches!(value, "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY"),
            "INTERVAL" | "COUNT" => value
                .parse::<u32>()
                .is_ok_and(|n| (1..=10_000).contains(&n)),
            "UNTIL" => super::parse_dt(value).is_some(),
            "BYDAY" => value.split(',').all(|day| {
                let Some(split) = day.len().checked_sub(2) else {
                    return false;
                };
                let (ordinal, day) = day.split_at(split);
                matches!(day, "MO" | "TU" | "WE" | "TH" | "FR" | "SA" | "SU")
                    && (ordinal.is_empty()
                        || ordinal
                            .parse::<i32>()
                            .is_ok_and(|n| n != 0 && (-5..=5).contains(&n)))
            }),
            "WKST" => value == "MO",
            _ => false,
        };
        if !valid {
            return Err(bad());
        }
    }
    if !keys.contains("FREQ") || (keys.contains("COUNT") && keys.contains("UNTIL")) {
        return Err(bad());
    }
    let fields = rule
        .split(';')
        .filter_map(|p| p.split_once('='))
        .collect::<std::collections::HashMap<_, _>>();
    if let Some(days) = fields.get("BYDAY") {
        let valid = match fields.get("FREQ").copied() {
            Some("WEEKLY") => days.split(',').all(|day| day.len() == 2),
            Some("MONTHLY") => !days.contains(',') && days.len() > 2,
            _ => false,
        };
        if !valid {
            return Err(bad());
        }
    }
    Ok(())
}

/// Graph's recurrence shape for the supported editor rules.
pub(crate) fn graph_recurrence(rule: Option<&str>, start: i64) -> Result<serde_json::Value> {
    graph_recurrence_in(rule, start, None)
}

pub(crate) fn graph_recurrence_in(
    rule: Option<&str>,
    start: i64,
    zone: Option<&str>,
) -> Result<serde_json::Value> {
    let Some(rule) = rule.filter(|r| !r.is_empty()) else {
        return Ok(serde_json::Value::Null);
    };
    validate_rule(rule)?;
    let fields = rule
        .split(';')
        .filter_map(|p| p.split_once('='))
        .collect::<std::collections::HashMap<_, _>>();
    let start = Utc
        .timestamp_millis_opt(start)
        .single()
        .ok_or_else(|| CoreError::Other("invalid recurrence start".into()))?;
    let zone = zone.and_then(|id| jiff::tz::db().get(id).ok().map(|zone| (id, zone)));
    let start = match &zone {
        Some((_, zone)) => super::iana_wall(zone, start.timestamp_millis())
            .ok_or_else(|| CoreError::Other("invalid recurrence start".into()))?,
        None => start.naive_utc(),
    };
    let interval = fields
        .get("INTERVAL")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(1);
    let days = |value: &str| match value {
        "MO" => "monday",
        "TU" => "tuesday",
        "WE" => "wednesday",
        "TH" => "thursday",
        "FR" => "friday",
        "SA" => "saturday",
        _ => "sunday",
    };
    let mut pattern = serde_json::json!({"interval":interval});
    match fields.get("FREQ").copied() {
        Some("DAILY") => pattern["type"] = "daily".into(),
        Some("WEEKLY") => {
            pattern["type"] = "weekly".into();
            let day = start.weekday().to_string().to_ascii_uppercase();
            let default = &day[..2];
            pattern["daysOfWeek"] = serde_json::json!(
                fields
                    .get("BYDAY")
                    .copied()
                    .unwrap_or(default)
                    .split(',')
                    .map(days)
                    .collect::<Vec<_>>()
            );
            pattern["firstDayOfWeek"] = "monday".into();
        }
        Some("MONTHLY" | "YEARLY") => {
            let yearly = fields.get("FREQ") == Some(&"YEARLY");
            if let Some(byday) = fields.get("BYDAY") {
                let ordinal = byday[..byday.len() - 2].parse::<i32>().map_err(|_| {
                    CoreError::Other(
                        "Outlook needs a single ordinal weekday for a monthly rule".into(),
                    )
                })?;
                let index = match ordinal {
                    1 => "first",
                    2 => "second",
                    3 => "third",
                    4 => "fourth",
                    -1 => "last",
                    _ => {
                        return Err(CoreError::Other(
                            "Outlook does not support this monthly weekday".into(),
                        ));
                    }
                };
                pattern["type"] = if yearly {
                    "relativeYearly"
                } else {
                    "relativeMonthly"
                }
                .into();
                pattern["index"] = index.into();
                pattern["daysOfWeek"] = serde_json::json!([days(&byday[byday.len() - 2..])]);
            } else {
                pattern["type"] = if yearly {
                    "absoluteYearly"
                } else {
                    "absoluteMonthly"
                }
                .into();
                pattern["dayOfMonth"] = start.day().into();
            }
            if yearly {
                pattern["month"] = start.month().into();
            }
        }
        _ => return Err(CoreError::Other("unsupported Outlook recurrence".into())),
    }
    let mut range = serde_json::json!({"type":"noEnd","startDate":start.format("%Y-%m-%d").to_string(),"recurrenceTimeZone":zone.as_ref().map_or("UTC", |(id, _)| *id)});
    if let Some(count) = fields.get("COUNT") {
        range["type"] = "numbered".into();
        range["numberOfOccurrences"] = count.parse::<u32>().unwrap_or(1).into();
    } else if let Some(until) = fields.get("UNTIL") {
        let end = super::parse_dt(until)
            .and_then(|(ms, _)| Utc.timestamp_millis_opt(ms).single())
            .ok_or_else(|| CoreError::Other("invalid recurrence end".into()))?;
        range["type"] = "endDate".into();
        let end = match &zone {
            Some((_, zone)) => super::iana_wall(zone, end.timestamp_millis())
                .ok_or_else(|| CoreError::Other("invalid recurrence end".into()))?,
            None => end.naive_utc(),
        };
        range["endDate"] = end.format("%Y-%m-%d").to_string().into();
    }
    Ok(serde_json::json!({"pattern":pattern,"range":range}))
}

/// Read a recurrence limit for the form without exposing the ICS parser.
pub fn rule_end(value: &str) -> Option<(i64, bool)> {
    super::parse_dt(value)
}

pub(crate) fn time_zone(raw: &str, uid: &str) -> Option<String> {
    let parts = CalendarParts::parse(raw);
    let i = index(&parts, uid, None)?;
    parts.components[i]
        .own_lines()
        .find(|line| property_is(line, &["DTSTART"]))
        .and_then(super::line_tzid)
}

/// A Graph response's metadata joins the ordinary iCalendar copy so opening
/// or syncing the editor doesn't lose categories or formatted descriptions.
pub(crate) fn event_copy(event: &super::IcsEvent, details: &EventEditorDetails) -> Result<String> {
    let mut raw = String::new();
    for (name, value) in [
        ("BEGIN", "VCALENDAR"),
        ("VERSION", "2.0"),
        ("BEGIN", "VEVENT"),
    ] {
        super::push_prop(&mut raw, name, value);
    }
    super::push_prop(&mut raw, "UID", &event.uid);
    super::push_prop(&mut raw, "SEQUENCE", &event.sequence.to_string());
    if event.all_day {
        super::push_prop(
            &mut raw,
            "DTSTART;VALUE=DATE",
            &super::fmt_utc_date(event.starts_at_ms),
        );
        if let Some(end) = event.ends_at_ms {
            super::push_prop(&mut raw, "DTEND;VALUE=DATE", &super::fmt_utc_date(end));
        }
    } else {
        super::push_prop(&mut raw, "DTSTART", &super::fmt_utc(event.starts_at_ms));
        if let Some(end) = event.ends_at_ms {
            super::push_prop(&mut raw, "DTEND", &super::fmt_utc(end));
        }
    }
    for (name, value) in [
        ("SUMMARY", event.summary.as_deref()),
        ("DESCRIPTION", event.description.as_deref()),
        ("LOCATION", event.location.as_deref()),
        ("STATUS", event.status.as_deref()),
    ] {
        if let Some(value) = value {
            super::push_prop(&mut raw, name, &escape(value));
        }
    }
    if let Some(organizer) = &event.organizer {
        super::push_prop(&mut raw, "ORGANIZER", &format!("mailto:{organizer}"));
    }
    for attendee in &event.attendees {
        let key = format!(
            "ATTENDEE;PARTSTAT={}",
            attendee.partstat.as_deref().unwrap_or("NEEDS-ACTION")
        );
        super::push_prop(&mut raw, &key, &format!("mailto:{}", attendee.email));
    }
    super::push_prop(&mut raw, "END", "VEVENT");
    super::push_prop(&mut raw, "END", "VCALENDAR");
    let patch = EventEditorPatch {
        categories: Some(details.categories.clone()),
        html: details.html.clone(),
        ..Default::default()
    }
    .validated()?;
    apply(&raw, &event.uid, None, &patch)
}

fn index(parts: &CalendarParts, uid: &str, occurrence: Option<i64>) -> Option<usize> {
    let zones = parts.zones();
    parts.components.iter().position(|c| {
        CalendarParts::event_key(c, &zones)
            .is_some_and(|key| key.uid == uid && key.recurrence_id_ms == occurrence)
    })
}

fn values(component: &Component) -> EventEditorDetails {
    let mut result = EventEditorDetails::default();
    for line in component.own_lines() {
        let Some((key, _, value)) = split_prop(line) else {
            continue;
        };
        match key.as_str() {
            "CATEGORIES" => {
                let mut start = 0;
                let mut escaped = false;
                for (at, ch) in value.char_indices() {
                    if ch == ',' && !escaped {
                        result.categories.push(unescape(&value[start..at]));
                        start = at + 1;
                    }
                    escaped = ch == '\\' && !escaped;
                }
                result.categories.push(unescape(&value[start..]));
            }
            "X-ALT-DESC" | "STYLED-DESCRIPTION" => result.html = Some(unescape(value)),
            "RRULE" => result.rrule = Some(value.to_owned()),
            _ => {}
        }
    }
    result
}

pub fn read(raw: &str, uid: &str, occurrence: Option<i64>) -> EventEditorDetails {
    let parts = CalendarParts::parse(raw);
    let mut result = index(&parts, uid, occurrence)
        .or_else(|| index(&parts, uid, None))
        .map(|i| values(&parts.components[i]))
        .unwrap_or_default();
    let zones = parts.zones();
    result.has_overrides = parts.components.iter().any(|c| {
        CalendarParts::event_key(c, &zones)
            .is_some_and(|key| key.uid == uid && key.recurrence_id_ms.is_some())
    });
    result
}

/// Keep an entire losing edit as a device-only conflict copy, including
/// metadata, alarms and overrides, but never unrelated UIDs from the resource.
pub(crate) fn detached_copy(raw: &str, uid: &str, new_uid: &str) -> String {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    parts.components.retain(|component| {
        component.kind != "VEVENT"
            || CalendarParts::event_key(component, &zones).is_some_and(|key| key.uid == uid)
    });
    for component in parts.components.iter_mut().filter(|c| c.kind == "VEVENT") {
        let mut depth = 0usize;
        for line in &mut component.lines {
            if line.to_ascii_uppercase().starts_with("BEGIN:") {
                depth += 1;
            }
            if depth == 1 && property_is(line, &["UID"]) {
                *line = format!("UID:{}", escape(new_uid));
            }
            if line.to_ascii_uppercase().starts_with("END:") {
                depth = depth.saturating_sub(1);
            }
        }
    }
    parts.render()
}

/// Write only the requested properties, preserving other events, overrides,
/// unknown properties, time zones and nested alarms.
pub(crate) fn apply(
    raw: &str,
    uid: &str,
    occurrence: Option<i64>,
    patch: &EventEditorPatch,
) -> Result<String> {
    if patch.categories.is_none() && patch.html.is_none() && patch.rrule.is_none() {
        return Ok(raw.to_owned());
    }
    if occurrence.is_some() && patch.rrule.is_some() {
        return Err(CoreError::Other(
            "change the repeating pattern for all events, not one occurrence".into(),
        ));
    }
    let mut parts = CalendarParts::parse(raw);
    let master = index(&parts, uid, None)
        .ok_or_else(|| CoreError::NotFound("event's calendar copy".into()))?;
    let zones = parts.zones();
    if patch.rrule.is_some()
        && parts.components.iter().enumerate().any(|(i, c)| {
            i != master
                && CalendarParts::event_key(c, &zones)
                    .is_some_and(|key| key.uid == uid && key.recurrence_id_ms.is_some())
        })
    {
        return Err(CoreError::Other(
            "the repeating pattern has separately changed events; keep its existing rule".into(),
        ));
    }
    let selected = match index(&parts, uid, occurrence) {
        Some(i) => i,
        None => {
            let original = occurrence.ok_or_else(|| CoreError::NotFound("event".into()))?;
            let series = parse_ics(raw)
                .into_iter()
                .find(|e| e.uid == uid && e.recurrence_id_ms.is_none())
                .ok_or_else(|| CoreError::NotFound("series".into()))?;
            let copy = occurrence_component(
                &parts.components[master],
                &series,
                original,
                crate::models::now_ms(),
            );
            parts.components.push(copy);
            parts.components.len() - 1
        }
    };
    let before = values(&parts.components[selected]);
    let inherited = if occurrence.is_none() {
        parts
            .components
            .iter()
            .filter_map(|component| {
                let key = CalendarParts::event_key(component, &zones)?;
                let original = key.recurrence_id_ms.filter(|_| key.uid == uid)?;
                let own = values(component);
                Some((
                    original,
                    EventEditorPatch {
                        categories: patch
                            .categories
                            .clone()
                            .filter(|_| own.categories == before.categories),
                        html: patch.html.clone().filter(|_| own.html == before.html),
                        ..Default::default()
                    },
                ))
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut additions = Vec::new();
    if let Some(categories) = &patch.categories
        && !categories.is_empty()
    {
        additions.push(format!(
            "CATEGORIES:{}",
            categories
                .iter()
                .map(|c| escape(c))
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if let Some(html) = &patch.html
        && !html.is_empty()
    {
        additions.push(format!("X-ALT-DESC;FMTTYPE=text/html:{}", escape(html)));
    }
    if let Some(rule) = &patch.rrule
        && !rule.is_empty()
    {
        additions.push(format!("RRULE:{rule}"));
    }
    // A named clock keeps the appointment at the chosen wall time across DST
    // and when another device reads this calendar. Never rewrite a server's
    // existing zone. Fall back to UTC if the OS cannot identify its zone.
    let local_clock = before.rrule.is_none() && patch.rrule.as_ref().is_some_and(|r| !r.is_empty());
    let zone = local_clock
        .then(|| {
            std::env::var("TZ")
                .ok()
                .filter(|id| jiff::tz::db().get(id).is_ok())
                .or_else(|| iana_time_zone::get_timezone().ok())
        })
        .flatten()
        .and_then(|id| jiff::tz::db().get(&id).ok().map(|zone| (id, zone)));
    let mut depth = 0usize;
    let mut lines = Vec::new();
    for line in &parts.components[selected].lines {
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            depth = 1;
        } else if line.to_ascii_uppercase().starts_with("BEGIN:") {
            depth += 1;
        }
        let own = depth == 1;
        if own
            && ((patch.categories.is_some() && property_is(line, &["CATEGORIES"]))
                || (patch.html.is_some()
                    && property_is(line, &["X-ALT-DESC", "STYLED-DESCRIPTION"]))
                || (patch.rrule.is_some() && property_is(line, &["RRULE"])))
        {
            continue;
        }
        let mut line = line.clone();
        if own
            && let Some((id, zone)) = &zone
            && let Some((name, params, value)) = split_prop(&line)
            && matches!(name.as_str(), "DTSTART" | "DTEND")
            && super::param(&params, "TZID").is_none()
            && value.ends_with('Z')
            && let Some((at, false)) = super::parse_dt(value)
            && let Some(local) = super::iana_wall(zone, at)
        {
            line = format!("{name};TZID={id}:{}", local.format("%Y%m%dT%H%M%S"));
        }
        if own && line.eq_ignore_ascii_case("END:VEVENT") {
            lines.append(&mut additions);
        }
        if line.to_ascii_uppercase().starts_with("END:") {
            depth = depth.saturating_sub(1);
        }
        lines.push(line);
    }
    parts.components[selected].lines = lines;
    let mut result = parts.render();
    for (original, patch) in inherited {
        if !patch.is_empty() {
            result = apply(&result, uid, Some(original), &patch)?;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    const RAW: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:test\r\nDTSTART:20261210T090000Z\r\nDTEND:20261210T100000Z\r\nSUMMARY:Plan\r\nCATEGORIES:Old\r\nX-OTHER:keep\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn metadata_round_trips_without_rewriting_other_properties() {
        let patch = EventEditorPatch {
            categories: Some(vec!["Work, private".into(), "Ærinder".into()]),
            html: Some("<p><b>Agenda</b> <u>underlined</u><script>bad()</script></p>".into()),
            rrule: Some("FREQ=WEEKLY;INTERVAL=2;COUNT=4".into()),
            ..Default::default()
        }
        .validated()
        .unwrap();
        let raw = apply(RAW, "test", None, &patch).unwrap();
        let details = read(&raw, "test", None);
        assert_eq!(details.categories, patch.categories.unwrap());
        assert_eq!(
            details.rrule.as_deref(),
            Some("FREQ=WEEKLY;INTERVAL=2;COUNT=4")
        );
        assert!(details.html.unwrap().contains("<b>Agenda</b>"));
        assert!(!raw.contains("<script>"));
        assert!(raw.contains("X-OTHER:keep"));
        assert!(raw.contains("TRIGGER:-PT15M"));
        let cleared = apply(
            &raw,
            "test",
            None,
            &EventEditorPatch {
                categories: Some(vec![]),
                html: Some(String::new()),
                rrule: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(read(&cleared, "test", None), EventEditorDetails::default());
    }

    #[test]
    fn unsafe_and_invalid_rules_are_rejected() {
        for rule in [
            "FREQ=WEEKLY\r\nATTENDEE:bad",
            "FREQ=HOURLY",
            "FREQ=DAILY;COUNT=0",
            "FREQ=DAILY;COUNT=2;UNTIL=20261220",
            "FREQ=DAILY;INTERVAL=0",
            "FREQ=WEEKLY;BYDAY=-1FR",
            "FREQ=MONTHLY;BYDAY=MO,TU",
            "FREQ=YEARLY;BYDAY=2FR",
        ] {
            assert!(validate_rule(rule).is_err(), "{rule}");
        }
    }

    #[test]
    fn named_zone_recurrence_stays_at_the_same_hour_across_dst() {
        let raw = RAW
            .replace(
                "DTSTART:20261210T090000Z",
                "DTSTART;TZID=Europe/Copenhagen:20260322T090000",
            )
            .replace(
                "DTEND:20261210T100000Z",
                "DTEND;TZID=Europe/Copenhagen:20260322T100000",
            );
        let raw = apply(
            &raw,
            "test",
            None,
            &EventEditorPatch {
                rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let event = parse_ics(&raw).remove(0);
        let occurrences = crate::caldav::rrule::expand(
            event.rrule.as_deref().unwrap(),
            event.starts_at_ms,
            3_600_000,
            false,
            Some(&raw),
            event.starts_at_ms - 1,
            event.starts_at_ms + 22 * 86_400_000,
        )
        .unwrap();
        assert_eq!(occurrences.len(), 3);
        let zone = jiff::tz::db().get("Europe/Copenhagen").unwrap();
        for occurrence in &occurrences {
            assert_eq!(
                super::super::iana_wall(&zone, occurrence.start)
                    .unwrap()
                    .format("%H:%M")
                    .to_string(),
                "09:00"
            );
        }
        assert_eq!(
            occurrences[1].start - occurrences[0].start,
            7 * 86_400_000 - 3_600_000
        );
    }

    #[test]
    fn graph_rules_use_the_named_clock_and_explicit_null_clears() {
        let start = super::super::parse_dt("20261210T230000Z").unwrap().0;
        let recurrence = graph_recurrence_in(
            Some("FREQ=WEEKLY;COUNT=4"),
            start,
            Some("Europe/Copenhagen"),
        )
        .unwrap();
        assert_eq!(
            recurrence["pattern"]["daysOfWeek"],
            serde_json::json!(["friday"])
        );
        assert_eq!(recurrence["range"]["startDate"], "2026-12-11");
        assert_eq!(
            recurrence["range"]["recurrenceTimeZone"],
            "Europe/Copenhagen"
        );
        let until = graph_recurrence_in(
            Some("FREQ=WEEKLY;UNTIL=20261230T230000Z"),
            start,
            Some("Europe/Copenhagen"),
        )
        .unwrap();
        assert_eq!(until["range"]["endDate"], "2026-12-31");
        assert!(graph_recurrence(None, start).unwrap().is_null());
    }

    #[test]
    fn another_uids_override_does_not_prevent_editing_this_rule() {
        let raw = RAW.replace("END:VCALENDAR","BEGIN:VEVENT\r\nUID:other\r\nRECURRENCE-ID:20261210T090000Z\r\nDTSTART:20261210T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR");
        assert!(
            apply(
                &raw,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=DAILY;COUNT=2".into()),
                    ..Default::default()
                }
            )
            .is_ok()
        );
        assert!(!read(&raw, "test", None).has_overrides);
    }

    #[test]
    fn series_metadata_follows_inherited_overrides_but_keeps_their_own_changes() {
        let overrides = "BEGIN:VEVENT\r\nUID:test\r\nRECURRENCE-ID:20261211T090000Z\r\nDTSTART:20261211T090000Z\r\nCATEGORIES:Old\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:test\r\nRECURRENCE-ID:20261212T090000Z\r\nDTSTART:20261212T090000Z\r\nCATEGORIES:Own\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let raw = RAW.replace("END:VCALENDAR", overrides);
        let changed = apply(
            &raw,
            "test",
            None,
            &EventEditorPatch {
                categories: Some(vec!["New".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        let inherited = super::super::parse_dt("20261211T090000Z").unwrap().0;
        let own = super::super::parse_dt("20261212T090000Z").unwrap().0;
        assert_eq!(
            read(&changed, "test", Some(inherited)).categories,
            vec!["New"]
        );
        assert_eq!(read(&changed, "test", Some(own)).categories, vec!["Own"]);
    }
}
