//! The original MIME is the signature input. Only after a match may its
//! transfer encoding, charset, flowed text and HTML be decoded for reading.

use super::{Failure, MAX_HEADERS, PREVIEW_BYTES, Preview, Result};
use crate::mime;
use mail_parser::{
    Message, MessageParser, MessagePart, MimeHeaders, PartType, parsers::MessageStream,
};

const MAX_PARTS: usize = 512;

// Walk the declared boundaries with the reader's own scanner before it
// allocates a tree. A patch or a log may have thousands of lines beginning
// with "--" or "Content-Type" that are just body text.
fn check_parts(mut raw: &[u8]) -> Result<usize> {
    let parser = MessageParser::new()
        .with_mime_headers()
        .default_header_ignore();
    let mut boundaries = Vec::new();
    let mut digest = false;
    'part: for count in 1..=MAX_PARTS {
        let mut headers = MessageStream::new(&raw[..raw.len().min(MAX_HEADERS)]);
        let mut part = MessagePart::default();
        if !headers.parse_headers(&parser, &mut part.headers) {
            return if raw.len() > MAX_HEADERS {
                Err(Failure::Limit)
            } else {
                Ok(count - 1)
            };
        }
        raw = &raw[headers.offset()..];
        let mut body = MessageStream::new(raw);
        let kind = part.content_type();
        // As in mail-parser, enter a multipart only on finding its first
        // delimiter. Otherwise this is a leaf of the enclosing multipart.
        if let Some(kind) = kind.filter(|k| k.ctype() == "multipart")
            && let Some(boundary) = kind.attribute("boundary")
            && body.seek_next_part(boundary.as_bytes())
        {
            digest = kind.subtype() == Some("digest");
            boundaries.push((boundary.as_bytes().to_vec(), digest));
            // Only delimiters after a part are tested for a closing "--".
            body.skip_crlf();
            raw = &raw[body.offset()..];
            continue;
        }
        if kind.map_or(digest, |k| {
            k.ctype() == "message" && matches!(k.subtype(), Some("rfc822" | "global"))
        }) && !part.content_transfer_encoding().is_some_and(|e| {
            e.eq_ignore_ascii_case("base64") || e.eq_ignore_ascii_case("quoted-printable")
        }) {
            // Inside multipart/digest, message/rfc822 is the default.
            digest = false;
            continue;
        }
        while let Some((boundary, is_digest)) = boundaries.last() {
            if !body.seek_next_part(boundary) {
                break;
            }
            if !body.is_multipart_end() {
                digest = *is_digest;
                raw = &raw[body.offset()..];
                continue 'part;
            }
            boundaries.pop();
        }
        return Ok(count);
    }
    Err(Failure::Limit)
}

pub(super) fn parse(raw: &[u8]) -> Result<Option<Message<'_>>> {
    parse_with_reserve(raw, 0)
}

/// An outgoing detached signature adds the wrapper and the signature part.
/// Reserve their places before asking the provider to sign anything.
pub(super) fn parse_with_reserve(raw: &[u8], reserve: usize) -> Result<Option<Message<'_>>> {
    let budget = MAX_PARTS.checked_sub(reserve).ok_or(Failure::Limit)?;
    if check_parts(raw)? > budget {
        return Err(Failure::Limit);
    }
    let Some(parsed) = MessageParser::default().parse(raw) else {
        return Ok(None);
    };
    // Encoded message/rfc822 bodies only become visible after decoding.
    if tree_parts(&parsed)? > budget {
        return Err(Failure::Limit);
    }
    Ok(Some(parsed))
}

fn tree_parts(parsed: &Message<'_>) -> Result<usize> {
    let mut pending = vec![parsed];
    let mut left = MAX_PARTS;
    while let Some(message) = pending.pop() {
        left = left
            .checked_sub(message.parts.len())
            .ok_or(Failure::Limit)?;
        pending.extend(message.attachments().filter_map(|part| part.message()));
    }
    Ok(MAX_PARTS - left)
}

#[cfg(test)]
#[track_caller]
pub(super) fn assert_part_count(raw: &[u8]) {
    let parsed = MessageParser::default().parse(raw).unwrap();
    assert_eq!(check_parts(raw).unwrap(), tree_parts(&parsed).unwrap());
}

