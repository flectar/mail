//! vCard value types (RFC 6350 section 4) and their JSContact and jCard
//! (RFC 7095 section 3.5) forms.

use serde_json::{Map, Value, json};

use crate::carddav::vcard::{split_escaped, unescape};

/// A DATE value as `(year, month, day)`, in the basic format of vCard 4.0
/// or the extended format older writers use. Times are not dates.
fn parse_date(value: &str) -> Option<(Option<u32>, Option<u32>, Option<u32>)> {
    let num = |s: &str| s.parse::<u32>().ok();
    let value = value.trim();
    if let Some(rest) = value.strip_prefix("---") {
        return (rest.len() == 2 && digits(rest)).then(|| (None, None, num(rest)));
    }
    if let Some(rest) = value.strip_prefix("--") {
        let rest = rest.replace('-', "");
        return match rest.len() {
            2 if digits(&rest) => Some((None, num(&rest), None)),
            4 if digits(&rest) => Some((None, num(&rest[..2]), num(&rest[2..]))),
            _ => None,
        };
    }
    match value.len() {
        4 if digits(value) => Some((num(value), None, None)),
        7 if value.as_bytes()[4] == b'-' && digits(&value[..4]) && digits(&value[5..]) => {
            Some((num(&value[..4]), num(&value[5..]), None))
        }
        8 if digits(value) => Some((num(&value[..4]), num(&value[4..6]), num(&value[6..]))),
        10 if value.as_bytes()[4] == b'-'
            && value.as_bytes()[7] == b'-'
            && digits(&value[..4])
            && digits(&value[5..7])
            && digits(&value[8..]) =>
        {
            Some((num(&value[..4]), num(&value[5..7]), num(&value[8..])))
        }
        _ => None,
    }
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: Option<i64>, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        // Without a year, February 29 stays possible.
        2 if year.is_none_or(is_leap) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Whether the parts form a JSContact PartialDate (RFC 9553 section
/// 2.8.1): a year, a month in a year, a day in a month, or a full date.
fn valid_partial(year: Option<u32>, month: Option<u32>, day: Option<u32>) -> bool {
    match (year, month, day) {
        (Some(_), None, None) => true,
        (_, Some(month), None) => year.is_some() && (1..=12).contains(&month),
        (_, Some(month), Some(day)) => {
            (1..=12).contains(&month)
                && day >= 1
                && day <= days_in_month(year.map(i64::from), month)
        }
        _ => false,
    }
}

/// Days since 1970-01-01 (proleptic Gregorian).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A UTC offset such as `Z`, `-05`, `-0500` or `-05:00`, in seconds.
fn parse_offset(value: &str) -> Option<i64> {
    if value == "Z" || value == "z" {
        return Some(0);
    }
    let sign = match value.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = value[1..].replace(':', "");
    if !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hours, minutes) = match rest.len() {
        2 => (rest.parse::<i64>().ok()?, 0),
        4 => (
            rest[..2].parse::<i64>().ok()?,
            rest[2..].parse::<i64>().ok()?,
        ),
        _ => return None,
    };
    (hours <= 23 && minutes <= 59).then_some(sign * (hours * 3600 + minutes * 60))
}

/// A TIMESTAMP, or a DATE-TIME with a complete date, a complete time and
/// a UTC offset, as a JSContact UTCDateTime. Local times have no instant.
pub(super) fn utc_from_vcard(value: &str) -> Option<String> {
    let (date, time) = value.trim().split_once(['T', 't'])?;
    let (Some(year), Some(month), Some(day)) = parse_date(date)? else {
        return None;
    };
    if !valid_partial(Some(year), Some(month), Some(day)) {
        return None;
    }
    let zone_start = time.find(['Z', 'z', '+', '-'])?;
    let offset = parse_offset(&time[zone_start..])?;
    let clock = time[..zone_start].replace(':', "");
    if !clock.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hour, minute, second): (i64, i64, i64) = match clock.len() {
        4 => (clock[..2].parse::<i64>().ok()?, clock[2..].parse().ok()?, 0),
        6 => (
            clock[..2].parse::<i64>().ok()?,
            clock[2..4].parse().ok()?,
            clock[4..].parse().ok()?,
        ),
        _ => return None,
    };
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let seconds =
        days_from_civil(i64::from(year), month, day) * 86_400 + hour * 3600 + minute * 60 + second
            - offset;
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let rest = seconds.rem_euclid(86_400);
    if !(0..=9999).contains(&year) {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    ))
}

