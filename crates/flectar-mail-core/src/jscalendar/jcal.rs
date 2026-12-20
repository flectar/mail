//! jCal (RFC 7265): iCalendar properties and components as JSON, which
//! the `iCalendar` member keeps (section 5.1 of the mapping).

use serde_json::{Map, Value};

use super::ical::Component;
use crate::carddav::vcard::{split_escaped, unescape};
use crate::jsconvert::line::{Line, Param, text};

/// The value type of a property without a VALUE parameter (RFC 5545
/// section 3.8, RFC 7986, RFC 9073, RFC 9074 and the mapping). "unknown"
/// for properties this module doesn't know (RFC 7265 section 5) and for
/// those whose type has no default.
fn default_type(name: &str) -> &'static str {
    match name {
        "ATTENDEE" | "ORGANIZER" | "CALENDAR-ADDRESS" => "cal-address",
        "COMPLETED" | "CREATED" | "DTEND" | "DTSTAMP" | "DTSTART" | "DUE" | "EXDATE"
        | "LAST-MODIFIED" | "RDATE" | "RECURRENCE-ID" | "ACKNOWLEDGED" | "TZUNTIL" => "date-time",
        "DURATION" | "TRIGGER" => "duration",
        "GEO" => "float",
        "PERCENT-COMPLETE" | "PRIORITY" | "REPEAT" | "SEQUENCE" => "integer",
        "FREEBUSY" => "period",
        "EXRULE" | "RRULE" => "recur",
        "ATTACH" | "COORDINATES" | "SOURCE" | "TZURL" | "URL" => "uri",
        "TZOFFSETFROM" | "TZOFFSETTO" => "utc-offset",
        "ACTION" | "CALSCALE" | "CATEGORIES" | "CLASS" | "COLOR" | "COMMENT" | "CONTACT"
        | "DESCRIPTION" | "JSID" | "JSPROP" | "LOCATION" | "LOCATION-TYPE" | "METHOD" | "NAME"
        | "PARTICIPANT-TYPE" | "PRODID" | "PROXIMITY" | "RELATED-TO" | "REQUEST-STATUS"
        | "RESOURCE-TYPE" | "RESOURCES" | "STATUS" | "SUMMARY" | "TRANSP" | "TZID" | "TZNAME"
        | "UID" | "VERSION" => "text",
        _ => "unknown",
    }
}

/// Properties whose value is a list (RFC 7265 section 3.4.1.2).
fn multi_valued(name: &str) -> bool {
    matches!(
        name,
        "CATEGORIES"
            | "EXDATE"
            | "FREEBUSY"
            | "LOCATION-TYPE"
            | "RDATE"
            | "RESOURCE-TYPE"
            | "RESOURCES"
    )
}

/// Properties whose value is structured (section 3.4.1.1).
fn structured(name: &str) -> bool {
    matches!(name, "GEO" | "REQUEST-STATUS")
}

/// The parameters of a property as jCal (section 3.5): lowercase names,
/// a list where a parameter has several values. VALUE is the type.
/// A parameter named twice, which RFC 5545 doesn't allow, keeps its first
/// value, the one the converter reads.
pub(super) fn parameters(params: &[Param]) -> Map<String, Value> {
    let mut out = Map::new();
    for param in params {
        if param.name == "VALUE" {
            continue;
        }
        let value = match param.values.as_slice() {
            [one] => Value::String(one.clone()),
            many => Value::Array(many.iter().cloned().map(Value::String).collect()),
        };
        out.entry(param.name.to_ascii_lowercase()).or_insert(value);
    }
    out
}

/// The parameters that a jCal parameter object names, `None` when it is
/// not one.
pub(super) fn params_of(map: &Map<String, Value>) -> Option<Vec<Param>> {
    let mut params = Vec::with_capacity(map.len());
    for (name, value) in map {
        if name.is_empty() || name.eq_ignore_ascii_case("value") {
            return None;
        }
        let values = match value {
            Value::String(one) => vec![one.clone()],
            Value::Array(many) if !many.is_empty() => many
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?,
            _ => return None,
        };
        params.push(Param {
            name: name.to_ascii_uppercase(),
            values,
        });
    }
    Some(params)
}

