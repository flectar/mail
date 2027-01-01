use super::*;
use cms::{
    content_info::ContentInfo,
    der::{
        Any, Decode, Encode, Tag,
        asn1::SetOfVec,
        oid::db::rfc5911::{ID_CONTENT_TYPE, ID_MESSAGE_DIGEST, ID_SIGNED_DATA},
    },
    signed_data::{SignedData, SignerInfo},
};

// Synthetic .eml samples made on a hosted runner. There are no private
// keys in the fixtures and no certificate needs to be installed.
const DETACHED: &str = include_str!("examples/detached.eml");
const OPAQUE: &[u8] = include_bytes!("examples/opaque.eml");
const ENTITY: &[u8] = b"Content-Type: text/plain; charset=utf-8\r\n\r\nProject notes. \r\n";

fn address(email: &str, listed: bool) -> Address {
    Address::Single {
        email: email.into(),
        listed,
    }
}

#[test]
fn the_same_entity_detached_encapsulated_or_streamed() {
    let mut fingerprints = Vec::new();
    for message in [
        DETACHED.as_bytes(),
        OPAQUE,
        include_bytes!("examples/ber.eml"),
    ] {
        let checked = check(message).unwrap();
        assert_eq!(checked.signed, ENTITY);
        assert_eq!(checked.addresses, ["pat@example.test"]);
        assert_eq!(checked.from, address("pat@example.test", true));
        assert_eq!(checked.sender, Address::Missing);
        assert_eq!(checked.fingerprint.len(), 64);
        assert!(checked.signing_time.is_some());
        assert!(checked.not_after > checked.not_before);
        fingerprints.push(checked.fingerprint);
    }
    fingerprints.dedup();
    assert_eq!(fingerprints.len(), 1);
}

#[test]
fn the_outer_headers_are_not_signed() {
    let changed = DETACHED
        .replace(
            "From: Pat <pat@example.test>",
            "From: Pat <old@example.test>\nSender: PAT@EXAMPLE.TEST",
        )
        .replace("Subject: Meeting", "Subject: Other");
    let result = check(changed.as_bytes()).unwrap();
    // rfc822Name takes precedence over a stale subject emailAddress.
    assert_eq!(result.from, address("old@example.test", false));
    assert_eq!(result.sender, address("PAT@EXAMPLE.TEST", true));
    assert_eq!(result.signed, ENTITY);
    for two in ["From: a@example.test\nFrom:", "From: a@example.test,"] {
        let changed = DETACHED.replace("From:", two);
        assert_eq!(check(changed.as_bytes()).unwrap().from, Address::Ambiguous);
    }
}

#[test]
fn signed_whitespace_matters_and_line_endings_can_be_unix() {
    let unix = DETACHED.replace("\r\n", "\n");
    assert_eq!(check(unix.as_bytes()).unwrap().signed, ENTITY);
    assert_eq!(
        check(unix.replace('\n', "\r\n").as_bytes()).unwrap().signed,
        ENTITY
    );
    for new in ["Project notes.", "Project costs. "] {
        let edited = unix.replace("Project notes. ", new);
        assert_eq!(check(edited.as_bytes()).unwrap_err(), Failure::Mismatch);
    }
}

#[test]
fn ecdsa_with_no_attributes_or_email_address() {
    let checked = check(include_bytes!("examples/direct.eml")).unwrap();
    assert!(checked.addresses.is_empty());
    assert_eq!(checked.signing_time, None);
    assert_eq!(checked.from, address("pat@example.test", false));
    assert_eq!(checked.signed, ENTITY);
}

#[test]
fn a_tls_only_certificate_and_a_weak_hash_are_not_bad_signature_claims() {
    assert_eq!(
        check(include_bytes!("examples/ecdsa.eml")).unwrap_err(),
        Failure::WrongUsage
    );
    assert_eq!(
        check(include_bytes!("examples/sha1.eml")).unwrap_err(),
        Failure::Unsupported
    );
}

#[test]
fn no_signature_on_an_unsigned_or_wrapping_message() {
    let wrapped = format!("Content-Type: multipart/mixed; boundary=z\n\n--z\n{DETACHED}\n--z--\n");
    assert_eq!(
        check(b"From: a@example.org\r\n\r\nplain").unwrap_err(),
        Failure::NoSignature
    );
    assert_eq!(
        check(wrapped.as_bytes()).unwrap_err(),
        Failure::NestedSignature
    );
    let encrypted = b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\n\n...";
    assert_eq!(check(encrypted).unwrap_err(), Failure::Encrypted);
}

