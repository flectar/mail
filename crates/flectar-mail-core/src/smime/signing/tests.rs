use super::*;
use crate::{
    mime::{OutgoingAttachment, build_message},
    models::{Address, Importance},
    smime::{CertificateStatus::*, content},
};
use cms::signed_data::SignedAttributes;
use std::cell::Cell;

fn address(email: &str) -> Address {
    Address {
        email: email.into(),
        name: None,
    }
}

pub(super) fn mail<'a>(to: &'a [Address], bcc: &'a [Address]) -> OutgoingMessage<'a> {
    OutgoingMessage {
        from: Address {
            name: Some("Pat".into()),
            ..address("pat@example.test")
        },
        reply_to: Some(address("answers@example.test")),
        to,
        cc: &[],
        bcc,
        subject: "Project notes",
        body_text: "From Pat\nCafé schedule.  \n",
        body_html: Some("<p>Café schedule.</p>"),
        in_reply_to: Some("prior@example.test"),
        references: &[],
        message_id: Some("stable@example.test"),
        message_id_domain: "example.test",
        attachments: vec![OutgoingAttachment {
            filename: "plan.bin".into(),
            mime_type: "application/octet-stream".into(),
            bytes: vec![0, 1, 254, 255],
        }],
        receipt_to: &[],
        importance: Importance::High,
    }
}

#[test]
fn the_visible_headers_and_the_complete_body_are_covered() {
    let hidden: Vec<_> = (0..8)
        .map(|i| address(&format!("hidden-{i}@example.test")))
        .collect();
    let mut out = mail(&[], &hidden);
    let to = [address("team@example.test")];
    let cc = [address("desk@example.test")];
    out.to = &to;
    out.cc = &cc;
    out.receipt_to = &cc;
    let (id, raw) = build_message(&out).unwrap();
    assert_eq!(id, "<stable@example.test>");
    let prepared = message::prepare(&raw, "pat@example.test").unwrap();
    let expected = prepared.entity.clone();
    let wire = prepared.attach(&[1, 2, 3]).unwrap();
    let parsed = envelope::read(&wire).unwrap();
    assert_eq!(parsed.detached.unwrap(), expected);
    let text = std::str::from_utf8(&wire).unwrap();
    let signed = std::str::from_utf8(&expected).unwrap();
    assert!(text.is_ascii());
    assert!(!text.contains("hidden-") && !text.contains("Bcc:"));
    assert!(signed.contains("hp=\"clear\""));
    assert!(!signed.contains("MIME-Version:"));
    for field in [
        "Date:",
        "From:",
        "To:",
        "Cc:",
        "Reply-To:",
        "Message-ID:",
        "X-Flectar-Submission-ID:",
        "In-Reply-To:",
        "Subject:",
        "Importance:",
        "Disposition-Notification-To:",
    ] {
        let line = signed
            .lines()
            .find(|line| line.starts_with(field))
            .unwrap_or_else(|| panic!("{field}"));
        assert_eq!(text.lines().filter(|l| *l == line).count(), 2, "{field}");
    }
    let preview = content::preview(&expected).unwrap().unwrap();
    assert!(preview.text.contains("Café schedule."));
    assert_eq!(preview.attachments, ["plan.bin"]);
    let parsed = content::parse(&expected).unwrap().unwrap();
    assert_eq!(parsed.attachment(0).unwrap().contents(), &[0, 1, 254, 255]);
}

#[test]
fn blind_only_mail_preserves_the_group_and_never_discloses_the_list() {
    let hidden = [address("hidden@example.test")];
    let mut out = mail(&[], &hidden);
    out.attachments.clear();
    out.body_html = None;
    out.subject = "Café";
    let (_, raw) = build_message(&out).unwrap();
    let wire = message::prepare(&raw, "pat@example.test")
        .unwrap()
        .attach(&[1])
        .unwrap();
    let text = std::str::from_utf8(&wire).unwrap();
    assert_eq!(text.matches("To: undisclosed-recipients:;").count(), 2);
    assert!(!text.contains("hidden@example.test"));
    let signed = envelope::read(&wire).unwrap().detached.unwrap();
    let parsed = content::parse(&signed).unwrap().unwrap();
    assert_eq!(parsed.subject(), Some("Café"));
    assert!(parsed.body_text(0).unwrap().contains("Café"));
}

#[test]
fn require_exactly_the_expected_sender() {
    for from in [
        "other@example.test",
        "pat@example.test, a@example.test",
        "pat@example.test\r\nFrom: pat@example.test",
        "pat@example.test\r\nSender: other@example.test",
    ] {
        let raw =
            format!("From: {from}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nMail");
        assert!(matches!(
            message::prepare(raw.as_bytes(), "pat@example.test"),
            Err(SigningError::WrongSender)
        ));
    }
}

// Read only public certificates from the existing hosted examples. There
// is no private key here. A real signature is exercised by the hosted job.
struct Identity {
    leaf: Vec<u8>,
    calls: Cell<usize>,
    answer: Result<Vec<u8>>,
}

