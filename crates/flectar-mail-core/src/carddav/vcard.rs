//! Small, defensive vCard 3.0/4.0 projection for the fields the contact UI owns.

use std::borrow::Cow;

use crate::contact_name;
use crate::error::Result;
use crate::jscontact::name;
use crate::models::{ContactName, ContactRecord, ContactValue};
use base64::Engine;
use sha2::{Digest, Sha256};

pub const MAX_VCARD_BYTES: usize = 2 * 1024 * 1024;

pub fn ensure_size(input: &str) -> Result<()> {
    if input.len() > MAX_VCARD_BYTES {
        return Err(super::err("vCard exceeds the 2 MiB safety limit"));
    }
    Ok(())
}

/// Sending requires one mailbox; importing a contact does not.
pub fn usable_email(value: &str) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_whitespace)
        && value.parse::<lettre::Address>().is_ok()
}

/// Whether an escaped "r" with `rest` after it is half of a line end that a
/// server wrote as `\r\n`. The rules know no such escape, only `\n` for a
/// line break (RFC 5545 section 3.3.11, RFC 6350 section 3.4). On its own an
/// escaped "r" stays a letter, as in a path whose backslashes a server left
/// unescaped.
pub(crate) fn escaped_line_end(rest: &str) -> bool {
    rest.starts_with("\\n") || rest.starts_with("\\N")
}

pub(crate) fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some('r') if escaped_line_end(chars.as_str()) => {}
                Some(ch) => out.push(ch),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn escape(value: &str) -> String {
    let capacity = value
        .chars()
        .map(|ch| match ch {
            '\\' | '\n' | ';' | ',' => 2,
            _ => ch.len_utf8(),
        })
        .sum();
    let mut escaped = String::with_capacity(capacity);
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => {}
            ';' => escaped.push_str("\\;"),
            ',' => escaped.push_str("\\,"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// CATEGORIES is a list; the editor shows it as comma-separated text.
fn categories(text: &str) -> String {
    text.split(',')
        .map(str::trim)
        .filter(|category| !category.is_empty())
        .map(escape)
        .collect::<Vec<_>>()
        .join(",")
}

/// The document with a name that has no parts in N's given name as well, for
/// address books whose other clients may show N and not FN. `None` for one
/// with parts, and when only an address or a number stands in for the name.
pub(crate) fn name_as_given(document: &str) -> Result<Option<String>> {
    let mut record = parse(document)?;
    record.clear_stand_in_name();
    let full = record.name.clone();
    match &mut record.details.name_parts {
        Some(parts) if parts.is_empty() && !full.is_empty() => parts.given = full,
        _ => return Ok(None),
    }
    update(document, &record).map(Some)
}

pub(crate) fn split_escaped(value: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut escaped = false;
    let mut start = 0;
    for (byte, ch) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == delimiter {
            parts.push(&value[start..byte]);
            start = byte + ch.len_utf8();
        }
    }
    parts.push(&value[start..]);
    parts
}

fn folded_len(line: &str) -> usize {
    let mut size = line.len() + 2;
    let mut column = 0;
    for ch in line.chars() {
        if column + ch.len_utf8() > 75 {
            size += 3; // CRLF and continuation space
            column = 1;
        }
        column += ch.len_utf8();
    }
    size
}

fn append_folded_line(output: &mut String, line: &str) {
    let mut column = 0;
    for ch in line.chars() {
        if column + ch.len_utf8() > 75 {
            output.push_str("\r\n ");
            column = 1;
        }
        output.push(ch);
        column += ch.len_utf8();
    }
    output.push_str("\r\n");
}

fn physical_lines(input: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(input);
    std::iter::from_fn(move || {
        let current = rest.take()?;
        if let Some(end) = current.find(['\r', '\n']) {
            let newline = current.as_bytes()[end];
            let tail = &current[end + 1..];
            rest = Some(if newline == b'\r' {
                tail.strip_prefix('\n').unwrap_or(tail)
            } else {
                tail
            });
            Some(&current[..end])
        } else {
            Some(current)
        }
    })
}

pub(crate) fn unfold(input: &str) -> Vec<Cow<'_, str>> {
    let mut lines: Vec<Cow<'_, str>> = Vec::new();
    for line in physical_lines(input) {
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().to_mut().push_str(&line[1..]);
        } else {
            lines.push(Cow::Borrowed(line));
        }
    }
    let mut joined = Vec::<Cow<'_, str>>::new();
    for line in lines {
        let continues_quoted_printable = joined.last().is_some_and(|previous| {
            previous.ends_with('=')
                && split_line(previous)
                    .is_some_and(|(head, _)| contains_ascii_case(head, "QUOTED-PRINTABLE"))
        });
        if continues_quoted_printable {
            joined.last_mut().unwrap().to_mut().pop();
            joined.last_mut().unwrap().to_mut().push_str(&line);
        } else {
            joined.push(line);
        }
    }
    joined
}

/// A content line's head and value. The value starts at the first colon
/// outside a quoted parameter value (RFC 6350 section 3.3), as in
/// `ADR;GEO="geo:12.3,45.6":...`; a line whose quote never closes splits
/// at its first colon.
fn split_line(line: &str) -> Option<(&str, &str)> {
    let mut quoted = false;
    let colon = line
        .bytes()
        .position(|byte| {
            if byte == b'"' {
                quoted = !quoted;
            }
            byte == b':' && !quoted
        })
        .or_else(|| line.find(':'))?;
    Some((&line[..colon], &line[colon + 1..]))
}

/// A head's property name and parameters, split at the semicolons outside
/// quoted parameter values.
fn head_parts(head: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut quoted) = (0, false);
    for (index, byte) in head.bytes().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b';' if !quoted => {
                parts.push(&head[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&head[start..]);
    parts
}

pub(super) fn contains_ascii_case(value: &str, needle: &str) -> bool {
    value
        .as_bytes()
        .windows(needle.len())
        .any(|candidate| candidate.eq_ignore_ascii_case(needle.as_bytes()))
}

pub(crate) fn decoded_value<'a>(head: &str, raw: &'a str) -> Cow<'a, str> {
    if !contains_ascii_case(head, "QUOTED-PRINTABLE") {
        return Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'='
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (
                (bytes[index + 1] as char).to_digit(16),
                (bytes[index + 2] as char).to_digit(16),
            )
        {
            decoded.push(((high << 4) | low) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let charset = head_parts(head).into_iter().find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.eq_ignore_ascii_case("CHARSET")
            .then(|| value.trim_matches('"'))
    });
    if let Some(encoding) =
        charset.and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
    {
        Cow::Owned(encoding.decode(&decoded).0.into_owned())
    } else {
        Cow::Owned(
            String::from_utf8(decoded)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
        )
    }
}

