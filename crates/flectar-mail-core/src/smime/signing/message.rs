//! RFC 9788 §5.2.1 and RFC 8551 §3.5.3. Protect the visible headers and
//! the complete MIME entity. Only the envelope knows the blind recipients.

use super::{Result, SigningError};
use crate::{
    mime::{base64_lines, seven_bit_for_signing},
    smime::{Address, MAX_HEADERS, MAX_MESSAGE, content, envelope, signer},
};
use mail_parser::HeaderName;

pub(super) struct Prepared {
    outer: Vec<u8>,
    pub(super) entity: Vec<u8>,
}

pub(super) fn prepare(raw: &[u8], sender: &str) -> Result<Prepared> {
    if raw.len() > MAX_MESSAGE {
        return Err(SigningError::Limit);
    }
    let (headers, body) = envelope::split(raw).map_err(|e| match e {
        crate::smime::Failure::Limit => SigningError::Limit,
        _ => SigningError::InvalidMessage,
    })?;
    if !matches!(
        signer::compare(&headers, HeaderName::From, &[]),
        Address::Single { email, .. } if email.eq_ignore_ascii_case(sender)
    ) || headers.header(HeaderName::Sender).is_some()
    {
        return Err(SigningError::WrongSender);
    }

    // Only the app's message builder supplies input. Copy complete fields,
    // including continuation lines. Never rebuild a display name or a list.
    let mut outer = Vec::new();
    let mut entity = Vec::new();
    let mut offset = 0;
    for header in headers.headers() {
        let start = header.offset_field() as usize;
        let end = header.offset_end() as usize;
        let field = raw
            .get(start..end)
            .and_then(|v| v.strip_suffix(b"\r\n"))
            .filter(|_| start == offset)
            .ok_or(SigningError::InvalidMessage)?;
        offset = end;
        match header.name {
            HeaderName::Bcc => continue,
            HeaderName::MimeVersion => (),
            HeaderName::ContentType => {
                entity.extend_from_slice(field);
                entity.extend_from_slice(b";\r\n hp=\"clear\"\r\n");
                continue;
            }
            HeaderName::ContentTransferEncoding => {
                entity.extend_from_slice(field);
                entity.extend_from_slice(b"\r\n");
                continue;
            }
            _ => {
                entity.extend_from_slice(field);
                entity.extend_from_slice(b"\r\n");
            }
        }
        outer.extend_from_slice(field);
        outer.extend_from_slice(b"\r\n");
    }
    if offset + 2 + body.len() != raw.len()
        || headers.header(HeaderName::ContentType).is_none()
        || headers.header(HeaderName::MimeVersion).is_none()
    {
        return Err(SigningError::InvalidMessage);
    }
    if outer.len() + 256 > MAX_HEADERS || entity.len() + 128 > MAX_HEADERS {
        return Err(SigningError::Limit);
    }
    entity.extend_from_slice(b"\r\n");
    entity.extend_from_slice(body);
    content::parse_with_reserve(&entity, 2)?.ok_or(SigningError::InvalidMessage)?;
    let entity = seven_bit_for_signing(&entity).ok_or(SigningError::InvalidMessage)?;
    if !transport_safe(&outer) || !transport_safe(&entity) {
        return Err(SigningError::Unsupported);
    }
    // Space for the second part, including up to seven 64 KiB certificates.
    if outer.len() + entity.len() + 768 * 1024 > MAX_MESSAGE {
        return Err(SigningError::Limit);
    }
    Ok(Prepared { outer, entity })
}

fn transport_safe(bytes: &[u8]) -> bool {
    bytes.is_ascii()
        && bytes.split_inclusive(|&b| b == b'\n').all(|line| {
            let line = line.strip_suffix(b"\r\n").unwrap_or(line);
            line.len() <= 998 && !line.iter().any(|b| matches!(b, b'\r' | b'\n' | 0))
        })
}

impl Prepared {
    pub(super) fn attach(self, cms: &[u8]) -> Result<Vec<u8>> {
        let boundary = format!("flectar-{:032x}", rand::random::<u128>());
        let start = format!(
            "Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\";\r\n \
             micalg=sha-256; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n"
        );
        // The CRLF before the delimiter belongs to the delimiter, even if
        // the first entity itself already ends in CRLF (RFC 2046 §5.1.1).
        let end = format!(
            "\r\n--{boundary}\r\n\
             Content-Type: application/pkcs7-signature; name=\"smime.p7s\"\r\n\
             Content-Transfer-Encoding: base64\r\n\
             Content-Disposition: attachment; filename=\"smime.p7s\"\r\n\r\n{}\r\n--{boundary}--\r\n",
            base64_lines(cms)
        );
        let size = self.outer.len() + start.len() + self.entity.len() + end.len();
        if size > MAX_MESSAGE {
            return Err(SigningError::Limit);
        }
        let mut wire = self.outer;
        wire.reserve(size - wire.len());
        wire.extend_from_slice(start.as_bytes());
        wire.extend_from_slice(&self.entity);
        wire.extend_from_slice(end.as_bytes());
        Ok(wire)
    }
}
