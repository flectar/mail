//! Projection between an Outlook contact and the fields Flectar's editor owns.
//! Compare against the same projection before PATCH so untouched structured
//! fields, address names and Outlook-only properties survive a round trip.
use crate::carddav::vcard::{self, Card, escape};
use crate::error::Result;
use crate::models::{ContactName, ContactRecord};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

pub(super) const FIELDS: &str = "id,changeKey,parentFolderId,displayName,givenName,middleName,surname,title,generation,emailAddresses,mobilePhone,homePhones,businessPhones,companyName,jobTitle,businessHomePage,birthday,homeAddress,businessAddress,otherAddress,personalNotes,categories";
const ADDRESSES: [&str; 3] = ["homeAddress", "businessAddress", "otherAddress"];
const PARTS: [&str; 5] = ["street", "city", "state", "postalCode", "countryOrRegion"];

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default().trim()
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(super) fn version(v: &Value) -> Result<String> {
    let tag = text(&v["@odata.etag"]);
    let key = text(&v["changeKey"]);
    let valid = |s: &str| {
        !s.is_empty() && s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic() && b != b'"')
    };
    if let Some(raw) = tag
        .strip_prefix("W/")
        .unwrap_or(tag)
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        && valid(raw)
    {
        Ok(tag.to_owned())
    } else if valid(key) {
        Ok(format!("W/\"{key}\""))
    } else {
        Err(super::invalid("contact version"))
    }
}

pub(super) fn uid(account: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("{}\0{id}", account.to_ascii_lowercase()).as_bytes());
    format!("urn:flectar:outlook:{digest:x}")
}

fn address(v: &Value) -> &'static str {
    ADDRESSES
        .into_iter()
        .find(|field| PARTS.iter().any(|key| !text(&v[field][key]).is_empty()))
        .unwrap_or(ADDRESSES[0])
}

pub(super) fn card(v: &Value, uid: &str) -> Result<Card> {
    let mut lines: Vec<Cow<'_, str>> = vec![
        "BEGIN:VCARD".into(),
        "VERSION:3.0".into(),
        format!("UID:{uid}").into(),
    ];
    let name = text(&v["displayName"]);
    let parts =
        ["surname", "givenName", "middleName", "title", "generation"].map(|k| escape(text(&v[k])));
    lines.push(format!("FN:{}", escape(name)).into());
    lines.push(format!("N:{}", parts.join(";")).into());
    for (field, key) in [
        ("ORG", "companyName"),
        ("TITLE", "jobTitle"),
        ("URL", "businessHomePage"),
        ("NOTE", "personalNotes"),
        ("TEL;TYPE=CELL", "mobilePhone"),
    ] {
        let s = text(&v[key]);
        if !s.is_empty() {
            lines.push(format!("{field}:{}", escape(s)).into());
        }
    }
    for (field, key) in [
        ("EMAIL", "emailAddresses"),
        ("TEL;TYPE=HOME", "homePhones"),
        ("TEL;TYPE=WORK", "businessPhones"),
    ] {
        for item in list(&v[key]) {
            let value = if key == "emailAddresses" {
                text(&item["address"])
            } else {
                text(item)
            };
            if !value.is_empty() {
                lines.push(format!("{field}:{}", escape(value)).into());
            }
        }
    }
    if let Some(date) = text(&v["birthday"]).get(..10)
        && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
    {
        lines.push(format!("BDAY:{date}").into());
    }
    let field = address(v);
    let parts = PARTS.map(|key| escape(text(&v[field][key])));
    if parts.iter().any(|s| !s.is_empty()) {
        let label = match field {
            "homeAddress" => ";TYPE=HOME",
            "businessAddress" => ";TYPE=WORK",
            _ => "",
        };
        lines.push(format!("ADR{label}:;;{}", parts.join(";")).into());
    }
    let tags = list(&v["categories"])
        .iter()
        .map(|t| escape(text(t)))
        .collect::<Vec<_>>()
        .join(",");
    if !tags.is_empty() {
        lines.push(format!("CATEGORIES:{tags}").into());
    }
    lines.push("END:VCARD".into());
    Card::parse(vcard::render(lines))
}

/// Keep local-only properties (e.g. embedded photos and custom extensions)
/// when refreshing a contact. Value keys always refer to the original vCard.
pub(crate) fn overlay(document: &str, remote: &Card) -> Result<Card> {
    let before = vcard::parse(document)?;
    let mut after = remote.record().clone();
    for (old, new) in [
        (&before.details.emails, &mut after.details.emails),
        (&before.details.phones, &mut after.details.phones),
    ] {
        for (i, value) in new.iter_mut().enumerate() {
            if let Some(original) = old.get(i) {
                value.key.clone_from(&original.key);
                if value.value == original.value
                    && (value.label.is_empty() || value.label == original.label)
                {
                    value.clone_from(original);
                }
            } else {
                value.key.clear();
            }
        }
    }
    if let (Some(local), Some(remote)) = (before.details.name_parts, &mut after.details.name_parts)
    {
        // An Outlook contact can have a display name alone. While that is the
        // same, the parts are only here (`patch` sends them).
        if remote.is_empty() && before.name == after.name {
            *remote = local;
        // Outlook has one field for both surnames.
        } else if outlook_name(&local)[3] == remote.surname {
            remote.surname = local.surname;
            remote.second_surname = local.second_surname;
        }
    }
    let document = vcard::update(document, &after)?;
    let uid = vcard::uid(remote.document()).ok_or_else(|| super::invalid("contact UID"))?;
    Card::parse(with_uid(&document, &uid))
}