fn property_name(line: &str) -> Option<&str> {
    let (head, _) = split_line(line)?;
    Some(
        head.split(';')
            .next()
            .unwrap_or(head)
            .rsplit('.')
            .next()
            .unwrap_or(head),
    )
}

pub(crate) fn render(lines: Vec<Cow<'_, str>>) -> String {
    if lines.is_empty() {
        return "\r\n".into();
    }
    let mut output = String::with_capacity(lines.iter().map(|line| folded_len(line)).sum());
    for line in lines {
        append_folded_line(&mut output, &line);
    }
    output
}

fn value_head(name: &str, value: &ContactValue, version3: bool) -> String {
    let mut head = name.to_owned();
    let mut label = value.label.clone();
    if version3
        && value.preference == 1
        && !label.split(',').any(|p| p.eq_ignore_ascii_case("PREF"))
    {
        if !label.is_empty() {
            label.push(',');
        }
        label.push_str("PREF");
    }
    if !label.is_empty() {
        head.push_str(&format!(";TYPE={label}"));
    }
    if !version3 && value.preference < 100 {
        head.push_str(&format!(";PREF={}", value.preference));
    }
    head
}

fn serialized_lines(record: &ContactRecord, uid: &str, version: &str) -> Vec<Cow<'static, str>> {
    let display_name = [&record.name, &record.email, &record.phone]
        .into_iter()
        .find(|value| !value.trim().is_empty())
        .map_or("", |value| value.trim());
    let mut lines = vec![
        "BEGIN:VCARD".into(),
        format!("VERSION:{version}").into(),
        format!("UID:{}", escape(uid)).into(),
        format!("FN:{}", escape(display_name)).into(),
        // N is mandatory in vCard 3.0, and empty for a name without parts.
        format!(
            "N:{}",
            name::value(
                record
                    .details
                    .name_parts
                    .as_ref()
                    .unwrap_or(&Default::default())
            )
        )
        .into(),
    ];
    for (name, values) in [
        ("EMAIL", &record.details.emails),
        ("TEL", &record.details.phones),
    ] {
        for value in values.iter().filter(|value| !value.value.trim().is_empty()) {
            lines.push(
                format!(
                    "{}:{}",
                    value_head(name, value, version == "3.0"),
                    escape(value.value.trim())
                )
                .into(),
            );
        }
    }
    for (name, value) in [
        ("ORG", &record.company),
        ("TITLE", &record.job_title),
        ("URL", &record.website),
        ("BDAY", &record.birthday),
        ("NOTE", &record.notes),
    ] {
        if !value.trim().is_empty() {
            lines.push(format!("{name}:{}", escape(value.trim())).into());
        }
    }
    let tags = categories(&record.tags);
    if !tags.is_empty() {
        lines.push(format!("CATEGORIES:{tags}").into());
    }
    if !record.postal_address.trim().is_empty() {
        lines.push(format!("ADR:;;{};;;;", escape(record.postal_address.trim())).into());
    }
    lines.push("END:VCARD".into());
    lines
}

