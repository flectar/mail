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

pub(crate) use super::windows_zones::graph_time_zone;

pub const LOCAL_TIME_ZONE_ERROR: &str = "the local time zone is unavailable; configure an IANA time zone before creating a timed repeating event";
pub const EXCEPTION_MODE_ERROR: &str = "this series has exceptions with their own clock times or durations; keep its current timed or all-day mode";
pub const START_DAY_ERROR: &str = "the repeating pattern must include the event's start date";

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
    pub floating: bool,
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
            let mut seen = std::collections::HashSet::new();
            categories.retain(|category| seen.insert(category.clone()));
        }
        if let Some(html) = &mut self.html {
            if html.len() > 256 * 1024 {
                return Err(CoreError::Other(
                    "the event description is too large".into(),
                ));
            }
            *html = sanitize_html(html);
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

fn sanitize_html(html: &str) -> String {
    ammonia::Builder::default()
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
                                    || matches!(c, '#' | '.' | ',' | '-' | '%' | ' ' | '\'' | '"')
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
        .to_string()
}

/// Sanitized `html` for Google Calendar's DESCRIPTION, using only bold,
/// italic, underline, links to web and mail addresses, lists and line
/// breaks. Any other element keeps only its text, and a block such as a
/// paragraph ends its line with a break, so the text reads the same.
fn google_html(html: &str) -> String {
    use html5ever::local_name;
    use html5ever::tokenizer::{
        BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer,
    };
    use std::cell::RefCell;

    #[derive(Default)]
    struct Out {
        html: String,
        /// Whether the line being written has text.
        in_line: bool,
        /// For each open link, whether it was written.
        links: Vec<bool>,
    }

    impl Out {
        fn text(&mut self, text: &str) {
            for c in text.chars() {
                match c {
                    '&' => self.html.push_str("&amp;"),
                    '<' => self.html.push_str("&lt;"),
                    '>' => self.html.push_str("&gt;"),
                    // HTML reads a line break in text as a space, and one
                    // written as is would show as a break in Google Calendar.
                    '\n' | '\r' => self.html.push(' '),
                    c => self.html.push(c),
                }
            }
            // HTML's white space; a no-break space is text.
            self.in_line |= text
                .chars()
                .any(|c| !matches!(c, ' ' | '\t' | '\n' | '\u{c}' | '\r'));
        }

        fn end_line(&mut self) {
            if std::mem::take(&mut self.in_line) {
                self.html.push_str("<br>");
            }
        }
    }

    struct Sink(RefCell<Out>);

    impl TokenSink for Sink {
        type Handle = ();

        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            let mut out = self.0.borrow_mut();
            let tag = match token {
                Token::CharacterTokens(text) => {
                    out.text(&text);
                    return TokenSinkResult::Continue;
                }
                Token::TagToken(tag) => tag,
                _ => return TokenSinkResult::Continue,
            };
            let start = tag.kind == TagKind::StartTag;
            let close = if start { "" } else { "/" };
            match tag.name {
                local_name!("b") | local_name!("strong") => {
                    out.html.push_str(&format!("<{close}b>"));
                }
                local_name!("i") | local_name!("em") => {
                    out.html.push_str(&format!("<{close}i>"));
                }
                local_name!("u") => out.html.push_str(&format!("<{close}u>")),
                local_name!("a") if start => {
                    let href = tag
                        .attrs
                        .iter()
                        .find(|a| a.name.local == local_name!("href"))
                        .map(|a| a.value.trim().to_owned())
                        .filter(|url| {
                            ["http://", "https://", "mailto:"].iter().any(|scheme| {
                                url.get(..scheme.len())
                                    .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
                            })
                        });
                    out.links.push(href.is_some());
                    if let Some(href) = href {
                        let href = href
                            .replace('&', "&amp;")
                            .replace('"', "&quot;")
                            .replace('<', "&lt;");
                        out.html.push_str(&format!("<a href=\"{href}\">"));
                    }
                }
                local_name!("a") => {
                    if out.links.pop() == Some(true) {
                        out.html.push_str("</a>");
                    }
                }
                local_name!("ul") | local_name!("li") => {
                    out.in_line = false;
                    out.html.push_str(&format!("<{close}{}>", &*tag.name));
                }
                local_name!("ol") => {
                    out.in_line = false;
                    let first = tag
                        .attrs
                        .iter()
                        .find(|a| a.name.local == local_name!("start"))
                        .and_then(|a| a.value.parse::<u32>().ok())
                        .filter(|first| start && *first != 1);
                    match first {
                        Some(first) => out.html.push_str(&format!("<ol start=\"{first}\">")),
                        None => out.html.push_str(&format!("<{close}ol>")),
                    }
                }
                local_name!("br") => {
                    out.in_line = false;
                    out.html.push_str("<br>");
                }
                local_name!("address")
                | local_name!("blockquote")
                | local_name!("center")
                | local_name!("dd")
                | local_name!("div")
                | local_name!("dl")
                | local_name!("dt")
                | local_name!("h1")
                | local_name!("h2")
                | local_name!("h3")
                | local_name!("h4")
                | local_name!("h5")
                | local_name!("h6")
                | local_name!("hr")
                | local_name!("p")
                | local_name!("pre")
                | local_name!("table")
                | local_name!("tr") => out.end_line(),
                _ => {}
            }
            TokenSinkResult::Continue
        }
    }

    let tokenizer = Tokenizer::new(Sink(RefCell::new(Out::default())), Default::default());
    let input = BufferQueue::default();
    input.push_back(html.into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    let mut html = tokenizer.sink.0.into_inner().html;
    while let Some(rest) = html.strip_suffix("<br>") {
        html.truncate(rest.len());
    }
    html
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
            "BYMONTHDAY" => value
                .parse::<u32>()
                .is_ok_and(|day| (1..=31).contains(&day)),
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
    if fields.contains_key("BYMONTHDAY")
        && (fields.get("FREQ") != Some(&"MONTHLY") || fields.contains_key("BYDAY"))
    {
        return Err(bad());
    }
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
pub fn graph_recurrence(rule: Option<&str>, start: i64) -> Result<serde_json::Value> {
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
    let graph_zone = zone
        .map(graph_time_zone)
        .transpose()?
        .unwrap_or_else(|| "UTC".into());
    let zone = zone.map(super::windows_zones::clock).transpose()?;
    let start = match &zone {
        Some(zone) => super::iana_wall(zone, start.timestamp_millis())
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
                let day = fields
                    .get("BYMONTHDAY")
                    .and_then(|day| day.parse::<u32>().ok())
                    .unwrap_or_else(|| start.day());
                if (!yearly && day > 28) || (yearly && start.month() == 2 && day == 29) {
                    return Err(CoreError::Other(
                        "Outlook moves this repeat date in shorter months; choose a day up to 28 or a weekday pattern".into(),
                    ));
                }
                pattern["dayOfMonth"] = day.into();
            }
            if yearly {
                pattern["month"] = start.month().into();
            }
        }
        _ => return Err(CoreError::Other("unsupported Outlook recurrence".into())),
    }
    let mut range = serde_json::json!({"type":"noEnd","startDate":start.format("%Y-%m-%d").to_string(),"recurrenceTimeZone":graph_zone});
    if let Some(count) = fields.get("COUNT") {
        let count = count.parse::<u32>().unwrap_or(1);
        if count > 999 {
            return Err(CoreError::Other(
                "Outlook supports at most 999 occurrences".into(),
            ));
        }
        range["type"] = "numbered".into();
        range["numberOfOccurrences"] = count.into();
    } else if let Some(until) = fields.get("UNTIL") {
        let end = super::parse_dt(until)
            .and_then(|(ms, _)| Utc.timestamp_millis_opt(ms).single())
            .ok_or_else(|| CoreError::Other("invalid recurrence end".into()))?;
        range["type"] = "endDate".into();
        let end = match &zone {
            Some(zone) if until.contains('T') => super::iana_wall(zone, end.timestamp_millis())
                .ok_or_else(|| CoreError::Other("invalid recurrence end".into()))?,
            _ => end.naive_utc(),
        };
        range["endDate"] = end.format("%Y-%m-%d").to_string().into();
    }
    Ok(serde_json::json!({"pattern":pattern,"range":range}))
}