fn altered(change: impl FnOnce(&mut SignedData)) -> Failure {
    let mut outer = ContentInfo::from_der(&envelope::read(OPAQUE).unwrap().cms).unwrap();
    let mut data = outer.content.decode_as::<SignedData>().unwrap();
    change(&mut data);
    outer.content = Any::encode_from(&data).unwrap();
    match signature::check(&outer.to_der().unwrap(), None) {
        Ok(_) => panic!("accepted changed CMS"),
        Err(error) => error,
    }
}

fn alter_signer(change: impl FnOnce(&mut SignerInfo)) -> Failure {
    altered(|data| {
        let mut signer = data.signer_infos.0.as_slice()[0].clone();
        change(&mut signer);
        data.signer_infos.0 = SetOfVec::from_iter([signer]).unwrap();
    })
}

#[test]
fn one_octet_string_or_detached_content_never_both() {
    let opaque = envelope::read(OPAQUE).unwrap();
    let detached = envelope::read(DETACHED.as_bytes()).unwrap();
    assert!(matches!(
        signature::check(&opaque.cms, detached.detached),
        Err(Failure::Malformed)
    ));
    assert!(matches!(
        signature::check(&detached.cms, None),
        Err(Failure::Malformed)
    ));
    assert_eq!(
        altered(
            |d| d.encap_content_info.econtent = Some(Any::new(Tag::Utf8String, ENTITY).unwrap())
        ),
        Failure::Malformed
    );
    assert_eq!(
        altered(|d| d.encap_content_info.econtent_type = ID_SIGNED_DATA),
        Failure::Unsupported
    );
    assert_eq!(
        altered(|d| d.encap_content_info.econtent =
            Some(Any::new(Tag::OctetString, b"edited".as_slice()).unwrap())),
        Failure::Mismatch
    );
}

#[test]
fn require_exactly_one_digest_and_content_type_in_signed_attributes() {
    assert_eq!(
        alter_signer(|s| s.signed_attrs = Some(SetOfVec::new())),
        Failure::Malformed
    );
    for oid in [ID_MESSAGE_DIGEST, ID_CONTENT_TYPE] {
        assert_eq!(
            alter_signer(|s| {
                let attrs = s.signed_attrs.take().unwrap().into_vec();
                s.signed_attrs =
                    Some(SetOfVec::from_iter(attrs.into_iter().filter(|a| a.oid != oid)).unwrap());
            }),
            Failure::Malformed
        );
        assert_eq!(
            alter_signer(|s| {
                let attrs = s.signed_attrs.as_mut().unwrap();
                let mut other = attrs.iter().find(|a| a.oid == oid).unwrap().clone();
                other.values = SetOfVec::from_iter([Any::null()]).unwrap();
                attrs.insert(other).unwrap();
            }),
            Failure::Malformed
        );
    }
}

#[test]
fn changing_the_signature_or_losing_its_certificate_cannot_return_content() {
    assert_eq!(
        alter_signer(|s| {
            let mut changed = s.signature.as_bytes().to_vec();
            changed[0] ^= 1;
            s.signature = cms::der::asn1::OctetString::new(changed).unwrap();
        }),
        Failure::Mismatch
    );
    assert_eq!(
        altered(|s| s.certificates = None),
        Failure::MissingCertificate
    );
}

#[test]
fn reject_ambiguous_mime_and_excessive_headers() {
    let duplicate = format!("Content-Type: text/plain\n{DETACHED}");
    assert_eq!(check(duplicate.as_bytes()).unwrap_err(), Failure::Malformed);
    let long = format!("X-Test: {}\n{DETACHED}", "a".repeat(128 * 1024));
    assert_eq!(check(long.as_bytes()).unwrap_err(), Failure::Limit);
    let truncated = DETACHED.rsplit_once("\n--").unwrap().0;
    assert_eq!(check(truncated.as_bytes()).unwrap_err(), Failure::Malformed);
}

#[test]
fn no_result_for_the_first_of_two_signers() {
    assert_eq!(
        altered(|data| {
            let mut second = data.signer_infos.0.as_slice()[0].clone();
            second.signature = cms::der::asn1::OctetString::new(vec![1, 2]).unwrap();
            data.signer_infos.0.insert(second).unwrap();
        }),
        Failure::MultipleSigners
    );
}