fn name_in(lines: &[Cow<'_, str>]) -> ContactName {
    name::line_of(lines)
        .map(|index| name::read(&lines[index]))
        .unwrap_or_default()
}

/// The parts of the name of a card.
pub fn name_parts(input: &str) -> ContactName {
    name_in(&unfold(input))
}

pub fn parse(input: &str) -> Result<ContactRecord> {
    ensure_size(input)?;
    let lines = unfold(input);
    if lines
        .iter()
        .filter(|line| line.eq_ignore_ascii_case("BEGIN:VCARD"))
        .count()
        != 1
        || lines
            .iter()
            .filter(|line| line.eq_ignore_ascii_case("END:VCARD"))
            .count()
            != 1
    {
        return Err(super::err("resource is not a vCard"));
    }
    let version = lines.iter().find_map(|line| {
        let (head, value) = split_line(line)?;
        head.eq_ignore_ascii_case("VERSION").then(|| value.trim())
    });
    if !matches!(version, Some("3.0" | "4.0")) {
        return Err(super::err("vCard has no supported VERSION"));
    }
    let has_uid = lines
        .iter()
        .any(|line| uid_property(line).is_some_and(|(_, value)| !value.trim().is_empty()));
    // FN may be empty: RFC 6350 requires the property, not a value, and a
    // JSContact card without a name converts to an empty one (RFC 9555
    // section 3.1).
    let has_fn = lines
        .iter()
        .any(|line| property_name(line).is_some_and(|name| name.eq_ignore_ascii_case("FN")));
    if !has_uid || !has_fn {
        return Err(super::err("vCard is missing its required UID or FN"));
    }
    let mut record = ContactRecord {
        details: Default::default(),
        id: 0,
        name: String::new(),
        email: String::new(),
        phone: String::new(),
        company: String::new(),
        job_title: String::new(),
        website: String::new(),
        birthday: String::new(),
        postal_address: String::new(),
        notes: String::new(),
        tags: String::new(),
        is_favorite: false,
        interactions: 0,
        last_interacted: None,
        account_ids: Vec::new(),
        is_managed: true,
    };
    record.details.name_parts = Some(name_in(&lines));
    for line in lines {
        let Some((head, raw)) = split_line(&line) else {
            continue;
        };
        let name = head
            .split(';')
            .next()
            .unwrap_or(head)
            .rsplit('.')
            .next()
            .unwrap_or(head);
        let Some(name) = [
            "FN",
            "N",
            "ORG",
            "TITLE",
            "URL",
            "BDAY",
            "ADR",
            "NOTE",
            "CATEGORIES",
        ]
        .into_iter()
        .find(|candidate| name.eq_ignore_ascii_case(candidate)) else {
            continue;
        };
        if (name == "N" && !record.name.is_empty()) || (name == "URL" && !record.website.is_empty())
        {
            continue;
        }
        let decoded = decoded_value(head, raw);
        let value = if matches!(name, "N" | "ORG" | "ADR") {
            String::new()
        } else {
            unescape(&decoded).trim().to_owned()
        };
        match name {
            "FN" => record.name = value,
            "N" if record.name.is_empty() => {
                let parts = split_escaped(decoded.trim(), ';');
                for part in [
                    parts.get(1).copied().unwrap_or(""),
                    parts.first().copied().unwrap_or(""),
                ]
                .into_iter()
                .filter(|value| !value.is_empty())
                {
                    if !record.name.is_empty() {
                        record.name.push(' ');
                    }
                    record.name.push_str(&unescape(part));
                }
            }
            "ORG" => {
                record.company = split_escaped(decoded.trim(), ';')
                    .first()
                    .map(|value| unescape(value).trim().to_owned())
                    .unwrap_or_default()
            }
            "TITLE" => record.job_title = value,
            "URL" if record.website.is_empty() => record.website = value,
            "BDAY" => record.birthday = value,
            // The last address shows. An ADR without one, such as a GEO
            // parameter alone, leaves the one before it.
            "ADR" => {
                let address = crate::jscontact::address_text(&line);
                if !address.is_empty() {
                    record.postal_address = address;
                }
            }
            "NOTE" => record.notes = value,
            "CATEGORIES" => {
                record.tags = split_escaped(decoded.trim(), ',')
                    .into_iter()
                    .map(|category| unescape(category).trim().to_owned())
                    .filter(|category| !category.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
            _ => {}
        }
    }
    record.details.emails = values(input, "EMAIL");
    record.details.phones = values(input, "TEL");
    record.refresh_primary_values();
    // A card without a name shows its address or else its number, as the
    // editor names one (contact_entries::save).
    if record.name.is_empty() {
        record.name = [&record.email, &record.phone]
            .into_iter()
            .find(|value| !value.is_empty())
            .cloned()
            .unwrap_or_default();
    }
    Ok(record)
}

/// A vCard document and the record parsed from it. The record's value keys
/// refer to lines of this exact document.
#[derive(Debug, Clone)]
pub struct Card {
    document: String,
    record: ContactRecord,
}

impl Card {
    pub fn parse(document: impl Into<String>) -> Result<Self> {
        let document = document.into();
        let record = parse(&document)?;
        Ok(Self { document, record })
    }

    pub fn document(&self) -> &str {
        &self.document
    }

    pub fn record(&self) -> &ContactRecord {
        &self.record
    }
}

pub fn serialize(record: &ContactRecord, uid: &str) -> String {
    // vCard 3.0 is CardDAV's mandatory baseline. A collection may advertise
    // v4 support, but new objects must remain interoperable when it does not.
    render(serialized_lines(record, uid, "3.0"))
}

pub fn new_uid() -> String {
    let mut bytes = rand::random::<[u8; 16]>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "urn:uuid:{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// The head and value of a UID, including one with a group or parameters.
pub(super) fn uid_property(line: &str) -> Option<(&str, &str)> {
    if !property_name(line)?.eq_ignore_ascii_case("UID") {
        return None;
    }
    split_line(line)
}

/// The document's UID, which also names a new resource on the server. One
/// that isn't a URI comes with VALUE=TEXT (RFC 6350 section 6.7.6).
pub fn uid(input: &str) -> Option<String> {
    unfold(input).iter().find_map(|line| {
        let (head, value) = uid_property(line)?;
        Some(unescape(decoded_value(head, value).trim())).filter(|uid| !uid.is_empty())
    })
}

/// Whether two documents contain the same properties in the same order,
/// ignoring line folding.
pub fn equivalent(a: &str, b: &str) -> bool {
    unfold(a)
        .into_iter()
        .filter(|l| !l.is_empty())
        .eq(unfold(b).into_iter().filter(|l| !l.is_empty()))
}

/// Every non-empty occurrence of a repeated property, keyed by its line.
pub fn values(input: &str, name: &str) -> Vec<ContactValue> {
    unfold(input)
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            if !property_name(line)?.eq_ignore_ascii_case(name) {
                return None;
            }
            let (head, raw) = split_line(line)?;
            let mut value = unescape(&decoded_value(head, raw)).trim().to_owned();
            // A number written as a tel: URI (RFC 6350 section 6.4.1) shows
            // as the number.
            if name.eq_ignore_ascii_case("TEL")
                && value
                    .get(..4)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("tel:"))
            {
                value = value[4..].trim().to_owned();
            }
            if value.is_empty() {
                return None;
            }
            // vCard 3.0 writers may repeat TYPE, e.g. TYPE=WORK;TYPE=PREF.
            let label = head_parts(head)
                .into_iter()
                .filter_map(|p| p.split_once('='))
                .filter(|(key, _)| key.eq_ignore_ascii_case("TYPE"))
                .map(|(_, value)| value.trim_matches('"'))
                .collect::<Vec<_>>()
                .join(",");
            let preference = head_parts(head)
                .into_iter()
                .filter_map(|p| p.split_once('='))
                .find(|(key, _)| key.eq_ignore_ascii_case("PREF"))
                .and_then(|(_, value)| value.parse().ok())
                .unwrap_or(
                    if label.split(',').any(|t| t.eq_ignore_ascii_case("PREF")) {
                        1
                    } else {
                        100
                    },
                );
            Some(ContactValue {
                key: index.to_string(),
                value,
                label: label
                    .split(',')
                    .filter(|p| !p.eq_ignore_ascii_case("PREF"))
                    .collect::<Vec<_>>()
                    .join(","),
                preference,
            })
        })
        .collect()
}

/// Content hash identifying an embedded photo in storage.
pub fn photo_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Decode embedded photographs only. URI properties remain in the document.
/// A bad/oversized photo does not invalidate the contact.
pub fn photo(input: &str) -> Option<Vec<u8>> {
    const MAX_PHOTO_BYTES: usize = 1024 * 1024;
    for line in unfold(input) {
        if !property_name(&line).is_some_and(|name| name.eq_ignore_ascii_case("PHOTO")) {
            continue;
        }
        let (head, raw) = split_line(&line)?;
        let encoded = if raw
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
        {
            let (metadata, data) = raw.split_once(',')?;
            if !metadata.to_ascii_lowercase().starts_with("data:image/")
                || !metadata.to_ascii_lowercase().ends_with(";base64")
            {
                continue;
            }
            data
        } else if head_parts(head).into_iter().any(|p| {
            p.eq_ignore_ascii_case("ENCODING=b") || p.eq_ignore_ascii_case("ENCODING=BASE64")
        }) {
            raw
        } else {
            continue;
        };
        if encoded.len() > MAX_PHOTO_BYTES * 4 / 3 + 4 {
            continue;
        }
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded)
            && bytes.len() <= MAX_PHOTO_BYTES
        {
            return Some(bytes);
        }
    }
    None
}

fn param_name(parameter: &str) -> &str {
    parameter
        .split_once('=')
        .map_or(parameter, |(name, _)| name)
        .trim()
}

