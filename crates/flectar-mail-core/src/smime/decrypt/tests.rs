use super::*;
use cms::{
    authenveloped_data::AuthEnvelopedData,
    cert::IssuerAndSerialNumber,
    content_info::ContentInfo,
    enveloped_data::{EncryptedContentInfo, RecipientInfo, RecipientInfos},
    signed_data::SignedData,
};
use der::{Any, TagMode};
use std::cell::Cell;

use DecryptionError::*;

// Public certificates from the hosted signature examples. No private operation.
pub(super) fn certificate(raw: &[u8]) -> Vec<u8> {
    let encoded = envelope::read(raw).unwrap().cms;
    let signed = ContentInfo::from_der(&encoded)
        .unwrap()
        .content
        .decode_as::<SignedData>()
        .unwrap();
    signed.certificates.unwrap().0.as_slice()[0]
        .to_der()
        .unwrap()
}

struct Selected {
    certificate: Vec<u8>,
    calls: Cell<usize>,
    answer: std::result::Result<usize, KeyError>,
    published_key: Option<[u8; 16]>,
}

impl DecryptionIdentity for Selected {
    fn certificate_der(&self) -> &[u8] {
        &self.certificate
    }

    fn unwrap_oaep_sha256(
        &self,
        wrapped: &[u8],
        output: &mut [u8],
    ) -> std::result::Result<usize, KeyError> {
        self.calls.set(self.calls.get() + 1);
        assert_eq!(wrapped.len(), output.len());
        if let Some(key) = self.published_key {
            output[..key.len()].copy_from_slice(&key);
            return Ok(key.len());
        }
        self.answer
    }
}

fn selected() -> Selected {
    Selected {
        certificate: certificate(include_bytes!("../examples/cades.eml")),
        calls: Cell::new(0),
        answer: Err(KeyError::Cancelled),
        published_key: None,
    }
}

fn algorithm(oid: ObjectIdentifier, parameters: Option<Any>) -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned { oid, parameters }
}

fn oaep_parameters(digest: ObjectIdentifier, mgf_digest: ObjectIdentifier) -> Any {
    let hash = algorithm(digest, None);
    let inner = algorithm(mgf_digest, None);
    let mask = algorithm(ID_MGF_1, Some(Any::encode_from(&inner).unwrap()));
    let field = |number, value| {
        ContextSpecific {
            tag_number: TagNumber(number),
            tag_mode: TagMode::Explicit,
            value,
        }
        .to_der()
        .unwrap()
    };
    Any::new(Tag::Sequence, [field(0, hash), field(1, mask)].concat()).unwrap()
}

pub(super) fn info(cert: &[u8], by_key: bool) -> KeyTransRecipientInfo {
    let cert = Certificate::from_der(cert).unwrap();
    let tbs = cert.tbs_certificate();
    let (version, rid) = if by_key {
        let (_, id) = tbs
            .get_extension::<SubjectKeyIdentifier>()
            .unwrap()
            .unwrap();
        (
            CmsVersion::V2,
            RecipientIdentifier::SubjectKeyIdentifier(id),
        )
    } else {
        let id = IssuerAndSerialNumber {
            issuer: tbs.issuer().clone(),
            serial_number: tbs.serial_number().clone(),
        };
        (
            CmsVersion::V0,
            RecipientIdentifier::IssuerAndSerialNumber(id),
        )
    };
    KeyTransRecipientInfo {
        version,
        rid,
        key_enc_alg: algorithm(ID_RSAES_OAEP, Some(oaep_parameters(ID_SHA_256, ID_SHA_256))),
        enc_key: OctetString::new(vec![b'x'; 256]).unwrap(),
    }
}

