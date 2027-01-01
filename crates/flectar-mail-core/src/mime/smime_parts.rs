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

// Preserve this one distinction when reducing the Content-Type to a
// media type. Never copy arbitrary parameter text into a stored type.
pub(super) fn marked(mut kind: String, hint: Option<&str>) -> String {
    if opaque(&kind) && hint.is_some_and(|s| s.eq_ignore_ascii_case("signed-data")) {
        kind.push_str("; smime-type=signed-data");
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

pub fn smime_parts(parts: &[AttachmentMeta]) -> SmimeParts {
    let mut hints = SmimeParts::default();
    for part in parts.iter().filter(|part| !part.inside_message) {
        let field = part.mime_type.as_deref().unwrap_or_default();
        let kind = field.split(';').next().unwrap_or_default().trim();
        if kind.eq_ignore_ascii_case("application/pkcs7-signature")
            || kind.eq_ignore_ascii_case("application/x-pkcs7-signature")
        {
            hints.signed = true;
        } else if opaque(kind) {
            if written_params(field).is_some_and(|p| {
                param(&p, "smime-type").is_some_and(|v| v.eq_ignore_ascii_case("signed-data"))
            }) {
                hints.signed = true;
            } else {
                hints.encrypted = true;
            }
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
    fn smime_parts_keep_the_signed_data_hint_when_storing_an_original() {
        let raw = b"Content-Type: application/pkcs7-mime; name=smime.p7m; smime-type=\"Signed-Data\"\r\n\r\nBody";
        let parsed = super::super::parse_message(raw).unwrap();
        let kind = "application/pkcs7-mime; smime-type=signed-data";
        assert_eq!(parsed.attachments[0].mime_type.as_deref(), Some(kind));
        assert_eq!(
            from_header(
                "application/pkcs7-mime".into(),
                Some("application/pkcs7-mime; smime-type=Signed-Data")
            ),
            kind
        );
    }
}
