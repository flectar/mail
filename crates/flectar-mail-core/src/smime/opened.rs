//! A read-only view of one authenticated envelope. Never return HTML,
//! source bytes or attachment payloads to the view.
use super::{
    Address, CertificateStatus, Decrypted, Failure, Preview, Result, Signature, check_envelope,
    content, envelope, signature, signer, trust,
};
use mail_parser::{HeaderName, Message, MimeHeaders};
use zeroize::{Zeroize, Zeroizing};

/// Headers belong to the innermost message. Never fill gaps from a wrapper.
/// No Debug, Clone or serialization of this view.
pub struct OpenedMail {
    pub text: String,
    pub partial: bool,
    pub attachments: Vec<String>,
    /// Certificate details only. The raw signed entity is taken out before
    /// returning. The From and Sender comparisons refer to the original.
    pub signature: Option<Signature>,
    pub unconfirmed: bool,
    pub nested_signature: bool,
    pub subject: String,
    pub date: Option<i64>,
    pub outer_from: String,
    pub from: String,
    pub from_differs: bool,
    pub from_listed: bool,
    pub different_sender: Option<Address>,
    pub to: String,
    pub cc: String,
    pub omitted: usize,
    pub incomplete: bool,
    consistent: bool,
}

impl Drop for OpenedMail {
    fn drop(&mut self) {
        self.text.zeroize();
        self.attachments.zeroize();
        self.subject.zeroize();
        self.date.zeroize();
        self.outer_from.zeroize();
        if let Some(Address::Single { email, .. }) = &mut self.different_sender {
            email.zeroize();
        }
        self.from.zeroize();
        self.to.zeroize();
        self.cc.zeroize();
        if let Some(signature) = &mut self.signature {
            signature.addresses.zeroize();
            signature.fingerprint.zeroize();
        }
    }
}

impl OpenedMail {
    /// RFC 8550 §3 and RFC 9787 §6.4. The system must accept the bound
    /// certificate for mail. A match with a different author is insufficient.
    pub fn confirms(&self, shown: &str) -> bool {
        self.consistent
            && self.signature.as_ref().is_some_and(|s| {
                matches!(
                    s.certificate_status,
                    CertificateStatus::Accepted | CertificateStatus::RevocationUnknown
                ) && matches!(&s.from, Address::Single { email, listed: true }
                    if crate::link_safety::shown_email(email).eq_ignore_ascii_case(shown))
            })
    }
}

impl Decrypted {
    pub fn preview(self) -> Result<OpenedMail> {
        read_with(self.mime(), &self.outer, |envelope| {
            check_envelope(envelope, trust::local, |_| Ok(None))
        })
    }
}