#[test]
fn rsa_pss_and_ed25519() {
    for mail in [
        include_bytes!("examples/pss.eml").as_slice(),
        include_bytes!("examples/ed25519.eml").as_slice(),
    ] {
        let report = check(mail).unwrap();
        assert_eq!(report.signed, ENTITY);
        assert_eq!(report.addresses, ["pat@example.test"]);
    }
}

#[test]
fn the_two_parts_must_be_the_entire_signed_envelope() {
    let (before, close) = DETACHED.rsplit_once("\n--").unwrap();
    let boundary = close.trim_end().strip_suffix("--").unwrap();
    let extra = format!("{before}\n--{boundary}\nContent-Type: text/plain\n\nUnsigned.\n--{close}");
    assert_eq!(check(extra.as_bytes()).unwrap_err(), Failure::Malformed);
    let changed = DETACHED.replace(
        "Content-Type: application/pkcs7-signature",
        "Content-Type: text/plain",
    );
    assert_eq!(check(changed.as_bytes()).unwrap_err(), Failure::Malformed);
    let duplicate = DETACHED.replace("; boundary=", "; boundary=other; boundary=");
    assert_eq!(check(duplicate.as_bytes()).unwrap_err(), Failure::Malformed);
}

#[test]
fn a_large_digest_set_withholds_the_signature_but_preserves_the_entity() {
    let mut outer = ContentInfo::from_der(&envelope::read(OPAQUE).unwrap().cms).unwrap();
    let mut data = outer.content.decode_as::<SignedData>().unwrap();
    let mut algorithm = data.digest_algorithms.as_slice()[0].clone();
    algorithm.parameters = Some(Any::new(Tag::OctetString, vec![0; 129]).unwrap());
    data.digest_algorithms = SetOfVec::from_iter([algorithm]).unwrap();
    outer.content = Any::encode_from(&data).unwrap();
    let encoded = outer.to_der().unwrap();
    assert!(matches!(
        signature::check(&encoded, None),
        Err(Failure::Limit)
    ));
    assert_eq!(signature::attached(&encoded).unwrap(), ENTITY);
}

#[test]
fn a_mismatched_digest_algorithm_and_an_unrelated_content_type_fail() {
    assert_eq!(
        alter_signer(|s| {
            s.digest_alg.oid = cms::der::oid::db::rfc5912::ID_SHA_256;
        }),
        Failure::Malformed
    );
    assert_eq!(
        alter_signer(|s| {
            let mut attrs = s.signed_attrs.take().unwrap().into_vec();
            let kind = attrs.iter_mut().find(|a| a.oid == ID_CONTENT_TYPE).unwrap();
            kind.values =
                SetOfVec::from_iter([Any::encode_from(&ID_SIGNED_DATA).unwrap()]).unwrap();
            s.signed_attrs = Some(SetOfVec::from_iter(attrs).unwrap());
        }),
        Failure::Malformed
    );
}

#[test]
fn the_reader_and_check_take_the_same_parts() {
    let boundary = DETACHED
        .rsplit_once("\n--")
        .unwrap()
        .1
        .trim()
        .strip_suffix("--")
        .unwrap();
    let line = format!("--{boundary}");
    for other in [format!("text {line}"), format!("{line}longer")] {
        let changed = DETACHED.replacen(
            &line,
            &format!("{other}\nContent-Type: text/plain\n\nExtra.\n{line}"),
            1,
        );
        assert!(check(changed.as_bytes()).is_err());
    }
    let old_name = DETACHED.replace(
        "Content-Type: application/pkcs7-signature",
        "Content-Type: application/x-pkcs7-signature",
    );
    assert_eq!(check(old_name.as_bytes()).unwrap().signed, ENTITY);
}

#[test]
fn an_international_from_is_one_address() {
    let mail = DETACHED.replace("pat@example.test", "grüße@example.test");
    assert_eq!(check(mail.as_bytes()).unwrap().from, Address::Unsupported);
}

#[test]
fn older_certificates_and_signing_usage() {
    assert_eq!(
        check(include_bytes!("examples/short.eml")).unwrap_err(),
        Failure::Unsupported
    );
    assert_eq!(
        check(include_bytes!("examples/critical.eml")).unwrap_err(),
        Failure::Unsupported
    );
    let legacy = check(include_bytes!("examples/legacy.eml")).unwrap();
    assert_eq!(legacy.signed, ENTITY);
    assert!(legacy.addresses.is_empty());
    let bound = check(include_bytes!("examples/cades.eml")).unwrap();
    assert_eq!(bound.signed, ENTITY);
    assert_eq!(bound.from, address("pat@example.test", true));
}

