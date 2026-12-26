//! Edits of a card on this device as the PatchObjects that upload them
//! (RFC 8620 section 5.3, RFC 9610 section 3.5), and their merge with
//! what the server changed meanwhile.
//!
//! An entry keeps its card as a vCard, so an edit is the difference
//! between the card its vCard reads as and the card the vCard made of the
//! server's version reads as. Objects differ member by member and arrays
//! as a whole, as a PatchObject can't point into an array. Media take no
//! part, as edits here leave them alone and an entry holds the server's
//! blobs as data, and nor do the vCard conversion members (RFC 9555
//! section 2.15), which Stalwart refuses.

use super::{Card, Error, import::from_vcard_unlimited, patch, to_vcard};
use serde_json::{Map, Value};

/// The members of a card that its JMAP account keeps rather than the card
/// (RFC 9610 section 3). Cyrus 3.12 names its one address book in
/// `addressBookId`.
pub const ACCOUNT_MEMBERS: [&str; 3] = ["id", "addressBookIds", "addressBookId"];

/// The path of a member and its new value, null when it's gone.
type Change = (Vec<String>, Value);

fn conversion(member: &str) -> bool {
    member.starts_with("vCard")
}

fn without_conversion(mut value: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.retain(|member, _| !conversion(member));
                object.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    value
}

/// The card an entry holding `document` shows, without its media.
fn entry_form(document: &str) -> Result<Card, Error> {
    let mut card = from_vcard_unlimited(document)?;
    // JSPROP lines that no longer apply would read as if the members they
    // carry were removed (RFC 9555 section 3.2.1).
    let stale = card
        .get("vCardProps")
        .and_then(Value::as_array)
        .is_some_and(|props| props.iter().any(|prop| prop[0] == "jsprop"));
    if stale {
        return Err(Error::new("the card's JSPROP lines no longer apply"));
    }
    card.remove("media");
    Ok(card)
}

/// The card an entry made of `card` shows, without its media.
fn base_form(card: &Card) -> Result<Card, Error> {
    let mut card = card.clone();
    for member in ACCOUNT_MEMBERS.iter().chain(&["media"]) {
        card.remove(*member);
    }
    entry_form(&to_vcard(&card)?)
}

/// The vCard an entry shows `card` as, with the media of `document`, which
/// holds the server's blobs as data.
pub fn shown(card: &Card, document: &str) -> Result<String, Error> {
    let mut card = card.clone();
    for member in ACCOUNT_MEMBERS.iter().chain(&["media"]) {
        card.remove(*member);
    }
    let media = media(document);
    if !media.is_empty() {
        card.insert("media".into(), Value::Object(media));
    }
    to_vcard(&card)
}

/// The card to create on a server for an entry holding `document`, before
/// it names the address books that hold it (RFC 9610 section 3).
pub fn creation(document: &str) -> Result<Card, Error> {
    from_vcard_unlimited(document)
}

/// The media of the card an entry holding `document` shows, such as a
/// photo the server keeps as a blob and the entry as data, by key.
pub fn media(document: &str) -> Map<String, Value> {
    match from_vcard_unlimited(document).map(|mut card| card.remove("media")) {
        Ok(Some(Value::Object(media))) => media,
        _ => Map::new(),
    }
}

/// The changes that turn `before` into `after`.
fn changes(before: &Card, after: &Card) -> Vec<Change> {
    patch::diff(
        &Value::Object(after.clone()),
        &Value::Object(before.clone()),
    )
}

/// The changes a server takes: none to conversion members.
fn uploadable(changes: Vec<Change>) -> Vec<Change> {
    changes
        .into_iter()
        .filter(|(path, _)| !path.iter().any(|token| conversion(token)))
        .map(|(path, value)| (path, without_conversion(value)))
        .collect()
}

/// The edits `document` holds of the card `base` it was made from, as a
/// PatchObject, empty when the edits change nothing the card holds.
pub fn edits(base: &Card, document: &str) -> Result<Map<String, Value>, Error> {
    let changes = uploadable(changes(&base_form(base)?, &entry_form(document)?));
    Ok(changes
        .into_iter()
        .map(|(path, value)| (patch::pointer(&path), value))
        .collect())
}

