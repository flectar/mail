//! A message's address as a `mid:` URL (RFC 2392). An event made from the
//! message keeps it to lead back to it (#260), as other calendar apps show an
//! event's URL as a link, and "Copy link" gives it out (#1537).

/// Longer links are neither made nor read. A Message-ID that follows RFC 5322
/// is on one line of at most 998 characters, so even with all of them encoded
/// its link is shorter.
pub const MAX_BYTES: usize = 8 * 1024;

/// Whether `url` is a `mid:` URL, readable or not.
pub fn is_mid(url: &str) -> bool {
    let scheme = url.trim_start().get(..4);
    scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("mid:"))
}

/// The `mid:` URL of the message with this Message-ID, without its angle
/// brackets. Characters a URL path can't hold are percent-encoded (RFC 3986
/// section 3.3), "/" too, since it would start a Content-ID. So are brackets,
/// commas and semicolons, which text around a link and a search give a meaning
/// of their own. The rest stay as they are, so most Message-IDs read the same
/// in the URL. None for one that [`message_id`] wouldn't read back.
pub fn for_message_id(message_id: &str) -> Option<String> {
    let id = message_id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>');
    if id.is_empty() || id.chars().any(char::is_control) {
        return None;
    }
    let mut url = String::with_capacity(4 + id.len());
    url.push_str("mid:");
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~!$&'*+=:@".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    (url.len() <= MAX_BYTES).then_some(url)
}

/// The Message-ID a `mid:` URL names, without its angle brackets: the part
/// before any "/", percent-decoded. URLs written without encoding, as some
/// apps write them, read as they are.
pub fn message_id(url: &str) -> Option<String> {
    let url = url.trim();
    if !is_mid(url) || url.len() > MAX_BYTES {
        return None;
    }
    let rest = &url[4..];
    let id = rest.split('/').next().unwrap_or_default();
    let bytes = id.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |at: usize| {
            bytes
                .get(at)
                .and_then(|byte| char::from(*byte).to_digit(16))
        };
        match (bytes[index], hex(index + 1), hex(index + 2)) {
            (b'%', Some(high), Some(low)) => {
                decoded.push((high * 16 + low) as u8);
                index += 3;
            }
            (byte, _, _) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    let id = String::from_utf8(decoded).ok()?;
    let id = id.trim().trim_start_matches('<').trim_end_matches('>');
    (!id.is_empty() && !id.chars().any(char::is_control)).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_ids_become_mid_urls_and_back() {
        for (id, url) in [
            ("CAF=x+y@mail.gmail.com", "mid:CAF=x+y@mail.gmail.com"),
            ("<abc.123@example.com>", "mid:abc.123@example.com"),
            ("a/b%c d@host", "mid:a%2Fb%25c%20d@host"),
            ("€@example.com", "mid:%E2%82%AC@example.com"),
            ("x?y#z@host", "mid:x%3Fy%23z@host"),
            ("no-at-sign", "mid:no-at-sign"),
            ("\"a b\"@[127.0.0.1]", "mid:%22a%20b%22@%5B127.0.0.1%5D"),
            ("a(b),c;@host", "mid:a%28b%29%2Cc%3B@host"),
        ] {
            let made = for_message_id(id).unwrap();
            assert_eq!(made, url);
            assert_eq!(
                message_id(&made).as_deref(),
                Some(id.trim_matches(['<', '>']))
            );
        }
        assert_eq!(for_message_id(" <> "), None);
        assert_eq!(for_message_id("a\u{1}b@host"), None);
    }

    #[test]
    fn a_link_is_made_only_as_long_as_it_is_read() {
        let made = |letters: usize| for_message_id(&"€".repeat(letters));
        // Each letter takes nine characters.
        let most = (MAX_BYTES - 4) / 9;
        let longest = made(most).unwrap();
        assert_eq!(message_id(&longest), Some("€".repeat(most)));
        assert_eq!(made(most + 1), None);
        assert_eq!(message_id(&format!("mid:{}", "a".repeat(MAX_BYTES))), None);
        // All of the longest line that RFC 5322 allows, encoded.
        assert!(for_message_id(&"%".repeat(998)).is_some());
    }

    #[test]
    fn mid_urls_from_other_apps_read() {
        assert_eq!(message_id("MID:abc@host").as_deref(), Some("abc@host"));
        assert_eq!(
            message_id("mid:abc@host/part1@host").as_deref(),
            Some("abc@host")
        );
        assert_eq!(message_id("mid:a(b)@host").as_deref(), Some("a(b)@host"));
        assert_eq!(message_id("mid:100%@host").as_deref(), Some("100%@host"));
        assert_eq!(
            message_id("mid:%3Cabc@host%3E").as_deref(),
            Some("abc@host")
        );
        assert_eq!(message_id("https://example.com"), None);
        assert_eq!(message_id("mid:"), None);
        assert_eq!(message_id("mid:%FF@host"), None);
        assert_eq!(message_id("mid:a%0Ab@host"), None);
    }
}
