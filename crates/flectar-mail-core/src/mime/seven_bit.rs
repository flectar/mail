//! Making a message 7-bit, for an SMTP server that takes only 7-bit content
//! and for signing.

use mail_parser::{MessageParser, MimeHeaders, PartType};

/// `raw` with each part whose body holds bytes beyond ASCII sent as base64,
/// for an SMTP server that takes only 7-bit content (no 8BITMIME, RFC 6152).
/// Every other byte stays as it is. None when nothing changes, or when the
/// message still isn't 7-bit after it: headers beyond ASCII need SMTPUTF8,
/// and an attached message can't be base64 (RFC 2046 section 5.2.1).
pub fn seven_bit(raw: &[u8]) -> Option<Vec<u8>> {
    let message = MessageParser::default().parse(raw)?;
    let mut parts = Vec::new();
    for part in &message.parts {
        if matches!(part.body, PartType::Multipart(_)) {
            continue;
        }
        let header = part.offset_header as usize..part.offset_body as usize;
        let body = part.offset_body as usize..part.offset_end as usize;
        if raw.get(body.clone())?.is_ascii() {
            continue;
        }
        if matches!(part.body, PartType::Message(_)) {
            return None;
        }
        parts.push((header, body));
    }
    if parts.is_empty() {
        return None;
    }
    parts.sort_by_key(|(header, _)| header.start);
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 3);
    let mut copied = 0;
    for (header, body) in parts {
        // A part inside one already rewritten is in its body.
        if header.start < copied {
            return None;
        }
        out.extend_from_slice(&raw[copied..header.start]);
        out.extend_from_slice(&header_with_encoding(&raw[header], "base64"));
        out.extend_from_slice(super::base64_lines(&raw[body.clone()]).as_bytes());
        copied = body.end;
    }
    out.extend_from_slice(&raw[copied..]);
    out.is_ascii().then_some(out)
}

/// A part's header block, blank line included, saying its body is in
/// `encoding`: any Content-Transfer-Encoding field goes, and one that says
/// `encoding` comes before the blank line.
fn header_with_encoding(header: &[u8], encoding: &str) -> Vec<u8> {
    let field = format!("Content-Transfer-Encoding: {encoding}\r\n");
    let mut out = Vec::with_capacity(header.len() + field.len());
    let mut dropping = false;
    let mut lines = header.split_inclusive(|&byte| byte == b'\n').peekable();
    while let Some(line) = lines.next() {
        if lines.peek().is_none() && matches!(line, b"\r\n" | b"\n") {
            out.extend_from_slice(field.as_bytes());
            out.extend_from_slice(line);
            return out;
        }
        let continuation = line
            .first()
            .is_some_and(|&byte| byte == b' ' || byte == b'\t');
        if !continuation {
            dropping = line
                .get(..26)
                .is_some_and(|name| name.eq_ignore_ascii_case(b"content-transfer-encoding:"));
        }
        if !dropping {
            out.extend_from_slice(line);
        }
    }
    // A header block without its blank line ends the message.
    out.extend_from_slice(field.as_bytes());
    out.extend_from_slice(b"\r\n");
    out
}

/// `entity` as RFC 3156 section 3 has signed data: in 7 bits and with no
/// whitespace at line ends, since gateways that convert 8-bit mail or trim
/// lines would break the signature. Parts that need it go in
/// quoted-printable, which keeps format=flowed's trailing spaces, or base64,
/// down through multiparts and forwarded messages. None for an entity that
/// doesn't parse.
pub fn seven_bit_for_signing(entity: &[u8]) -> Option<Vec<u8>> {
    signable(entity, 0)
}