impl Identity {
    fn from_example(raw: &[u8]) -> (Self, Duration) {
        let input = envelope::read(raw).unwrap();
        let checked = signature::check(&input.cms, input.detached).unwrap();
        let leaf = checked.certificate.to_der().unwrap();
        let now = checked
            .certificate
            .tbs_certificate()
            .validity()
            .not_before
            .to_unix_duration();
        (
            Self {
                leaf,
                calls: Cell::new(0),
                answer: Err(SigningError::Cancelled),
            },
            now,
        )
    }
}

impl SigningIdentity for Identity {
    fn certificate_der(&self) -> &[u8] {
        &self.leaf
    }

    fn sign_sha256(&self, algorithm: SigningAlgorithm, attributes: &[u8]) -> Result<Vec<u8>> {
        self.calls.set(self.calls.get() + 1);
        assert_eq!(algorithm, SigningAlgorithm::RsaPkcs1Sha256);
        assert_eq!(attributes[0], 0x31);
        let attrs = SignedAttributes::from_der(attributes).unwrap();
        assert_eq!(attrs.to_der().unwrap(), attributes);
        assert_eq!(attrs.len(), 5);
        self.answer.clone()
    }
}

// The common example has no KeyUsage restriction. The detached example
// permits only content commitment, which the Mac signing policy rejects.
const EXAMPLE: &[u8] = include_bytes!("../examples/identified.eml");

#[test]
fn commitment_only_is_subject_to_the_platform_signing_policy() {
    let (identity, now) = Identity::from_example(include_bytes!("../examples/detached.eml"));
    let to = [address("team@example.test")];
    let result = sign_with(mail(&to, &[]), &identity, now, |_, _| Accepted);
    if cfg!(target_os = "macos") {
        assert_eq!(result, Err(SigningError::Policy(Rejected)));
        assert_eq!(identity.calls.get(), 0);
    } else {
        assert_eq!(result, Err(SigningError::Cancelled));
        assert_eq!(identity.calls.get(), 1);
    }
}

#[test]
fn refuse_a_different_sender_invalid_dates_or_uncertain_policy_before_signing() {
    let (identity, now) = Identity::from_example(EXAMPLE);
    let mut other = mail(&[], &[]);
    other.from = address("elsewhere@example.test");
    assert_eq!(
        sign_with(other, &identity, now, |_, _| unreachable!()),
        Err(SigningError::WrongSender)
    );
    for at in [Duration::ZERO, now + Duration::from_secs(86400 * 20)] {
        assert_eq!(
            sign_with(mail(&[], &[]), &identity, at, |_, _| unreachable!()),
            Err(SigningError::Policy(OutsideDates))
        );
    }
    for status in [
        Revoked,
        RevocationUnknown,
        UnknownIssuer,
        NotChecked,
        Unavailable,
        Rejected,
    ] {
        assert_eq!(
            sign_with(mail(&[], &[]), &identity, now, |_, _| status),
            Err(SigningError::Policy(status))
        );
    }
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn the_signature_and_wrapper_count_before_any_key_operation() {
    let (identity, now) = Identity::from_example(EXAMPLE);
    let mut out = mail(&[], &[]);
    out.body_html = None;
    // One multipart, one text part and 509 files fit before wrapping.
    out.attachments = (0..509)
        .map(|i| OutgoingAttachment {
            filename: format!("{i}.bin"),
            mime_type: "application/octet-stream".into(),
            bytes: vec![1],
        })
        .collect();
    let (_, raw) = build_message(&out).unwrap();
    assert_eq!(content::parse(&raw).unwrap().unwrap().parts.len(), 511);
    assert_eq!(
        sign_with(out, &identity, now, |_, _| Accepted),
        Err(SigningError::Limit)
    );
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn reject_oversized_or_unrelated_chain_entries() {
    let (identity, _) = Identity::from_example(EXAMPLE);
    let cert = certificate(&identity.leaf).unwrap();
    assert_eq!(
        intermediates(&cert, &[identity.leaf]),
        Err(SigningError::InvalidCertificate)
    );
    assert_eq!(
        intermediates(&cert, &[vec![0; 65537]]),
        Err(SigningError::Limit)
    );
    assert_eq!(
        intermediates(&cert, &vec![Vec::new(); 7]),
        Err(SigningError::Limit)
    );
}

#[test]
fn a_ca_is_never_an_outgoing_personal_certificate() {
    let (identity, now) = Identity::from_example(include_bytes!("../examples/cades.eml"));
    assert_eq!(
        sign_with(mail(&[], &[]), &identity, now, |_, _| unreachable!()),
        Err(SigningError::WrongUsage)
    );
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn no_unsigned_retry_after_cancellation_or_a_bad_provider_result() {
    let (mut identity, now) = Identity::from_example(EXAMPLE);
    let to = [address("team@example.test")];
    for (count, (answer, error)) in [
        (Err(SigningError::Cancelled), SigningError::Cancelled),
        (Err(SigningError::Unavailable), SigningError::Unavailable),
        (Ok(vec![0; 256]), SigningError::Failed),
        (Ok(vec![]), SigningError::Failed),
    ]
    .into_iter()
    .enumerate()
    {
        identity.answer = answer;
        assert_eq!(
            sign_with(mail(&to, &[]), &identity, now, |_, _| Accepted),
            Err(error)
        );
        assert_eq!(identity.calls.get(), count + 1);
    }
}