pub(crate) fn with_uid(document: &str, uid: &str) -> String {
    vcard::render(
        vcard::unfold(document)
            .into_iter()
            .map(|line| {
                if line
                    .split([';', ':'])
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("UID"))
                {
                    Cow::Owned(format!("UID:{uid}"))
                } else {
                    line
                }
            })
            .collect(),
    )
}

fn phones(record: &ContactRecord) -> [Vec<&str>; 3] {
    let mut groups = [vec![], vec![], vec![]];
    for phone in &record.details.phones {
        let has = |name| phone.label.split(',').any(|s| s.eq_ignore_ascii_case(name));
        let group = if has("WORK") {
            2
        } else if has("HOME") {
            1
        } else if has("CELL") || has("MOBILE") || groups[0].is_empty() {
            0
        } else if groups[1].len() < 2 {
            1
        } else {
            2
        };
        groups[group].push(phone.value.as_str());
    }
    groups
}

/// The parts of a name as Outlook's title, given name, middle name, surname
/// and generation, in the order of `ContactName::changes`.
fn outlook_name(name: &ContactName) -> [String; 5] {
    let surnames = [name.surname.as_str(), &name.second_surname]
        .into_iter()
        .filter(|surname| !surname.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    [
        name.prefix.clone(),
        name.given.clone(),
        name.middle.clone(),
        surnames,
        name.suffix.clone(),
    ]
}

/// The changes that make the Outlook contact `current`, or a new one when
/// it is null, read as `record`. Of the parts of its name only those in
/// `name_changes` are sent (`ContactName::changes`), and all of them while
/// Outlook has none.
pub(super) fn patch(
    record: &ContactRecord,
    current: &Value,
    name_changes: u8,
) -> std::result::Result<Value, &'static str> {
    let previous = card(current, "base").map_err(|_| "Could not read the Outlook contact")?;
    let old = previous.record();
    let mut patch = json!({});
    for (key, before, after) in [
        ("displayName", &old.name, &record.name),
        ("companyName", &old.company, &record.company),
        ("jobTitle", &old.job_title, &record.job_title),
        ("businessHomePage", &old.website, &record.website),
        ("personalNotes", &old.notes, &record.notes),
    ] {
        if after != before {
            patch[key] = json!(after);
        }
    }
    if let (Some(before), Some(after)) = (&old.details.name_parts, &record.details.name_parts) {
        let keys = ["title", "givenName", "middleName", "surname", "generation"];
        // The whole name in the given name's place is one saved without parts.
        let has_parts = after.given != record.name;
        let missing = before.is_empty() && has_parts;
        let (before, after) = (outlook_name(before), outlook_name(after));
        for (bit, key) in keys.into_iter().enumerate() {
            let changed = current.is_null() || missing || name_changes & (1 << bit) != 0;
            if changed && before[bit] != after[bit] {
                patch[key] = json!(after[bit]);
            }
        }
    }
    if old.birthday != record.birthday {
        patch["birthday"] = if record.birthday.is_empty() {
            Value::Null
        } else {
            let date = chrono::NaiveDate::parse_from_str(&record.birthday, "%Y-%m-%d")
                .or_else(|_| chrono::NaiveDate::parse_from_str(&record.birthday, "%Y%m%d"))
                .map_err(|_| "Use a full date for an Outlook birthday (YYYY-MM-DD)")?;
            json!(format!("{date}T00:00:00Z"))
        };
    }
    if old.tags != record.tags {
        patch["categories"] = json!(
            record
                .tags
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        );
    }
    if old.postal_address != record.postal_address {
        // The editor has one free-form address. Replace only the one it showed.
        patch[address(current)] = json!({
            "street": record.postal_address,
            "city": "", "state": "", "postalCode": "", "countryOrRegion": ""
        });
    }
    let emails = &record.details.emails;
    if !emails
        .iter()
        .map(|e| &e.value)
        .eq(old.details.emails.iter().map(|e| &e.value))
    {
        if emails.len() > 3 {
            return Err("Outlook supports up to three email addresses per contact");
        }
        patch["emailAddresses"] = Value::Array(
            emails
                .iter()
                .map(|email| {
                    list(&current["emailAddresses"])
                        .iter()
                        .find(|e| text(&e["address"]) == email.value)
                        .cloned()
                        .unwrap_or_else(|| json!({"address":email.value,"name":record.name}))
                })
                .collect(),
        );
    }
    for ((key, before), after) in ["mobilePhone", "homePhones", "businessPhones"]
        .into_iter()
        .zip(phones(old))
        .zip(phones(record))
    {
        if before == after {
            continue;
        }
        if after.len() > 2 || (key == "mobilePhone" && after.len() > 1) {
            return Err("Outlook supports one mobile, two home and two work numbers per contact");
        }
        patch[key] = if key == "mobilePhone" {
            json!(after.first())
        } else {
            json!(after)
        };
    }
    // Outlook can otherwise recompute displayName on an unrelated edit.
    // https://learn.microsoft.com/graph/api/contact-update
    if current.is_null() || patch != json!({}) {
        patch["displayName"] = json!(record.name);
    }
    Ok(patch)
}

/// An incremental delta can be missing even a single nullable field.
pub(super) fn sparse(value: &Value) -> bool {
    FIELDS.split(',').any(|name| value.get(name).is_none())
}

pub(super) fn complete(value: &Value) -> bool {
    // All four multi-value properties are present (possibly empty) on
    // normal contact responses. A sparse delta needs a full GET.
    [
        "emailAddresses",
        "businessPhones",
        "homePhones",
        "categories",
    ]
    .iter()
    .all(|k| value[*k].is_array())
        && value.get("displayName").is_some()
        && version(value).is_ok()
}
