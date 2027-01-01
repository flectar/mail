//! RFC 8551 §§3.4–3.5. Preserve the signed entity, including header folding,
//! transfer encoding and trailing spaces. Never guess at a second encoding.

use super::{Failure, MAX_HEADERS, MAX_MESSAGE, Result, content};
use base64::{Engine, engine::general_purpose::STANDARD};
use der::{
    Decode, EncodingRules, SliceReader,
    asn1::{ObjectIdentifier, SequenceRef},
    oid::db::rfc5911::{ID_CT_AUTH_ENVELOPED_DATA, ID_ENVELOPED_DATA, ID_SIGNED_DATA},
};
use mail_parser::{ContentType, HeaderName, Message, MessageParser, MimeHeaders};

pub(super) struct Envelope<'a> {
    pub headers: Message<'a>,
    pub cms: Vec<u8>,
    pub detached: Option<Vec<u8>>,
}

fn pkcs7_mime(kind: &ContentType<'_>) -> bool {
    kind.ctype().eq_ignore_ascii_case("application")
        && kind.subtype().is_some_and(|s| {
            s.eq_ignore_ascii_case("pkcs7-mime") || s.eq_ignore_ascii_case("x-pkcs7-mime")
        })
}

// Both commands must agree before one can direct the reader to the other.
// Check the signature/encryption distinction only. The CMS decoder decides
// which encryption format is present, never the optional MIME parameter.
fn opaque_payload(kind: &ContentType<'_>, headers: &Message<'_>, body: &[u8]) -> Result<Vec<u8>> {
    let Some(hint) = parameter(kind, "smime-type")? else {
        return payload(headers, body);
    };
    let signed = hint.eq_ignore_ascii_case("signed-data");
    if !signed
        && !hint.eq_ignore_ascii_case("enveloped-data")
        && !hint.eq_ignore_ascii_case("authEnveloped-data")
    {
        return Err(Failure::Unsupported);
    }
    let cms = payload(headers, body)?;
    let outer = <&SequenceRef>::from_ber(&cms)?;
    let mut fields = SliceReader::new_with_encoding_rules(outer.as_bytes(), EncodingRules::Ber)?;
    match ObjectIdentifier::decode(&mut fields)? {
        ID_SIGNED_DATA if !signed => Err(Failure::Malformed),
        ID_CT_AUTH_ENVELOPED_DATA | ID_ENVELOPED_DATA if signed => Err(Failure::Malformed),
        _ => Ok(cms),
    }
}

pub(super) struct Opaque<'a> {
    pub headers: Message<'a>,
    pub cms: Vec<u8>,
}

// The stored type may have lost its parameters. Read the original before
// deciding whether to suggest the signature command or look for a key.
pub(super) fn opaque(raw: &[u8]) -> Result<Opaque<'_>> {
    if raw.len() > MAX_MESSAGE {
        return Err(Failure::Limit);
    }
    let (outer, body) = split(raw)?;
    let kind = outer.content_type().ok_or(Failure::Unsupported)?;
    if !pkcs7_mime(kind) {
        return Err(Failure::Unsupported);
    }
    Ok(Opaque {
        cms: opaque_payload(kind, &outer, body)?,
        headers: outer,
    })
}

pub(super) fn read(raw: &[u8]) -> Result<Envelope<'_>> {
    if raw.len() > MAX_MESSAGE {
        return Err(Failure::Limit);
    }
    let (outer, body) = split(raw)?;
    let kind = outer.content_type().ok_or(Failure::NoSignature)?;
    let sub = kind.subtype().unwrap_or_default();
    let (cms, detached) = if pkcs7_mime(kind) {
        (opaque_payload(kind, &outer, body)?, None)
    } else if kind.ctype().eq_ignore_ascii_case("multipart") && sub.eq_ignore_ascii_case("signed") {
        let protocol = parameter(kind, "protocol")?.ok_or(Failure::Malformed)?;
        let Some((media, subtype)) = protocol.split_once('/') else {
            return Err(Failure::Malformed);
        };
        if !media.eq_ignore_ascii_case("application")
            || !(subtype.eq_ignore_ascii_case("pkcs7-signature")
                || subtype.eq_ignore_ascii_case("x-pkcs7-signature"))
        {
            return Err(Failure::NoSignature);
        }
        let boundary = parameter(kind, "boundary")?.ok_or(Failure::Malformed)?;
        let (part, signature) = parts(body, boundary)?;
        // Use the same MIME parts as the reader, before canonicalization.
        let parsed = content::parse(raw)?.ok_or(Failure::Malformed)?;
        let Some([first, second]) = parsed.root_part().sub_parts() else {
            return Err(Failure::Malformed);
        };
        for (index, expected) in [(first, part), (second, signature)] {
            let p = parsed
                .parts
                .get(*index as usize)
                .ok_or(Failure::Malformed)?;
            let actual = raw
                .get(p.offset_header as usize..p.offset_end as usize)
                .ok_or(Failure::Malformed)?;
            if !std::ptr::eq(actual, expected) {
                return Err(Failure::Malformed);
            }
        }
        drop(parsed);
        let (headers, encoded) = split(signature)?;
        let sig_type = headers.content_type().ok_or(Failure::Malformed)?;
        if !sig_type.ctype().eq_ignore_ascii_case("application")
            || !sig_type.subtype().is_some_and(|s| {
                s.eq_ignore_ascii_case("pkcs7-signature")
                    || s.eq_ignore_ascii_case("x-pkcs7-signature")
            })
        {
            return Err(Failure::Malformed);
        }
        let cms = payload(&headers, encoded)?;
        (cms, Some(canonical(part)?))
    } else if (kind.ctype().eq_ignore_ascii_case("multipart")
        || kind.ctype().eq_ignore_ascii_case("message"))
        && content::nested(raw)?
    {
        return Err(Failure::NestedSignature);
    } else {
        return Err(Failure::NoSignature);
    };
    Ok(Envelope {
        headers: outer,
        cms,
        detached,
    })
}