/// [`seven_bit_for_signing`] for an entity `depth` messages down.
fn signable(entity: &[u8], depth: usize) -> Option<Vec<u8>> {
    let parsed = MessageParser::default().parse(entity)?;
    let mut out = Vec::with_capacity(entity.len() + entity.len() / 4);
    let mut at = 0;
    for part in &parsed.parts {
        let (start, body, end) = (
            part.offset_header as usize,
            part.offset_body as usize,
            part.offset_end as usize,
        );
        if start < at || body < start || end < body || end > entity.len() {
            return None;
        }
        out.extend(trim_line_ends(&entity[at..start]));
        at = end;
        let (header, content) = (&entity[start..body], &entity[body..end]);
        let declared = part
            .content_transfer_encoding()
            .map(|encoding| encoding.trim().to_ascii_lowercase());
        let unencoded = matches!(declared.as_deref(), None | Some("7bit" | "8bit" | "binary"));
        let relabel = matches!(declared.as_deref(), Some("8bit" | "binary")).then_some("7bit");
        let (kind, subtype) = part.content_type().map_or(("text", "plain"), |ct| {
            (ct.ctype(), ct.subtype().unwrap_or_default())
        });
        let message = kind.eq_ignore_ascii_case("message")
            && ["rfc822", "global"]
                .iter()
                .any(|known| subtype.eq_ignore_ascii_case(known));
        if let PartType::Multipart(_) = part.body {
            // Its parts follow, each made 7-bit in turn.
            out.extend(clean_header(header, relabel));
            at = body;
        } else if !unencoded {
            // Already 7-bit, and decoders drop whitespace at line ends.
            out.extend(clean_header(header, None));
            out.extend(trim_line_ends(content));
        } else if message {
            // A forwarded message can't be encoded (RFC 2046 section 5.2.1),
            // so its own parts are. One with 8-bit headers goes in base64, as
            // the message builder sends it when 8bit can't carry it.
            let inner = if depth < 8 {
                signable(content, depth + 1)
            } else {
                None
            };
            match inner.filter(|inner| inner.is_ascii()) {
                Some(inner) => {
                    out.extend(clean_header(header, relabel));
                    out.extend(inner);
                }
                None => {
                    out.extend(clean_header(header, Some("base64")));
                    out.extend(super::base64_lines(content).into_bytes());
                }
            }
        } else if !needs_encoding(content) {
            out.extend(clean_header(header, None));
            out.extend_from_slice(content);
        } else if kind.eq_ignore_ascii_case("text") && crlf_lines(content) {
            out.extend(clean_header(header, Some("quoted-printable")));
            out.extend(quoted_printable(content));
        } else {
            out.extend(clean_header(header, Some("base64")));
            out.extend(super::base64_lines(content).into_bytes());
        }
    }
    out.extend(trim_line_ends(&entity[at..]));
    Some(out)
}

/// Whether an unencoded body can't be signed as it is: 8-bit, with trailing
/// whitespace or lines too long, or with a line starting "From ", which mail
/// stores turn into ">From " (RFC 3156 section 3).
fn needs_encoding(body: &[u8]) -> bool {
    !body.is_ascii()
        || !crlf_lines(body)
        || body.split(|&byte| byte == b'\n').any(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            line.ends_with(b" ")
                || line.ends_with(b"\t")
                || line.starts_with(b"From ")
                || line.len() > 998
        })
}

/// Whether `body` is text: no NUL, and every line ending in CRLF.
fn crlf_lines(body: &[u8]) -> bool {
    body.iter().enumerate().all(|(i, &byte)| match byte {
        0 => false,
        b'\r' => body.get(i + 1) == Some(&b'\n'),
        b'\n' => i > 0 && body[i - 1] == b'\r',
        _ => true,
    })
}

/// CRLF-delimited `text` in quoted-printable (RFC 2045 section 6.7): lines of
/// at most 76 characters, whitespace at a line's end and "From " at its start
/// encoded. mail-builder's encoder leaves "From " as it is.
fn quoted_printable(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + text.len() / 4);
    for (index, line) in text.split(|&byte| byte == b'\n').enumerate() {
        if index > 0 {
            out.extend_from_slice(b"\r\n");
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut width = 0;
        for (i, &byte) in line.iter().enumerate() {
            let literal = match byte {
                b' ' | b'\t' => i + 1 < line.len(),
                b'F' => !(i == 0 && line.starts_with(b"From ")),
                b'=' => false,
                33..=126 => true,
                _ => false,
            };
            let size = if literal { 1 } else { 3 };
            // A soft line break keeps the line, with its "=", within 76.
            if width + size > 75 {
                out.extend_from_slice(b"=\r\n");
                width = 0;
            }
            if literal {
                out.push(byte);
            } else {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.extend_from_slice(&[
                    b'=',
                    HEX[usize::from(byte >> 4)],
                    HEX[usize::from(byte & 15)],
                ]);
            }
            width += size;
        }
    }
    out
}

