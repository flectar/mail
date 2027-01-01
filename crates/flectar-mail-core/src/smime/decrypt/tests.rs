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

// Use only public certificates from the hosted signature examples. The
// placeholders below exercise parsing without performing any private operation.
fn certificate(raw: &[u8]) -> Vec<u8> {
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
        self.answer
    }
}

fn selected() -> Selected {
    Selected {
        certificate: certificate(include_bytes!("../examples/cades.eml")),
        calls: Cell::new(0),
        answer: Err(KeyError::Cancelled),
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

fn info(cert: &[u8], by_key: bool) -> KeyTransRecipientInfo {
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

fn message(recipient: KeyTransRecipientInfo) -> AuthEnvelopedData {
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

fn encoded(data: &AuthEnvelopedData) -> Vec<u8> {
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

#[test]
fn only_the_selected_identity_is_asked_once() {
    for by_key in [false, true] {
        let mut identity = selected();
        let data = encoded(&message(info(&identity.certificate, by_key)));
        assert_eq!(decrypt(&data, &identity).err(), Some(Cancelled));
        assert_eq!(identity.calls.get(), 1);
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
        assert_eq!(
            select(&entry.repeat(129), &identity.certificate).err(),
            Some(Limit)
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
        Some(Unsupported)
    );
    assert_eq!(identity.calls.get(), 0);
}

#[test]
fn the_mime_envelope_and_the_size_limits_apply_before_unlocking() {
    let identity = selected();
    let repeated = b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data; smime-type=signed-data\nContent-Transfer-Encoding: base64\n\nYQ==";
    assert_eq!(decrypt(repeated, &identity).err(), Some(Malformed));
    let signed = include_bytes!("../examples/opaque.eml");
    assert_eq!(decrypt(signed, &identity).err(), Some(Unsupported));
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
