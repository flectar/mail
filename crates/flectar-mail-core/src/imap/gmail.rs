//! What only Gmail's IMAP server tells: the ids that its API names messages
//! and conversations by, and labels
//! (<https://developers.google.com/workspace/gmail/imap/imap-extensions>).

use super::{
    CONTENT_TIMEOUT, METADATA_TIMEOUT, Session, command_error, fetched_header, normalized_uid_set,
    selective_fetch, with_deadline,
};
use crate::error::Result;
use crate::mime::as_gmail;
use async_imap::imap_proto::AttributeValue;
use async_imap::types::Mailbox;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Opens `folder` to read only, and says what the server tells of it.
pub(crate) async fn examine(session: &mut Session, folder: &str) -> Result<Mailbox> {
    let examine = async { session.examine(folder).await.map_err(command_error) };
    with_deadline("EXAMINE", METADATA_TIMEOUT, examine).await
}

/// The API's id of each message in the open mailbox from the UID `first` on,
/// as a number, with its UID, by id.
pub(crate) async fn message_ids(session: &mut Session, first: u32) -> Result<Vec<(u64, u32)>> {
    let mut ids = Vec::new();
    let set = format!("{first}:*");
    let fetch = selective_fetch(session, &set, "(UID X-GM-MSGID)", |uid, attributes| {
        for attribute in attributes {
            if let AttributeValue::GmailMsgId(id) = attribute {
                ids.push((*id, uid));
            }
        }
    });
    with_deadline("UID FETCH message ids", CONTENT_TIMEOUT, fetch).await?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Each message as the API's metadata has it, without a preview and without
/// the names of its labels turned into ids, which `labels` holds as the
/// server names them. `names` are the header's fields to bring. Those the
/// server answered for are in `answered`, also when this fails.
pub(crate) async fn metadata(
    session: &mut Session,
    uids: &[u32],
    names: &[String],
    answered: &mut HashSet<u32>,
) -> Result<Vec<(u32, Value)>> {
    let query = format!(
        "(UID X-GM-MSGID X-GM-THRID X-GM-LABELS FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE \
         BODY.PEEK[HEADER.FIELDS ({})])",
        names.join(" ").to_ascii_uppercase()
    );
    listed(session, uids, &query, answered).await
}

/// Each message's parts, and the fields of its header that reading them needs.
/// Those the server answered for are in `answered`, as with [`metadata`].
pub(crate) async fn parts(
    session: &mut Session,
    uids: &[u32],
    answered: &mut HashSet<u32>,
) -> Result<Vec<(u32, Value)>> {
    let query = "(UID X-GM-MSGID BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS (FROM DATE IN-REPLY-TO)])";
    listed(session, uids, query, answered).await
}

async fn listed(
    session: &mut Session,
    uids: &[u32],
    query: &str,
    answered: &mut HashSet<u32>,
) -> Result<Vec<(u32, Value)>> {
    let uid_set = normalized_uid_set(uids)?;
    let mut found = Vec::new();
    if uid_set.is_empty() {
        return Ok(found);
    }
    let fetch = selective_fetch(session, &uid_set, query, |uid, attributes| {
        answered.insert(uid);
        if let Some(message) = message(attributes) {
            found.push((uid, message));
        }
    });
    with_deadline("UID FETCH message parts", CONTENT_TIMEOUT, fetch).await?;
    Ok(found)
}

/// None when an answer lacks what the message can't be read without, as with
/// a BODYSTRUCTURE that doesn't parse.
fn message(attributes: &[AttributeValue<'_>]) -> Option<Value> {
    let mut value = json!({"threadId": ""});
    let mut payload = None;
    let mut labels = Vec::new();
    for attribute in attributes {
        match attribute {
            AttributeValue::GmailMsgId(id) => value["id"] = json!(format!("{id:x}")),
            AttributeValue::GmailThrId(id) => value["threadId"] = json!(format!("{id:x}")),
            AttributeValue::GmailLabels(names) => {
                labels.extend(names.iter().map(|name| name.to_string()));
            }
            AttributeValue::Flags(flags) => {
                value["seen"] = json!(flags.iter().any(|flag| flag.eq_ignore_ascii_case("\\Seen")));
            }
            AttributeValue::Rfc822Size(size) => value["sizeEstimate"] = json!(size),
            AttributeValue::BodyStructure(structure) => {
                payload = Some(as_gmail::payload(structure));
            }
            _ => {}
        }
    }
    if let Some(date) = super::fetched_internal_date_ms(attributes) {
        value["internalDate"] = json!(date.to_string());
    }
    value["labels"] = json!(labels);
    let mut payload = payload?;
    value.get("id")?;
    if let Some(headers) = payload["headers"].as_array_mut() {
        // The root part's own fields come with the others where those were
        // asked for, as they are written.
        let fields = fields(fetched_header(attributes)?);
        for name in ["Content-Type", "Content-Disposition", "Content-ID"] {
            if fields
                .iter()
                .any(|(field, _)| field.eq_ignore_ascii_case(name))
            {
                headers.retain(|header| header["name"] != name);
            }
        }
        headers.extend(
            fields
                .into_iter()
                .map(|(name, value)| json!({"name": name, "value": value})),
        );
    }
    value["payload"] = payload;
    Some(value)
}

/// The fields of a header, each with its line breaks as they are.
fn fields(header: &[u8]) -> Vec<(String, String)> {
    let mut fields = Vec::<(String, Vec<u8>)>::new();
    let mut rest = header;
    while !rest.is_empty() {
        let end = rest.windows(2).position(|two| two == b"\r\n");
        let (line, next) = end.map_or((rest, &[][..]), |end| (&rest[..end], &rest[end + 2..]));
        rest = next;
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if let Some((_, value)) = fields.last_mut() {
                value.extend_from_slice(b"\r\n");
                value.extend_from_slice(line);
            }
        } else if let Some(colon) = line.iter().position(|byte| *byte == b':') {
            let name = String::from_utf8_lossy(&line[..colon]);
            let value = line[colon + 1..].trim_ascii_start();
            fields.push((name.trim_end().to_owned(), value.to_vec()));
        }
    }
    // Letters that were sent as they are, in an encoding nothing names. All
    // of them together show it better than one short field.
    let other: Vec<u8> = fields
        .iter()
        .filter(|(_, value)| std::str::from_utf8(value).is_err())
        .flat_map(|(_, value)| value.iter().copied().chain(*b"\r\n"))
        .collect();
    let encoding = crate::mime::encoding_of(&other, None, false, None)
        .and_then(|name| encoding_rs::Encoding::for_label(name.as_bytes()));
    let read = |value: Vec<u8>| match (String::from_utf8(value), encoding) {
        (Ok(text), _) => text,
        (Err(error), Some(encoding)) => encoding
            .decode_without_bom_handling(error.as_bytes())
            .0
            .into_owned(),
        (Err(error), None) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    };
    fields
        .into_iter()
        .map(|(name, value)| (name, read(value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::fields;

    fn field(header: &[u8], name: &str) -> String {
        let fields = fields(header);
        let found = fields.into_iter().find(|(field, _)| field == name);
        found.expect("the field").1
    }

    #[test]
    fn fields_keep_their_folds_and_encoded_words() {
        let header = b"Subject: =?utf-8?q?Caf=C3=A9?=\r\n =?utf-8?q?_open?=\r\n\
            List-Unsubscribe: <https://example.com/a>,\r\n\t<mailto:b@example.com>\r\n\
            X-Empty:\r\n\r\n";
        assert_eq!(
            field(header, "Subject"),
            "=?utf-8?q?Caf=C3=A9?=\r\n =?utf-8?q?_open?="
        );
        assert_eq!(
            field(header, "List-Unsubscribe"),
            "<https://example.com/a>,\r\n\t<mailto:b@example.com>"
        );
        assert_eq!(field(header, "X-Empty"), "");
    }

    /// A subject that names no encoding, as some senders write it.
    #[test]
    fn letters_sent_as_they_are_stay_readable() {
        let utf_8 = "Subject: R\u{e9}union \u{e0} No\u{eb}l\r\nTo: a@example.com\r\n";
        assert_eq!(
            field(utf_8.as_bytes(), "Subject"),
            "R\u{e9}union \u{e0} No\u{eb}l"
        );
        let latin = b"Subject: Une r\xe9union apr\xe8s le d\xe9jeuner, \xe0 bient\xf4t\r\n\
            From: Ren\xe9 <rene@example.com>\r\nTo: a@example.com\r\n";
        assert_eq!(
            field(latin, "Subject"),
            "Une r\u{e9}union apr\u{e8}s le d\u{e9}jeuner, \u{e0} bient\u{f4}t"
        );
        assert_eq!(field(latin, "From"), "Ren\u{e9} <rene@example.com>");
        assert_eq!(field(latin, "To"), "a@example.com");
    }
}