/// A UTCDateTime as a vCard TIMESTAMP. Fractional seconds have no vCard
/// form.
pub(super) fn utc_to_vcard(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let ok = value.len() == 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'Z'
        && [0..4, 5..7, 8..10, 11..13, 14..16, 17..19]
            .into_iter()
            .all(|range| bytes[range].iter().all(u8::is_ascii_digit));
    ok.then(|| {
        format!(
            "{}{}{}T{}{}{}Z",
            &value[..4],
            &value[5..7],
            &value[8..10],
            &value[11..13],
            &value[14..16],
            &value[17..19]
        )
    })
    .filter(|vcard| utc_from_vcard(vcard).as_deref() == Some(value))
}

/// An anniversary date (RFC 9555 section 2.2.2): a PartialDate unless
/// only a month or only a day is known, or a Timestamp.
pub(super) fn anniversary_date(value: &str) -> Option<Value> {
    let value = value.trim();
    if value.contains(['T', 't']) {
        return utc_from_vcard(value).map(|utc| json!({ "@type": "Timestamp", "utc": utc }));
    }
    let (year, month, day) = parse_date(value)?;
    if !valid_partial(year, month, day) {
        return None;
    }
    let mut date = Map::new();
    for (name, part) in [("year", year), ("month", month), ("day", day)] {
        if let Some(part) = part {
            date.insert(name.into(), part.into());
        }
    }
    Some(Value::Object(date))
}

/// The vCard form of an Anniversary date, if it is valid.
pub(super) fn anniversary_date_to_vcard(date: &Map<String, Value>) -> Option<String> {
    let is_timestamp = date.get("@type").and_then(Value::as_str) == Some("Timestamp");
    if is_timestamp {
        return utc_to_vcard(date.get("utc")?.as_str()?);
    }
    if date.get("@type").is_some_and(|kind| kind != "PartialDate") {
        return None;
    }
    let part = |name: &str| -> Option<Option<u32>> {
        match date.get(name) {
            None => Some(None),
            Some(value) => value.as_u64().and_then(|n| u32::try_from(n).ok()).map(Some),
        }
    };
    let (year, month, day) = (part("year")?, part("month")?, part("day")?);
    if !valid_partial(year, month, day) || year.is_some_and(|year| year > 9999) {
        return None;
    }
    Some(match (year, month, day) {
        (Some(year), None, None) => format!("{year:04}"),
        (Some(year), Some(month), None) => format!("{year:04}-{month:02}"),
        (Some(year), Some(month), Some(day)) => format!("{year:04}{month:02}{day:02}"),
        (None, Some(month), Some(day)) => format!("--{month:02}{day:02}"),
        _ => return None,
    })
}

/// A UTC-OFFSET as an IANA time zone name (RFC 9555 section 2.8.2): only
/// whole hours from -12 to +14 have one.
pub(super) fn offset_zone(value: &str) -> Option<String> {
    let seconds = parse_offset(value.trim()).filter(|_| value.trim() != "Z")?;
    if seconds % 3600 != 0 {
        return None;
    }
    let hours = seconds / 3600;
    match hours {
        0 => Some("Etc/UTC".into()),
        -12..=14 => Some(format!("Etc/GMT{:+}", -hours)),
        _ => None,
    }
}

