//! JSContact cards (RFC 9553, version 2.0 of RFC 9982) and their
//! conversion from and to vCard (RFC 9555), for JMAP for Contacts
//! (RFC 9610).
//!
//! The app keeps every contact as a vCard. A JMAP server sends JSContact,
//! so [`to_vcard`] turns its cards into the vCard the app stores, and
//! [`from_vcard`] reads them back. `from_vcard(&to_vcard(card)?)?` gives
//! the same card again: anything vCard has no property for travels in
//! JSPROP lines (RFC 9555 section 3.2.1), and anything JSContact has no
//! member for travels in `vCardProps` and `vCardParams` (section 2.15).

pub mod changes;
mod export;
mod import;
mod line;
mod patch;
mod values;

#[cfg(test)]
mod tests;

use serde_json::{Map, Value};

pub use export::to_vcard;
pub use import::from_vcard;
pub(crate) use import::{address_text, converted_path, jsprop_pointer};

/// A JSContact Card as a JSON object.
pub type Card = Map<String, Value>;

/// The JSContact version this module writes (RFC 9982 section 3).
pub const VERSION: &str = "2.0";

/// vCard parameters whose values are lists (RFC 6350 section 5).
const MULTI_VALUED_PARAMS: [&str; 3] = ["TYPE", "PID", "SORT-AS"];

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
        crate::error::CoreError::Jmap(format!("contact card: {error}"))
    }
}

/// Whether `value` is a JSContact Id (RFC 9553 section 1.4.1), which is
/// also the syntax of a vCard PROP-ID (RFC 9554 section 4.7).
fn is_id(value: &str) -> bool {
    (1..=255).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether `value` starts with a URI scheme (RFC 3986 section 3.1).
fn has_scheme(value: &str) -> bool {
    let Some((scheme, _)) = value.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// A language tag in its conventional case (RFC 5646 section 2.1.1):
/// `de-AT`, `zh-Hant`, `sr-Latn-RS`.
fn language_tag(tag: &str) -> String {
    tag.trim()
        .split('-')
        .enumerate()
        .map(|(index, subtag)| {
            if index > 0 && subtag.len() == 4 && subtag.bytes().all(|b| b.is_ascii_alphabetic()) {
                let mut chars = subtag.chars();
                let first = chars.next().map(|c| c.to_ascii_uppercase());
                first
                    .into_iter()
                    .chain(chars.map(|c| c.to_ascii_lowercase()))
                    .collect()
            } else if index > 0 && subtag.len() == 2 {
                subtag.to_ascii_uppercase()
            } else {
                subtag.to_ascii_lowercase()
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// The `@type` values of RFC 9553 that only name the type a member has
/// anyway. A Timestamp's type tells it apart from a PartialDate, and
/// vendor types may mean more.
const IMPLIED_TYPES: [&str; 27] = [
    "Address",
    "AddressComponent",
    "Anniversary",
    "Author",
    "Calendar",
    "CryptoKey",
    "Directory",
    "EmailAddress",
    "LanguagePref",
    "Link",
    "Media",
    "Name",
    "NameComponent",
    "Nickname",
    "Note",
    "OnlineService",
    "OrgUnit",
    "Organization",
    "PartialDate",
    "PersonalInfo",
    "Phone",
    "Pronouns",
    "Relation",
    "Resource",
    "SchedulingAddress",
    "SpeakToAs",
    "Title",
];

/// A card in the form [`from_vcard`] gives for it, so two cards that mean
/// the same compare equal: no implied `@type`, no version, no members
/// that only repeat a default, and unordered name and address components
/// sorted.
fn normalize(card: &Card) -> Value {
    let mut value = Value::Object(card.clone());
    let sort_components = !card
        .get("localizations")
        .and_then(Value::as_object)
        .is_some_and(|languages| {
            languages.values().any(|patch| {
                patch
                    .as_object()
                    .is_some_and(|patch| patch.keys().any(|key| key.contains("components")))
            })
        });
    if let Value::Object(root) = &mut value {
        root.remove("@type");
        root.remove("version");
        if let Some(Value::Object(titles)) = root.get_mut("titles") {
            for title in titles.values_mut() {
                if let Value::Object(title) = title
                    && title.get("kind").and_then(Value::as_str) == Some("title")
                {
                    title.remove("kind");
                }
            }
        }
        // A SOCIALPROFILE may or may not name itself (RFC 9555 section
        // 2.7.5); the importer leaves the name out.
        if let Some(Value::Object(services)) = root.get_mut("onlineServices") {
            for service in services.values_mut() {
                if let Value::Object(service) = service
                    && service
                        .get("vCardName")
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.eq_ignore_ascii_case("socialprofile"))
                {
                    service.remove("vCardName");
                }
            }
        }
        if let Some(Value::Object(related)) = root.get_mut("relatedTo") {
            for relation in related.values_mut() {
                if let Value::Object(relation) = relation
                    && relation
                        .get("relation")
                        .and_then(Value::as_object)
                        .is_some_and(Map::is_empty)
                {
                    relation.remove("relation");
                }
            }
        }
        if sort_components {
            if let Some(name) = root.get_mut("name") {
                sort_unordered(name);
            }
            if let Some(Value::Object(addresses)) = root.get_mut("addresses") {
                addresses.values_mut().for_each(sort_unordered);
            }
            if let Some(Value::Object(anniversaries)) = root.get_mut("anniversaries") {
                for anniversary in anniversaries.values_mut() {
                    if let Some(place) = anniversary.get_mut("place") {
                        sort_unordered(place);
                    }
                }
            }
        }
    }
    strip_types(&mut value, true);
    value
}

fn strip_types(value: &mut Value, root: bool) {
    match value {
        Value::Object(object) => {
            if !root
                && object
                    .get("@type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| IMPLIED_TYPES.contains(&kind))
            {
                object.remove("@type");
            }
            if object.get("isOrdered") == Some(&Value::Bool(false)) {
                object.remove("isOrdered");
            }
            for (key, child) in object.iter_mut() {
                // Patches and jCard data are values, not JSContact objects.
                if key != "vCardProps" && key != "localizations" {
                    strip_types(child, false);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| strip_types(item, false)),
        _ => {}
    }
}

/// Components whose order means nothing (`isOrdered` false) in one
/// canonical order.
fn sort_unordered(object: &mut Value) {
    let Value::Object(object) = object else {
        return;
    };
    if object.get("isOrdered") == Some(&Value::Bool(true)) {
        return;
    }
    if let Some(Value::Array(components)) = object.get_mut("components") {
        components.sort_by_cached_key(|component| {
            let kind = component.get("kind").and_then(Value::as_str).unwrap_or("");
            (kind.to_owned(), component.to_string())
        });
    }
}