/// The iCalendar RRULE implied by a Graph `recurrence` object, when the
/// editor understands the pattern.
pub(crate) fn rrule_from_graph_recurrence(
    recurrence: &serde_json::Value,
    start_ms: i64,
) -> Option<String> {
    let pattern = recurrence.get("pattern")?;
    let typ = pattern.get("type")?.as_str()?;
    let interval = pattern
        .get("interval")
        .and_then(|v| v.as_i64())
        .filter(|&v| v > 0)
        .unwrap_or(1);
    let start = Utc.timestamp_millis_opt(start_ms).single()?;
    let graph_day = |name: &str| match name {
        "monday" => "MO",
        "tuesday" => "TU",
        "wednesday" => "WE",
        "thursday" => "TH",
        "friday" => "FR",
        "saturday" => "SA",
        _ => "SU",
    };
    let mut rule = match typ {
        "daily" => format!("FREQ=DAILY;INTERVAL={interval}"),
        "weekly" => {
            let days = pattern.get("daysOfWeek")?.as_array()?;
            let byday = days
                .iter()
                .filter_map(|day| day.as_str())
                .map(graph_day)
                .collect::<Vec<_>>()
                .join(",");
            if byday.is_empty() {
                return None;
            }
            format!("FREQ=WEEKLY;INTERVAL={interval};BYDAY={byday}")
        }
        "absoluteMonthly" => {
            let day = pattern
                .get("dayOfMonth")
                .and_then(|day| day.as_i64())
                .unwrap_or(start.day() as i64);
            format!("FREQ=MONTHLY;INTERVAL={interval};BYMONTHDAY={day}")
        }
        "relativeMonthly" => {
            let index = pattern.get("index")?.as_str()?;
            let ordinal = match index {
                "first" => 1,
                "second" => 2,
                "third" => 3,
                "fourth" => 4,
                "last" => -1,
                _ => return None,
            };
            let day = pattern
                .get("daysOfWeek")
                .and_then(|days| days.as_array())
                .and_then(|days| days.first())
                .and_then(|day| day.as_str())
                .map(graph_day)?;
            format!("FREQ=MONTHLY;INTERVAL={interval};BYDAY={ordinal}{day}")
        }
        "absoluteYearly" => {
            let month = pattern
                .get("month")
                .and_then(|month| month.as_i64())
                .unwrap_or(start.month() as i64);
            let day = pattern
                .get("dayOfMonth")
                .and_then(|day| day.as_i64())
                .unwrap_or(start.day() as i64);
            format!("FREQ=YEARLY;INTERVAL={interval};BYMONTH={month};BYMONTHDAY={day}")
        }
        "relativeYearly" => {
            let index = pattern.get("index")?.as_str()?;
            let ordinal = match index {
                "first" => 1,
                "second" => 2,
                "third" => 3,
                "fourth" => 4,
                "last" => -1,
                _ => return None,
            };
            let day = pattern
                .get("daysOfWeek")
                .and_then(|days| days.as_array())
                .and_then(|days| days.first())
                .and_then(|day| day.as_str())
                .map(graph_day)?;
            let month = pattern
                .get("month")
                .and_then(|month| month.as_i64())
                .unwrap_or(start.month() as i64);
            format!("FREQ=YEARLY;INTERVAL={interval};BYMONTH={month};BYDAY={ordinal}{day}")
        }
        _ => return None,
    };
    if let Some(range) = recurrence.get("range") {
        match range.get("type").and_then(|t| t.as_str()) {
            Some("endDate") => {
                let end = range.get("endDate")?.as_str()?;
                let end = chrono::NaiveDate::parse_from_str(end, "%Y-%m-%d").ok()?;
                rule.push_str(&format!(";UNTIL={}", end.format("%Y%m%d")));
            }
            Some("numbered") => {
                let count = range.get("numberOfOccurrences")?.as_i64()?;
                rule.push_str(&format!(";COUNT={count}"));
            }
            _ => {}
        }
    }
    validate_rule(&rule).ok()?;
    Some(rule)
}

/// Read a recurrence limit for the form without exposing the ICS parser.
pub fn rule_end(value: &str) -> Option<(i64, bool)> {
    super::parse_dt(value)
}