/// A part's header block, blank line included, with no whitespace at line
/// ends, and with `encoding` as its Content-Transfer-Encoding when given. A
/// folded line of only whitespace goes (RFC 3156 section 3), as trimming it
/// would end the block.
fn clean_header(header: &[u8], encoding: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(header.len());
    for line in header.split(|&byte| byte == b'\n') {
        let line = line.trim_ascii_end();
        if !line.is_empty() {
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(b"\r\n");
    match encoding {
        Some(encoding) => header_with_encoding(&out, encoding),
        None => out,
    }
}

/// `bytes` without spaces or tabs at the end of its lines.
fn trim_line_ends(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        if matches!(byte, b'\r' | b'\n') {
            while out.last().is_some_and(|&last| matches!(last, b' ' | b'\t')) {
                out.pop();
            }
        }
        out.push(byte);
    }
    while out.last().is_some_and(|&last| matches!(last, b' ' | b'\t')) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_parser::MimeHeaders;

    fn parsed(raw: &[u8]) -> mail_parser::Message<'_> {
        MessageParser::default().parse(raw).unwrap()
    }

    #[test]
    fn sends_eight_bit_parts_as_base64() {
        let raw = "From: a@example.com\r\nTo: b@example.com\r\nSubject: Hi\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
--outer\r\nContent-Type: multipart/alternative; boundary=\"inner\"\r\n\r\n\
--inner\r\nContent-Type: text/plain; charset=utf-8; format=flowed; delsp=no\r\n\
Content-Transfer-Encoding: 8bit\r\n\r\nGrüße aus \r\nBerlin\r\n\
--inner\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n\
<p>Hi</p>\r\n--inner--\r\n\
--outer\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--outer--\r\n";
        let seven = seven_bit(raw.as_bytes()).unwrap();
        assert!(seven.is_ascii());
        let before = parsed(raw.as_bytes());
        let after = parsed(&seven);
        assert_eq!(after.body_text(0), before.body_text(0));
        assert_eq!(after.body_text(0).as_deref(), Some("Grüße aus \r\nBerlin"));
        assert_eq!(after.body_html(0), before.body_html(0));
        assert_eq!(after.attachment(0).unwrap().contents(), [0, 1, 2]);
        let text = after.text_part(0).unwrap();
        assert_eq!(
            text.content_type().unwrap().attribute("format"),
            Some("flowed")
        );
        let text_header = &seven[text.offset_header as usize..text.offset_body as usize];
        let text_header = String::from_utf8_lossy(text_header);
        assert!(text_header.contains("Content-Transfer-Encoding: base64\r\n\r\n"));
        assert!(!text_header.contains("8bit"));
        // The HTML part and the attachment come through as they were.
        let html = String::from_utf8_lossy(&seven);
        assert!(html.contains("Content-Transfer-Encoding: 7bit\r\n\r\n<p>Hi</p>\r\n--inner--"));
        assert!(html.contains("Content-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--outer--"));
    }

    #[test]
    fn rewrites_a_single_part_message() {
        let raw = "From: a@example.com\r\nSubject: Hi\r\nContent-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: 8bit\r\nMIME-Version: 1.0\r\n\r\nCafé\r\n";
        let seven = seven_bit(raw.as_bytes()).unwrap();
        assert!(seven.is_ascii());
        let after = parsed(&seven);
        assert_eq!(after.body_text(0).as_deref(), Some("Café\r\n"));
        assert_eq!(after.subject(), Some("Hi"));
        // A part without the field gets one.
        let raw = "Subject: Hi\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nCafé";
        let seven = seven_bit(raw.as_bytes()).unwrap();
        assert_eq!(parsed(&seven).body_text(0).as_deref(), Some("Café"));
    }

    #[test]
    fn leaves_what_it_cannot_make_seven_bit() {
        // Already 7-bit.
        assert!(seven_bit(b"Subject: Hi\r\n\r\nHello\r\n").is_none());
        // A header beyond ASCII needs SMTPUTF8 instead.
        assert!(seven_bit("Subject: Grüße\r\n\r\nCafé\r\n".as_bytes()).is_none());
        // An attached message must stay 7bit or 8bit.
        let raw = "Subject: Fwd\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
Content-Type: message/rfc822\r\n\r\nSubject: Inner\r\nContent-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: 8bit\r\n\r\nCafé\r\n--b--\r\n";
        assert!(seven_bit(raw.as_bytes()).is_none());
    }

    #[test]
    fn signs_parts_in_seven_bits_without_trailing_whitespace() {
        let raw = "Content-Type: multipart/mixed; boundary=\"outer\"\r\nContent-Transfer-Encoding: 8bit\r\n\r\n\
--outer\r\nContent-Type: multipart/alternative; boundary=\"inner\"\r\n\r\n\
--inner\r\nContent-Type: text/plain; charset=utf-8; format=flowed; delsp=no\r\n\
Content-Transfer-Encoding: 8bit\r\n\r\nGrüße aus \r\nBerlin.\r\nFrom here on, a line mail stores change.\r\n\
--inner\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n\
<p>Grüße</p>\r\n--inner--\r\n\
--outer\r\nContent-Type: text/plain; name=notes.txt\r\n\
Content-Disposition: attachment; filename=notes.txt \r\n\r\nNotes  \r\n\
--outer\r\nContent-Type: message/rfc822\r\nContent-Transfer-Encoding: 8bit\r\n\r\n\
From: carol@example.org\r\nSubject: Forwarded\r\nContent-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: 8bit\r\n\r\nCafé au lait  \r\nFrom the café\r\n--outer--\r\n";
        let signed = seven_bit_for_signing(raw.as_bytes()).unwrap();
        assert!(signed.is_ascii());
        for line in signed.split(|&byte| byte == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let shown = String::from_utf8_lossy(line);
            assert!(!line.ends_with(b" ") && !line.ends_with(b"\t"), "{shown}");
            assert!(!line.starts_with(b"From "), "{shown}");
        }
        assert!(signed.starts_with(
            b"Content-Type: multipart/mixed; boundary=\"outer\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n"
        ));
        // Each part reads as it did.
        let (before, after) = (parsed(raw.as_bytes()), parsed(&signed));
        assert_eq!(after.body_text(0), before.body_text(0));
        assert_eq!(after.body_html(0), before.body_html(0));
        let files = |message: &mail_parser::Message| {
            message
                .attachments()
                .filter(|part| part.message().is_none())
                .map(|part| part.contents().to_vec())
                .collect::<Vec<_>>()
        };
        assert_eq!(files(&after), files(&before));
        assert_eq!(files(&after), [b"Notes  ".to_vec()]);
        let forwarded = |message: &mail_parser::Message| {
            message
                .attachments()
                .find_map(|part| part.message())
                .and_then(|message| message.body_text(0))
                .map(|text| text.into_owned())
        };
        assert_eq!(forwarded(&after), forwarded(&before));
        let text = forwarded(&after).unwrap();
        assert!(text.contains("Café au lait  ") && text.contains("From the café"));
        // 7-bit parts with nothing to protect stay as they are.
        let plain = b"Content-Type: text/plain\r\n\r\nHello\r\n";
        assert_eq!(seven_bit_for_signing(plain).unwrap(), plain);
        assert_eq!(
            quoted_printable(b"From x=1 \t\r\nCaf\xc3\xa9 \r\n"),
            b"=46rom x=3D1 =09\r\nCaf=C3=A9=20\r\n"
        );
        // A folded line of only whitespace would end the header block.
        assert_eq!(
            clean_header(
                b"Content-Type: text/plain;\r\n \r\n name=a.txt \r\nContent-Transfer-Encoding: 8bit\r\n\r\n",
                Some("quoted-printable")
            ),
            b"Content-Type: text/plain;\r\n name=a.txt\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n"
        );
    }
}