/// Whether a parameter describes the value it came with rather than its
/// property, so that an edit replacing the value drops it: the value is
/// UTF-8 text now, not in a legacy transfer encoding or charset, and typed
/// rather than derived from other properties (DERIVED, RFC 9554 section
/// 4.4). JSCOMPS orders the old value's components (RFC 9555 section
/// 3.3.1), LABEL is the old address as text (RFC 9554 section 4.5), and
/// SORT-AS is how the old value sorts (RFC 6350 section 5.9).
fn describes_value(parameter: &str) -> bool {
    let name = param_name(parameter);
    [
        "ENCODING", "CHARSET", "DERIVED", "JSCOMPS", "LABEL", "SORT-AS",
    ]
    .iter()
    .any(|known| name.eq_ignore_ascii_case(known))
        || (!parameter.contains('=') && name.eq_ignore_ascii_case("QUOTED-PRINTABLE"))
}

/// A line's head for an edited value that replaces its own. DERIVED stays
/// when the new value is still what the other properties give: RFC 9554
/// section 4.4 has clients edit those rather than the derived one.
fn edited_head(head: &str, still_derived: bool) -> String {
    let mut parts = head_parts(head).into_iter();
    let property = parts.next().unwrap_or_default();
    std::iter::once(property)
        .chain(parts.filter(|part| {
            !describes_value(part)
                || (still_derived && param_name(part).eq_ignore_ascii_case("DERIVED"))
        }))
        .collect::<Vec<_>>()
        .join(";")
}

