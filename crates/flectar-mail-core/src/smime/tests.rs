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
// keys in the fixtures and the tests never need a certificate store.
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
    for mail in ["From: a@example.org\r\n\r\nplain", &wrapped] {
        assert_eq!(check(mail.as_bytes()).unwrap_err(), Failure::NoSignature);
    }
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