pub(super) fn preview(signed: &[u8]) -> Result<Option<Preview>> {
    let Some(parsed) = parse(signed)? else {
        return Ok(None);
    };
    Ok(render(&parsed, false))
}

pub(super) fn render(message: &Message<'_>, encrypted: bool) -> Option<Preview> {
    let mut preview = Preview::default();
    preview.read(message, 0, encrypted)?;
    Some(preview)
}

// RFC 9788 §4.5.3. A compatibility copy of protected headers is
// decorative only in a marked text part inside encryption.
fn legacy_display(part: &MessagePart<'_>) -> bool {
    (part.is_content_type("text", "plain") || part.is_content_type("text", "html"))
        && part
            .content_type()
            .and_then(|kind| kind.attribute("hp-legacy-display"))
            == Some("1")
}

fn after_headers(mut text: &str) -> Option<&str> {
    while let Some((line, rest)) = text.split_once('\n') {
        if line.is_empty() || line == "\r" {
            return Some(rest);
        }
        text = rest;
    }
    None
}

impl Preview {
    // Limit the copy, including separators, at a UTF-8 character boundary.
    // Once the view is full, keep checking encodings and listing files.
    fn append(&mut self, text: &str) {
        if self.partial || text.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            if PREVIEW_BYTES - self.text.len() < 2 {
                self.partial = true;
                return;
            }
            self.text.push_str("\n\n");
        }
        let end = text.floor_char_boundary(PREVIEW_BYTES - self.text.len());
        self.text
            .push_str(&mime::without_bidi_controls(&text[..end]));
        self.partial = end < text.len();
    }

    fn read(&mut self, message: &Message<'_>, depth: usize, encrypted: bool) -> Option<()> {
        for part in message.text_bodies() {
            if part.is_encoding_problem {
                return None;
            }
            if self.partial {
                continue;
            }
            let legacy = encrypted && legacy_display(part);
            match &part.body {
                PartType::Text(text) => {
                    let text = if legacy {
                        after_headers(text).unwrap_or(text)
                    } else {
                        text
                    };
                    let end = text.floor_char_boundary(PREVIEW_BYTES - self.text.len());
                    let format = mime::flowed::Format::of(part.content_type());
                    self.append(&format.read(&text[..end]));
                    self.partial |= end < text.len();
                }
                PartType::Html(html) => {
                    let left = PREVIEW_BYTES - self.text.len();
                    self.append(&mime::html_description_prefix(html, left, legacy));
                }
                _ => (),
            }
        }

        for part in message.attachments() {
            let inner = part.message();
            let name = mime::attachment_name(message, part);
            // On a decoding error mail-parser can move an inline text to
            // attachments. Don't present the other text as the whole body.
            if part.is_encoding_problem
                && name.as_deref().is_none_or(str::is_empty)
                && !part
                    .content_disposition()
                    .is_some_and(|d| d.is_attachment())
                && (part.content_type().is_none()
                    || part.is_content_type("text", "plain")
                    || part.is_content_type("text", "html"))
            {
                return None;
            }
            let name = name
                .or_else(|| mime::message_file_name(inner?.subject()?))
                .map(|name| crate::safe_filename(&mime::shown_attachment_name(&name)))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| {
                    mime::unnamed_attachment_name(self.attachments.len() as i64 + 1)
                });
            self.attachments.push(name);
            if let Some(inner) = inner {
                if depth >= mime::MAX_EMBEDDED_DEPTH {
                    self.partial = true;
                    continue;
                }
                // Use the reader's forwarded header lines, without producing
                // a second HTML rendering or copying a whole nested body.
                if !self.partial {
                    self.append(&mime::message_text(&mime::EmbeddedMessage {
                        headers: mime::EmbeddedHeaders::of(inner),
                        ..Default::default()
                    }));
                }
                // A forwarded message has its own protection.
                self.read(inner, depth + 1, false)?;
            }
        }
        Some(())
    }
}