/// A property as jCal: `[name, parameters, type, value...]`.
pub(super) fn property(line: &Line) -> Value {
    let declared = line.value_type();
    let kind = declared
        .clone()
        .unwrap_or_else(|| default_type(&line.name).to_owned());
    let values = values(&line.name, &kind, &line.value);
    let (kind, values) = match values {
        Some(values) => (kind, values),
        // A value that doesn't parse as its type stays as written, with
        // the type a VALUE parameter declares: that type is what keeps the
        // property from converting, so it has to come back.
        None => (
            declared.unwrap_or_else(|| "unknown".to_owned()),
            vec![Value::String(line.value.clone())],
        ),
    };
    let mut out = vec![
        Value::String(line.name.to_ascii_lowercase()),
        Value::Object(parameters(&line.params)),
        Value::String(kind),
    ];
    out.extend(values);
    Value::Array(out)
}

/// The content line of a jCal property, `None` when it is not one.
pub(super) fn line_of(property: &Value) -> Option<Line> {
    let items = property.as_array()?;
    let [name, params, kind, values @ ..] = items.as_slice() else {
        return None;
    };
    let name = name.as_str()?.to_ascii_uppercase();
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let kind = kind.as_str()?.to_ascii_lowercase();
    let mut params = params_of(params.as_object()?)?;
    if values.is_empty() {
        return None;
    }
    let value = write_values(&name, &kind, values)?;
    if kind != default_type(&name) && kind != "unknown" {
        params.push(Param::new("VALUE", kind.to_ascii_uppercase()));
    }
    Some(Line {
        group: None,
        name,
        params,
        value,
    })
}

/// A component as jCal: `[name, [properties], [components]]`.
pub(super) fn component(component: &Component) -> Value {
    Value::Array(vec![
        Value::String(component.name.to_ascii_lowercase()),
        Value::Array(component.properties.iter().map(property).collect()),
        Value::Array(component.components.iter().map(self::component).collect()),
    ])
}

/// The component a jCal component names, `None` when it is not one.
pub(super) fn component_of(value: &Value) -> Option<Component> {
    component_at(value, 0)
}

fn component_at(value: &Value, depth: usize) -> Option<Component> {
    if depth > 16 {
        return None;
    }
    let [name, properties, components] = value.as_array()?.as_slice() else {
        return None;
    };
    let name = name.as_str()?;
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let mut out = Component::new(name);
    for property in properties.as_array()? {
        out.properties.push(line_of(property)?);
    }
    for component in components.as_array()? {
        out.components.push(component_at(component, depth + 1)?);
    }
    Some(out)
}

/// The jCal values of a property value of `kind`, `None` when the value
/// doesn't parse as that type.
fn values(name: &str, kind: &str, value: &str) -> Option<Vec<Value>> {
    if kind == "text" && structured(name) {
        let parts = split_escaped(value, ';');
        return Some(vec![Value::Array(
            parts
                .into_iter()
                .map(|part| Value::String(unescape(part)))
                .collect(),
        )]);
    }
    if kind == "float" && structured(name) {
        let parts: Vec<&str> = value.split(';').collect();
        let numbers = parts
            .iter()
            .map(|part| float(part))
            .collect::<Option<Vec<_>>>()?;
        return Some(vec![Value::Array(numbers)]);
    }
    let pieces: Vec<&str> = if multi_valued(name) {
        if kind == "text" {
            split_escaped(value, ',')
        } else {
            value.split(',').collect()
        }
    } else {
        vec![value]
    };
    pieces
        .into_iter()
        .map(|piece| one_value(kind, piece))
        .collect()
}