pub(super) fn message(recipient: KeyTransRecipientInfo) -> AuthEnvelopedData {
    let nonce = OctetString::new(b"123456789012".to_vec())
        .unwrap()
        .to_der()
        .unwrap();
    let params = Any::new(Tag::Sequence, [nonce, 16u8.to_der().unwrap()].concat()).unwrap();
    AuthEnvelopedData {
        version: CmsVersion::V0,
        originator_info: None,
        recip_infos: RecipientInfos::try_from(vec![RecipientInfo::Ktri(recipient)]).unwrap(),
        auth_encrypted_content_info: EncryptedContentInfo {
            content_type: ID_DATA,
            content_enc_alg: algorithm(ID_AES_128_GCM, Some(params)),
            encrypted_content: Some(OctetString::new(b"ciphertext".to_vec()).unwrap()),
        },
        auth_attrs: None,
        mac: OctetString::new(b"placeholder only".to_vec()).unwrap(),
        unauth_attrs: None,
    }
}

pub(super) fn encoded(data: &AuthEnvelopedData) -> Vec<u8> {
    let cms = ContentInfo {
        content_type: ID_CT_AUTH_ENVELOPED_DATA,
        content: Any::encode_from(data).unwrap(),
    };
    binary(&cms.to_der().unwrap())
}

pub(super) fn binary(cms: &[u8]) -> Vec<u8> {
    let header = b"Content-Type: application/pkcs7-mime; smime-type=authEnveloped-data\r\nContent-Transfer-Encoding: binary\r\n\r\n";
    [header.as_slice(), cms].concat()
}

pub(in crate::smime) fn encrypted_mail() -> Vec<u8> {
    encoded(&message(info(&selected().certificate, true)))
}

#[test]
fn only_the_selected_identity_is_asked_once() {
    for by_key in [false, true] {
        let mut identity = selected();
        let data = encoded(&message(info(&identity.certificate, by_key)));
        assert_eq!(decrypt(&data, &identity).err(), Some(Cancelled));
        assert_eq!(identity.calls.get(), 1);
        identity.answer = Err(KeyError::Unavailable);
        assert_eq!(decrypt(&data, &identity).err(), Some(Unavailable));
        assert_eq!(identity.calls.get(), 2);
        for answer in [Err(KeyError::Failed), Ok(0), Ok(32), Ok(usize::MAX)] {
            identity.calls.set(0);
            identity.answer = answer;
            assert_eq!(decrypt(&data, &identity).err(), Some(Failed));
            assert_eq!(identity.calls.get(), 1);
        }
    }
}

