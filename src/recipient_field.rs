//! The text of an address field, such as the composer's To or an event's
//! attendees. Sending, the composer's chips and the other address fields all
//! read a field through these, so they split it the same way.

use flectar_mail_core::mime::{is_bidi_control, without_bidi_controls};
use flectar_mail_core::models::Address;

/// The entries of a recipient field. Commas, semicolons and line breaks
/// separate them, since pasted lists often put one address per line. A
/// separator inside a quoted name, as in `"Doe, Jane" <jane@example.com>`
/// (RFC 5322 section 3.2.4), doesn't.
pub(crate) fn recipient_entries(field: &str) -> impl Iterator<Item = &str> {
    let mut entries = Vec::new();
    let mut start = 0;
    for separator in separators(field) {
        entries.push(&field[start..separator]);
        start = separator + 1;
    }
    entries.push(&field[start..]);
    entries
        .into_iter()
        .map(trimmed)
        .filter(|entry| !entry.is_empty())
}

/// `text` without the spaces around it, or the direction marks that Windows
/// puts around an address it copies.
fn trimmed(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || is_bidi_control(c))
}

/// A field split at its last separator, into the entries before it and the
/// one still being typed after it.
pub(crate) fn split_last_entry(field: &str) -> (&str, &str) {
    match separators(field).last() {
        Some(&separator) => (&field[..separator], &field[separator + 1..]),
        None => ("", field),
    }
}

/// Where the separators are, as byte offsets: commas, semicolons and line
/// breaks outside a quoted name. Each one is a single byte.
fn separators(field: &str) -> Vec<usize> {
    let mut separators = Vec::new();
    let (mut quoted, mut escaped) = (false, false);
    for (index, character) in field.char_indices() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' | ';' | '\n' if !quoted => separators.push(index),
            _ => {}
        }
    }
    separators
}

pub(crate) fn parse_address(value: &str) -> Result<Address, String> {
    let (name, email) = value
        .rsplit_once('<')
        .and_then(|(name, email)| email.strip_suffix('>').map(|email| (Some(name), email)))
        .unwrap_or((None, value));
    let email = trimmed(email);
    // Reject header breaks and directional controls. Deleting a control
    // could change the destination, so keep the entry for correction.
    if email.contains(char::is_control)
        || email.contains(['\u{2028}', '\u{2029}'])
        || without_bidi_controls(email) != email
        || !email.contains('@')
    {
        return Err(format!("invalid recipient: {value}"));
    }
    Ok(Address {
        name: name
            .map(without_bidi_controls)
            .as_deref()
            .map(str::trim)
            .map(unquoted_name)
            .filter(|name| !name.is_empty()),
        email: email.to_owned(),
    })
}

/// A display name without the quotes and backslashes a header puts around
/// it, as copied from a message: `"Doe, Jane"` is `Doe, Jane`.
fn unquoted_name(name: &str) -> String {
    let Some(inner) = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
    else {
        return name.to_owned();
    };
    let mut unquoted = String::with_capacity(inner.len());
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => unquoted.extend(characters.next()),
            _ => unquoted.push(character),
        }
    }
    unquoted.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_split_where_sending_splits() {
        let entries: Vec<_> = recipient_entries(
            "\"Doe, Jane\" <jane@example.com>; bob@example.com\n\nada@example.com,",
        )
        .collect();
        assert_eq!(
            entries,
            [
                "\"Doe, Jane\" <jane@example.com>",
                "bob@example.com",
                "ada@example.com"
            ]
        );
    }

    #[test]
    fn the_entry_being_typed_follows_the_last_separator() {
        assert_eq!(
            split_last_entry("ada@example.com, gr"),
            ("ada@example.com", " gr")
        );
        assert_eq!(split_last_entry("gr"), ("", "gr"));
        assert_eq!(
            split_last_entry("ada@example.com\ngrace@example.com\n"),
            ("ada@example.com\ngrace@example.com", "")
        );
        assert_eq!(split_last_entry("\"Doe, Jane"), ("", "\"Doe, Jane"));
    }

    #[test]
    fn direction_marks_go_from_around_an_address_and_never_from_within() {
        let entries: Vec<_> = recipient_entries(
            "\u{202a}ada@example.com\u{202c}, Bo <\u{200e}bo@example.com>\u{200f}",
        )
        .collect();
        assert_eq!(entries, ["ada@example.com", "Bo <\u{200e}bo@example.com>"]);
        let emails: Vec<_> = entries
            .into_iter()
            .map(|entry| parse_address(entry).unwrap().email)
            .collect();
        assert_eq!(emails, ["ada@example.com", "bo@example.com"]);
        assert!(parse_address("a\u{202e}da@example.com").is_err());
    }
}