#[test]
fn an_intermediate_and_a_readable_signed_part() {
    let checked = check(include_bytes!("examples/chain.eml")).unwrap();
    let preview = checked.preview.unwrap();
    assert_eq!(preview.text.trim(), "Grüße.");
    assert_eq!(preview.attachments, ["notes.pdf"]);
    assert!(String::from_utf8_lossy(&checked.signed).contains("Gr=C3=BC"));
}

#[test]
fn local_status_alone_cannot_clear_a_message_with_revocation_data() {
    let input = envelope::read(include_bytes!("examples/cades.eml")).unwrap();
    let mut outer = ContentInfo::from_der(&input.cms).unwrap();
    let mut data = outer.content.decode_as::<SignedData>().unwrap();
    data.crls = Some(cms::revocation::RevocationInfoChoices(SetOfVec::new()));
    outer.content = Any::encode_from(&data).unwrap();
    let checked = signature::check(&outer.to_der().unwrap(), None).unwrap();
    assert_eq!(
        trust::evaluate(checked.binding, None, CertificateStatus::Accepted),
        CertificateStatus::Unavailable
    );
    assert_eq!(
        trust::evaluate(checked.binding, None, CertificateStatus::RevocationUnknown),
        CertificateStatus::Unavailable
    );
    assert_eq!(
        trust::evaluate(checked.binding, None, CertificateStatus::Revoked),
        CertificateStatus::Revoked
    );
}

#[test]
fn a_second_time_and_the_older_certificate_attribute_are_refused() {
    use der::oid::db::rfc5911::{ID_AA_SIGNING_CERTIFICATE, ID_SIGNING_TIME};
    for (oid, expected) in [
        (ID_SIGNING_TIME, Failure::Malformed),
        (ID_AA_SIGNING_CERTIFICATE, Failure::Unsupported),
    ] {
        assert_eq!(
            alter_signer(|s| {
                let attrs = s.signed_attrs.as_mut().unwrap();
                let mut other = attrs
                    .iter()
                    .find(|a| a.oid == ID_SIGNING_TIME)
                    .unwrap()
                    .clone();
                other.oid = oid;
                other.values = SetOfVec::from_iter([Any::null()]).unwrap();
                attrs.insert(other).unwrap();
            }),
            expected
        );
    }
}

#[test]
fn signed_attributes_must_arrive_in_der_order() {
    let mut encoded = envelope::read(OPAQUE).unwrap().cms;
    let data = ContentInfo::from_der(&encoded)
        .unwrap()
        .content
        .decode_as::<SignedData>()
        .unwrap();
    let attrs = data.signer_infos.0.as_slice()[0]
        .signed_attrs
        .as_ref()
        .unwrap();
    let mut sequence = attrs.to_der().unwrap();
    sequence[0] = 0xa0;
    let start = encoded
        .windows(sequence.len())
        .position(|w| w == sequence)
        .unwrap();
    let first = attrs.as_slice()[0].to_der().unwrap();
    let offset = sequence
        .windows(first.len())
        .position(|w| w == first)
        .unwrap();
    encoded[start + offset..start + sequence.len()].rotate_left(first.len());
    assert!(matches!(
        signature::check(&encoded, None),
        Err(Failure::Malformed)
    ));
}

#[test]
fn streamed_content_can_have_several_pieces() {
    let mut encoded = envelope::read(include_bytes!("examples/ber.eml"))
        .unwrap()
        .cms;
    let start = encoded
        .windows(ENTITY.len())
        .position(|w| w == ENTITY)
        .unwrap();
    let mid = ENTITY.len() / 2;
    assert_eq!(&encoded[start - 2..start], &[4, ENTITY.len() as u8]);
    encoded[start - 1] = mid as u8;
    encoded.splice(start + mid..start + mid, [4, (ENTITY.len() - mid) as u8]);
    assert_eq!(
        signature::check(&encoded, None).ok().unwrap().signed,
        ENTITY
    );
}