fn one_value(kind: &str, value: &str) -> Option<Value> {
    Some(match kind {
        "text" => Value::String(unescape(value)),
        "boolean" => match value.to_ascii_uppercase().as_str() {
            "TRUE" => Value::Bool(true),
            "FALSE" => Value::Bool(false),
            _ => return None,
        },
        "integer" => Value::Number(value.trim().parse::<i64>().ok()?.into()),
        "float" => float(value)?,
        "date" => Value::String(date(value)?),
        "date-time" => Value::String(date_time(value)?),
        "time" => Value::String(time(value)?),
        "utc-offset" => Value::String(utc_offset(value)?),
        "period" => {
            let (start, end) = value.split_once('/')?;
            let end = if end.starts_with(['P', 'p', '+', '-']) {
                end.to_owned()
            } else {
                date_time(end)?
            };
            Value::Array(vec![Value::String(date_time(start)?), Value::String(end)])
        }
        "recur" => Value::Object(recur(value)?),
        _ => Value::String(value.to_owned()),
    })
}

fn write_values(name: &str, kind: &str, values: &[Value]) -> Option<String> {
    typed_values(name, kind, values).or_else(|| match values {
        // A value that didn't parse as its type was kept as written.
        [Value::String(raw)] if safe_raw(raw) => Some(raw.clone()),
        _ => None,
    })
}