/// The values of a TEXT list such as CATEGORIES or NICKNAME.
pub(super) fn text_list(value: &str) -> Vec<String> {
    split_escaped(value, ',')
        .into_iter()
        .map(unescape)
        .collect()
}

/// The components of a structured value, each a list of values.
pub(super) fn structured(value: &str) -> Vec<Vec<String>> {
    split_escaped(value, ';')
        .into_iter()
        .map(|component| {
            if component.is_empty() {
                Vec::new()
            } else {
                text_list(component)
            }
        })
        .collect()
}

/// The values of a parameter as jCard lists them (RFC 7095 section
/// 3.4): those of a list parameter such as TYPE one by one even when
/// written as one quoted value, and those of any other parameter as
/// written between its unquoted commas.
pub(super) fn param_values(param: &crate::jsconvert::line::Param) -> Vec<String> {
    if super::MULTI_VALUED_PARAMS.contains(&param.name.as_str()) {
        param.items().map(str::to_owned).collect()
    } else {
        param.values.clone()
    }
}

/// A jCard property (RFC 7095) for a vCard line that has no JSContact
/// form. Without a VALUE parameter its type is "unknown" and the value
/// stays as written (RFC 7095 section 5.1).
pub(super) fn jcard_property(line: &crate::jsconvert::line::Line) -> Value {
    let mut params = Map::new();
    if let Some(group) = &line.group {
        params.insert("group".into(), group.to_ascii_lowercase().into());
    }
    let mut value_type = None;
    for param in &line.params {
        if param.name == "VALUE" {
            value_type = Some(param.text().to_ascii_lowercase());
            continue;
        }
        let entry = params
            .entry(param.name.to_ascii_lowercase())
            .or_insert(Value::Array(Vec::new()));
        if let Value::Array(existing) = entry {
            existing.extend(param_values(param).into_iter().map(Value::String));
        }
    }
    for value in params.values_mut() {
        if let Value::Array(values) = value
            && values.len() == 1
        {
            *value = values.pop().unwrap_or(Value::Null);
        }
    }
    let mut prop = vec![
        Value::String(line.name.to_ascii_lowercase()),
        Value::Object(params),
    ];
    match value_type.as_deref() {
        None => {
            prop.push("unknown".into());
            prop.push(line.value.clone().into());
        }
        Some(kind) => {
            prop.push(kind.into());
            prop.extend(jcard_values(kind, &line.value));
        }
    }
    Value::Array(prop)
}

/// The jCard values of a typed vCard value.
fn jcard_values(kind: &str, value: &str) -> Vec<Value> {
    match kind {
        "text" => {
            let components = split_escaped(value, ';');
            if components.len() > 1 {
                return vec![Value::Array(
                    components
                        .into_iter()
                        .map(|component| {
                            let values = text_list(component);
                            if values.len() == 1 {
                                Value::String(values.into_iter().next().unwrap_or_default())
                            } else {
                                Value::Array(values.into_iter().map(Value::String).collect())
                            }
                        })
                        .collect(),
                )];
            }
            text_list(value).into_iter().map(Value::String).collect()
        }
        "boolean" => match value.trim().to_ascii_lowercase().as_str() {
            "true" => vec![true.into()],
            "false" => vec![false.into()],
            _ => vec![value.into()],
        },
        "integer" => split_escaped(value, ',')
            .into_iter()
            .map(|item| {
                item.trim()
                    .parse::<i64>()
                    .map(Value::from)
                    .unwrap_or_else(|_| item.into())
            })
            .collect(),
        "float" => split_escaped(value, ',')
            .into_iter()
            .map(|item| {
                item.trim()
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
                    .unwrap_or_else(|| item.into())
            })
            .collect(),
        "date" | "time" | "date-time" | "date-and-or-time" | "timestamp" => {
            split_escaped(value, ',')
                .into_iter()
                .map(|item| Value::String(extended_datetime(item.trim())))
                .collect()
        }
        "utc-offset" => vec![Value::String(extended_offset(value.trim()))],
        _ => vec![Value::String(value.to_owned())],
    }
}