/// Whether the rule `rule` itself makes a start on the civil date `date`.
/// A rule this doesn't read passes.
pub fn rule_includes_date(rule: &str, date: &str) -> bool {
    let Ok(date) = chrono::NaiveDate::parse_from_str(&date.replace('-', ""), "%Y%m%d") else {
        return false;
    };
    crate::caldav::rrule::makes_date(rule, date).unwrap_or(true)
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
    if let Some(original) = event.recurrence_id_ms {
        let (name, value) = if event.all_day {
            ("RECURRENCE-ID;VALUE=DATE", super::fmt_utc_date(original))
        } else {
            ("RECURRENCE-ID", super::fmt_utc(original))
        };
        super::push_prop(&mut raw, name, &value);
    }
    if let Some(link) = &event.join_url {
        super::push_prop(&mut raw, "X-MICROSOFT-SKYPETEAMSMEETINGURL", &escape(link));
    }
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
    // Import is not an editor submission. Server metadata may legitimately
    // exceed the form's limits; neither reject a delta page nor parse a second,
    // potentially huge serialized calendar just to append these properties.
    if !details.categories.is_empty() {
        super::push_prop(
            &mut raw,
            "CATEGORIES",
            &details
                .categories
                .iter()
                .map(|c| escape(c))
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(html) = &details.html {
        super::push_prop(&mut raw, "X-ALT-DESC;FMTTYPE=text/html", &escape(html));
    }
    super::push_prop(&mut raw, "END", "VEVENT");
    super::push_prop(&mut raw, "END", "VCALENDAR");
    Ok(raw)
}

/// Recover metadata from the single VEVENT written by `event_copy`.
/// Sync must round-trip the original HTML. The editor sanitizes its
/// own copy when it opens the event in `read`.
pub(crate) fn graph_event_details(raw: &str) -> EventEditorDetails {
    let parts = CalendarParts::parse(raw);
    let google = parts.written_by_google();
    parts
        .components
        .iter()
        .find(|component| component.kind == "VEVENT")
        .map(|component| values(component, google))
        .unwrap_or_default()
}

fn index(parts: &CalendarParts, uid: &str, occurrence: Option<i64>) -> Option<usize> {
    let zones = parts.zones();
    parts.components.iter().position(|c| {
        CalendarParts::event_key(c, &zones)
            .is_some_and(|key| key.uid == uid && key.recurrence_id_ms == occurrence)
    })
}

/// The event's DESCRIPTION as it reads, as [`super::parse_ics`] reads it
/// in a calendar Google wrote (`google`) or another.
fn description(component: &Component, google: bool) -> Option<String> {
    let alternative = has_alternative(component);
    component.own_lines().find_map(|line| {
        let (key, _, value) = split_prop(line)?;
        (key == "DESCRIPTION").then(|| {
            let value = unescape(value).trim().to_owned();
            if alternative {
                value
            } else {
                super::description_text(value, google)
            }
        })
    })
}

/// Whether the event gives its description in another, formatted form too,
/// which makes DESCRIPTION plain text (RFC 5545 section 3.2.1, RFC 9073
/// section 6.5).
fn has_alternative(component: &Component) -> bool {
    component.own_lines().any(|line| {
        property_is(line, &["X-ALT-DESC", "STYLED-DESCRIPTION"])
            || split_prop(line).is_some_and(|(key, params, _)| {
                key == "DESCRIPTION" && super::param(&params, "ALTREP").is_some()
            })
    })
}

/// Whether the event in `raw`, a copy from a calendar on Google (`google`)
/// or another, keeps its formatted description as HTML in DESCRIPTION, as
/// Google Calendar does, rather than beside plain text.
fn html_in_description(raw: &str, uid: &str, occurrence: Option<i64>, google: bool) -> bool {
    let parts = CalendarParts::parse(raw);
    if !parts.holds_google_html(google) {
        return false;
    }
    let Some(index) = index(&parts, uid, occurrence).or_else(|| index(&parts, uid, None)) else {
        return false;
    };
    let component = &parts.components[index];
    !has_alternative(component)
        && component.own_lines().any(|line| {
            split_prop(line).is_some_and(|(key, _, value)| {
                key == "DESCRIPTION" && crate::mime::description_is_html(&unescape(value))
            })
        })
}

fn recurrence_rule(component: &Component) -> Option<&str> {
    component.own_lines().find_map(|line| {
        let (key, _, value) = split_prop(line)?;
        (key == "RRULE").then_some(value)
    })
}

/// The editor's details of the event `component`, in a calendar Google
/// wrote (`google`) or another.
fn values(component: &Component, google: bool) -> EventEditorDetails {
    let mut result = EventEditorDetails::default();
    let alternative = has_alternative(component);
    let mut html_description = None;
    for line in component.own_lines() {
        let Some((key, params, value)) = split_prop(line) else {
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
            // Only an HTML alternative opens formatted; another type, such
            // as the plain text a JSCalendar description may say it is
            // (RFC 8984 section 4.2.3), opens as the text DESCRIPTION has.
            "X-ALT-DESC" | "STYLED-DESCRIPTION"
                if super::param(&params, "FMTTYPE").is_none_or(|format| {
                    format
                        .split(';')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .eq_ignore_ascii_case("text/html")
                }) =>
            {
                result.html = Some(unescape(value))
            }
            "DESCRIPTION" if !alternative && google => {
                let value = unescape(value);
                if crate::mime::description_is_html(&value) {
                    html_description = Some(super::raw_breaks_as_html(&value));
                }
            }
            "RRULE" => result.rrule = Some(value.to_owned()),
            "DTSTART" => {
                result.floating = value.contains('T')
                    && !value.ends_with('Z')
                    && super::param(&params, "TZID").is_none()
            }
            _ => {}
        }
    }
    result.html = result.html.or(html_description);
    result
}

/// A stale alternate body must never replace a newer plain DESCRIPTION.
/// Only insignificant line-ending/outer whitespace differences are ignored.
fn consistent_html(component: &Component, html: &str, google: bool) -> bool {
    let plain = description(component, google).unwrap_or_default();
    html_plain_text(html).replace("\r\n", "\n").trim() == plain.replace("\r\n", "\n").trim()
}

/// Visible text paired with an explicitly edited HTML description. Callers
/// writing nonempty HTML must save this as DESCRIPTION in the same edit.
/// Empty HTML only removes formatting; it does not clear DESCRIPTION.
pub fn html_plain_text(html: &str) -> String {
    crate::mime::html_description(html)
}

/// Category hints do not need to render or sanitize an event's (possibly
/// large imported) description just to read its category names.
pub(crate) fn category_names(raw: &str, uid: &str) -> Vec<String> {
    let parts = CalendarParts::parse(raw);
    index(&parts, uid, None)
        .map(|index| values(&parts.components[index], false).categories)
        .unwrap_or_default()
}

/// A real instance supersedes the local override. A rejected edit likewise
/// leaves no override, including the single EXDATE written for a deletion.
pub(crate) fn without_graph_override(raw: &str, uid: &str, original: i64) -> String {
    let mut parts = CalendarParts::parse(raw);
    if let Some(i) = index(&parts, uid, Some(original)) {
        parts.components.remove(i);
    }
    if let Some(i) = index(&parts, uid, None) {
        let zones = parts.zones();
        parts.components[i].lines.retain(|line| {
            if !property_is(line, &["EXDATE"]) {
                return true;
            }
            let Some((_, params, value)) = split_prop(line) else {
                return true;
            };
            value.contains(',')
                || super::resolve_dt(value, super::param(&params, "TZID"), &zones)
                    .is_none_or(|(at, _)| at != original)
        });
    }
    parts.render()
}

/// Use a materialized Graph instance as the baseline of an editor operation.
/// Its provider UID stays in its own row; only this temporary copy names the
/// locally authored master. Other instances and private properties are retained.
pub(crate) fn with_occurrence_copy(
    raw: &str,
    uid: &str,
    instance: &str,
    instance_uid: &str,
    original: i64,
) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let incoming = CalendarParts::parse(instance);
    let selected = index(&incoming, instance_uid, Some(original))?;
    let mut component = incoming.components[selected].clone();
    let mut depth = 0usize;
    for line in &mut component.lines {
        if line.to_ascii_uppercase().starts_with("BEGIN:") {
            depth += 1;
        } else if line.to_ascii_uppercase().starts_with("END:") {
            depth = depth.saturating_sub(1);
        } else if depth == 1 && property_is(line, &["UID"]) {
            *line = format!("UID:{uid}");
        }
    }
    if let Some(selected) = index(&parts, uid, Some(original)) {
        parts.components[selected] = component;
    } else {
        parts.components.push(component);
    }
    for zone in incoming
        .components
        .iter()
        .filter(|part| part.kind == "VTIMEZONE")
    {
        let id = CalendarParts::zone_id(zone);
        if !parts
            .components
            .iter()
            .any(|part| part.kind == "VTIMEZONE" && CalendarParts::zone_id(part) == id)
        {
            parts.components.push(zone.clone());
        }
    }
    Some(parts.render())
}

pub fn read(raw: &str, uid: &str, occurrence: Option<i64>) -> EventEditorDetails {
    read_on(raw, uid, occurrence, false)
}

/// [`read`] for a copy from a calendar on Google (`google`), whose
/// DESCRIPTION may hold HTML whatever its PRODID says, or another.
pub fn read_on(raw: &str, uid: &str, occurrence: Option<i64>, google: bool) -> EventEditorDetails {
    let parts = CalendarParts::parse(raw);
    let google = parts.holds_google_html(google);
    let mut result = index(&parts, uid, occurrence)
        .or_else(|| index(&parts, uid, None))
        .map(|i| {
            let component = &parts.components[i];
            let mut details = values(component, google);
            details.html = details
                .html
                .filter(|html| consistent_html(component, html, google))
                .map(|html| sanitize_html(&html));
            details
        })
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
/// unknown properties, time zones and nested alarms. `raw` is the event
/// `original` with the basic fields of the same edit written into it, which
/// may have made its DESCRIPTION plain text. On a Google calendar
/// (`google`), a description that `original` kept as HTML in DESCRIPTION
/// goes back there. Every other server gets the standard form.
pub(crate) fn apply_edited(
    original: &str,
    raw: &str,
    uid: &str,
    occurrence: Option<i64>,
    patch: &EventEditorPatch,
    google: bool,
) -> Result<String> {
    let keep_html = google && html_in_description(original, uid, occurrence, google);
    apply_in_form(raw, uid, occurrence, patch, None, keep_html, google)
}

/// [`apply_edited`] to a copy whose basic fields the edit left as they were,
/// on a calendar other than Google's.
#[cfg(test)]
pub(crate) fn apply(
    raw: &str,
    uid: &str,
    occurrence: Option<i64>,
    patch: &EventEditorPatch,
) -> Result<String> {
    apply_with_local_zone(raw, uid, occurrence, patch, None)
}

#[cfg(test)]
fn apply_with_local_zone(
    raw: &str,
    uid: &str,
    occurrence: Option<i64>,
    patch: &EventEditorPatch,
    local_zone: Option<&str>,
) -> Result<String> {
    apply_in_form(raw, uid, occurrence, patch, local_zone, false, false)
}

/// `on_google`: the copy is from a calendar on Google, whose DESCRIPTION
/// may hold HTML whatever its PRODID says.
/// `keep_html`: the edited description goes into DESCRIPTION as HTML,
/// where the event kept it, rather than in X-ALT-DESC.
fn apply_in_form(
    raw: &str,
    uid: &str,
    occurrence: Option<i64>,
    patch: &EventEditorPatch,
    local_zone: Option<&str>,
    keep_html: bool,
    on_google: bool,
) -> Result<String> {
    if occurrence.is_some() && patch.rrule.is_some() {
        return Err(CoreError::Other(
            "change the repeating pattern for all events, not one occurrence".into(),
        ));
    }
    let mut parts = CalendarParts::parse(raw);
    let google = parts.holds_google_html(on_google);
    let master = index(&parts, uid, None)
        .ok_or_else(|| CoreError::NotFound("event's calendar copy".into()))?;
    let existing_rule = recurrence_rule(&parts.components[master]);
    if patch.rrule.is_some() {
        validate_until(&parts.components[master], patch.rrule.as_deref())?;
    }
    if patch.categories.is_none() && patch.html.is_none() && patch.rrule.is_none() {
        return Ok(raw.to_owned());
    }
    let zones = parts.zones();
    let rule_changed = patch
        .rrule
        .as_ref()
        .is_some_and(|rule| existing_rule.unwrap_or("") != rule);
    let converted_end = patch
        .rrule
        .as_deref()
        .zip(existing_rule)
        .is_some_and(|(new, old)| {
            let parts = |rule: &str| {
                rule.split(';')
                    .filter(|part| !part.starts_with("UNTIL="))
                    .collect::<Vec<_>>()
                    .join(";")
            };
            let end = |rule: &str| {
                rule.split(';')
                    .find_map(|part| part.strip_prefix("UNTIL="))
                    .and_then(super::parse_dt)
            };
            parts(new) == parts(old)
                && end(new)
                    .zip(end(old))
                    .is_some_and(|((_, new), (_, old))| new != old)
        });
    if rule_changed
        && !converted_end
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
    let before = values(&parts.components[selected], google);
    if let Some(html) = patch.html.as_deref().filter(|html| !html.is_empty())
        && !consistent_html(&parts.components[selected], html, google)
    {
        return Err(CoreError::Other(
            "the formatted description does not match the event text".into(),
        ));
    }
    let before_description = description(&parts.components[selected], google);
    let inherited = if occurrence.is_none() {
        parts
            .components
            .iter()
            .filter_map(|component| {
                let key = CalendarParts::event_key(component, &zones)?;
                let original = key.recurrence_id_ms.filter(|_| key.uid == uid)?;
                let own = values(component, google);
                Some((
                    original,
                    EventEditorPatch {
                        categories: patch
                            .categories
                            .clone()
                            .filter(|_| own.categories == before.categories),
                        html: patch.html.clone().filter(|_| {
                            own.html == before.html
                                && description(component, google) == before_description
                        }),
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
    // Google Calendar's event description is one field that can hold HTML,
    // and its copies carry a formatted description as HTML in DESCRIPTION,
    // so one edited there goes back the same way. That HTML must read as the
    // same text, or the description would be written again as plain text on
    // the next save.
    let mut html_line = patch
        .html
        .as_deref()
        .filter(|html| keep_html && !html.is_empty())
        .map(google_html)
        .filter(|written| {
            super::description_text(written.trim().to_owned(), true)
                == html_plain_text(patch.html.as_deref().unwrap_or_default()).trim()
        })
        .map(|written| format!("DESCRIPTION:{}", escape(&written)));
    if let Some(html) = &patch.html
        && !html.is_empty()
        && html_line.is_none()
    {
        additions.push(format!("X-ALT-DESC;FMTTYPE=text/html:{}", escape(html)));
    }
    // The standard form over a DESCRIPTION that holds HTML, as when only the
    // formatting changed. With a formatted copy beside it DESCRIPTION reads
    // as plain text, so it becomes the text the formatted copy reads as.
    if html_line.is_none()
        && google
        && let Some(html) = patch.html.as_deref().filter(|html| !html.is_empty())
        && parts.components[selected].own_lines().any(|line| {
            split_prop(line).is_some_and(|(key, _, value)| {
                key == "DESCRIPTION" && crate::mime::description_is_html(&unescape(value))
            })
        })
    {
        html_line = Some(format!(
            "DESCRIPTION:{}",
            escape(html_plain_text(html).trim())
        ));
    }
    let replace_description = html_line.is_some();
    if let Some(line) = &html_line
        && !parts.components[selected]
            .own_lines()
            .any(|line| property_is(line, &["DESCRIPTION"]))
    {
        additions.push(line.clone());
    }
    if let Some(rule) = &patch.rrule
        && !rule.is_empty()
    {
        additions.push(format!("RRULE:{rule}"));
    }
    // A named clock keeps the appointment at the chosen wall time across DST
    // and when another device reads this calendar. Never rewrite a server's
    // existing zone. An unavailable local zone is an actionable failure,
    // not a promise of local-clock recurrence secretly stored in UTC.
    let local_clock = before.rrule.is_none() && patch.rrule.as_ref().is_some_and(|r| !r.is_empty());
    let needs_local_zone = local_clock
        && parts.components[selected].own_lines().any(|line| {
            split_prop(line).is_some_and(|(name, params, value)| {
                name == "DTSTART" && super::param(&params, "TZID").is_none() && value.ends_with('Z')
            })
        });
    let zone = if needs_local_zone {
        Some(match local_zone {
            Some(id) => (
                id.to_owned(),
                jiff::tz::db()
                    .get(id)
                    .map_err(|_| CoreError::Other(LOCAL_TIME_ZONE_ERROR.into()))?,
            ),
            None => super::timezones::local_zone()?,
        })
    } else {
        None
    };
    let mut depth = 0usize;
    let mut lines = Vec::new();
    for line in &parts.components[selected].lines {
        // RFC 5545 properties precede nested components.
        if depth == 1
            && (line.to_ascii_uppercase().starts_with("BEGIN:")
                || line.eq_ignore_ascii_case("END:VEVENT"))
        {
            lines.append(&mut additions);
        }
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            depth = 1;
        } else if line.to_ascii_uppercase().starts_with("BEGIN:") {
            depth += 1;
        }
        let own = depth == 1;
        if own && replace_description && property_is(line, &["DESCRIPTION"]) {
            lines.extend(html_line.take());
            continue;
        }
        if own
            && ((patch.categories.is_some() && property_is(line, &["CATEGORIES"]))
                || (patch.html.is_some()
                    && property_is(line, &["X-ALT-DESC", "STYLED-DESCRIPTION"]))
                || (patch.rrule.is_some() && property_is(line, &["RRULE"]))
                || (patch.rrule.as_deref() == Some("") && property_is(line, &["EXDATE", "RDATE"])))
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
    // Embed every newly used IANA clock, including older records that named
    // one without its definition. Existing server definitions always win.
    let ids = parts.components[selected]
        .own_lines()
        .filter_map(super::line_tzid)
        .collect::<Vec<_>>();
    for id in ids {
        let start = parse_ics(raw)
            .into_iter()
            .find(|event| event.uid == uid && event.recurrence_id_ms == occurrence)
            .map_or(crate::models::now_ms(), |event| event.starts_at_ms);
        super::timezones::ensure(&mut parts, &id, start)?;
    }
    let mut result = parts.render();
    for (original, patch) in inherited {
        if !patch.is_empty() {
            result = apply_in_form(
                &result,
                uid,
                Some(original),
                &patch,
                None,
                keep_html,
                on_google,
            )?;
        }
    }
    Ok(result)
}

/// UNTIL has DTSTART's type: DATE, floating date-time, or UTC for zoned times.
fn validate_until(component: &Component, rule: Option<&str>) -> Result<()> {
    let Some(until) = rule.and_then(|r| r.split(';').find_map(|p| p.strip_prefix("UNTIL="))) else {
        return Ok(());
    };
    let start = component
        .own_lines()
        .find(|line| property_is(line, &["DTSTART"]))
        .and_then(split_prop);
    let all_day = start
        .as_ref()
        .is_some_and(|(_, _, value)| !value.contains('T'));
    let floating = start.as_ref().is_some_and(|(_, params, value)| {
        value.contains('T') && !value.ends_with('Z') && super::param(params, "TZID").is_none()
    });
    if super::parse_dt(until).is_none_or(|(_, date)| date != all_day)
        || (!all_day && until.ends_with('Z') == floating)
    {
        return Err(CoreError::Other("the repeat end must be a date for an all-day event or a UTC date-time for a timed event; choose the repeat end again".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_html_keeps_web_and_mail_links_and_no_raw_line_breaks() {
        assert_eq!(
            google_html(
                "<div><a href=\"javascript:alert(1)\">one</a> <a href=\"data:text/html,x\">two</a> \
                 <a href=\"file:///etc/hosts\">three</a> <a href=\"HTTPS://example.com/?a=1&amp;b=&quot;\">four</a> \
                 <a href=\"mailto:ana@example.com\">five</a></div><div>six\nseven</div>"
            ),
            "one two three <a href=\"HTTPS://example.com/?a=1&amp;b=&quot;\">four</a> \
             <a href=\"mailto:ana@example.com\">five</a><br>six seven"
        );
    }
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
        let fixture = RAW.replace(
            "SUMMARY:Plan",
            "SUMMARY:Plan\r\nDESCRIPTION:Agenda underlined",
        );
        let raw = apply(&fixture, "test", None, &patch).unwrap();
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
            "FREQ=MONTHLY;BYMONTHDAY=0",
            "FREQ=MONTHLY;BYMONTHDAY=32",
            "FREQ=MONTHLY;BYMONTHDAY=-1",
            "FREQ=MONTHLY;BYMONTHDAY=1,15",
            "FREQ=MONTHLY;BYMONTHDAY=1;BYDAY=1MO",
            "FREQ=MONTHLY;BYMONTHDAY=1;BYMONTHDAY=2",
            "FREQ=YEARLY;BYMONTHDAY=1",
            "FREQ=WEEKLY;BYMONTHDAY=1",
            "FREQ=DAILY;BYMONTHDAY=1",
        ] {
            assert!(validate_rule(rule).is_err(), "{rule}");
        }
    }

    #[test]
    fn monthly_explicit_day_is_validated_mapped_and_preserved() {
        let start = super::super::parse_dt("20260115T090000Z").unwrap().0;
        for day in [1, 15, 28, 29, 30, 31] {
            let rule = format!("FREQ=MONTHLY;BYMONTHDAY={day};COUNT=3");
            validate_rule(&rule).unwrap();
            if day <= 28 {
                let graph = graph_recurrence(Some(&rule), start).unwrap();
                assert_eq!(graph["pattern"]["type"], "absoluteMonthly");
                assert_eq!(graph["pattern"]["dayOfMonth"], day);
                assert_eq!(graph["range"]["numberOfOccurrences"], 3);
            } else {
                assert!(graph_recurrence(Some(&rule), start).is_err());
            }
            let raw = RAW
                .replace(
                    "DTSTART:20261210T090000Z",
                    &format!("DTSTART:202601{day:02}T090000Z"),
                )
                .replace(
                    "DTEND:20261210T100000Z",
                    &format!("DTEND:202601{day:02}T100000Z"),
                );
            let changed = apply_with_local_zone(
                &raw,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some(rule.clone()),
                    ..Default::default()
                },
                Some("UTC"),
            )
            .unwrap();
            assert_eq!(
                read(&changed, "test", None).rrule.as_deref(),
                Some(rule.as_str())
            );
            assert_eq!(
                parse_ics(&changed)[0].starts_at_ms,
                parse_ics(&raw)[0].starts_at_ms
            );
        }
        // A server's unsupported pattern remains opaque on a metadata-only
        // edit: it must not be rewritten into an implicit DTSTART day.
        let unsupported = "FREQ=MONTHLY;BYMONTHDAY=-1;COUNT=3";
        let raw = RAW.replace(
            "SUMMARY:Plan",
            &format!("RRULE:{unsupported}\r\nSUMMARY:Plan"),
        );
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
        assert_eq!(
            read(&changed, "test", None).rrule.as_deref(),
            Some(unsupported)
        );
        assert_eq!(
            parse_ics(&changed)[0].starts_at_ms,
            parse_ics(&raw)[0].starts_at_ms
        );
    }

    #[test]
    #[test]
    fn graph_monthly_recurrence_round_trips_to_rrule() {
        let start = super::super::parse_dt("20261223T000000Z").unwrap().0;
        let recurrence = serde_json::json!({
            "pattern": {"type": "absoluteMonthly", "interval": 1, "dayOfMonth": 23},
            "range": {"type": "noEnd", "startDate": "2026-12-23"},
        });
        assert_eq!(
            rrule_from_graph_recurrence(&recurrence, start).as_deref(),
            Some("FREQ=MONTHLY;INTERVAL=1;BYMONTHDAY=23")
        );
    }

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
            "Romance Standard Time"
        );
        let until = graph_recurrence_in(
            Some("FREQ=WEEKLY;UNTIL=20261230T230000Z"),
            start,
            Some("Europe/Copenhagen"),
        )
        .unwrap();
        assert_eq!(until["range"]["endDate"], "2026-12-31");
        assert!(graph_recurrence(None, start).unwrap().is_null());
        assert!(graph_recurrence_in(Some("FREQ=DAILY"), start, Some("Mars/Clock")).is_err());
        assert!(graph_recurrence(Some("FREQ=DAILY;COUNT=1000"), start).is_err());
        assert_eq!(
            graph_recurrence(Some("FREQ=DAILY;COUNT=999"), start).unwrap()["range"]["numberOfOccurrences"],
            999
        );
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

    #[test]
    fn graph_imports_preserve_large_metadata_without_editor_limits() {
        let html = format!(
            "<p>{}</p><script>hidden()</script>",
            "large description ".repeat(20_000)
        );
        let details = EventEditorDetails {
            html: Some(html.clone()),
            categories: (0..40).map(|i| format!("category {i}")).collect(),
            ..Default::default()
        };
        assert!(html.len() > 256 * 1024);
        assert!(
            EventEditorPatch {
                html: Some(html.clone()),
                ..Default::default()
            }
            .validated()
            .is_err()
        );
        assert!(
            EventEditorPatch {
                categories: Some(details.categories.clone()),
                ..Default::default()
            }
            .validated()
            .is_err()
        );
        let event = super::super::IcsEvent {
            uid: "large".into(),
            starts_at_ms: super::super::parse_dt("20261210T090000Z").unwrap().0,
            description: Some(html_plain_text(&html)),
            ..Default::default()
        };
        let raw = event_copy(&event, &details).unwrap();
        let parts = CalendarParts::parse(&raw);
        let imported = values(&parts.components[0], parts.written_by_google());
        assert_eq!(imported.categories, details.categories);
        assert_eq!(imported.html.as_deref(), Some(html.as_str()));
        assert_eq!(parse_ics(&raw)[0].description, event.description);
        let opened = read(&raw, "large", None);
        assert_eq!(opened.categories.len(), 40);
        assert_eq!(
            html_plain_text(opened.html.as_deref().unwrap()),
            event.description.unwrap()
        );
        assert!(!opened.html.as_deref().unwrap().contains("<script>"));
        assert_eq!(
            apply(&raw, "large", None, &EventEditorPatch::default()).unwrap(),
            raw
        );
    }

    #[test]
    fn categories_keep_the_users_insertion_order() {
        let patch = EventEditorPatch {
            categories: Some(vec![
                "Zebra".into(),
                " Alpha ".into(),
                "Zebra".into(),
                "".into(),
                "Beta".into(),
            ]),
            ..Default::default()
        }
        .validated()
        .unwrap();
        assert_eq!(
            patch.categories.as_ref().unwrap(),
            &["Zebra", "Alpha", "Beta"]
        );
        let changed = apply(RAW, "test", None, &patch).unwrap();
        assert_eq!(
            read(&changed, "test", None).categories,
            patch.categories.unwrap()
        );
    }

    #[test]
    fn properties_are_before_alarms_and_alarm_bytes_and_unknown_order_survive() {
        let raw = RAW
            .replace("SUMMARY:Plan", "SUMMARY:Plan\r\nDESCRIPTION:Agenda")
            .replace("X-OTHER:keep", "X-OTHER:keep\r\nX-SECOND:also keep");
        let changed = apply(
            &raw,
            "test",
            None,
            &EventEditorPatch {
                categories: Some(vec!["New".into()]),
                html: Some("<b>Agenda</b>".into()),
                rrule: Some("FREQ=DAILY;COUNT=2".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let parts = CalendarParts::parse(&changed);
        let event = &parts.components[index(&parts, "test", None).unwrap()];
        let alarm = event
            .lines
            .iter()
            .position(|l| l == "BEGIN:VALARM")
            .unwrap();
        for name in ["CATEGORIES", "X-ALT-DESC", "RRULE"] {
            assert!(
                event
                    .lines
                    .iter()
                    .position(|l| property_is(l, &[name]))
                    .unwrap()
                    < alarm,
                "{name}"
            );
        }
        assert_eq!(
            &event.lines[alarm..event.lines.len() - 1],
            &[
                "BEGIN:VALARM",
                "ACTION:DISPLAY",
                "TRIGGER:-PT15M",
                "END:VALARM"
            ]
        );
        let unknowns = event
            .own_lines()
            .filter(|l| l.starts_with("X-OTHER:") || l.starts_with("X-SECOND:"))
            .collect::<Vec<_>>();
        assert_eq!(unknowns, ["X-OTHER:keep", "X-SECOND:also keep"]);
    }

    #[test]
    fn html_inheritance_requires_plain_and_html_to_match_and_clearing_is_explicit() {
        let master = RAW.replace(
            "SUMMARY:Plan",
            "SUMMARY:Plan\r\nDESCRIPTION:Agenda\r\nX-ALT-DESC;FMTTYPE=text/html:<b>Agenda</b>",
        );
        let overrides = "BEGIN:VEVENT\r\nUID:test\r\nRECURRENCE-ID:20261211T090000Z\r\nDTSTART:20261211T090000Z\r\nDESCRIPTION:Agenda\r\nX-ALT-DESC;FMTTYPE=text/html:<b>Agenda</b>\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:test\r\nRECURRENCE-ID:20261212T090000Z\r\nDTSTART:20261212T090000Z\r\nDESCRIPTION:My own agenda\r\nX-ALT-DESC;FMTTYPE=text/html:<b>Agenda</b>\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let raw = master.replace("END:VCALENDAR", overrides);
        let inherited = super::super::parse_dt("20261211T090000Z").unwrap().0;
        let own = super::super::parse_dt("20261212T090000Z").unwrap().0;
        assert_eq!(
            read(&raw, "test", Some(inherited)).html.as_deref(),
            Some("<b>Agenda</b>")
        );
        assert_eq!(read(&raw, "test", Some(own)).html, None);
        let formatted = apply(
            &raw,
            "test",
            None,
            &EventEditorPatch {
                html: Some("<i>Agenda</i>".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            read(&formatted, "test", Some(inherited)).html.as_deref(),
            Some("<i>Agenda</i>")
        );
        let parts = CalendarParts::parse(&formatted);
        assert_eq!(
            values(
                &parts.components[index(&parts, "test", Some(own)).unwrap()],
                false
            )
            .html
            .as_deref(),
            Some("<b>Agenda</b>")
        );
        assert_eq!(
            parse_ics(&formatted)
                .into_iter()
                .find(|e| e.recurrence_id_ms == Some(own))
                .unwrap()
                .description
                .as_deref(),
            Some("My own agenda")
        );
        let cleared = apply(
            &formatted,
            "test",
            None,
            &EventEditorPatch {
                html: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(read(&cleared, "test", None).html, None);
        assert_eq!(read(&cleared, "test", Some(inherited)).html, None);
        assert_eq!(
            parse_ics(&cleared)[0].description.as_deref(),
            Some("Agenda")
        );
        let parts = CalendarParts::parse(&cleared);
        assert_eq!(
            values(
                &parts.components[index(&parts, "test", Some(own)).unwrap()],
                false
            )
            .html
            .as_deref(),
            Some("<b>Agenda</b>")
        );
        let external = master.replace(
            "DESCRIPTION:Agenda",
            "DESCRIPTION:New text from another client",
        );
        assert_eq!(read(&external, "test", None).html, None);
        assert_eq!(
            parse_ics(&external)[0].description.as_deref(),
            Some("New text from another client")
        );
        assert!(
            apply(
                &external,
                "test",
                None,
                &EventEditorPatch {
                    html: Some("<b>Agenda</b>".into()),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn recurrence_removal_clears_dates_but_changing_a_rule_keeps_explicit_dates() {
        let raw = RAW.replace("SUMMARY:Plan", "RRULE:FREQ=DAILY;COUNT=3\r\nEXDATE:20261211T090000Z\r\nRDATE:20261215T090000Z\r\nSUMMARY:Plan");
        let changed = apply(
            &raw,
            "test",
            None,
            &EventEditorPatch {
                rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let parts = CalendarParts::parse(&changed);
        let event = &parts.components[index(&parts, "test", None).unwrap()];
        assert_eq!(
            event
                .own_lines()
                .filter(|l| property_is(l, &["EXDATE", "RDATE"]))
                .collect::<Vec<_>>(),
            ["EXDATE:20261211T090000Z", "RDATE:20261215T090000Z"]
        );
        let cleared = apply(
            &changed,
            "test",
            None,
            &EventEditorPatch {
                rrule: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
        let parts = CalendarParts::parse(&cleared);
        assert!(
            !parts.components[index(&parts, "test", None).unwrap()]
                .own_lines()
                .any(|l| property_is(l, &["RRULE", "EXDATE", "RDATE"]))
        );
        let with_override = raw.replace("END:VCALENDAR", "BEGIN:VEVENT\r\nUID:test\r\nRECURRENCE-ID:20261212T090000Z\r\nDTSTART:20261212T100000Z\r\nSUMMARY:Explicit override\r\nEND:VEVENT\r\nEND:VCALENDAR");
        assert!(
            apply(
                &with_override,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some(String::new()),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            apply(
                &with_override,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=WEEKLY".into()),
                    ..Default::default()
                }
            )
            .is_err()
        );
        let unchanged_rule = apply(
            &with_override,
            "test",
            None,
            &EventEditorPatch {
                rrule: Some("FREQ=DAILY;COUNT=3".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(parse_ics(&unchanged_rule).len(), 2);
        assert_eq!(
            parse_ics(&unchanged_rule)[1].summary.as_deref(),
            Some("Explicit override")
        );
    }

    #[test]
    fn existing_rules_are_preserved_and_changed_until_matches_start_type() {
        let timed = RAW.replace(
            "SUMMARY:Plan",
            "RRULE:FREQ=DAILY;UNTIL=20261220T090000Z\r\nSUMMARY:Plan",
        );
        assert!(apply(&timed, "test", None, &EventEditorPatch::default()).is_ok());
        let all_day = timed
            .replace("DTSTART:20261210T090000Z", "DTSTART;VALUE=DATE:20261210")
            .replace("DTEND:20261210T100000Z", "DTEND;VALUE=DATE:20261211");
        assert_eq!(
            apply(&all_day, "test", None, &EventEditorPatch::default()).unwrap(),
            all_day
        );
        assert!(
            apply(
                &all_day,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=DAILY;UNTIL=20261220T090000Z".into()),
                    ..Default::default()
                }
            )
            .is_err()
        );
        let all_day = all_day.replace("UNTIL=20261220T090000Z", "UNTIL=20261220");
        assert!(apply(&all_day, "test", None, &EventEditorPatch::default()).is_ok());
        assert!(
            apply(
                &timed.replace("UNTIL=20261220T090000Z", "UNTIL=20261220"),
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=DAILY;UNTIL=20261220".into()),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            apply(
                &timed.replace("UNTIL=20261220T090000Z", "UNTIL=20261220T090000"),
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=DAILY;UNTIL=20261220T090000".into()),
                    ..Default::default()
                }
            )
            .is_err()
        );
        let floating = timed
            .replace("T090000Z", "T090000")
            .replace("T100000Z", "T100000");
        assert!(read(&floating, "test", None).floating);
        let updated = apply(
            &floating,
            "test",
            None,
            &EventEditorPatch {
                categories: Some(vec!["Work".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(updated.contains("UNTIL=20261220T090000"));
        assert!(!updated.contains("UNTIL=20261220T090000Z"));
        assert!(
            apply(
                &floating,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=DAILY;UNTIL=20261222T090000".into()),
                    ..Default::default()
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn outlook_month_end_and_leap_day_patterns_are_not_silently_clamped() {
        for day in [29, 30, 31] {
            let start = super::super::parse_dt(&format!("202601{day}T090000Z"))
                .unwrap()
                .0;
            assert!(graph_recurrence(Some("FREQ=MONTHLY"), start).is_err());
        }
        let leap = super::super::parse_dt("20280229T090000Z").unwrap().0;
        assert!(graph_recurrence(Some("FREQ=YEARLY"), leap).is_err());
        let ordinary = super::super::parse_dt("20280131T090000Z").unwrap().0;
        assert!(graph_recurrence(Some("FREQ=YEARLY"), ordinary).is_ok());
    }

    #[test]
    fn changed_explicit_pattern_must_include_dtstart_but_imported_rule_can_stay() {
        for rule in [
            "FREQ=WEEKLY;BYDAY=MO",
            "FREQ=MONTHLY;BYMONTHDAY=15",
            "FREQ=MONTHLY;BYDAY=1MO",
        ] {
            assert!(!rule_includes_date(rule, "2026-12-10"), "{rule}");
            let imported = RAW.replace("SUMMARY:Plan", &format!("RRULE:{rule}\r\nSUMMARY:Plan"));
            assert!(
                apply(
                    &imported,
                    "test",
                    None,
                    &EventEditorPatch {
                        categories: Some(vec!["Keep".into()]),
                        ..Default::default()
                    }
                )
                .is_ok(),
                "{rule}"
            );
        }
        assert!(rule_includes_date("FREQ=WEEKLY;BYDAY=TH", "2026-12-10"));
        assert!(rule_includes_date("FREQ=MONTHLY;BYDAY=2TH", "2026-12-10"));
        assert!(rule_includes_date(
            "FREQ=WEEKLY;BYDAY=TH;BYHOUR=9",
            "2026-12-10"
        ));
        assert!(rule_includes_date(
            "FREQ=HOURLY;BYDAY=TH;BYHOUR=9",
            "2026-12-10"
        ));
        assert!(!rule_includes_date(
            "FREQ=HOURLY;BYDAY=FR;BYHOUR=9",
            "2026-12-10"
        ));
    }

    fn move_series(raw: &str, by: i64) -> String {
        let before = parse_ics(raw)
            .into_iter()
            .find(|e| e.uid == "test" && e.recurrence_id_ms.is_none())
            .unwrap();
        super::super::edit::edited(
            raw,
            &super::super::edit::EventEdit {
                uid: &before.uid,
                sequence: before.sequence + 1,
                stamp_ms: before.starts_at_ms,
                starts_at: before.starts_at_ms + by,
                ends_at: before.ends_at_ms.map(|end| end + by),
                all_day: before.all_day,
                summary: before.summary.as_deref(),
                location: before.location.as_deref(),
                description: before.description.as_deref(),
                url: before.url.as_deref(),
                join_url: before.join_url.as_deref(),
                status: before.status.as_deref(),
                rrule: before.rrule.as_deref(),
                organizer: None,
                client_schedules: false,
                attendees: vec![],
                google: false,
            },
        )
        .unwrap()
    }

    #[test]
    fn new_local_recurrence_embeds_its_clock_and_later_edits_survive_dst() {
        let raw = RAW
            .replace("20261210T090000Z", "20260322T080000Z")
            .replace("20261210T100000Z", "20260322T090000Z");
        let created = apply_with_local_zone(
            &raw,
            "test",
            None,
            &EventEditorPatch {
                rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
                ..Default::default()
            },
            Some("Europe/Copenhagen"),
        )
        .unwrap();
        let parts = CalendarParts::parse(&created);
        assert!(parts.zones().contains_key("Europe/Copenhagen"));
        let moved = move_series(&created, 3_600_000);
        let event = parse_ics(&moved).remove(0);
        assert_eq!(event.tzid.as_deref(), Some("Europe/Copenhagen"));
        let occurrences = crate::caldav::rrule::expand(
            event.rrule.as_deref().unwrap(),
            event.starts_at_ms,
            3_600_000,
            false,
            Some(&moved),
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
                    .time()
                    .to_string(),
                "10:00:00"
            );
        }
        assert_eq!(
            occurrences[1].start - occurrences[0].start,
            7 * 86_400_000 - 3_600_000
        );
        assert!(
            apply_with_local_zone(
                &raw,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=WEEKLY".into()),
                    ..Default::default()
                },
                Some("Missing/Local")
            )
            .is_err()
        );
    }

    #[test]
    fn existing_named_clocks_without_definitions_are_not_converted_to_utc() {
        let raw = RAW
            .replace(
                "DTSTART:20261210T090000Z",
                "DTSTART;TZID=Europe/Copenhagen:20260322T090000",
            )
            .replace(
                "DTEND:20261210T100000Z",
                "DTEND;TZID=Europe/Copenhagen:20260322T100000",
            )
            .replace("SUMMARY:Plan", "RRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Plan");
        let moved = move_series(&raw, 3_600_000);
        assert_eq!(
            time_zone(&moved, "test").as_deref(),
            Some("Europe/Copenhagen")
        );
        let event = parse_ics(&moved).remove(0);
        let clock = super::super::repetition(&moved).0;
        assert_eq!(
            clock.wall(event.starts_at_ms).unwrap().time().to_string(),
            "10:00:00"
        );
        let occurrences = crate::caldav::rrule::expand(
            event.rrule.as_deref().unwrap(),
            event.starts_at_ms,
            3_600_000,
            false,
            Some(&moved),
            event.starts_at_ms - 1,
            event.starts_at_ms + 22 * 86_400_000,
        )
        .unwrap();
        assert_eq!(occurrences.len(), 3);
        assert_eq!(
            occurrences[1].start - occurrences[0].start,
            7 * 86_400_000 - 3_600_000
        );
        for occurrence in occurrences {
            assert_eq!(
                clock.wall(occurrence.start).unwrap().time().to_string(),
                "10:00:00"
            );
        }
    }

    #[test]
    fn embedded_server_clocks_win_even_for_unknown_or_conflicting_iana_names() {
        for id in ["Arbitrary/Server Clock", "Europe/Copenhagen"] {
            let raw = RAW.replace("BEGIN:VEVENT", &format!("BEGIN:VTIMEZONE\r\nTZID:{id}\r\nBEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0530\r\nTZOFFSETTO:+0530\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT"))
                .replace("DTSTART:20261210T090000Z", &format!("DTSTART;TZID=\"{id}\":20260322T090000"))
                .replace("DTEND:20261210T100000Z", &format!("DTEND;TZID=\"{id}\":20260322T100000"));
            let created = apply(
                &raw,
                "test",
                None,
                &EventEditorPatch {
                    rrule: Some("FREQ=WEEKLY;COUNT=3".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            let moved = move_series(&created, 3_600_000);
            let parts = CalendarParts::parse(&moved);
            assert_eq!(
                parts
                    .components
                    .iter()
                    .filter(|c| c.kind == "VTIMEZONE")
                    .count(),
                1
            );
            assert_eq!(time_zone(&moved, "test").as_deref(), Some(id));
            let event = parse_ics(&moved).remove(0);
            assert_eq!(
                super::super::fmt_utc(event.starts_at_ms),
                "20260322T043000Z"
            );
            let clock = super::super::repetition(&moved).0;
            assert_eq!(
                clock.wall(event.starts_at_ms).unwrap().time().to_string(),
                "10:00:00"
            );
        }
    }

    #[test]
    fn graph_instance_baselines_change_only_the_event_identity_not_alarm_uids() {
        let instance = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:provider-instance\r\n\
            DTSTART:20261211T090000Z\r\nRECURRENCE-ID:20261211T090000Z\r\n\
            DESCRIPTION:Own body\r\nX-OTHER:keep\r\nBEGIN:VALARM\r\nUID:private-alarm\r\n\
            ACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let original = super::super::parse_dt("20261211T090000Z").unwrap().0;
        let raw =
            with_occurrence_copy(RAW, "test", instance, "provider-instance", original).unwrap();
        assert!(raw.contains("UID:private-alarm"));
        assert!(raw.contains("X-OTHER:keep"));
        assert!(!raw.contains("UID:provider-instance"));
        assert_eq!(
            parse_ics(&raw)
                .iter()
                .filter(|event| event.uid == "test")
                .count(),
            2
        );
        assert!(with_occurrence_copy(RAW, "test", instance, "wrong-instance", original).is_none());
        assert!(
            with_occurrence_copy(RAW, "test", instance, "provider-instance", original + 1)
                .is_none()
        );
    }
}