/// Change only edited properties. Untouched structured values, parameters,
/// extension properties, and photos survive the round trip, and so do the
/// JSPROP lines of untouched properties. The full name and each part of the
/// name are properties of their own here, and a record that doesn't say what
/// the parts are leaves them alone.
pub fn update(existing: &str, record: &ContactRecord) -> Result<String> {
    let before = parse(existing)?;
    let mut lines: Vec<String> = unfold(existing)
        .into_iter()
        .map(|s| s.into_owned())
        .collect();
    let version3 = lines.iter().any(|l| l.eq_ignore_ascii_case("VERSION:3.0"));
    let name_line = name::line_of(&lines);
    let edited_name = record
        .details
        .name_parts
        .as_ref()
        .filter(|parts| before.details.name_parts.as_ref() != Some(*parts))
        .map(|parts| match name_line {
            Some(index) => name::edit(&lines[index], parts),
            None => (!parts.is_empty()).then(|| format!("N:{}", name::value(parts))),
        })
        .unwrap_or_default();
    // Work with original occurrence indexes until every replacement is applied.
    let mut replacements = std::collections::HashMap::<usize, Option<String>>::new();
    let mut additions = Vec::new();
    for (name, old, new) in [
        ("FN", &before.name, &record.name),
        ("ORG", &before.company, &record.company),
        ("TITLE", &before.job_title, &record.job_title),
        ("URL", &before.website, &record.website),
        ("BDAY", &before.birthday, &record.birthday),
        ("ADR", &before.postal_address, &record.postal_address),
        ("NOTE", &before.notes, &record.notes),
        ("CATEGORIES", &before.tags, &record.tags),
    ] {
        if old == new {
            continue;
        }
        let candidates: Vec<_> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| property_name(line).is_some_and(|n| n.eq_ignore_ascii_case(name)))
            // The ADR that parse shows.
            .filter(|(_, line)| name != "ADR" || !crate::jscontact::address_text(line).is_empty())
            .collect();
        let selected = if name == "URL" {
            candidates.first().copied()
        } else {
            candidates.last().copied()
        };
        let value = if name == "ADR" {
            format!(";;{};;;;", escape(new))
        } else if name == "CATEGORIES" {
            categories(new)
        } else if name == "ORG" {
            let tail = selected
                .and_then(|(_, line)| split_line(line))
                .map(|(_, v)| {
                    split_escaped(v, ';')
                        .into_iter()
                        .skip(1)
                        .collect::<Vec<_>>()
                        .join(";")
                });
            match tail.filter(|s| !s.is_empty()) {
                Some(tail) => format!("{};{tail}", escape(new)),
                None => escape(new),
            }
        } else {
            escape(new)
        };
        if let Some((index, line)) = selected {
            let head = split_line(line).map_or(name, |(head, _)| head);
            // One put together in another way that only followed its parts
            // wasn't typed by anyone either.
            let followed = || match (&before.details.name_parts, &record.details.name_parts) {
                (Some(old), Some(parts)) => {
                    contact_name::follow(&before.name, old, parts) == record.name
                }
                _ => false,
            };
            let derived = name == "FN"
                && contains_ascii_case(head, "DERIVED")
                && (edited_name
                    .as_deref()
                    .or(name_line.map(|index| lines[index].as_str()))
                    .and_then(name::derived)
                    .is_some_and(|derived| derived == *new)
                    || followed());
            let head = edited_head(head, derived);
            replacements.insert(
                index,
                (!new.is_empty() || name == "FN").then(|| format!("{head}:{value}")),
            );
        } else if !new.is_empty() {
            additions.push(format!("{name}:{value}"));
        }
    }
    for (name, old, new) in [
        ("EMAIL", &before.details.emails, &record.details.emails),
        ("TEL", &before.details.phones, &record.details.phones),
    ] {
        if old == new {
            continue;
        }
        for previous in old {
            let Ok(index) = previous.key.parse::<usize>() else {
                continue;
            };
            if let Some(next) = new.iter().find(|v| v.key == previous.key) {
                if next != previous {
                    let Some((head, _)) = split_line(&lines[index]) else {
                        continue;
                    };
                    let mut parts = head_parts(head).into_iter();
                    let property = parts.next().unwrap_or(name);
                    // An edited number is text, which TEL may be (RFC 6350
                    // section 6.4.1), so a VALUE=uri of the old one goes.
                    let extra = parts
                        .filter(|p| {
                            !describes_value(p)
                                && !(p.contains('=')
                                    && ["TYPE", "PREF"]
                                        .iter()
                                        .any(|key| param_name(p).eq_ignore_ascii_case(key)))
                                && !(name == "TEL" && param_name(p).eq_ignore_ascii_case("VALUE"))
                        })
                        .collect::<Vec<_>>();
                    let mut head = value_head(property, next, version3);
                    for p in extra {
                        head.push(';');
                        head.push_str(p);
                    }
                    replacements.insert(
                        index,
                        (!next.value.is_empty()).then(|| format!("{head}:{}", escape(&next.value))),
                    );
                }
            } else {
                replacements.insert(index, None);
            }
        }
        for next in new.iter().filter(|v| v.key.is_empty()) {
            if !next.value.is_empty() {
                additions.push(format!(
                    "{}:{}",
                    value_head(name, next, version3),
                    escape(&next.value)
                ));
            }
        }
    }
    if let Some(line) = edited_name {
        match name_line {
            Some(index) => {
                replacements.insert(index, Some(line));
            }
            None => additions.push(line),
        }
    }
    // A JSPROP line patches the card its vCard converts to (RFC 9555
    // section 3.2.1). One that patches a property this edit rewrote or
    // removed would undo the edit, or else stop every JSPROP line from
    // applying, as they all patch together.
    let rewritten = replacements
        .keys()
        .filter_map(|&index| crate::jscontact::converted_path(&lines[index]))
        .collect::<Vec<_>>();
    let rewrites = |pointer: &[String]| {
        rewritten
            .iter()
            .any(|path| pointer.starts_with(path) || (pointer == ["name"] && path[0] == "name"))
    };
    let renamed = replacements
        .keys()
        .any(|&index| Some(index) == name_line && replacements[&index].is_some());
    let mut name_dropped = false;
    let mut output = Vec::new();
    for (index, line) in lines.drain(..).enumerate() {
        // Rendering ends every line itself; a trailing empty line would add a
        // blank line on each edit.
        if line.is_empty() {
            continue;
        }
        if let Some(pointer) = crate::jscontact::jsprop_pointer(&line)
            && rewrites(&pointer)
        {
            name_dropped |= pointer[0] == "name";
            continue;
        }
        if line.eq_ignore_ascii_case("END:VCARD") {
            output.extend(additions.drain(..).map(Cow::Owned));
        }
        match replacements.remove(&index) {
            Some(Some(line)) => output.push(Cow::Owned(line)),
            Some(None) => {}
            None => output.push(Cow::Owned(line)),
        }
    }
    let document = render(output);
    if !(renamed && name_dropped) {
        return Ok(document);
    }
    // What the parts of the name that stay hold besides N, such as how they
    // sound.
    let kept = name::kept(existing, &document);
    let mut lines = unfold(&document);
    let end = lines
        .iter()
        .position(|line| line.eq_ignore_ascii_case("END:VCARD"))
        .unwrap_or(lines.len());
    lines.splice(end..end, kept.into_iter().map(Cow::Owned));
    lines.retain(|line| !line.is_empty());
    Ok(render(lines))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_folded_vcard_and_prefers_preferred_email() {
        let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ada\r\nFN:Ada \r\n Lovelace\r\nEMAIL;TYPE=WORK:other@example.test\r\nEMAIL;PREF=1:ADA@example.test\r\nORG:Analytical Engines;Research\r\nADR:;;12 St James Sq;London;;;UK\r\nNOTE:Line one\\nLine two\r\nEND:VCARD\r\n";
        let parsed = parse(card).unwrap();
        assert_eq!(parsed.name, "Ada Lovelace");
        assert_eq!(parsed.email, "ada@example.test");
        assert_eq!(parsed.company, "Analytical Engines");
        assert!(parsed.postal_address.contains("London"));
    }

    #[test]
    fn escaped_line_ends_leave_no_stray_r() {
        let notes = |note: &str| {
            let card = format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ada\r\nFN:Ada\r\nNOTE:{note}\r\nEND:VCARD\r\n"
            );
            parse(&card).unwrap().notes
        };
        assert_eq!(
            notes(r"Door code 1234\r\n\r\nRing twice\r\NThen wait"),
            "Door code 1234\n\nRing twice\nThen wait"
        );
        // On its own it stays a letter, and an escaped backslash stays text.
        assert_eq!(notes(r"C:\reports"), "C:reports");
        assert_eq!(notes(r"Ends in \\r\\n"), r"Ends in \r\n");
    }

    #[test]
    fn serialized_card_round_trips_supported_fields() {
        let mut record =
            parse("BEGIN:VCARD\nVERSION:4.0\nUID:alice\nFN:Alice\nEMAIL:a@example.test\nEND:VCARD")
                .unwrap();
        record.notes = "one, two\nthree".into();
        let reparsed = parse(&serialize(&record, "contact-1@example.test")).unwrap();
        assert!(serialize(&record, "contact-1@example.test").contains("VERSION:3.0"));
        assert_eq!(reparsed.email, record.email);
        assert_eq!(reparsed.notes, record.notes);
    }

    #[test]
    fn structured_escapes_and_long_utf8_lines_round_trip() {
        let mut record =
            parse("BEGIN:VCARD\nVERSION:4.0\nUID:alice\nFN:Alice\nEMAIL:a@example.test\nEND:VCARD")
                .unwrap();
        record.company = "Research; Development".into();
        record.notes = "Résumé notes, ".repeat(12);
        let encoded = serialize(&record, "contact-2@example.test");
        assert!(encoded.contains("\r\n "));
        let reparsed = parse(&encoded).unwrap();
        assert_eq!(reparsed.company, record.company);
        assert_eq!(reparsed.notes, record.notes.trim());
    }

    #[test]
    fn update_preserves_unmodeled_and_additional_properties() {
        let original = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:server-id\r\nFN:Alice\r\nEMAIL;TYPE=PREF:old@example.test\r\nEMAIL;TYPE=HOME:other@example.test\r\nTEL;TYPE=CELL:111\r\nTEL;TYPE=HOME:222\r\nPHOTO;ENCODING=b:AAAB\r\nX-AB-LABEL:Friend\r\nEND:VCARD\r\n";
        let mut record = parse(original).unwrap();
        record.details.emails[0].value = "new@example.test".into();
        record.details.phones[0].value = "333".into();
        let encoded = update(original, &record).unwrap();
        assert!(encoded.contains("VERSION:3.0"));
        assert!(encoded.contains("UID:server-id"));
        assert!(encoded.contains("EMAIL;TYPE=PREF:new@example.test"));
        assert!(encoded.contains("EMAIL;TYPE=HOME:other@example.test"));
        assert!(encoded.contains("TEL;TYPE=CELL:333"));
        assert!(encoded.contains("TEL;TYPE=HOME:222"));
        assert!(encoded.contains("PHOTO;ENCODING=b:AAAB"));
        assert!(encoded.contains("X-AB-LABEL:Friend"));
    }

    #[test]
    fn edits_drop_the_jsprop_lines_of_what_they_rewrite() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:ada\r\nFN:Ada\r\nN:;Ada;;;\r\nEMAIL;PROP-ID=e1:ada@example.test\r\nEMAIL;PROP-ID=e2:old@example.test\r\nJSPROP;JSPTR=\"emails/e1/example.com:origin\":\"manual\"\r\nJSPROP;JSPTR=\"emails/e2/example.com:origin\":\"import\"\r\nJSPROP;JSPTR=\"name/example.com:script\":\"latin\"\r\nJSPROP;JSPTR=\"example.com:tier\":1\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        // Removing an address takes its JSPROP lines along, which would
        // otherwise patch an address that is gone and keep every JSPROP
        // line from applying.
        record.details.emails.truncate(1);
        let removed = update(card, &record).unwrap();
        assert!(!removed.contains("emails/e2"));
        assert!(removed.contains("JSPROP;JSPTR=\"emails/e1/example.com:origin\":\"manual\""));
        assert!(removed.contains("JSPROP;JSPTR=\"name/example.com:script\":\"latin\""));
        let converted = crate::jscontact::from_vcard(&removed).unwrap();
        assert_eq!(converted["example.com:tier"], 1);
        assert_eq!(converted["emails"]["e1"]["example.com:origin"], "manual");
        assert!(converted.get("vCardProps").is_none());

        // A rewritten address keeps none of what patched its old value.
        let mut record = parse(&removed).unwrap();
        record.details.emails[0].value = "ada@example.org".into();
        record.name = "Ada King".into();
        let renamed = update(&removed, &record).unwrap();
        assert!(renamed.contains("FN:Ada King\r\nN:;Ada;;;\r\n"));
        assert!(renamed.contains("name/example.com"));
        record.details.name_parts.as_mut().unwrap().surname = "King".into();
        let rewritten = update(&removed, &record).unwrap();
        assert!(!rewritten.contains("emails/e1"));
        assert!(rewritten.contains("JSPROP;JSPTR=\"name/example.com:script\":\"latin\""));
        assert!(rewritten.contains("EMAIL;PROP-ID=e1:ada@example.org"));
        assert!(rewritten.contains("JSPROP;JSPTR=\"example.com:tier\":1"));
    }

    #[test]
    fn repeated_type_parameters_keep_every_label_and_preference() {
        let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:p\r\nFN:P\r\nEMAIL;TYPE=INTERNET;TYPE=WORK;TYPE=PREF:work@example.test\r\nEMAIL;TYPE=HOME:home@example.test\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        assert_eq!(record.email, "work@example.test");
        assert_eq!(record.details.emails[0].label, "INTERNET,WORK");
        assert_eq!(record.details.emails[0].preference, 1);
        record.details.emails[0].value = "new@example.test".into();
        let updated = update(card, &record).unwrap();
        assert!(updated.contains("EMAIL;TYPE=INTERNET,WORK,PREF:new@example.test\r\n"));
        assert!(updated.contains("EMAIL;TYPE=HOME:home@example.test\r\n"));
    }

    #[test]
    fn renames_categories_and_repeated_edits_keep_the_document_clean() {
        let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:p\r\nFN:Ada Lovelace\r\nN:Lovelace;Ada;;;\r\nCATEGORIES:Friends,Work\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        assert_eq!(record.tags, "Friends, Work");
        record.notes = "Edited".into();
        let edited = update(card, &record).unwrap();
        assert!(edited.contains("N:Lovelace;Ada;;;\r\nCATEGORIES:Friends,Work\r\n"));
        assert!(edited.ends_with("END:VCARD\r\n"));
        assert!(update(&edited, &parse(&edited).unwrap()).unwrap() == edited);
        record.name = "Ada King".into();
        record.tags = "Friends, Family".into();
        let renamed = update(card, &record).unwrap();
        // The full name and its parts are properties of their own.
        assert!(renamed.contains("FN:Ada King\r\nN:Lovelace;Ada;;;\r\n"));
        assert!(renamed.contains("CATEGORIES:Friends,Family\r\n"));
        record.details.name_parts.as_mut().unwrap().surname = "King".into();
        let renamed = update(card, &record).unwrap();
        assert!(renamed.contains("FN:Ada King\r\nN:King;Ada;;;\r\n"));
        assert!(serialize(&record, "new").contains("FN:Ada King\r\nN:King;Ada;;;\r\n"));
        // A name without parts gets none of its own accord.
        record.details.name_parts = Some(ContactName::default());
        let whole = serialize(&record, "new");
        assert!(whole.contains("FN:Ada King\r\nN:;;;;\r\n"));
        assert_eq!(
            name_as_given(&whole).unwrap(),
            Some(whole.replace("N:;;;;", "N:;Ada King;;;"))
        );
        assert_eq!(name_as_given(&renamed).unwrap(), None);
        record.details.name_parts = None;
        assert_eq!(
            parse(&update(card, &record).unwrap())
                .unwrap()
                .details
                .name_parts,
            parse(card).unwrap().details.name_parts
        );
    }

    #[test]
    fn a_name_edit_writes_the_changed_parts_and_adds_a_missing_n() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN:Dr. Ana García López\r\nN;ALTID=1;LANGUAGE=es:García,López;Ana;María;Dr.;;López;\r\nN;ALTID=1;PHONETIC=ipa:x;y;;;\r\nX-PHONETIC-FIRST-NAME:Ana\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        let parts = record.details.name_parts.as_mut().unwrap();
        assert_eq!(
            (parts.surname.as_str(), parts.second_surname.as_str()),
            ("García", "López")
        );
        parts.given = "Eva".into();
        record.name = "Dr. Eva García López".into();
        assert_eq!(
            update(card, &record).unwrap(),
            card.replace("FN:Dr. Ana", "FN:Dr. Eva")
                .replace(";Ana;María", ";Eva;María")
        );

        let bare = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN:Ada King\r\nEND:VCARD\r\n";
        let mut record = parse(bare).unwrap();
        assert_eq!(record.details.name_parts, Some(ContactName::default()));
        assert_eq!(update(bare, &record).unwrap(), bare);
        let parts = record.details.name_parts.as_mut().unwrap();
        parts.given = "Ada".into();
        parts.surname = "King".into();
        assert_eq!(
            update(bare, &record).unwrap(),
            bare.replace("END:", "N:King;Ada;;;\r\nEND:")
        );
    }

    #[test]
    fn a_new_card_without_a_name_has_no_name_parts_either() {
        let mut record =
            parse("BEGIN:VCARD\nVERSION:4.0\nUID:p\nFN:\nEMAIL:ada@example.test\nEND:VCARD")
                .unwrap();
        assert_eq!(record.name, "ada@example.test");
        assert!(serialize(&record, "new").contains("N:;;;;\r\n"));
        let stand_in = serialize(&record, "new");
        assert_eq!(name_as_given(&stand_in).unwrap(), None);
        record.name = "Ada".into();
        assert!(serialize(&record, "new").contains("FN:Ada\r\nN:;;;;\r\n"));
    }

    #[test]
    fn a_derived_name_that_follows_its_parts_stays_derived() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN;DERIVED=TRUE:Ada Lovelace Jr.\r\nN:Lovelace;Ada;;;Jr.\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        record.details.name_parts.as_mut().unwrap().surname = "King".into();
        record.name = "Ada King Jr.".into();
        let edited = update(card, &record).unwrap();
        assert!(
            edited.contains("FN;DERIVED=TRUE:Ada King Jr.\r\n"),
            "{edited}"
        );
        record.name = "Ada, Countess of Lovelace".into();
        let typed = update(card, &record).unwrap();
        assert!(
            typed.contains("FN:Ada\\, Countess of Lovelace\r\n"),
            "{typed}"
        );
    }

    #[test]
    fn uid_is_read_from_the_unfolded_document() {
        let card =
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:0123-\r\n 4567\r\nFN:A\r\nEND:VCARD\r\n";
        assert_eq!(uid(card).as_deref(), Some("urn:uuid:0123-4567"));
        assert_eq!(uid("BEGIN:VCARD\r\nFN:A\r\nEND:VCARD\r\n"), None);
    }

    #[test]
    fn generated_uid_is_an_rfc_4122_version_4_urn() {
        let uid = new_uid();
        assert_eq!(uid.len(), 45);
        assert!(uid.starts_with("urn:uuid:"));
        assert_eq!(&uid[23..24], "4");
        assert!(matches!(&uid[28..29], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn parses_vcard3_quoted_printable_and_escaped_structured_name() {
        let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:andre\r\nFN;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:Andr=E9 Doe\\;Sr.\r\nN;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:Doe\\;Sr.;Andr=E9\r\nEMAIL:andre@example.test\r\nNOTE;ENCODING=QUOTED-PRINTABLE:Line=20one=\r\n=0ALine=20two\r\nEND:VCARD\r\n";
        let parsed = parse(card).unwrap();
        assert_eq!(parsed.name, "André Doe;Sr.");
        assert_eq!(parsed.notes, "Line one\nLine two");
    }

    #[test]
    fn rejects_multiple_cards_and_missing_required_properties() {
        assert!(parse("BEGIN:VCARD\nVERSION:3.0\nFN:A\nEMAIL:a@example.test\nEND:VCARD").is_err());
        assert!(
            parse("BEGIN:VCARD\nVERSION:2.1\nUID:a\nFN:A\nEMAIL:a@example.test\nEND:VCARD")
                .is_err()
        );
        assert!(parse("BEGIN:VCARD\nVERSION:3.0\nUID:a\nFN:A\nEMAIL:a@example.test\nEND:VCARD\nBEGIN:VCARD\nVERSION:3.0\nUID:b\nFN:B\nEMAIL:b@example.test\nEND:VCARD").is_err());
    }
    #[test]
    fn phone_only_photo_and_structured_fields_survive_email_edit() {
        for photo in [
            "PHOTO;ENCODING=b;TYPE=PNG:AAAB",
            "PHOTO:data:image/png;base64,AAAB",
        ] {
            let original = format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:person\r\nFN:Person\r\nN:Family;Given;Middle;Dr.;Jr.\r\nORG:Company;Department\r\nADR;TYPE=HOME:;;Street;City;Region;123;Country\r\nTEL;TYPE=CELL:123\r\n{photo}\r\nX-CUSTOM:Preserve me\r\nEND:VCARD\r\n"
            );
            let mut record = parse(&original).unwrap();
            assert_eq!(super::photo(&original), Some(vec![0, 0, 1]));
            record.details.emails.push(ContactValue {
                value: "person@example.test".into(),
                preference: 1,
                ..Default::default()
            });
            let changed = update(&original, &record).unwrap();
            for line in physical_lines(&original).filter(|line| !line.is_empty()) {
                assert!(unfold(&changed).iter().any(|v| v == line), "Lost {line}");
            }
            assert_eq!(parse(&changed).unwrap().email, "person@example.test");
            record = parse(&changed).unwrap();
            record.details.emails.clear();
            assert!(
                parse(&update(&changed, &record).unwrap())
                    .unwrap()
                    .email
                    .is_empty()
            );
        }
    }

    #[test]
    fn malformed_and_remote_photos_do_not_hide_people() {
        for value in [
            "PHOTO;ENCODING=b:invalid!",
            "PHOTO:https://photos.example/person.png",
            "PHOTO:data:image/png;base64,invalid!",
        ] {
            let doc = format!(
                "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN:Person\r\n{value}\r\nEND:VCARD\r\n"
            );
            assert!(photo(&doc).is_none());
            let mut record = parse(&doc).unwrap();
            record.notes = "Updated".into();
            assert!(update(&doc, &record).unwrap().contains(value));
        }
    }

    #[test]
    fn sendability_is_independent_of_contact_import() {
        for value in [
            "missing-at",
            "a@",
            "a@example.test,b@example.test",
            "a@example.test\r\nBcc:b@example.test",
        ] {
            assert!(!usable_email(value));
        }
        assert!(usable_email("person@example.test"));
        assert!(
            parse("BEGIN:VCARD\nVERSION:4.0\nUID:p\nFN:Person\nEMAIL:missing-at\nEND:VCARD")
                .is_ok()
        );
    }
    #[test]
    fn selecting_a_preferred_email_updates_vcard3_parameters() {
        let doc = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:p\r\nFN:Person\r\nEMAIL;TYPE=HOME,PREF:first@example.test\r\nEMAIL;TYPE=WORK:second@example.test\r\nEND:VCARD\r\n";
        let mut record = parse(doc).unwrap();
        record.details.emails[0].preference = 100;
        record.details.emails[1].preference = 1;
        let updated = update(doc, &record).unwrap();
        assert!(updated.contains("EMAIL;TYPE=HOME:first@example.test"));
        assert!(updated.contains("EMAIL;TYPE=WORK,PREF:second@example.test"));
        assert!(!updated.contains(";PREF="));
        assert_eq!(parse(&updated).unwrap().email, "second@example.test");
    }

    #[test]
    fn quoted_parameters_keep_their_colons_and_semicolons() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN:Person\r\nEMAIL;X-NOTE=\"a:b;c\":person@example.test\r\nADR;GEO=\"geo:12.3457,78.910\":;;123 Main Street;Any Town;CA;91921-1234;U.S.A\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        assert_eq!(record.email, "person@example.test");
        assert_eq!(
            record.postal_address,
            "123 Main Street, Any Town, CA, 91921-1234, U.S.A"
        );
        record.notes = "Edited".into();
        let edited = update(card, &record).unwrap();
        for line in physical_lines(card).filter(|line| !line.is_empty()) {
            assert!(unfold(&edited).iter().any(|v| v == line), "Lost {line}");
        }
        record.postal_address = "1 New Rd".into();
        record.details.emails[0].value = "new@example.test".into();
        let edited = update(card, &record).unwrap();
        let lines = unfold(&edited);
        for line in [
            "ADR;GEO=\"geo:12.3457,78.910\":;;1 New Rd;;;;",
            "EMAIL;X-NOTE=\"a:b;c\":new@example.test",
        ] {
            assert!(lines.iter().any(|v| v == line), "{line} in\n{edited}");
        }
        let reread = parse(&edited).unwrap();
        assert_eq!(reread.postal_address, "1 New Rd");
        assert_eq!(reread.email, "new@example.test");
    }

    #[test]
    fn an_address_without_a_value_leaves_the_one_before() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN:Person\r\nADR;TYPE=home:;;1 Main St;Town;;;\r\nADR;GEO=\"geo:1,2\":;;;;;;\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        assert_eq!(record.postal_address, "1 Main St, Town");
        // Edits change the address shown.
        record.postal_address = "2 High St".into();
        let edited = update(card, &record).unwrap();
        assert!(
            edited.contains("ADR;TYPE=home:;;2 High St;;;;\r\nADR;GEO=\"geo:1,2\":;;;;;;\r\n"),
            "{edited}"
        );
        record.postal_address.clear();
        let cleared = update(card, &record).unwrap();
        assert!(
            !cleared.contains("Main St") && cleared.contains("ADR;GEO=\"geo:1,2\":;;;;;;\r\n"),
            "{cleared}"
        );
        assert_eq!(parse(&cleared).unwrap().postal_address, "");
        // Without an address shown, an edit adds one.
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN:Person\r\nADR;GEO=\"geo:1,2\":;;;;;;\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        assert_eq!(record.postal_address, "");
        record.postal_address = "3 Low St".into();
        let added = update(card, &record).unwrap();
        assert!(
            added.contains("ADR;GEO=\"geo:1,2\":;;;;;;\r\nADR:;;3 Low St;;;;\r\nEND:VCARD"),
            "{added}"
        );
    }

    #[test]
    fn edits_drop_parameters_that_described_the_old_value() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN;DERIVED=TRUE:Ada Lovelace\r\nN;SORT-AS=\"Lovelace,Ada\";JSCOMPS=\";1;0\":Lovelace;Ada;;;\r\nORG;SORT-AS=\"Engines\":Analytical Engines\r\nADR;LABEL=\"12 St James Sq^nLondon\";JSCOMPS=\";10;s, ;11;s,\\, ;3\";GEO=\"geo:51.5,-0.13\";TYPE=home:;;12 St James Sq;London;;;;;;;12;St James Sq;;;;;;\r\nNOTE;QUOTED-PRINTABLE:a=3Db\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        assert_eq!(record.postal_address, "12 St James Sq, London");
        assert_eq!(record.notes, "a=b");
        record.name = "Ada King".into();
        record.details.name_parts.as_mut().unwrap().surname = "King".into();
        record.company = "Engines Ltd".into();
        record.postal_address = "1 New Rd, London".into();
        record.notes = "c=3Dd".into();
        let edited = update(card, &record).unwrap();
        let lines = unfold(&edited);
        for line in [
            // FN stays derived from the N that changes with it.
            "FN;DERIVED=TRUE:Ada King",
            "N;SORT-AS=,Ada;JSCOMPS=\";1;0\":King;Ada;;;",
            "ORG:Engines Ltd",
            "ADR;GEO=\"geo:51.5,-0.13\";TYPE=home:;;1 New Rd\\, London;;;;",
            "NOTE:c=3Dd",
        ] {
            assert!(lines.iter().any(|v| v == line), "{line} in\n{edited}");
        }
        let reread = parse(&edited).unwrap();
        assert_eq!(reread.name, "Ada King");
        assert_eq!(reread.postal_address, "1 New Rd, London");
        assert_eq!(reread.notes, "c=3Dd");
        // A full name that no longer is what N gives is the name as typed.
        let mut typed = parse(card).unwrap();
        typed.name = "The Countess".into();
        let edited = update(card, &typed).unwrap();
        assert!(edited.contains("\r\nFN:The Countess\r\n"), "{edited}");
        assert!(edited.contains(":Lovelace;Ada;;;\r\n"), "{edited}");
        // So is one without an N.
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:p\r\nFN;DERIVED=TRUE:Analytical Engines\r\nEND:VCARD\r\n";
        let mut record = parse(card).unwrap();
        record.name = "Engines Ltd".into();
        let edited = update(card, &record).unwrap();
        assert!(edited.contains("\r\nFN:Engines Ltd\r\n"), "{edited}");
    }

    #[test]
    fn text_uids_empty_names_and_tel_uris_read_as_written() {
        // As a JSContact card converts: a UID that isn't a URI, no name and
        // a number as a tel: URI.
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID;VALUE=TEXT:abc-123\r\nFN:\r\nEMAIL:ada@example.test\r\nTEL;VALUE=uri;TYPE=cell:tel:+1-555-0100\r\nEND:VCARD\r\n";
        assert_eq!(uid(card).as_deref(), Some("abc-123"));
        let mut record = parse(card).unwrap();
        // Like any card without a name, it shows its address, or else its
        // number.
        assert_eq!(record.name, "ada@example.test");
        let numbered =
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:n\r\nFN:\r\nTEL:+1 555 0100\r\nEND:VCARD\r\n";
        assert_eq!(parse(numbered).unwrap().name, "+1 555 0100");
        assert_eq!(record.details.phones[0].value, "+1-555-0100");
        // A number left alone stays as it was written, and so does the name.
        record.notes = "Met at the fair".into();
        let noted = update(card, &record).unwrap();
        assert!(
            noted.contains("\r\nTEL;VALUE=uri;TYPE=cell:tel:+1-555-0100\r\n"),
            "{noted}"
        );
        assert!(noted.contains("\r\nFN:\r\n"), "{noted}");
        // An edited one is text.
        record.details.phones[0].value = "+1 555 0199".into();
        let edited = update(card, &record).unwrap();
        assert!(
            edited.contains("\r\nTEL;TYPE=cell:+1 555 0199\r\n"),
            "{edited}"
        );
        assert_eq!(
            parse(&edited).unwrap().details.phones[0].value,
            "+1 555 0199"
        );
        // A card without FN is still refused.
        assert!(parse("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:x\r\nEND:VCARD\r\n").is_err());
    }
}
