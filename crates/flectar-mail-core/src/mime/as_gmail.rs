//! A message's parts as Gmail's API lists them, made from the BODYSTRUCTURE
//! that Gmail's IMAP server gives of the same message, so that one set of
//! rules reads both.

use async_imap::imap_proto::{
    BodyContentCommon, BodyContentSinglePart, BodyStructure, ContentEncoding,
};
use serde_json::{Value, json};

/// What stands for the name that Gmail gives a file, which IMAP doesn't tell:
/// the number of its part follows.
pub(crate) const PART_NAME: &str = "part:";

/// The `payload` of a message. The parts have no content. `encoded` is how
/// many bytes one takes on the way.
pub(crate) fn payload(structure: &BodyStructure<'_>) -> Value {
    part(structure, "")
}

fn part(structure: &BodyStructure<'_>, id: &str) -> Value {
    match structure {
        BodyStructure::Multipart { common, bodies, .. } => {
            let mut value = described(common, None, id);
            value["body"] = json!({"size": 0});
            value["parts"] = bodies
                .iter()
                .enumerate()
                .map(|(index, body)| part(body, format!("{id}.{index}").trim_start_matches('.')))
                .collect();
            value
        }
        BodyStructure::Basic { common, other, .. }
        | BodyStructure::Text { common, other, .. }
        | BodyStructure::Message { common, other, .. } => described(common, Some(other), id),
    }
}

fn described(
    common: &BodyContentCommon<'_>,
    single: Option<&BodyContentSinglePart<'_>>,
    id: &str,
) -> Value {
    let mime_type = super::media_type(common.ty.ty.as_ref(), Some(common.ty.subtype.as_ref()))
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let mut content_type = mime_type.clone();
    for name in ["charset", "format", "delsp"] {
        if let Some(value) = super::parameters::param(&common.ty.params, name) {
            content_type.push_str(&format!("; {name}=\"{value}\""));
        }
    }
    let mut headers = vec![json!({"name": "Content-Type", "value": content_type})];
    let disposition = common.disposition.as_ref();
    if let Some(disposition) = disposition {
        headers.push(json!({"name": "Content-Disposition", "value": disposition.ty}));
    }
    if let Some(content_id) = single.and_then(|part| part.id.as_ref()) {
        headers.push(json!({"name": "Content-ID", "value": content_id}));
    }
    let filename = single.and_then(|_| {
        super::parameters::part_name(disposition.map(|value| &value.params), &common.ty.params)
    });
    let mut value = json!({
        "partId": id,
        "mimeType": mime_type,
        "filename": filename.map(|name| unquoted(&name)).unwrap_or_default(),
        "headers": headers,
    });
    if let Some(single) = single {
        value["body"] = json!({"size": decoded_size(single)});
        // Gmail lists a part without content without a name to ask it by.
        if single.octets > 0 {
            value["body"]["attachmentId"] = json!(format!("{PART_NAME}{id}"));
            value["body"]["encoded"] = json!(single.octets);
        }
    }
    value
}

/// How large a part is decoded, within a few bytes: Base64 comes in lines of
/// 76 characters and a line break, for 57 bytes each.
fn decoded_size(part: &BodyContentSinglePart<'_>) -> u32 {
    match part.transfer_encoding {
        ContentEncoding::Base64 => {
            let characters = u64::from(part.octets) * 76 / 78;
            u32::try_from(characters / 4 * 3).unwrap_or(u32::MAX)
        }
        _ => part.octets,
    }
}

/// `imap-proto` leaves the backslashes in a quoted string.
fn unquoted(name: &str) -> String {
    let mut letters = name.chars();
    let mut plain = String::with_capacity(name.len());
    while let Some(letter) = letters.next() {
        match letter {
            '\\' => plain.extend(letters.next()),
            letter => plain.push(letter),
        }
    }
    plain
}

/// What a part holds, in the encoding its text was written in. None when it
/// isn't Base64 though it says so: Gmail reads such a part its own way.
pub(crate) fn content(mime_header: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    if super::header_declares_base64(mime_header) {
        super::decode_base64_transfer(body)
    } else if super::header_declares_qp(mime_header) {
        Some(super::lenient_qp_decode(body))
    } else {
        Some(body.to_vec())
    }
}