/// Applies a PatchObject to `card`, all of it or none (RFC 8620 section
/// 5.3). Returns whether it applied.
pub fn apply(card: &mut Card, patch_object: &Map<String, Value>) -> bool {
    let patches = patch_object
        .iter()
        .map(|(pointer, value)| (patch::tokens(pointer), value.clone()))
        .collect::<Vec<_>>();
    patch::apply(card, &patches)
}

/// The document of the server's current version of a card, which an
/// entry shows as `current`, with the edits `document` holds of its
/// earlier `base` version. `None` when the server changed a member they
/// change, and differently.
pub fn rebase(base: &Card, current: &str, document: &str) -> Result<Option<String>, Error> {
    let before = base_form(base)?;
    let mine = uploadable(changes(&before, &entry_form(document)?));
    let after = entry_form(current)?;
    let theirs = changes(&before, &after);
    let theirs_root = Value::Object(after.clone());
    let made = |path: &[String], value: &Value| {
        let found = path
            .iter()
            .try_fold(&theirs_root, |node, token| node.get(token))
            .cloned()
            .unwrap_or(Value::Null);
        &without_conversion(found) == value
    };
    let mut pending = Vec::with_capacity(mine.len());
    for (path, value) in mine {
        if made(&path, &value) {
            continue;
        }
        let touched = theirs
            .iter()
            .any(|(other, _)| other.starts_with(&path) || path.starts_with(other));
        if touched {
            return Ok(None);
        }
        pending.push((path, value));
    }
    let mut merged = after;
    if !patch::apply(&mut merged, &pending) {
        return Ok(None);
    }
    let media = media(current);
    if !media.is_empty() {
        merged.insert("media".into(), Value::Object(media));
    }
    to_vcard(&merged).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carddav::vcard;
    use serde_json::json;

    const PHOTO: &str = "data:image/png;base64,iVBORw0KGgo=";

    /// A card as a server sends it, in its account, with a photo blob.
    fn served() -> Card {
        json!({
            "@type": "Card",
            "version": "1.0",
            "id": "c1",
            "addressBookIds": {"b1": true},
            "uid": "urn:uuid:7c3f3b1e-5b0e-4f9e-9d2a-0c1d2e3f4a5b",
            "kind": "individual",
            "name": {
                "components": [
                    {"kind": "given", "value": "Ada"},
                    {"kind": "surname", "value": "Lovelace"}
                ],
                "isOrdered": true
            },
            "emails": {
                "e1": {"address": "ada@example.test", "contexts": {"work": true}},
                "e2": {"address": "ada@home.example", "label": "Personal"}
            },
            "phones": {"p1": {"number": "+1 555 0100", "features": {"mobile": true}}},
            "media": {"m1": {"kind": "photo", "blobId": "blob-1", "mediaType": "image/png"}},
            "example.com:tier": "gold"
        })
        .as_object()
        .unwrap()
        .clone()
    }

    /// The document an entry holds for `card`: without its account
    /// members, and with its photo blob as data.
    fn held(card: &Card) -> String {
        let mut local = card.clone();
        for member in ACCOUNT_MEMBERS {
            local.remove(member);
        }
        if let Some(Value::Object(media)) = local.get_mut("media") {
            for item in media.values_mut() {
                item.as_object_mut().unwrap().remove("blobId");
                item["uri"] = PHOTO.into();
            }
        }
        to_vcard(&local).unwrap()
    }

    fn edited(document: &str, edit: impl FnOnce(&mut crate::models::ContactRecord)) -> String {
        let mut record = vcard::parse(document).unwrap();
        edit(&mut record);
        vcard::update(document, &record).unwrap()
    }

    #[test]
    fn an_edit_uploads_what_it_changed_and_nothing_else() {
        let base = served();
        let unedited = held(&base);
        assert!(edits(&base, &unedited).unwrap().is_empty());

        let document = edited(&unedited, |record| {
            let work = &mut record.details.emails[0];
            assert_eq!(work.value, "ada@example.test");
            work.value = "ada@example.org".into();
            record.details.phones.clear();
            record.details.emails.push(crate::models::ContactValue {
                value: "countess@example.net".into(),
                preference: crate::models::ContactValue::NO_PREFERENCE,
                ..Default::default()
            });
        });
        let patch = edits(&base, &document).unwrap();
        let added = patch
            .keys()
            .find(|key| key.starts_with("emails/") && *key != "emails/e1/address")
            .cloned()
            .unwrap();
        let mut expected = json!({"emails/e1/address": "ada@example.org", "phones": null});
        expected[added.as_str()] = json!({"address": "countess@example.net"});
        assert_eq!(Value::Object(patch.clone()), expected);
        // The server's version with the patch applied reads as the edit.
        let mut uploaded = base.clone();
        assert!(apply(&mut uploaded, &patch));
        assert_eq!(uploaded["media"], base["media"]);
        assert!(edits(&uploaded, &document).unwrap().is_empty());
    }

    #[test]
    fn a_name_edit_uploads_the_changed_part_in_its_place() {
        let mut base = served();
        base["name"]["components"][0]["phonetic"] = "eɪdə".into();
        base["name"]["components"][1]["phonetic"] = "ˈlʌvleɪs".into();
        base["name"]["phoneticSystem"] = "ipa".into();
        let document = edited(&held(&base), |record| {
            assert_eq!(record.name, "Ada Lovelace");
            record.details.name_parts.as_mut().unwrap().surname = "King".into();
            record.name = "Ada King".into();
        });
        let patch = edits(&base, &document).unwrap();
        let mut uploaded = base.clone();
        assert!(apply(&mut uploaded, &patch));
        // The name is still what its parts make, so no full name is set.
        assert!(uploaded["name"].get("full").is_none(), "{patch:?}");
        assert_eq!(uploaded["name"]["isOrdered"], true);
        assert_eq!(uploaded["name"]["phoneticSystem"], "ipa");
        let values = uploaded["name"]["components"]
            .as_array()
            .unwrap()
            .iter()
            .map(|part| {
                (
                    part["kind"].as_str(),
                    part["value"].as_str(),
                    part["phonetic"].as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            [
                (Some("given"), Some("Ada"), Some("eɪdə")),
                (Some("surname"), Some("King"), None)
            ]
        );

        // A full name of its own leaves the parts alone.
        let document = edited(&held(&base), |record| record.name = "The Countess".into());
        assert_eq!(
            Value::Object(edits(&base, &document).unwrap()),
            json!({"name/full": "The Countess"})
        );
    }

    #[test]
    fn edits_merge_with_other_changes_of_the_server() {
        let base = served();
        let document = edited(&held(&base), |record| {
            record.details.emails[0].value = "ada@example.org".into();
        });
        let mut current = base.clone();
        current["phones"]["p1"]["number"] = "+1 555 0199".into();
        current["media"]["m1"]["blobId"] = "blob-2".into();
        current["example.com:tier"] = "platinum".into();

        let merged = rebase(&base, &held(&current), &document).unwrap().unwrap();
        let record = vcard::parse(&merged).unwrap();
        assert_eq!(record.details.emails[0].value, "ada@example.org");
        assert_eq!(record.details.phones[0].value, "+1 555 0199");
        assert!(vcard::photo(&merged).is_some());
        // What uploads from the merge is the edit alone.
        assert_eq!(
            Value::Object(edits(&current, &merged).unwrap()),
            json!({"emails/e1/address": "ada@example.org"})
        );

        // The same change on both sides is no conflict.
        let mut same = base.clone();
        same["emails"]["e1"]["address"] = "ada@example.org".into();
        let merged = rebase(&base, &held(&same), &document).unwrap().unwrap();
        assert!(edits(&same, &merged).unwrap().is_empty());
    }

    #[test]
    fn different_changes_of_the_same_member_conflict() {
        let base = served();
        let document = edited(&held(&base), |record| {
            record.details.emails[0].value = "ada@example.org".into();
        });
        let mut current = base.clone();
        current["emails"]["e1"]["address"] = "ada@analytical.example".into();
        assert_eq!(rebase(&base, &held(&current), &document).unwrap(), None);

        // Nor can an edit go to an address the server removed.
        let mut removed = base.clone();
        removed["emails"].as_object_mut().unwrap().remove("e1");
        assert_eq!(rebase(&base, &held(&removed), &document).unwrap(), None);
    }

    #[test]
    fn jsprop_lines_that_no_longer_apply_never_upload() {
        let base = served();
        // A JSPROP line for an address the document no longer has.
        let document = held(&base).replace(
            "END:VCARD",
            "JSPROP;JSPTR=\"emails/gone/example.com:x\":1\r\nEND:VCARD",
        );
        assert!(edits(&base, &document).is_err());
    }
}
