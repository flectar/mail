//! Hints for offering commands on the selected message (RFC 8551 §3.2).
//! Only the original can establish what is signed or encrypted.
use super::parameters::{param, written_params};
use crate::models::AttachmentMeta;

#[derive(Default, Debug, Eq, PartialEq)]
pub struct SmimeParts {
    pub signed: bool,
    pub encrypted: bool,
}

fn opaque(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("application/pkcs7-mime")
        || kind.eq_ignore_ascii_case("application/x-pkcs7-mime")
}

// Only these fixed hints can go into a stored media type.
fn known(hint: &str) -> Option<&'static str> {
    ["signed-data", "enveloped-data", "authEnveloped-data"]
        .into_iter()
        .find(|ty| hint.eq_ignore_ascii_case(ty))
}

pub(super) fn marked(mut kind: String, hint: Option<&str>) -> String {
    if opaque(&kind)
        && let Some(hint) = hint.and_then(known)
    {
        kind.push_str("; smime-type=");
        kind.push_str(hint);
    }
    kind
}

pub(crate) fn from_header(kind: String, field: Option<&str>) -> String {
    if opaque(&kind)
        && let Some(parameters) = field.and_then(written_params)
    {
        return marked(kind, param(&parameters, "smime-type"));
    }
    kind
}

pub fn smime_parts(parts: &[AttachmentMeta], has_text: bool) -> SmimeParts {
    let mut hints = SmimeParts::default();
    for part in parts.iter().filter(|part| !part.inside_message) {
        let field = part.mime_type.as_deref().unwrap_or_default();
        let kind = field.split(';').next().unwrap_or_default().trim();
        if kind.eq_ignore_ascii_case("application/pkcs7-signature")
            || kind.eq_ignore_ascii_case("application/x-pkcs7-signature")
        {
            hints.signed = true;
        } else if opaque(kind) {
            // A named file such as contract.pdf.p7m beside the message's
            // own text is a separate document.
            if has_text
                && part
                    .filename
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && !name.eq_ignore_ascii_case("smime.p7m"))
            {
                continue;
            }
            // RFC 8551 §3.2.2 makes smime-type optional. Older rows and
            // some providers also omit it. Offer both actions in that case
            // and keep the conservative encrypted flag for automated access.
            let hint = written_params(field).and_then(|p| param(&p, "smime-type").and_then(known));
            hints.signed |= matches!(hint, None | Some("signed-data"));
            hints.encrypted |= hint != Some("signed-data");
        } else if part
            .filename
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case("smime.p7m"))
        {
            // Gateways sometimes replace the Content-Type with a generic one.
            hints.signed = true;
            hints.encrypted = true;
        }
    }
    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smime_parts_preserve_only_known_hints() {
        let mime = "application/pkcs7-mime";
        for hint in ["signed-data", "enveloped-data", "authEnveloped-data"] {
            let field = format!(
                "{mime}; name=smime.p7m; smime-type=\"{}\"",
                hint.to_ascii_uppercase()
            );
            let raw = format!("Content-Type: {field}\r\n\r\nBody");
            let parsed = super::super::parse_message(raw.as_bytes()).unwrap();
            let kind = format!("{mime}; smime-type={hint}");
            assert_eq!(
                parsed.attachments[0].mime_type.as_deref(),
                Some(kind.as_str())
            );
            assert_eq!(from_header(mime.into(), Some(&field)), kind);
        }
        assert_eq!(marked(mime.into(), Some("other")), mime);
    }
}
