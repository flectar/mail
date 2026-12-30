//! The original MIME is the signature input. Only after a match may its
//! transfer encoding, charset, flowed text and HTML be decoded for reading.

use super::Preview;
use crate::mime;
use mail_parser::{Message, MessageParser, MimeHeaders};

pub(super) fn parse(raw: &[u8]) -> Option<Message<'_>> {
    // Limit part headers and MIME boundaries before building a message tree.
    // Even a small message can contain many nested messages or empty parts.
    let mut budget = 512;
    for line in raw.split(|b| *b == b'\n') {
        if line.starts_with(b"--")
            || line
                .get(..12)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"content-type"))
        {
            if budget == 0 {
                return None;
            }
            budget -= 1;
        }
    }
    MessageParser::default().parse(raw)
}

pub(super) fn preview(signed: &[u8]) -> Option<Preview> {
    let parsed = parse(signed)?;
    if parsed
        .text_part(0)
        .is_some_and(|part| part.is_encoding_problem)
    {
        return None;
    }
    let text = mime::first_body_text(&parsed).unwrap_or_default();
    let attachments = parsed
        .attachments()
        .enumerate()
        .map(|(index, part)| {
            mime::attachment_name(&parsed, part)
                .map(|name| crate::safe_filename(&mime::shown_attachment_name(&name)))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| mime::unnamed_attachment_name(index as i64 + 1))
        })
        .collect();
    Some(Preview {
        text: mime::without_bidi_controls(&text).into_owned(),
        attachments,
    })
}

// A mailing list can wrap a signed message. Recognize such parts to explain
// the result, without ever checking them on behalf of the outer message.
pub(super) fn nested(raw: &[u8]) -> bool {
    let Some(parsed) = parse(raw) else {
        return false;
    };
    let mut pending = vec![&parsed];
    while let Some(message) = pending.pop() {
        for part in &message.parts {
            if let Some(inner) = part.message() {
                pending.push(inner);
            }
            let Some(kind) = part.content_type() else {
                continue;
            };
            if !kind.ctype().eq_ignore_ascii_case("application") {
                continue;
            }
            let sub = kind.subtype().unwrap_or_default();
            if sub.eq_ignore_ascii_case("pkcs7-signature")
                || sub.eq_ignore_ascii_case("x-pkcs7-signature")
                || ((sub.eq_ignore_ascii_case("pkcs7-mime")
                    || sub.eq_ignore_ascii_case("x-pkcs7-mime"))
                    && kind
                        .attribute("smime-type")
                        .is_some_and(|v| v.eq_ignore_ascii_case("signed-data")))
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_text_and_attachment_names_without_opening_anything() {
        let entity = b"Content-Type: multipart/mixed; boundary=part\r\n\r\n\
            --part\r\nContent-Type: text/plain; charset=utf-8\r\n\
            Content-Transfer-Encoding: quoted-printable\r\n\r\nGr=C3=BC=C3=9Fe=E2=80=AE\r\n\
            --part\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename*=utf-8''K%C3%B6ln%E2%80%AE.pdf\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nU2VjcmV0\r\n--part--\r\n";
        let result = preview(entity).unwrap();
        assert_eq!(result.text.trim(), "Grüße");
        assert_eq!(result.attachments, ["Köln.pdf"]);
    }

    #[test]
    fn base64_html_is_read_as_text() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let html = "<p>A &amp; B</p><img src='https://example.test/hidden.png'>";
        let entity = format!(
            "Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
            STANDARD.encode(html)
        );
        let result = preview(entity.as_bytes()).unwrap();
        assert_eq!(result.text.trim(), "A & B");
        assert!(result.attachments.is_empty());
    }
}