/// The vCard line of a jCard property, or `None` if it is malformed.
pub(super) fn jcard_line(prop: &Value) -> Option<crate::jsconvert::line::Line> {
    let items = prop.as_array()?;
    let name = items.first()?.as_str()?.to_ascii_uppercase();
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let params = items.get(1)?.as_object()?;
    let kind = items.get(2)?.as_str()?.to_ascii_lowercase();
    let values = &items[3..];
    let mut line = crate::jsconvert::line::Line::new(&name, String::new());
    for (param, value) in params {
        if param.eq_ignore_ascii_case("group") {
            line.group = value
                .as_str()
                .filter(|group| {
                    !group.is_empty()
                        && group
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
                .map(str::to_owned);
            continue;
        }
        if param.eq_ignore_ascii_case("value") {
            continue;
        }
        let values: Vec<String> = match value {
            Value::Array(values) => values.iter().filter_map(scalar_text).collect(),
            value => scalar_text(value).into_iter().collect(),
        };
        if values.is_empty() {
            continue;
        }
        line.params.push(crate::jsconvert::line::Param {
            name: param.to_ascii_uppercase(),
            values,
        });
    }
    if kind == "unknown" {
        // The value as written. Some servers put it unescaped, so line
        // breaks must not end the line.
        let raw = |value: &Value| {
            scalar_text(value).map(|text| {
                text.replace("\r\n", "\n")
                    .replace('\r', "")
                    .replace('\n', "\\n")
            })
        };
        let mut parts = Vec::with_capacity(values.len());
        for value in values {
            parts.push(match value {
                Value::Array(components) => components
                    .iter()
                    .map(|component| match component {
                        Value::Array(list) => list
                            .iter()
                            .map(raw)
                            .collect::<Option<Vec<_>>>()
                            .map(|list| list.join(",")),
                        component => raw(component),
                    })
                    .collect::<Option<Vec<_>>>()?
                    .join(";"),
                value => raw(value)?,
            });
        }
        if parts.is_empty() {
            return None;
        }
        line.value = parts.join(",");
        return Some(line);
    }
    if !vcard_default_type(&name).is_some_and(|default| default == kind) {
        line.params.insert(
            0,
            crate::jsconvert::line::Param::new("VALUE", kind.to_ascii_uppercase()),
        );
    }
    let text = |value: &Value| -> Option<String> {
        Some(match kind.as_str() {
            "text" => crate::jsconvert::line::text(&scalar_text(value)?),
            "date" | "time" | "date-time" | "date-and-or-time" | "timestamp" => {
                basic_datetime(&scalar_text(value)?)
            }
            "utc-offset" => scalar_text(value)?.replace(':', ""),
            _ => scalar_text(value)?,
        })
    };
    let mut parts = Vec::with_capacity(values.len());
    for value in values {
        match value {
            Value::Array(components) => {
                let mut joined = Vec::with_capacity(components.len());
                for component in components {
                    match component {
                        Value::Array(list) => joined.push(
                            list.iter()
                                .map(&text)
                                .collect::<Option<Vec<_>>>()?
                                .join(","),
                        ),
                        component => joined.push(text(component)?),
                    }
                }
                parts.push(joined.join(";"));
            }
            value => parts.push(text(value)?),
        }
    }
    line.value = parts.join(",");
    // Only TEXT escapes line breaks; in any other value they would end
    // the line and start another property.
    (!line.value.contains(['\r', '\n'])).then_some(line)
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(if *flag { "TRUE" } else { "FALSE" }.into()),
        _ => None,
    }
}

/// The default value types of the properties jCard data may carry, so
/// that writing them back needs no VALUE parameter.
fn vcard_default_type(name: &str) -> Option<&'static str> {
    Some(match name {
        "FN" | "N" | "NICKNAME" | "GENDER" | "ORG" | "TITLE" | "ROLE" | "NOTE" | "CATEGORIES"
        | "PRODID" | "XML" | "KIND" | "VERSION" | "TEL" | "EMAIL" | "EXPERTISE" | "HOBBY"
        | "INTEREST" | "PRONOUNS" | "GRAMGENDER" | "BIRTHPLACE" | "DEATHPLACE" | "TZ" | "LABEL"
        | "ADR" => "text",
        "SOURCE" | "PHOTO" | "IMPP" | "GEO" | "LOGO" | "MEMBER" | "SOUND" | "URL" | "KEY"
        | "FBURL" | "CALADRURI" | "CALURI" | "ORG-DIRECTORY" | "CONTACT-URI" | "UID"
        | "SOCIALPROFILE" | "RELATED" => "uri",
        "BDAY" | "ANNIVERSARY" | "DEATHDATE" => "date-and-or-time",
        "REV" | "CREATED" => "timestamp",
        "LANG" | "LANGUAGE" => "language-tag",
        _ => return None,
    })
}