// A mailing list can wrap a signed message. Recognize such parts to explain
// the result, without ever checking them on behalf of the outer message.
pub(super) fn nested(raw: &[u8]) -> Result<bool> {
    let Some(parsed) = parse(raw)? else {
        return Ok(false);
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
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};

    #[test]
    fn the_walk_and_parser_count_the_same_parts_in_each_example() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/smime/examples");
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "eml") {
                let raw = std::fs::read(path).unwrap();
                assert_part_count(&raw);
            }
        }
    }

    #[test]
    fn a_missing_inner_boundary_keeps_the_outer_part_limit() {
        let parts = "--f\nContent-Type: text/plain\n\nbody\n".repeat(MAX_PARTS);
        let raw = format!(
            "Content-Type: multipart/mixed; boundary=f\n\n\
            --f\nContent-Type: multipart/mixed; boundary=absent\n\nbody\n{parts}--f--\n"
        );
        assert_eq!(check_parts(raw.as_bytes()).unwrap_err(), Failure::Limit);
    }

    #[test]
    fn a_closing_first_delimiter_does_not_end_the_count() {
        let parts = "--f\nContent-Type: text/plain\n\nbody\n".repeat(MAX_PARTS);
        let raw = format!(
            "Content-Type: multipart/mixed; boundary=f\n\n\
            --f--\nContent-Type: text/plain\n\nbody\n{parts}--f--\n"
        );
        assert_eq!(check_parts(raw.as_bytes()).unwrap_err(), Failure::Limit);
    }

    #[test]
    fn undecodable_text_among_mixed_parts_prevents_a_partial_reading() {
        for kind in ["Content-Type: text/plain\n", ""] {
            let raw = format!(
                "Content-Type: multipart/mixed; boundary=p\n\n\
                --p\nContent-Type: text/plain\n\nFirst\n\
                --p\n{kind}Content-Transfer-Encoding: base64\n\n!!\n--p--\n"
            );
            assert!(preview(raw.as_bytes()).unwrap().is_none());
        }
    }

    #[test]
    fn undecodable_html_is_not_an_empty_message() {
        let raw = b"Content-Type: text/html\nContent-Transfer-Encoding: base64\n\n!!";
        assert!(preview(raw).unwrap().is_none());
    }

    #[test]
    fn unreadable_files_still_have_names() {
        let raw = b"Content-Type: multipart/mixed; boundary=p\n\n\
            --p\nContent-Type: text/plain\n\nBody\n\
            --p\nContent-Type: application/pdf; name=file.pdf\nContent-Transfer-Encoding: base64\n\n!!\n\
            --p\nContent-Type: text/plain; name=notes.txt\nContent-Transfer-Encoding: base64\n\n!!\n\
            --p\nContent-Disposition: attachment\nContent-Transfer-Encoding: base64\n\n!!\n--p--\n";
        let result = preview(raw).unwrap().unwrap();
        assert_eq!(result.text, "Body");
        assert_eq!(
            result.attachments,
            ["file.pdf", "notes.txt", "attachment-3"]
        );
    }

    #[test]
    fn carried_parts_share_the_budget_even_when_encoded() {
        let parts = "--f\nContent-Type: text/plain\n\nbody\n".repeat(MAX_PARTS - 1);
        let entity = format!("Content-Type: multipart/mixed; boundary=f\n\n{parts}--f--\n");
        assert!(parse(entity.as_bytes()).unwrap().is_some());
        let mail = format!(
            "Content-Type: message/rfc822\nContent-Transfer-Encoding: base64\n\n{}",
            STANDARD.encode(entity)
        );
        assert!(matches!(preview(mail.as_bytes()), Err(Failure::Limit)));
    }

    #[test]
    fn read_text_and_attachment_names_without_opening_anything() {
        let entity = b"Content-Type: multipart/mixed; boundary=part\r\n\r\n\
            --part\r\nContent-Type: text/plain; charset=utf-8\r\n\
            Content-Transfer-Encoding: quoted-printable\r\n\r\nGr=C3=BC=C3=9Fe=E2=80=AE\r\n\
            --part\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename*=utf-8''K%C3%B6ln%E2%80%AE.pdf\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nU2VjcmV0\r\n--part--\r\n";
        let result = preview(entity).unwrap().unwrap();
        assert_eq!(result.text.trim(), "Grüße");
        assert_eq!(result.attachments, ["Köln.pdf"]);
    }

    #[test]
    fn base64_html_is_read_as_text() {
        let html = "<p>A &amp; B</p><img src='https://example.test/hidden.png'>";
        let entity = format!(
            "Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
            STANDARD.encode(html)
        );
        let result = preview(entity.as_bytes()).unwrap().unwrap();
        assert_eq!(result.text.trim(), "A & B");
        assert!(result.attachments.is_empty());
    }

    #[test]
    fn text_on_both_sides_of_an_attachment() {
        let raw = b"Content-Type: multipart/mixed; boundary=p\n\n\
            --p\nContent-Type: text/plain\n\nBefore\n\
            --p\nContent-Type: application/pdf\n\
            Content-Disposition: attachment; filename=notes.pdf\n\nPDF\n\
            --p\nContent-Type: text/plain; format=flowed\n\nAfter \nfile\n--p--\n";
        let result = preview(raw).unwrap().unwrap();
        assert_eq!(result.text, "Before\n\nAfter file");
        assert_eq!(result.attachments, ["notes.pdf"]);
    }

    #[test]
    fn an_inline_image_does_not_hide_the_text() {
        let raw = b"Content-Type: multipart/mixed; boundary=p\n\n\
            --p\nContent-Type: image/png\nContent-Disposition: inline; filename=photo.png\n\nPNG\n\
            --p\nContent-Type: text/plain\n\nAfter picture\n--p--\n";
        let result = preview(raw).unwrap().unwrap();
        assert_eq!(result.text, "After picture");
        assert_eq!(result.attachments, ["photo.png"]);
    }

    #[test]
    fn a_carried_message_shows_its_headers_and_text() {
        let raw = b"Content-Type: message/rfc822\n\nSubject: Enclosed\n\
            Content-Type: multipart/mixed; boundary=p\n\n\
            --p\nContent-Type: text/plain\n\nFirst\n\
            --p\nContent-Type: text/plain\n\nLast\n--p--\n";
        let result = preview(raw).unwrap().unwrap();
        assert!(result.text.contains("Subject: Enclosed"));
        assert!(result.text.ends_with("First\n\nLast"));
        assert_eq!(result.attachments, ["Enclosed.eml"]);
    }

    #[test]
    fn a_later_text_with_bad_encoding_prevents_a_partial_reading() {
        let raw = b"Content-Type: multipart/mixed; boundary=p\n\n\
            --p\nContent-Type: text/plain\n\nFirst\n\
            --p\nContent-Type: multipart/alternative; boundary=a\n\n\
            --a\nContent-Type: text/plain\nContent-Transfer-Encoding: base64\n\n!!\n--a--\n--p--\n";
        assert!(preview(raw).unwrap().is_none());
    }

    #[test]
    fn the_preview_limit_counts_visible_text_across_parts() {
        let raw = format!(
            "Content-Type: multipart/mixed; boundary=p\n\n\
            --p\nContent-Type: text/plain\n\nFirst\n\
            --p\nContent-Type: text/plain; charset=utf-8\n\n{}é\n\
            --p\nContent-Type: application/pdf; name=notes.pdf\n\nPDF\n--p--\n",
            "x".repeat(PREVIEW_BYTES - "First\n\n".len() - 1)
        );
        let result = preview(raw.as_bytes()).unwrap().unwrap();
        assert!(result.partial);
        assert_eq!(result.text.len(), PREVIEW_BYTES - 1);
        assert!(result.text.starts_with("First\n\nx"));
        assert_eq!(result.attachments, ["notes.pdf"]);
    }

    #[test]
    fn html_preview_keeps_link_destinations_after_a_long_head() {
        let raw = format!(
            "Content-Type: text/html\n\n<head><style>{}</style></head>\
            <p><a href='https://example.test/'>Visit</a></p>{}",
            " ".repeat(PREVIEW_BYTES),
            "z".repeat(PREVIEW_BYTES)
        );
        let result = preview(raw.as_bytes()).unwrap().unwrap();
        assert!(result.partial);
        assert_eq!(result.text.len(), PREVIEW_BYTES);
        assert!(result.text.starts_with("Visit <https://example.test/>"));
    }
}