fn parameter<'a>(kind: &'a ContentType<'_>, name: &str) -> Result<Option<&'a str>> {
    let mut found = kind
        .attributes()
        .unwrap_or_default()
        .iter()
        .filter(|a| a.name.eq_ignore_ascii_case(name));
    let value = found.next().map(|a| a.value.as_ref());
    if found.next().is_some() {
        return Err(Failure::Malformed);
    }
    Ok(value)
}

pub(super) fn split(raw: &[u8]) -> Result<(Message<'_>, &[u8])> {
    let mut offset = 0;
    for line in raw.split_inclusive(|&b| b == b'\n') {
        offset += line.len();
        if offset > MAX_HEADERS {
            return Err(Failure::Limit);
        }
        if line == b"\n" || line == b"\r\n" {
            let headers = MessageParser::default()
                .parse_headers(&raw[..offset])
                .ok_or(Failure::Malformed)?;
            for name in [HeaderName::ContentType, HeaderName::ContentTransferEncoding] {
                if headers.header_values(name).nth(1).is_some() {
                    return Err(Failure::Malformed);
                }
            }
            return Ok((headers, &raw[offset..]));
        }
    }
    Err(Failure::Malformed)
}

fn payload(headers: &Message<'_>, bytes: &[u8]) -> Result<Vec<u8>> {
    match headers.content_transfer_encoding() {
        Some(t) if t.eq_ignore_ascii_case("base64") => {
            let compact: Vec<_> = bytes
                .iter()
                .copied()
                // RFC 2045 §6.8 permits characters outside the alphabet.
                .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                .collect();
            STANDARD.decode(compact).map_err(|_| Failure::Malformed)
        }
        Some(t) if t.eq_ignore_ascii_case("binary") => Ok(bytes.to_vec()),
        _ => Err(Failure::Unsupported),
    }
}

// RFC 2046 §5.1.1. The CRLF just before each delimiter belongs to the
// delimiter. Match whole lines, never a boundary prefix inside a part.
fn parts<'a>(body: &'a [u8], boundary: &str) -> Result<(&'a [u8], &'a [u8])> {
    if boundary.is_empty() || boundary.len() > 70 || !boundary.is_ascii() || boundary.ends_with(' ')
    {
        return Err(Failure::Malformed);
    }
    let mut offset = 0;
    let mut start = None;
    let mut first = None;
    for line in body.split_inclusive(|&b| b == b'\n') {
        let end = offset;
        offset += line.len();
        let Some(rest) = line
            .strip_prefix(b"--")
            .and_then(|s| s.strip_prefix(boundary.as_bytes()))
        else {
            continue;
        };
        let rest = rest.trim_ascii_end();
        if !rest.is_empty() && rest != b"--" {
            continue;
        }
        if let Some(begin) = start {
            let bytes: &[u8] = &body[begin..end];
            let part = bytes
                .strip_suffix(b"\r\n")
                .or_else(|| bytes.strip_suffix(b"\n"))
                .filter(|s| !s.is_empty())
                .ok_or(Failure::Malformed)?;
            if let Some(content) = first {
                return if rest == b"--" {
                    Ok((content, part))
                } else {
                    Err(Failure::Malformed)
                };
            }
            first = Some(part);
        }
        if !rest.is_empty() {
            break;
        }
        start = Some(offset);
    }
    Err(Failure::Malformed)
}

// Locally saved .eml files can have Unix line endings throughout. Do not
// "repair" mixed endings or remove whitespace from the signed bytes.
fn canonical(part: &[u8]) -> Result<Vec<u8>> {
    if part.contains(&b'\r') {
        return Ok(part.to_vec());
    }
    let size = part.len() + part.iter().filter(|&&b| b == b'\n').count();
    if size > MAX_MESSAGE {
        return Err(Failure::Limit);
    }
    let mut out = Vec::with_capacity(size);
    for &byte in part {
        if byte == b'\n' {
            out.push(b'\r');
        }
        out.push(byte);
    }
    Ok(out)
}