#[test]
fn nested_signed_content_is_unsupported_before_checking_the_signature() {
    let mut encoded = envelope::read(include_bytes!("examples/ber.eml"))
        .unwrap()
        .cms;
    let start = encoded
        .windows(ENTITY.len())
        .position(|w| w == ENTITY)
        .unwrap();
    // Wrap the existing primitive piece without changing the signed bytes.
    encoded.splice(start - 2..start - 2, [0x24, (ENTITY.len() + 2) as u8]);
    assert!(matches!(
        signature::check(&encoded, None),
        Err(Failure::Unsupported)
    ));
}

#[test]
#[ignore = "needs the RFC 9788 messages and OpenSSL output described in smime/README.md"]
fn rfc9788_examples_match_openssl() {
    let dir = std::path::PathBuf::from(std::env::var_os("FLECTAR_SMIME_SAMPLES").unwrap());
    for kind in ["multipart", "one-part"] {
        for body in ["", "-complex"] {
            for headers in ["", "-wrapped", "-injected"] {
                let name = format!("smime-{kind}{body}{headers}");
                let raw = std::fs::read(dir.join(format!("{name}.eml"))).unwrap();
                let expected = std::fs::read(dir.join(format!("{name}.mime"))).unwrap();
                content::assert_part_count(&raw);
                content::assert_part_count(&expected);
                let result = check(&raw).unwrap_or_else(|e| panic!("{name} {e:?}"));
                assert!(result.signed == expected, "{name}");
                assert!(
                    result.addresses.iter().any(|a| a == "alice@smime.example"),
                    "{name}"
                );
                assert!(result.preview.is_some(), "{name}");
            }
        }
    }
}

fn detached_entity(entity: &str) -> String {
    format!(
        "Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=outer\n\n\
         --outer\n{entity}\n--outer\nContent-Type: application/pkcs7-signature\n\
         Content-Transfer-Encoding: base64\n\nAQID\n--outer--\n"
    )
}

#[test]
fn the_reader_and_check_agree_on_nested_parts_with_either_line_ending() {
    let mixed = "Content-Type: multipart/mixed; boundary=files\n\n\
        --files\nContent-Type: multipart/alternative; boundary=alt\n\n\
        --alt\nContent-Type: text/plain\nContent-Transfer-Encoding: quoted-printable\n\nA=20note\n\
        --alt\nContent-Type: text/html\nContent-Transfer-Encoding: base64\n\nPHA+QSBub3RlPC9wPg==\n\
        --alt--\n--files\nContent-Type: message/rfc822\n\nFrom: a@example.test\n\
        Subject: Forward\nContent-Type: text/plain\n\nEnclosed\n--files--\n";
    let forwarded = format!("Content-Type: message/rfc822\n\nSubject: Forward\n{mixed}");
    for entity in [
        mixed,
        mixed.trim_end(),
        &forwarded,
        forwarded.trim_end(),
        "Content-Type: message/rfc822\n\nSubject: Note\n\nInside",
        "Content-Type: text/plain\nContent-Transfer-Encoding: quoted-printable\n\nA=20note",
        "Content-Type: text/plain\nContent-Transfer-Encoding: base64\n\nQSBub3Rl",
    ] {
        let expected = entity.replace('\n', "\r\n");
        let raw = detached_entity(entity);
        for mail in [&raw, &raw.replace('\n', "\r\n")] {
            content::assert_part_count(mail.as_bytes());
            let envelope = envelope::read(mail.as_bytes()).unwrap();
            assert_eq!(envelope.detached.unwrap(), expected.as_bytes());
            assert_eq!(envelope.cms, [1, 2, 3]);
        }
    }
}

#[test]
fn content_lines_do_not_count_as_mime_parts() {
    let text = "-- SQL comment\n--- file\nContent-Type: text/plain\n".repeat(600);
    let entity = format!("Content-Type: text/plain\n\n{text}");
    let mail = detached_entity(&entity);
    assert!(envelope::read(mail.as_bytes()).is_ok());
    assert_eq!(
        content::preview(entity.as_bytes()).unwrap().unwrap().text,
        text
    );
}

#[test]
fn too_many_mime_parts_are_reported_as_a_limit() {
    let parts = "--item\nContent-Type: text/plain\n\nbody\n".repeat(513);
    let entity = format!("Content-Type: multipart/mixed;\n boundary=item\n\n{parts}--item--\n");
    for mail in [&entity, &detached_entity(&entity)] {
        assert_eq!(check(mail.as_bytes()).unwrap_err(), Failure::Limit);
    }
}