fn typed_values(name: &str, kind: &str, values: &[Value]) -> Option<String> {
    if structured(name) && matches!(kind, "text" | "float") {
        let [Value::Array(parts)] = values else {
            return None;
        };
        let parts = parts
            .iter()
            .map(|part| match (kind, part) {
                ("text", Value::String(part)) => Some(text(part)),
                ("float", Value::Number(number)) => Some(number.to_string()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        return Some(parts.join(";"));
    }
    if values.len() > 1 && !multi_valued(name) {
        return None;
    }
    let parts = values
        .iter()
        .map(|value| write_one(kind, value))
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join(","))
}

fn write_one(kind: &str, value: &Value) -> Option<String> {
    Some(match (kind, value) {
        ("text", Value::String(value)) => text(value),
        ("boolean", Value::Bool(value)) => if *value { "TRUE" } else { "FALSE" }.to_owned(),
        ("integer", Value::Number(number)) if number.is_i64() => number.to_string(),
        ("float", Value::Number(number)) => number.to_string(),
        ("date", Value::String(value)) => compact_date(value)?,
        ("date-time", Value::String(value)) => compact_date_time(value)?,
        ("time", Value::String(value)) => compact_time(value)?,
        ("utc-offset", Value::String(value)) => compact_offset(value)?,
        ("period", Value::Array(parts)) => {
            let [Value::String(start), Value::String(end)] = parts.as_slice() else {
                return None;
            };
            let end = if end.starts_with(['P', 'p', '+', '-']) {
                end.clone()
            } else {
                compact_date_time(end)?
            };
            format!("{}/{end}", compact_date_time(start)?)
        }
        ("recur", Value::Object(parts)) => write_recur(parts)?,
        (_, Value::String(value)) if safe_raw(value) => value.clone(),
        _ => return None,
    })
}

/// Whether a raw value can stand in a content line as written.
fn safe_raw(value: &str) -> bool {
    !value.chars().any(|ch| ch.is_control() && ch != '\t')
}

fn float(value: &str) -> Option<Value> {
    let number: f64 = value.trim().parse().ok()?;
    serde_json::Number::from_f64(number).map(Value::Number)
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

/// "20240102" to "2024-01-02".
fn date(value: &str) -> Option<String> {
    (value.len() == 8 && digits(value))
        .then(|| format!("{}-{}-{}", &value[..4], &value[4..6], &value[6..]))
}

fn compact_date(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    (value.len() == 10 && bytes[4] == b'-' && bytes[7] == b'-')
        .then(|| format!("{}{}{}", &value[..4], &value[5..7], &value[8..]))
        .filter(|compact| digits(compact))
}

/// "20240102T030405Z" to "2024-01-02T03:04:05Z".
fn date_time(value: &str) -> Option<String> {
    let (day, rest) = value.split_once(['T', 't'])?;
    Some(format!("{}T{}", date(day)?, time(rest)?))
}

fn compact_date_time(value: &str) -> Option<String> {
    let (day, rest) = value.split_once('T')?;
    Some(format!("{}T{}", compact_date(day)?, compact_time(rest)?))
}

/// "030405Z" to "03:04:05Z".
fn time(value: &str) -> Option<String> {
    let (clock, zulu) = match value.strip_suffix(['Z', 'z']) {
        Some(clock) => (clock, "Z"),
        None => (value, ""),
    };
    (clock.len() == 6 && digits(clock))
        .then(|| format!("{}:{}:{}{zulu}", &clock[..2], &clock[2..4], &clock[4..]))
}

fn compact_time(value: &str) -> Option<String> {
    let (clock, zulu) = match value.strip_suffix('Z') {
        Some(clock) => (clock, "Z"),
        None => (value, ""),
    };
    let bytes = clock.as_bytes();
    (clock.len() == 8 && bytes[2] == b':' && bytes[5] == b':')
        .then(|| format!("{}{}{}{zulu}", &clock[..2], &clock[3..5], &clock[6..]))
        .filter(|compact| digits(compact.trim_end_matches('Z')))
}

/// "+0130" to "+01:30", "-013045" to "-01:30:45".
fn utc_offset(value: &str) -> Option<String> {
    let (sign, rest) = value.split_at_checked(1)?;
    if !matches!(sign, "+" | "-") || !digits(rest) {
        return None;
    }
    match rest.len() {
        4 => Some(format!("{sign}{}:{}", &rest[..2], &rest[2..])),
        6 => Some(format!(
            "{sign}{}:{}:{}",
            &rest[..2],
            &rest[2..4],
            &rest[4..]
        )),
        _ => None,
    }
}

fn compact_offset(value: &str) -> Option<String> {
    let (sign, rest) = value.split_at_checked(1)?;
    let compact: String = rest.split(':').collect();
    (matches!(sign, "+" | "-") && digits(&compact) && matches!(compact.len(), 4 | 6))
        .then(|| format!("{sign}{compact}"))
}

/// Rule parts whose values are integers (RFC 7265 section 3.6.10). A
/// leap month of RFC 7529 ("5L") stays a string.
fn integer_part(name: &str) -> bool {
    matches!(
        name,
        "count"
            | "interval"
            | "bysecond"
            | "byminute"
            | "byhour"
            | "bymonthday"
            | "byyearday"
            | "byweekno"
            | "bymonth"
            | "bysetpos"
    )
}

/// A RECUR value as a jCal object: lowercase part names, integers as
/// numbers, UNTIL as a jCal date or date-time, several values as a list.
fn recur(value: &str) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for part in value.split(';').filter(|part| !part.is_empty()) {
        let (name, values) = part.split_once('=')?;
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() || out.contains_key(&name) {
            return None;
        }
        let items: Vec<Value> = values
            .split(',')
            .map(|item| {
                if name == "until" {
                    date(item).or_else(|| date_time(item)).map(Value::String)
                } else if let Some(number) = integer_part(&name)
                    .then(|| item.trim().parse::<i64>().ok())
                    .flatten()
                {
                    Some(Value::Number(number.into()))
                } else {
                    Some(Value::String(item.to_owned()))
                }
            })
            .collect::<Option<Vec<_>>>()?;
        let value = match <[Value; 1]>::try_from(items) {
            Ok([one]) => one,
            Err(many) => Value::Array(many),
        };
        out.insert(name, value);
    }
    Some(out)
}

fn write_recur(parts: &Map<String, Value>) -> Option<String> {
    let mut out = Vec::with_capacity(parts.len());
    // FREQ comes first (RFC 5545 section 3.3.10 asks for it).
    let mut names: Vec<&String> = parts.keys().collect();
    names.sort_by_key(|name| (name.as_str() != "freq", name.as_str()));
    for name in names {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        let items: Vec<&Value> = match &parts[name] {
            Value::Array(items) if !items.is_empty() => items.iter().collect(),
            Value::Array(_) => return None,
            one => vec![one],
        };
        let items = items
            .into_iter()
            .map(|item| match item {
                Value::String(item) if name == "until" => {
                    compact_date(item).or_else(|| compact_date_time(item))
                }
                Value::Number(number) if number.is_i64() => Some(number.to_string()),
                Value::String(item)
                    if !item.is_empty() && !item.contains([',', ';', '=']) && safe_raw(item) =>
                {
                    Some(item.clone())
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        out.push(format!("{}={}", name.to_ascii_uppercase(), items.join(",")));
    }
    Some(out.join(";"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::jsconvert::line::{parse_line, write_line};

    fn round_trip(line: &str, expected: Value) {
        let parsed = parse_line(line).unwrap();
        let jcal = property(&parsed);
        assert_eq!(jcal, expected, "{line}");
        let back = line_of(&jcal).unwrap();
        assert_eq!(property(&back), expected, "{line}");
    }

    #[test]
    fn properties_convert_as_rfc_7265_shows() {
        // RFC 7265 sections 3.4 to 3.6, and figure 90 of the mapping.
        round_trip("X-BAR:bam", json!(["x-bar", {}, "unknown", "bam"]));
        round_trip(
            "CATEGORIES:Work,Probe\\, two",
            json!(["categories", {}, "text", "Work", "Probe, two"]),
        );
        round_trip(
            "GEO:37.386013;-122.082932",
            json!(["geo", {}, "float", [37.386013, -122.082932]]),
        );
        round_trip(
            "REQUEST-STATUS:2.0;Success",
            json!(["request-status", {}, "text", ["2.0", "Success"]]),
        );
        round_trip(
            "EXDATE;TZID=Europe/Berlin:20240101T100000,20240108T100000",
            json!([
                "exdate",
                {"tzid": "Europe/Berlin"},
                "date-time",
                "2024-01-01T10:00:00",
                "2024-01-08T10:00:00"
            ]),
        );
        round_trip(
            "RDATE;VALUE=DATE:20240101",
            json!(["rdate", {}, "date", "2024-01-01"]),
        );
        round_trip(
            "FREEBUSY;FBTYPE=FREE:19970308T160000Z/PT8H30M",
            json!(["freebusy", {"fbtype": "FREE"}, "period", ["1997-03-08T16:00:00Z", "PT8H30M"]]),
        );
        round_trip(
            "RRULE:FREQ=YEARLY;COUNT=5;BYDAY=-1SU,2MO;BYMONTH=10",
            json!(["rrule", {}, "recur", {"freq": "YEARLY", "count": 5, "byday": ["-1SU", "2MO"], "bymonth": 10}]),
        );
        round_trip(
            "TZOFFSETFROM:-0500",
            json!(["tzoffsetfrom", {}, "utc-offset", "-05:00"]),
        );
        round_trip(
            "ATTENDEE;MEMBER=\"mailto:a@example.com\",\"mailto:b@example.com\":mailto:c@example.com",
            json!(["attendee", {"member": ["mailto:a@example.com", "mailto:b@example.com"]}, "cal-address", "mailto:c@example.com"]),
        );
        round_trip(
            "X-NUM;VALUE=INTEGER:42",
            json!(["x-num", {}, "integer", 42]),
        );
        // A value that doesn't parse as its type stays as written, with
        // the type its VALUE declares.
        round_trip("DTSTART:soon", json!(["dtstart", {}, "unknown", "soon"]));
        round_trip(
            "STYLED-DESCRIPTION;VALUE=DATE:soon",
            json!(["styled-description", {}, "date", "soon"]),
        );
        assert_eq!(
            write_line(&line_of(&json!(["x-on", {}, "boolean", "maybe"])).unwrap()),
            "X-ON;VALUE=BOOLEAN:maybe"
        );
    }

    #[test]
    fn components_convert_both_ways() {
        let mut alarm = Component::new("VALARM");
        alarm.push(parse_line("ACTION:AUDIO").unwrap());
        let mut component = Component::new("X-BAZ");
        component.push(parse_line("UID:507A08F9").unwrap());
        component.components.push(alarm);
        let jcal = self::component(&component);
        assert_eq!(
            jcal,
            json!([
                "x-baz",
                [["uid", {}, "text", "507A08F9"]],
                [["valarm", [["action", {}, "text", "AUDIO"]], []]]
            ])
        );
        assert_eq!(component_of(&jcal), Some(component));
    }
}
