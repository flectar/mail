//! A message's address as a `mid:` URL (RFC 2392), which an event made from
//! the message keeps to lead back to it (#260). Other calendar apps keep it
//! as the event's URL and show it as a link.

/// The `mid:` URL of the message with this Message-ID, without its angle
/// brackets. Characters a URL path can't hold are percent-encoded (RFC 3986
/// section 3.3), "/" too, since it would start a Content-ID, and the rest
/// stay as they are, so most Message-IDs read the same in the URL.
pub fn for_message_id(message_id: &str) -> Option<String> {
    let id = message_id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>');
    if id.is_empty() {
        return None;
    }
    let mut url = String::with_capacity(4 + id.len());
    url.push_str("mid:");
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(url)
}

/// The Message-ID a `mid:` URL names, without its angle brackets: the part
/// before any "/", percent-decoded. URLs written without encoding, as some
/// apps write them, read as they are.
pub fn message_id(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url
        .get(..4)
        .filter(|scheme| scheme.eq_ignore_ascii_case("mid:"))
        .map(|_| &url[4..])?;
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
        ] {
            let made = for_message_id(id).unwrap();
            assert_eq!(made, url);
            assert_eq!(
                message_id(&made).as_deref(),
                Some(id.trim_matches(['<', '>']))
            );
        }
        assert_eq!(for_message_id(" <> "), None);
    }

    #[test]
    fn mid_urls_from_other_apps_read() {
        assert_eq!(message_id("MID:abc@host").as_deref(), Some("abc@host"));
        assert_eq!(
            message_id("mid:abc@host/part1@host").as_deref(),
            Some("abc@host")
        );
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