fn read_with(
    raw: &[u8],
    outer: &Message<'_>,
    verify: impl FnOnce(envelope::Envelope<'_>) -> Result<Signature>,
) -> Result<OpenedMail> {
    // The content authentication check has already succeeded. An unusable
    // signature changes the attribution, not the readability (RFC 9787 §6.4).
    let envelope = envelope::read(raw);
    let nested_signature = matches!(envelope, Err(Failure::NestedSignature));
    let (mut signature, signed) = match envelope {
        Ok(envelope) => match verify(envelope) {
            Ok(mut result) => {
                let bytes = Zeroizing::new(std::mem::take(&mut result.signed));
                (Some(result), Some(bytes))
            }
            Err(Failure::Encrypted) => return Err(Failure::Encrypted),
            Err(_) => {
                // A limit on a signer or chain only withholds attribution.
                // The content still goes through its own size and MIME checks.
                let envelope = envelope::read(raw)?;
                let bytes = match envelope.detached {
                    Some(bytes) => bytes,
                    None => signature::attached(&envelope.cms)?,
                };
                (None, Some(Zeroizing::new(bytes)))
            }
        },
        // A signature on a file is not a signature on this message.
        Err(Failure::NoSignature | Failure::NestedSignature) => (None, None),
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
    } = content::render(headers, true).ok_or(Failure::Malformed)?;
    let cert = signature
        .as_ref()
        .map_or(&[][..], |s| s.addresses.as_slice());
    let from = signer::compare(outer, HeaderName::From, cert);
    let sender = signer::compare(outer, HeaderName::Sender, cert);
    let inner = signer::compare(headers, HeaderName::From, cert);
    let inner_sender = signer::compare(headers, HeaderName::Sender, cert);

    // Every explicit From or Sender must agree, including one on a wrapper
    // around a carried message. A wrapper cannot supply the signed address.
    let agrees = |address: &Address| {
        *address == Address::Missing
            || matches!((&from, address),
            (Address::Single { email, .. }, Address::Single { email: other, .. })
                if email.eq_ignore_ascii_case(other))
    };
    // RFC 9788 §4.4.5 compares the actual addresses. Equal author lists
    // can still be unsuitable for binding a signature to a single sender.
    let from_differs = !agrees(&inner) && authors_differ(outer, headers);
    let different_sender = std::iter::once(&inner_sender)
        .chain(signature.iter().map(|s| &s.sender))
        .find(|address| !agrees(address))
        .cloned();
    let consistent = agrees(&inner)
        && agrees(&sender)
        && different_sender.is_none()
        && signature.as_ref().is_some_and(|s| agrees(&s.from));
    let mut outside = AddressList::default();
    let outer_from = if from_differs {
        outside.read(outer, HeaderName::From)
    } else {
        String::new()
    };
    if let Some(s) = &mut signature {
        s.from = from;
        s.sender = sender;
    }
    let mut authors = AddressList::default();
    let mut recipients = AddressList::default();
    Ok(OpenedMail {
        text,
        partial,
        attachments,
        unconfirmed: signed.is_some() && signature.is_none(),
        nested_signature,
        signature,
        subject: crate::mime::without_bidi_controls(headers.subject().unwrap_or_default())
            .chars()
            .filter(|c| !c.is_control())
            .collect(),
        date: headers.date().filter(|d| d.is_valid()).and_then(|d| {
            chrono::NaiveDate::from_ymd_opt(d.year.into(), d.month.into(), d.day.into())
                .map(|_| d.to_timestamp())
        }),
        outer_from,
        from: authors.read(headers, HeaderName::From),
        from_differs,
        from_listed: matches!(inner, Address::Single { listed: true, .. }),
        different_sender,
        to: recipients.read(headers, HeaderName::To),
        cc: recipients.read(headers, HeaderName::Cc),
        omitted: recipients.omitted,
        incomplete: outside.incomplete
            || outside.omitted > 0
            || authors.incomplete
            || authors.omitted > 0
            || recipients.incomplete,
        consistent,
    })
}

fn authors_differ(outer: &Message<'_>, inner: &Message<'_>) -> bool {
    fn authors<'a>(message: &'a Message<'_>) -> impl Iterator<Item = &'a str> {
        message
            .header_values(HeaderName::From)
            .filter_map(|field| field.as_address())
            .flat_map(|list| list.iter())
            .filter_map(|entry| entry.address())
    }

    let mut outside = authors(outer);
    for address in authors(inner) {
        let Some(other) = outside.next() else {
            return true;
        };
        if address == other {
            continue;
        }
        let (Some((local, domain)), Some((other_local, other_domain))) =
            (address.rsplit_once('@'), other.rsplit_once('@'))
        else {
            return true;
        };
        let same_local = if local.is_ascii() {
            local.eq_ignore_ascii_case(other_local)
        } else {
            local == other_local
        };
        if !same_local {
            return true;
        }
        if !domain.eq_ignore_ascii_case(other_domain)
            && !matches!((signer::ascii_domain(domain), signer::ascii_domain(other_domain)),
                (Some(left), Some(right)) if left.eq_ignore_ascii_case(&right))
        {
            return true;
        }
    }
    outside.next().is_some()
}

#[derive(Default)]
struct AddressList {
    shown: usize,
    omitted: usize,
    incomplete: bool,
}

impl AddressList {
    fn read(&mut self, message: &Message<'_>, name: HeaderName<'static>) -> String {
        let mut text = String::new();
        for header in message.header_values(name) {
            let Some(list) = header.as_address() else {
                self.incomplete |= !header.is_empty();
                continue;
            };
            for entry in list.iter() {
                let Some(address) = entry.address().filter(|s| {
                    s.len() <= 255
                        && !s.chars().any(char::is_control)
                        && s.parse::<lettre::Address>().is_ok()
                }) else {
                    self.incomplete = true;
                    continue;
                };
                if self.shown >= 20 {
                    self.omitted += 1;
                    continue;
                }
                self.shown += 1;
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&crate::mime::without_bidi_controls(
                    &crate::link_safety::shown_email(address),
                ));
            }
        }
        text
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::smime::PREVIEW_BYTES;

    const OUTER: &[u8] = b"From: Pat <pat@example.test>\r\nSubject: [...]\r\n\r\n";

    fn read(raw: &[u8]) -> Result<OpenedMail> {
        read_with(raw, &content::parse(OUTER)?.unwrap(), |envelope| {
            check_envelope(envelope, |_, _| CertificateStatus::NotChecked, |_| Ok(None))
        })
    }

    #[test]
    fn only_a_trusted_signature_for_the_original_and_displayed_author_confirms() {
        let mail = include_bytes!("examples/cades.eml");
        for (outer, same) in [
            (OUTER, true),
            (b"From: Jo <jo@example.test>\r\n\r\n", false),
            (
                b"From: pat@example.test\r\nSender: jo@example.test\r\n\r\n",
                false,
            ),
            (b"From: pat@example.test, jo@example.test\r\n\r\n", false),
        ] {
            for status in [
                CertificateStatus::Accepted,
                CertificateStatus::RevocationUnknown,
                CertificateStatus::Rejected,
            ] {
                let body = read_with(mail, &content::parse(outer).unwrap().unwrap(), |envelope| {
                    check_envelope(envelope, |_, _| status, |_| Ok(None))
                })
                .unwrap();
                let sig = body.signature.as_ref().unwrap();
                assert_eq!(sig.addresses, ["pat@example.test"]);
                assert!(sig.signed.is_empty());
                assert_eq!(
                    body.confirms("PAT@example.test"),
                    same && status != CertificateStatus::Rejected
                );
                assert!(!body.confirms("jo@example.test"));
                assert!(body.text.contains("Project notes."));
            }
        }
    }

    // Supply the verifier's result to exercise the header comparisons
    // independently of the platform trust store.
    fn with_signer(outer: &str, headers: &str, address: &str) -> OpenedMail {
        let original = format!("From: {outer}\r\n\r\n");
        let outer = content::parse(original.as_bytes()).unwrap().unwrap();
        read_with(include_bytes!("examples/cades.eml"), &outer, |_| {
            Ok(Signature {
                from: Address::Missing,
                sender: Address::Missing,
                addresses: vec![address.into()],
                international_address: false,
                fingerprint: String::new(),
                certificate_status: CertificateStatus::Accepted,
                not_before: 0,
                not_after: 1,
                signing_time: None,
                signed: format!("{headers}\r\n\r\nNote").into_bytes(),
                preview: None,
            })
        })
        .unwrap()
    }

    #[test]
    fn international_domains_are_compared_before_display() {
        let ascii = "pat@xn--mller-kva.de";
        let unicode = "pat@müller.de";
        for (outer, inner) in [(ascii, unicode), (unicode, ascii)] {
            let body = with_signer(outer, &format!("From: {inner}"), ascii);
            assert!(body.from_listed && !body.from_differs);
            assert_eq!(body.from, unicode);
            assert!(body.confirms(unicode));
            assert!(!body.confirms("pat@muller.de"));
        }
        // Cyrillic small-letter ie, and an invisible character that the
        // display form can drop. Neither may establish a match.
        for other in ["pat@müll\u{0435}r.de", "pat@mül\u{200b}ler.de"] {
            let shown = crate::link_safety::shown_email(other);
            let body = with_signer(other, &format!("From: {other}"), ascii);
            assert!(!body.confirms(&shown));
            assert!(!body.from_listed && !body.from_differs);
            let body = with_signer(ascii, &format!("From: {other}"), ascii);
            assert!(body.from_differs && !body.confirms(unicode));
        }
    }

    #[test]
    fn ascii_mailboxes_and_international_labels_keep_their_own_checks() {
        for (outer, address) in [
            ("pat@EXAMPLE.TEST", "pat@example.test"),
            ("pat@AB--CD.EXAMPLE", "pat@ab--cd.example"),
            ("pat@XN--MLLER-KVA.DE", "pat@xn--mller-kva.de"),
        ] {
            let body = with_signer(outer, &format!("From: {address}"), address);
            assert!(!body.from_differs);
            assert!(body.confirms(&crate::link_safety::shown_email(outer)));
        }
        for invalid in [
            "pat@example.test.",
            "pat@xn--mller-kva.de.",
            "pat@XN--A.test",
        ] {
            let body = with_signer(invalid, &format!("From: {invalid}"), invalid);
            assert_eq!(body.signature.as_ref().unwrap().from, Address::Unsupported);
            assert!(!body.from_differs && !body.confirms(invalid));
        }
    }

    #[test]
    fn equal_author_lists_do_not_imply_a_confirmed_sender() {
        let pat = "pat@example.test";
        for (outer, inner) in [
            ("zoë@example.test", "zoë@example.test"),
            ("zoë@müller.de", "zoë@xn--mller-kva.de"),
            (
                "Pat <pat@example.test>, jo@example.test",
                "pat@example.test, Jo <jo@EXAMPLE.TEST>",
            ),
        ] {
            let body = with_signer(outer, &format!("From: {inner}"), pat);
            assert!(!body.from_differs && body.outer_from.is_empty());
            assert!(!body.confirms(pat));
        }
        // The group contains the same address, but cannot bind a signature.
        let body = with_signer(pat, "From: Team:pat@example.test;", pat);
        assert!(!body.from_differs && !body.confirms(pat));
    }

    #[test]
    fn the_warning_shows_both_outside_authors_when_the_lists_differ() {
        let outer = "Pat <pat@example.test>, Jo <jo@example.test>";
        for inner in [
            "pat@example.test",
            "pat@example.test, lee@example.test",
            "jo@example.test, pat@example.test",
        ] {
            let body = with_signer(outer, &format!("From: {inner}"), "pat@example.test");
            assert!(body.from_differs && !body.confirms("pat@example.test"));
            assert_eq!(body.outer_from, "pat@example.test\njo@example.test");
        }
    }

    #[test]
    fn two_authors_a_group_or_another_sender_cannot_confirm_the_author() {
        let pat = "pat@example.test";
        for fields in [
            "From: pat@example.test\r\nFrom: jo@example.test",
            "From: Team:pat@example.test, jo@example.test;",
        ] {
            let body = with_signer(pat, fields, pat);
            assert_eq!(body.from, "pat@example.test\njo@example.test");
            assert!(body.from_differs && !body.confirms(pat));
        }
        let body = with_signer(
            pat,
            "From: pat@example.test\r\nSender: jo@example.test",
            pat,
        );
        assert!(body.from_listed && !body.from_differs && !body.confirms(pat));
        assert!(
            matches!(body.different_sender, Some(Address::Single { ref email, .. }) if email == "jo@example.test")
        );
    }

    #[test]
    fn a_limit_on_the_signer_does_not_hide_authenticated_text() {
        for raw in [
            include_bytes!("examples/cades.eml").as_slice(),
            include_bytes!("examples/detached.eml"),
        ] {
            let body = read_with(raw, &content::parse(OUTER).unwrap().unwrap(), |_| {
                Err(Failure::Limit)
            })
            .unwrap();
            assert!(body.unconfirmed && body.text.contains("Project notes."));
        }
    }

    #[test]
    fn protected_headers_survive_a_hidden_subject_even_without_a_signature() {
        let body = read(b"From: jo@example.test\r\nSubject: =?utf-8?Q?Project_notes?=\r\n\
            To: team@example.test\r\nCc: list@example.test\r\nDate: Wed, 1 Jan 2025 10:00:00 +0100\r\n\
            Content-Type: text/plain; hp-legacy-display=1\r\n\r\nSubject: copy\r\n\r\nNote").unwrap();
        assert_eq!(body.subject, "Project notes");
        assert_eq!(body.date, Some(1_735_722_000));
        for date in ["45 Jan 2025", "29 Feb 2025"] {
            let invalid = format!("Date: {date} 10:00:00 +0100\r\n\r\nNote");
            assert!(read(invalid.as_bytes()).unwrap().date.is_none());
        }
        assert!(body.from_differs);
        assert_eq!(body.outer_from, "pat@example.test");
        assert_eq!(body.from, "jo@example.test");
        assert_eq!(body.to, "team@example.test");
        assert_eq!(body.cc, "list@example.test");
        assert_eq!(body.text, "Note");
        assert!(body.signature.is_none() && !body.unconfirmed);
    }

    #[test]
    fn addresses_are_optional_and_bounded() {
        let empty = read(b"To:\r\nCc: undisclosed-recipients:;\r\n\r\nNote").unwrap();
        assert!(!empty.incomplete && empty.to.is_empty() && empty.cc.is_empty());
        assert_eq!(empty.text, "Note");
        assert!(read(b"To: a name\r\n\r\nNote").unwrap().incomplete);
        let recipients = (0..4096)
            .map(|i| format!("p{i}@example.test"))
            .collect::<Vec<_>>()
            .join(", ");
        let body = read(format!("To: {recipients}\r\n\r\nNote").as_bytes()).unwrap();
        assert_eq!(body.to.lines().count(), 20);
        assert_eq!(body.omitted, 4096 - 20);
        assert_eq!(body.text, "Note");
        let group = read(b"To: Team: pat@example.test, jo@example.test;\r\n\r\nNote").unwrap();
        assert_eq!(group.to, "pat@example.test\njo@example.test");
        assert!(!group.incomplete);
    }

    #[test]
    fn a_signature_in_an_attachment_says_nothing_about_the_body() {
        let raw = format!(
            "Content-Type: multipart/mixed; boundary=b\r\n\r\n\
            --b\r\nContent-Type: text/plain\r\n\r\nNote\r\n\
            --b\r\nContent-Type: message/rfc822\r\nContent-Disposition: attachment; filename=letter.eml\r\n\r\n{}\r\n--b--\r\n",
            include_str!("examples/detached.eml")
        );
        let body = read(raw.as_bytes()).unwrap();
        assert!(body.signature.is_none() && !body.unconfirmed);
        assert!(body.nested_signature);
        assert!(body.text.starts_with("Note"));
        assert!(body.attachments.iter().any(|n| n == "letter.eml"));
    }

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
        assert_eq!(opened.to, "outer@example.test");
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
        assert!(body.from.is_empty());
        assert!(body.text.contains("Project notes."));
        let signed = content::parse(
            b"To: Alice <a@example.test>, b@example.test\r\nCc: c@example.test\r\n\r\nNote",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            AddressList::default().read(&signed, HeaderName::To),
            "a@example.test\nb@example.test"
        );
        assert_eq!(
            AddressList::default().read(&signed, HeaderName::Cc),
            "c@example.test"
        );
    }

    #[test]
    fn only_marked_encrypted_parts_omit_legacy_header_copies() {
        let unseparated =
            read(b"Content-Type: text/plain; hp-legacy-display=1\r\n\r\nBody").unwrap();
        assert_eq!(unseparated.text, "Body");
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
    fn a_declared_signature_with_no_signer_is_unconfirmed() {
        // RFC 5652 §5.2, SignedData with no signers or eContent.
        let mail = b"Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=b\r\n\r\n\
            --b\r\nContent-Type: text/plain\r\n\r\nNote\r\n\
            --b\r\nContent-Type: application/pkcs7-signature\r\nContent-Transfer-Encoding: base64\r\n\r\n\
            MCMGCSqGSIb3DQEHAqAWMBQCAQExADALBgkqhkiG9w0BBwExAA==\r\n--b--\r\n";
        assert!(envelope::read(mail).is_ok());
        let body = read(mail).unwrap();
        assert!(body.unconfirmed && body.text == "Note");
    }

    #[test]
    fn only_a_further_envelope_stops_the_preview() {
        assert_eq!(
            read(b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\n\nX").err(),
            Some(Failure::Encrypted)
        );
        let changed =
            include_str!("examples/detached.eml").replace("Project notes.", "Project costs.");
        let body = read(changed.as_bytes()).unwrap();
        assert!(body.unconfirmed && body.text.contains("Project costs."));
        let mut opaque = envelope::read(include_bytes!("examples/cades.eml"))
            .unwrap()
            .cms;
        *opaque.last_mut().unwrap() ^= 1;
        let mut raw = b"Content-Type: application/pkcs7-mime; smime-type=signed-data\r\nContent-Transfer-Encoding: binary\r\n\r\n".to_vec();
        raw.extend(opaque);
        let body = read(&raw).unwrap();
        assert!(body.unconfirmed && body.text.contains("Project notes."));
    }
}