#[test]
fn require_one_recipient_and_a_mail_encryption_certificate() {
    let mut identity = selected();
    let other = certificate(include_bytes!("../examples/other.eml"));
    for by_key in [false, true] {
        let entry = info(&identity.certificate, by_key).to_der().unwrap();
        assert_eq!(select(&entry, &other).err(), Some(NotRecipient));
        assert_eq!(
            select(&entry.repeat(2), &identity.certificate).err(),
            Some(Malformed)
        );
        let mut wrong = info(&identity.certificate, by_key);
        wrong.version = CmsVersion::V1;
        assert_eq!(
            decrypt(&encoded(&message(wrong)), &identity).err(),
            Some(Malformed)
        );
    }
    let one = info(&identity.certificate, true).to_der().unwrap();
    let two = info(&identity.certificate, false).to_der().unwrap();
    assert_eq!(
        select(&[one, two].concat(), &identity.certificate).err(),
        Some(Malformed)
    );
    identity.certificate = certificate(include_bytes!("../examples/opaque.eml"));
    let data = message(info(&identity.certificate, false));
    assert_eq!(decrypt(&encoded(&data), &identity).err(), Some(WrongUsage));
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn unreadable_neighbors_count_but_do_not_prevent_selection() {
    let identity = selected();
    let cert = &identity.certificate;
    let other = certificate(include_bytes!("../examples/other.eml"));
    let mut neighbor = info(&other, false);
    neighbor.version = CmsVersion::V1;
    let wrong_version = neighbor.to_der().unwrap();
    let good = info(cert, true).to_der().unwrap();
    // The outer length is valid, but this is not a KeyTransRecipientInfo.
    let unreadable = [0x30, 0x03, 0x02, 0x01, 0x00];
    let entries = [unreadable.as_slice(), &wrong_version, &good, &unreadable].concat();
    assert!(select(&entries, cert).is_ok());
    assert_eq!(select(&unreadable, cert).err(), Some(NotRecipient));
    let truncated = [good.as_slice(), &[0x30, 0x02, 0x00]].concat();
    assert_eq!(select(&truncated, cert).err(), Some(Malformed));

    let data = message(info(cert, true));
    let mut list = info(&other, false).to_der().unwrap().repeat(1023);
    list.extend(&good);
    assert!(list.len() < 512 * 1024);
    assert_eq!(
        decrypt(&streamed(&data, &list), &identity).err(),
        Some(Cancelled)
    );
    list.extend(unreadable);
    assert_eq!(
        decrypt(&streamed(&data, &list), &identity).err(),
        Some(Limit)
    );
    assert_eq!(identity.calls.get(), 1);
}

#[test]
fn a_key_agreement_group_counts_as_one_recipient_entry() {
    use cms::enveloped_data::{
        KeyAgreeRecipientIdentifier, KeyAgreeRecipientInfo, OriginatorIdentifierOrKey,
        RecipientEncryptedKey, RecipientKeyIdentifier,
    };
    use der::oid::db::rfc5753::DH_SINGLE_PASS_STD_DH_SHA_256_KDF_SCHEME;

    let id = |n| SubjectKeyIdentifier(OctetString::new(vec![n]).unwrap());
    let group = RecipientInfo::Kari(KeyAgreeRecipientInfo {
        version: CmsVersion::V3,
        originator: OriginatorIdentifierOrKey::SubjectKeyIdentifier(id(0)),
        ukm: None,
        key_enc_alg: algorithm(DH_SINGLE_PASS_STD_DH_SHA_256_KDF_SCHEME, None),
        recipient_enc_keys: (1..=129)
            .map(|n| RecipientEncryptedKey {
                rid: KeyAgreeRecipientIdentifier::RKeyId(RecipientKeyIdentifier {
                    subject_key_identifier: id(n),
                    date: None,
                    other: None,
                }),
                enc_key: OctetString::new(vec![b'x'; 24]).unwrap(),
            })
            .collect(),
    })
    .to_der()
    .unwrap();
    assert_eq!(signature::bounded_der(&group, 0), Err(Failure::Limit));
    let identity = selected();
    let ours = info(&identity.certificate, false).to_der().unwrap();
    assert!(select(&[group, ours].concat(), &identity.certificate).is_ok());
}

// Indefinite-length ContentInfo, explicit wrapper, AuthEnvelopedData,
// recipient SET and encrypted content. Individual recipients stay DER.
pub(super) fn streamed(data: &AuthEnvelopedData, entries: &[u8]) -> Vec<u8> {
    let mut out = vec![0x30, 0x80];
    out.extend(ID_CT_AUTH_ENVELOPED_DATA.to_der().unwrap());
    out.extend([0xa0, 0x80, 0x30, 0x80]);
    out.extend(data.version.to_der().unwrap());
    out.extend([0x31, 0x80]);
    out.extend(entries);
    out.extend([0, 0, 0x30, 0x80]);
    let encrypted = &data.auth_encrypted_content_info;
    out.extend(encrypted.content_type.to_der().unwrap());
    out.extend(encrypted.content_enc_alg.to_der().unwrap());
    out.extend([0xa0, 0x80]);
    for chunk in encrypted
        .encrypted_content
        .as_ref()
        .unwrap()
        .as_bytes()
        .chunks(13)
    {
        out.extend(OctetStringRef::new(chunk).unwrap().to_der().unwrap());
    }
    out.extend([0; 4]);
    out.extend(data.mac.to_der().unwrap());
    out.extend([0; 6]);
    binary(&out)
}

#[test]
fn a_stream_must_end_before_the_private_operation() {
    let identity = selected();
    let entry = info(&identity.certificate, false);
    let data = message(entry.clone());
    let bytes = streamed(&data, &entry.to_der().unwrap());
    let mut trailing = bytes.clone();
    trailing.push(0);
    for raw in [&bytes[..bytes.len() - 2], &trailing] {
        assert_eq!(decrypt(raw, &identity).err(), Some(Malformed));
    }
    // The same chunks in a definite-length constructed OCTET STRING are
    // valid BER but unsupported by the decoder.
    let mut definite = bytes;
    let marker = definite
        .windows(4)
        .position(|w| w == [0xa0, 0x80, 4, 10])
        .unwrap();
    definite[marker + 1] = 12;
    definite.drain(marker + 14..marker + 16);
    assert_eq!(decrypt(&definite, &identity).err(), Some(Unsupported));
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn constructed_pieces_are_refused_before_the_private_operation() {
    let identity = selected();
    let entry = info(&identity.certificate, false);
    let mut data = message(entry.clone());
    let recipients = entry.to_der().unwrap();
    let raw = streamed(&data, &recipients);
    let start = raw
        .windows(4)
        .position(|w| w == [0xa0, 0x80, 4, 10])
        .unwrap()
        + 2;
    let mut nested = raw.clone();
    // An empty primitive piece, then a definite-length constructed piece
    // around the original one. The ciphertext itself is unchanged.
    nested.splice(start..start, [4, 0, 0x24, 12]);
    assert_eq!(decrypt(&nested, &identity).err(), Some(Unsupported));
    let mut deep = raw.clone();
    deep.splice(start + 12..start + 12, [0, 0].repeat(65));
    deep.splice(start..start, [0x24, 0x80].repeat(65));
    assert_eq!(decrypt(&deep, &identity).err(), Some(Limit));

    let mut mac = raw.clone();
    let tag = mac.len() - 6 - 18;
    assert_eq!(&mac[tag..tag + 2], &[4, 16]);
    mac.splice(tag..tag, [0x24, 18]);
    assert_eq!(decrypt(&mac, &identity).err(), Some(Unsupported));
    let params = &mut data.auth_encrypted_content_info.content_enc_alg.parameters;
    let mut nonce = params.as_ref().unwrap().value().to_vec();
    nonce.splice(..0, [0x24, 14]);
    *params = Some(Any::new(Tag::Sequence, nonce).unwrap());
    assert_eq!(
        decrypt(&streamed(&data, &recipients), &identity).err(),
        Some(Unsupported)
    );

    for extra in [[0, 0], [5, 0]] {
        let mut bad = raw.clone();
        // Insert before the end of EncryptedContentInfo, inside its
        // wrapper but after the end of the ciphertext.
        bad.splice(tag - 2..tag - 2, extra);
        assert_eq!(decrypt(&bad, &identity).err(), Some(Malformed));
    }
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn published_gcm_example_opens_in_one_piece_or_streamed() {
    // NIST GCM-AES128 example 2, no additional data, pages 2–3.
    // https://csrc.nist.gov/CSRC/media/Projects/Cryptographic-Standards-and-Guidelines/documents/examples/AES_GCM.pdf
    let words = |s: &str| {
        s.split_ascii_whitespace()
            .flat_map(|w| u32::from_str_radix(w, 16).unwrap().to_be_bytes())
            .collect::<Vec<_>>()
    };
    let mut identity = selected();
    identity.published_key = Some(0xfeffe992_8665731c_6d6a8f94_67308308_u128.to_be_bytes());
    let nonce = words("CAFEBABE FACEDBAD DECAF888");
    let plaintext = words(
        "D9313225 F88406E5 A55909C5 AFF5269A 86A7A953 1534F7DA 2E4C303D 8A318A72
                           1C3C0C95 95680953 2FCF0E24 49A6B525 B16AEDF5 AA0DE657 BA637B39 1AAFD255",
    );
    let ciphertext = words("42831EC2 21777424 4B7221B7 84D0D49C E3AA212F 2C02A4E0 35C17E23 29ACA12E
                            21D514B2 5466931C 7D8F6A5A AC84AA05 1BA30B39 6A0AAC97 3D58E091 473F5985");
    let tag = words("4D5C2AF3 27CD64A6 2CF35ABD 2BA6FAB4");
    let entry = info(&identity.certificate, false);
    let mut data = message(entry.clone());
    let encrypted = &mut data.auth_encrypted_content_info;
    let mut params = OctetStringRef::new(&nonce).unwrap().to_der().unwrap();
    params.extend(16u8.to_der().unwrap());
    encrypted.content_enc_alg.parameters = Some(Any::new(Tag::Sequence, params).unwrap());
    encrypted.encrypted_content = Some(OctetString::new(ciphertext.clone()).unwrap());
    data.mac = OctetString::new(tag.clone()).unwrap();

    let ordinary = encoded(&data);
    let stream = streamed(&data, &entry.to_der().unwrap());
    for raw in [&ordinary, &stream] {
        assert_eq!(decrypt(raw, &identity).unwrap().mime(), plaintext);
        for field in [nonce.as_slice(), &ciphertext[..8], &tag] {
            let mut changed = raw.clone();
            let offset = changed
                .windows(field.len())
                .position(|w| w == field)
                .unwrap();
            changed[offset] ^= 1;
            assert_eq!(decrypt(&changed, &identity).err(), Some(Failed));
        }
    }
    // A different public example of the same length, NIST SP 800-38A §F.1.1.
    identity.published_key = Some(0x2b7e1516_28aed2a6_abf71588_09cf4f3c_u128.to_be_bytes());
    assert_eq!(decrypt(&ordinary, &identity).err(), Some(Failed));
}

#[test]
fn an_explicit_oaep_label_must_be_empty() {
    let identity = selected();
    for (bytes, error) in [(b"".as_slice(), Cancelled), (b"other", Unsupported)] {
        let mut entry = info(&identity.certificate, false);
        let source = algorithm(
            ID_P_SPECIFIED,
            Some(Any::new(Tag::OctetString, bytes.to_vec()).unwrap()),
        );
        let field = ContextSpecific {
            tag_number: TagNumber(2),
            tag_mode: TagMode::Explicit,
            value: source,
        };
        let mut fields = entry.key_enc_alg.parameters.unwrap().value().to_vec();
        fields.extend(field.to_der().unwrap());
        entry.key_enc_alg.parameters = Some(Any::new(Tag::Sequence, fields).unwrap());
        assert_eq!(
            decrypt(&encoded(&message(entry)), &identity).err(),
            Some(error)
        );
    }
    assert_eq!(identity.calls.get(), 1);
}

#[test]
fn no_fallback_on_unsupported_key_transport_or_parameters() {
    use der::oid::db::rfc5912::ID_SHA_384;
    let identity = selected();
    for algorithm in [
        algorithm(ID_RSAES_OAEP, Some(oaep_parameters(ID_SHA_384, ID_SHA_256))),
        algorithm(ID_RSAES_OAEP, Some(oaep_parameters(ID_SHA_256, ID_SHA_384))),
        algorithm(RSA_ENCRYPTION, None),
        algorithm(ID_RSAES_OAEP, None),
        algorithm(
            ID_RSAES_OAEP,
            Some(Any::new(Tag::Sequence, vec![]).unwrap()),
        ),
    ] {
        let mut entry = info(&identity.certificate, true);
        entry.key_enc_alg = algorithm;
        assert_eq!(
            decrypt(&encoded(&message(entry)), &identity).err(),
            Some(Unsupported)
        );
    }
    let mut entry = info(&identity.certificate, false);
    entry.enc_key = OctetString::new(vec![0; 255]).unwrap();
    assert_eq!(
        decrypt(&encoded(&message(entry)), &identity).err(),
        Some(Malformed)
    );
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn unsupported_envelopes_never_request_the_private_key() {
    let identity = selected();
    let data = message(info(&identity.certificate, true));
    let attempt = |msg: &AuthEnvelopedData| decrypt(&encoded(msg), &identity).err();
    let mut altered = data.clone();
    altered.auth_attrs = Some(Default::default());
    assert_eq!(attempt(&altered), Some(Unsupported));
    let mut altered = data.clone();
    altered.unauth_attrs = Some(Default::default());
    assert_eq!(attempt(&altered), Some(Unsupported));
    let mut altered = data.clone();
    altered.auth_encrypted_content_info.encrypted_content = None;
    assert_eq!(attempt(&altered), Some(Malformed));
    let mut altered = data.clone();
    altered.mac = OctetString::new(vec![0; 12]).unwrap();
    assert_eq!(attempt(&altered), Some(Malformed));
    for (size, tag) in [(12, None), (12, Some(12u8)), (11, Some(16u8))] {
        let mut altered = data.clone();
        let mut fields = OctetString::new(vec![0; size]).unwrap().to_der().unwrap();
        if let Some(tag) = tag {
            fields.extend(tag.to_der().unwrap());
        }
        altered
            .auth_encrypted_content_info
            .content_enc_alg
            .parameters = Some(Any::new(Tag::Sequence, fields).unwrap());
        assert_eq!(attempt(&altered), Some(Unsupported));
    }
    let mut trailing = encoded(&data);
    trailing.push(0);
    assert_eq!(decrypt(&trailing, &identity).err(), Some(Malformed));
    let old = ContentInfo {
        content_type: der::oid::db::rfc5911::ID_ENVELOPED_DATA,
        content: Any::encode_from(&data).unwrap(),
    };
    assert_eq!(
        decrypt(&binary(&old.to_der().unwrap()), &identity).err(),
        Some(LegacyEnvelope)
    );
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn signed_data_points_to_the_signature_check_before_any_key_operation() {
    let identity = selected();
    let signed = include_str!("../examples/opaque.eml");
    let bare = signed.replace("; smime-type=signed-data", "");
    for raw in [signed, &bare] {
        assert_eq!(
            decrypt(raw.as_bytes(), &identity).err(),
            Some(DecryptionError::SignedData)
        );
    }

    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn contradictory_types_never_send_the_reader_between_commands() {
    let identity = selected();
    let refuse = |raw: &[u8]| {
        assert_eq!(decrypt(raw, &identity).err(), Some(Malformed));
        assert_eq!(crate::smime::check(raw).err(), Some(Failure::Malformed));
        assert_eq!(identity.calls.get(), 0);
    };
    for hint in ["enveloped-data", "authEnveloped-data"] {
        let signed = include_str!("../examples/opaque.eml").replace("signed-data", hint);
        refuse(signed.as_bytes());
    }

    let envelope = encrypted_mail();
    assert_eq!(
        crate::smime::check(&envelope).err(),
        Some(Failure::Encrypted)
    );
    let mut conflicting = b"Content-Type: application/pkcs7-mime; smime-type=signed-data\r\nContent-Transfer-Encoding: binary\r\n\r\n".to_vec();
    conflicting.extend(envelope::opaque(&envelope).unwrap().cms);
    refuse(&conflicting);

    // A ContentInfo containing only the object identifier cannot be opened
    // or checked. Neither command should refer the user to the other.
    let mut missing =
        b"Content-Type: application/pkcs7-mime\r\nContent-Transfer-Encoding: binary\r\n\r\n"
            .to_vec();
    missing.extend(
        Any::new(Tag::Sequence, ID_SIGNED_DATA.to_der().unwrap())
            .unwrap()
            .to_der()
            .unwrap(),
    );
    refuse(&missing);
}

#[test]
fn the_mime_envelope_and_the_size_limits_apply_before_unlocking() {
    let identity = selected();
    let repeated = b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data; smime-type=signed-data\nContent-Transfer-Encoding: base64\n\nYQ==";
    assert_eq!(decrypt(repeated, &identity).err(), Some(Malformed));
    let oversized = vec![b'x'; crate::smime::MAX_HEADERS + 1];
    assert_eq!(decrypt(&oversized, &identity).err(), Some(Limit));
    assert_eq!(select(&[], &oversized).err(), Some(Limit));
    let mut entry = info(&identity.certificate, false);
    entry.enc_key = OctetString::new(vec![b'x'; 64 * 1024]).unwrap();
    assert_eq!(
        decrypt(&encoded(&message(entry.clone())), &identity).err(),
        Some(Limit)
    );
    entry.enc_key = OctetString::new(vec![b'x'; 512 * 1024]).unwrap();
    assert_eq!(
        decrypt(&encoded(&message(entry)), &identity).err(),
        Some(Limit)
    );
    assert_eq!(identity.calls.get(), 0);
}