/// vCard basic date and time format to the extended format jCard uses
/// (RFC 7095 sections 3.5.3 to 3.5.7).
fn extended_datetime(value: &str) -> String {
    let (date, time) = match value.split_once(['T', 't']) {
        Some((date, time)) => (date, Some(time)),
        None if value.len() >= 2
            && value.as_bytes()[0].is_ascii_digit()
            && value.as_bytes()[1].is_ascii_digit()
            && value.len() <= 6
            && !value.contains('-') =>
        {
            // A time alone, as in TIME values.
            return extended_time(value);
        }
        None => (value, None),
    };
    let date = if let Some(rest) = date.strip_prefix("---") {
        format!("---{rest}")
    } else if let Some(rest) = date.strip_prefix("--") {
        if rest.len() == 4 && digits(rest) {
            format!("--{}-{}", &rest[..2], &rest[2..])
        } else {
            date.to_owned()
        }
    } else if date.len() == 8 && digits(date) {
        format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..])
    } else {
        date.to_owned()
    };
    match time {
        Some(time) => format!("{date}T{}", extended_time(time)),
        None => date,
    }
}

fn extended_time(time: &str) -> String {
    let zone_start = time
        .char_indices()
        .skip(1)
        .find(|(_, ch)| matches!(ch, 'Z' | 'z' | '+' | '-'))
        .map_or(time.len(), |(index, _)| index);
    let (clock, zone) = time.split_at(zone_start);
    let clock = if digits(clock) {
        clock
            .as_bytes()
            .chunks(2)
            .map(|pair| String::from_utf8_lossy(pair).into_owned())
            .collect::<Vec<_>>()
            .join(":")
    } else {
        clock.to_owned()
    };
    format!("{clock}{}", extended_offset(zone))
}

fn extended_offset(zone: &str) -> String {
    match zone.strip_prefix(['+', '-']) {
        Some(rest) if rest.len() == 4 && digits(rest) => {
            format!("{}:{}", &zone[..3], &zone[3..])
        }
        _ => zone.to_owned(),
    }
}

/// Whether `value` is ASCII digits only, so that byte offsets are
/// character boundaries.
fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

/// The extended format back to vCard's basic format. A year and month
/// keep their hyphen (RFC 6350 section 4.3.1).
fn basic_datetime(value: &str) -> String {
    let (date, time) = match value.split_once(['T', 't']) {
        Some((date, time)) => (date, Some(time)),
        None if value.contains(':') => return value.replace(':', ""),
        None => (value, None),
    };
    let date = if let Some(rest) = date.strip_prefix("---") {
        format!("---{rest}")
    } else if let Some(rest) = date.strip_prefix("--") {
        format!("--{}", rest.replace('-', ""))
    } else if date.len() == 10 {
        date.replace('-', "")
    } else {
        date.to_owned()
    };
    match time {
        Some(time) => format!("{date}T{}", time.replace(':', "")),
        None => date,
    }
}
