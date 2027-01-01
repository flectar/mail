//! A read-only view of one authenticated envelope. Never return HTML,
//! source bytes, attachment payloads or a claim about the outer sender.
use super::{
    CertificateStatus, Decrypted, Failure, Preview, Result, check_envelope, content, envelope,
    trust,
};
use mail_parser::{HeaderName, Message, MimeHeaders};
use zeroize::{Zeroize, Zeroizing};

/// Keep only the rendered text, file names and the address fields covered
/// by an inner signature. No Debug, Clone or serialization of this view.
pub struct OpenedMail {
    pub text: String,
    pub partial: bool,
    pub attachments: Vec<String>,
    pub signature: Option<CertificateStatus>,
    pub signed_from: String,
    pub signed_to: String,
    pub signed_cc: String,
}

impl Drop for OpenedMail {
    fn drop(&mut self) {
        self.text.zeroize();
        self.attachments.zeroize();
        self.signed_from.zeroize();
        self.signed_to.zeroize();
        self.signed_cc.zeroize();
    }
}

impl Decrypted {
    /// Consume the original on a blocking worker. A damaged signature
    /// must never silently become an unsigned body. Do not recurse into
    /// a second encrypted layer or request another key.
    pub fn preview(self) -> Result<OpenedMail> {
        read(self.mime())
    }
}

fn read(raw: &[u8]) -> Result<OpenedMail> {
    // Only the MIME layer can tell us this is unsigned. Once it declares
    // an S/MIME signature, even a SignedData with no signers stops here.
    let (signature, signed) = match envelope::read(raw) {
        Ok(envelope) => {
            // Render once below, with the rules for encrypted content.
            let result = check_envelope(envelope, trust::local, |_| Ok(None))?;
            (
                Some(result.certificate_status),
                Some(Zeroizing::new(result.signed)),
            )
        }
        Err(Failure::NoSignature) => (None, None),
        Err(error) => return Err(error),
    };
    let payload = signed.as_ref().map_or(raw, |s| s.as_slice());
    let message = content::parse(payload)?.ok_or(Failure::Malformed)?;
    let part = message.root_part();
    let headers =
        if part.is_content_type("message", "rfc822") || part.is_content_type("message", "global") {
            part.message().ok_or(Failure::Malformed)?
        } else {
            &message
        };
    if headers.is_content_type("application", "pkcs7-mime")
        || headers.is_content_type("application", "x-pkcs7-mime")
    {
        let kind = headers
            .content_type()
            .and_then(|k| k.attribute("smime-type"));
        return Err(
            if kind.is_some_and(|s| s.eq_ignore_ascii_case("signed-data")) {
                Failure::NestedSignature
            } else {
                Failure::Encrypted
            },
        );
    }
    let Preview {
        text,
        partial,
        attachments,
    } = content::render(&message, true).ok_or(Failure::Malformed)?;
    let mut opened = OpenedMail {
        text,
        partial,
        attachments,
        signature,
        signed_from: String::new(),
        signed_to: String::new(),
        signed_cc: String::new(),
    };
    if signed.is_some() {
        // Never borrow a missing field from an outer wrapper.
        opened.signed_from = addresses(headers, HeaderName::From)?;
        opened.signed_to = addresses(headers, HeaderName::To)?;
        opened.signed_cc = addresses(headers, HeaderName::Cc)?;
    }
    Ok(opened)
}

fn addresses(message: &Message<'_>, name: HeaderName<'static>) -> Result<String> {
    let mut text = String::new();
    for header in message.header_values(name) {
        let list = header.as_address().ok_or(Failure::Malformed)?;
        for entry in list.iter() {
            let address = entry
                .address()
                .filter(|s| {
                    s.len() <= 255
                        && !s.chars().any(char::is_control)
                        && s.parse::<lettre::Address>().is_ok()
                })
                .ok_or(Failure::Malformed)?;
            if !text.is_empty() {
                text.push_str(", ");
            }
            text.push_str(&crate::mime::without_bidi_controls(address));
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smime::PREVIEW_BYTES;

    #[test]
    fn plain_text_and_file_names_only() {
        let mail = b"To: outer@example.test\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
            --b\r\nContent-Type: text/html\r\n\r\n<p>A note</p><img src=\"https://example.test/no\">\r\n\
            --b\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=notes.txt\r\n\r\nprivate file\r\n--b--\r\n";
        let opened = read(mail).unwrap();
        assert!(opened.text.contains("A note"));
        for omitted in ["<img", "https://", "private file"] {
            assert!(!opened.text.contains(omitted));
        }
        assert_eq!(opened.attachments, ["notes.txt"]);
        assert!(opened.signature.is_none());
        assert!(opened.signed_to.is_empty());
        let long = format!(
            "Content-Type: text/plain\n\n{}",
            "a".repeat(PREVIEW_BYTES + 1)
        );
        assert!(read(long.as_bytes()).unwrap().partial);
    }

    #[test]
    fn a_matching_signature_does_not_cover_its_outer_addresses() {
        let mail = include_bytes!("examples/cades.eml");
        let body = read(mail).unwrap();
        assert!(body.signature.is_some());
        assert!(body.signed_from.is_empty());
        assert!(body.text.contains("Project notes."));
        let signed = content::parse(
            b"To: Alice <a@example.test>, b@example.test\r\nCc: c@example.test\r\n\r\nNote",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            addresses(&signed, HeaderName::To).unwrap(),
            "a@example.test, b@example.test"
        );
        assert_eq!(
            addresses(&signed, HeaderName::Cc).unwrap(),
            "c@example.test"
        );
    }

    #[test]
    fn only_marked_encrypted_parts_omit_legacy_header_copies() {
        for (kind, body) in [
            ("plain", "To: copy@example.test\r\n\r\nBody"),
            ("plain", "To: copy@example.test\n\nBody"),
            (
                "html",
                "<div class=\"extra header-protection-legacy-display\"><div>copy</div>header</div><p>Body</p>",
            ),
        ] {
            let marked = format!("Content-Type: text/{kind}; hp-legacy-display=1\r\n\r\n{body}");
            assert_eq!(read(marked.as_bytes()).unwrap().text.trim(), "Body");
            let unmarked = marked.replace("; hp-legacy-display=1", "");
            assert!(read(unmarked.as_bytes()).unwrap().text.contains("copy"));
            assert!(
                content::preview(marked.as_bytes())
                    .unwrap()
                    .unwrap()
                    .text
                    .contains("copy")
            );
        }
    }

    #[test]
    fn a_declared_signature_needs_a_signer() {
        // RFC 5652 §5.2, SignedData with no signers or eContent.
        let mail = b"Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=b\r\n\r\n\
            --b\r\nContent-Type: text/plain\r\n\r\nNote\r\n\
            --b\r\nContent-Type: application/pkcs7-signature\r\nContent-Transfer-Encoding: base64\r\n\r\n\
            MCMGCSqGSIb3DQEHAqAWMBQCAQExADALBgkqhkiG9w0BBwExAA==\r\n--b--\r\n";
        assert!(envelope::read(mail).is_ok());
        assert_eq!(read(mail).err(), Some(Failure::NoSignature));
    }

    #[test]
    fn a_further_envelope_and_a_broken_signature_stop_the_preview() {
        assert_eq!(
            read(b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\n\nX").err(),
            Some(Failure::Encrypted)
        );
        let changed =
            include_str!("examples/detached.eml").replace("Project notes.", "Project costs.");
        assert_eq!(read(changed.as_bytes()).err(), Some(Failure::Mismatch));
    }
}
