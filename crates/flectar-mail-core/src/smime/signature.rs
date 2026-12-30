//! RFC 5652 §§5, 11. The outer containers can be streamed BER. Certificates
//! and the bytes signed as attributes must be DER. Check one signer only,
//! with one unambiguous certificate and one digest algorithm.

use super::{Failure, Result};
use cms::{
    content_info::{CmsVersion, ContentInfo},
    der::{
        Any, AnyRef, Decode, Encode, EncodingRules, Reader, SliceReader, Tag, TagNumber, Tagged,
        asn1::{ContextSpecific, ObjectIdentifier, OctetString},
        oid::db::{rfc5911::*, rfc5912::*, rfc8410::ID_ED_25519},
    },
    signed_data::{SignerIdentifier, SignerInfo},
    spki::AlgorithmIdentifierOwned,
    x509_cert::{Certificate, ext::pkix::SubjectKeyIdentifier, time::Time},
};
use ring::{digest, signature};

pub(super) struct Checked {
    pub certificate: Certificate,
    pub signed: Vec<u8>,
    pub signing_time: Option<i64>,
}

pub(super) fn check(encoded: &[u8], detached: Option<Vec<u8>>) -> Result<Checked> {
    let outer = ContentInfo::from_ber(encoded)?;
    match outer.content_type {
        ID_SIGNED_DATA => (),
        ID_ENVELOPED_DATA | ID_CT_AUTH_ENVELOPED_DATA => return Err(Failure::Encrypted),
        _ => return Err(Failure::Unsupported),
    }
    outer.content.tag().assert_eq(Tag::Sequence)?;
    let mut fields =
        SliceReader::new_with_encoding_rules(outer.content.value(), EncodingRules::Ber)?;
    let version = CmsVersion::decode(&mut fields)?;
    let algorithms = field(&mut fields, Tag::Set, 128)?;
    let algorithm = AlgorithmIdentifierOwned::from_der(algorithms.value())?;
    let signed = fields.sequence(|r| -> Result<_> {
        if ObjectIdentifier::decode(r)? != ID_DATA {
            return Err(Failure::Unsupported);
        }
        let embedded = ContextSpecific::<OctetString>::decode_explicit(r, TagNumber(0))?;
        match (embedded, detached) {
            (Some(content), None) => Ok(content.value.into_bytes().into_vec()),
            (None, Some(bytes)) => Ok(bytes),
            // Never let an opaque signature vouch for a detached part.
            _ => Err(Failure::Malformed),
        }
    })?;
    if Tag::peek(&fields)? != TagNumber(0).context_specific(true) {
        return Err(Failure::MissingCertificate);
    }
    let certs = field(&mut fields, TagNumber(0).context_specific(true), 512 * 1024)?;
    if Tag::peek(&fields)? == TagNumber(1).context_specific(true) {
        // A message's revocation list isn't a trusted source of status.
        field(&mut fields, TagNumber(1).context_specific(true), 512 * 1024)?;
    }
    let signers = field(&mut fields, Tag::Set, 64 * 1024)?;
    fields.finish()?;
    let mut entries = SliceReader::new(signers.value())?;
    let single = entries.tlv_bytes()?;
    if !entries.is_finished() {
        return Err(Failure::MultipleSigners);
    }
    bounded_der(single, 0)?;
    let signer = SignerInfo::from_der(single)?;
    // Reject any normalization (notably a reordered SET of attributes).
    if signer.to_der()? != single || !same_digest(&signer.digest_alg, &algorithm) {
        return Err(Failure::Malformed);
    }
    let expected = match signer.sid {
        SignerIdentifier::SubjectKeyIdentifier(_) => CmsVersion::V3,
        SignerIdentifier::IssuerAndSerialNumber(_) => CmsVersion::V1,
    };
    if signer.version != expected || version != expected {
        return Err(Failure::Unsupported);
    }
    if signer.signature_algorithm.oid == ID_ED_25519 && algorithm.parameters.is_some() {
        return Err(Failure::Malformed);
    }
    let certificate = certificate(certs.value(), &signer.sid)?;
    let signing_time = verify(&signer, &certificate, &signed)?;
    Ok(Checked {
        certificate,
        signed,
        signing_time,
    })
}

fn field(input: &mut SliceReader<'_>, tag: Tag, limit: usize) -> Result<Any> {
    let header = cms::der::Header::peek(input)?;
    header.tag().assert_eq(tag)?;
    if u32::from(header.length()) as usize > limit {
        return Err(Failure::Limit);
    }
    Ok(Any::decode(input)?)
}

// Bound nesting and collection lengths before decoding owned ASN.1 sets.
// The outer MIME size limit alone wouldn't bound the cost of sorting a set.
fn bounded_der(input: &[u8], depth: usize) -> Result<()> {
    if depth > 16 {
        return Err(Failure::Limit);
    }
    let mut reader = SliceReader::new(input)?;
    let mut count = 0;
    while !reader.is_finished() {
        count += 1;
        if count > 128 {
            return Err(Failure::Limit);
        }
        let item = AnyRef::decode(&mut reader)?;
        if item.tag().is_constructed() {
            bounded_der(item.value(), depth + 1)?;
        }
    }
    Ok(())
}

fn certificate(bytes: &[u8], id: &SignerIdentifier) -> Result<Certificate> {
    let mut certs = SliceReader::new(bytes)?;
    let mut found = None;
    let mut count = 0;
    while !certs.is_finished() {
        let der = certs.tlv_bytes()?;
        count += 1;
        if count > 16 || der.len() > 64 * 1024 {
            return Err(Failure::Limit);
        }
        bounded_der(der, 0)?;
        let cert = Certificate::from_der(der)?;
        let tbs = cert.tbs_certificate();
        let matches = match id {
            SignerIdentifier::IssuerAndSerialNumber(i) => {
                tbs.issuer() == &i.issuer && tbs.serial_number() == &i.serial_number
            }
            SignerIdentifier::SubjectKeyIdentifier(ski) => tbs
                .get_extension::<SubjectKeyIdentifier>()?
                .is_some_and(|(_, key)| &key == ski && !key.0.as_bytes().is_empty()),
        };
        if matches {
            if found.is_some() || cert.to_der()? != der {
                return Err(Failure::Malformed);
            }
            found = Some(cert);
        }
    }
    found.ok_or(Failure::MissingCertificate)
}

fn no_params(algorithm: &AlgorithmIdentifierOwned) -> bool {
    algorithm.parameters.as_ref().is_none_or(Any::is_null)
}

fn same_digest(a: &AlgorithmIdentifierOwned, b: &AlgorithmIdentifierOwned) -> bool {
    a.oid == b.oid && no_params(a) && no_params(b)
}

fn verify(signer: &SignerInfo, cert: &Certificate, data: &[u8]) -> Result<Option<i64>> {
    let hash = match signer.digest_alg.oid {
        ID_SHA_256 => &digest::SHA256,
        ID_SHA_384 => &digest::SHA384,
        ID_SHA_512 => &digest::SHA512,
        _ => return Err(Failure::Unsupported),
    };
    let spki = cert.tbs_certificate().subject_public_key_info();
    let algorithm = verification_algorithm(signer, &spki.algorithm)?;
    let key = signature::UnparsedPublicKey::new(
        algorithm,
        spki.subject_public_key
            .as_bytes()
            .ok_or(Failure::Malformed)?,
    );
    let (to_verify, signing_time);
    let bytes = if let Some(attrs) = &signer.signed_attrs {
        let mut content = None;
        let mut digest_value = None;
        let mut time = None;
        let mut protection = None;
        for attr in attrs.iter() {
            let slot = match attr.oid {
                ID_CONTENT_TYPE => &mut content,
                ID_MESSAGE_DIGEST => &mut digest_value,
                ID_SIGNING_TIME => &mut time,
                CMS_ALGORITHM_PROTECT => &mut protection,
                // ESS certificate bindings need their own checks.
                ID_AA_SIGNING_CERTIFICATE | ID_AA_SIGNING_CERTIFICATE_V_2 => {
                    return Err(Failure::Unsupported);
                }
                _ => continue,
            };
            let [value] = attr.values.as_slice() else {
                return Err(Failure::Malformed);
            };
            if slot.replace(value).is_some() {
                return Err(Failure::Malformed);
            }
        }
        if let Some(value) = protection {
            check_protection(value, signer)?;
        }
        if content
            .ok_or(Failure::Malformed)?
            .decode_as::<ObjectIdentifier>()?
            != ID_DATA
        {
            return Err(Failure::Malformed);
        }
        let expected = digest_value.ok_or(Failure::Malformed)?;
        expected.tag().assert_eq(Tag::OctetString)?;
        if expected.value() != digest::digest(hash, data).as_ref() {
            return Err(Failure::Mismatch);
        }
        signing_time = time
            .map(|value| {
                Time::from_der(&value.to_der()?).map(|t| t.to_unix_duration().as_secs() as i64)
            })
            .transpose()?;
        // RFC 5652 §5.4: DER SET OF, including the tag, not the [0] wrapper.
        to_verify = attrs.to_der()?;
        to_verify.as_slice()
    } else {
        signing_time = None;
        data
    };
    key.verify(bytes, signer.signature.as_bytes())
        .map_err(|_| Failure::Mismatch)?;
    Ok(signing_time)
}

const CMS_ALGORITHM_PROTECT: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.52");

// RFC 6211 §3.1. Reject a MAC field, extra data or a different signature
// algorithm, including different parameters.
fn check_protection(value: &Any, signer: &SignerInfo) -> Result<()> {
    value.sequence(|r| -> Result<_> {
        let hash = AlgorithmIdentifierOwned::decode(r)?;
        let signature =
            ContextSpecific::<AlgorithmIdentifierOwned>::decode_implicit(r, TagNumber(1))?
                .ok_or(Failure::Malformed)?;
        if !same_digest(&hash, &signer.digest_alg) || signature.value != signer.signature_algorithm
        {
            return Err(Failure::Malformed);
        }
        Ok(())
    })
}

fn verification_algorithm(
    signer: &SignerInfo,
    key: &AlgorithmIdentifierOwned,
) -> Result<&'static dyn signature::VerificationAlgorithm> {
    use signature::*;
    let sig = &signer.signature_algorithm;
    let hash = signer.digest_alg.oid;
    if key.oid == ID_ED_25519
        && sig.oid == ID_ED_25519
        && hash == ID_SHA_512
        && key.parameters.is_none()
        && sig.parameters.is_none()
        && signer.digest_alg.parameters.is_none()
    {
        return Ok(&ED25519);
    }
    if key.oid == RSA_ENCRYPTION && no_params(key) && sig.oid == ID_RSASSA_PSS {
        // Match the complete standard PSS profile (digest, MGF1 and salt
        // length) for the corresponding ring verifier. No implicit defaults.
        use rustls::pki_types::alg_id;
        let encoded = Any::encode_from(sig)?;
        return match hash {
            ID_SHA_256 if encoded.value() == alg_id::RSA_PSS_SHA256.as_ref() => {
                Ok(&RSA_PSS_2048_8192_SHA256)
            }
            ID_SHA_384 if encoded.value() == alg_id::RSA_PSS_SHA384.as_ref() => {
                Ok(&RSA_PSS_2048_8192_SHA384)
            }
            ID_SHA_512 if encoded.value() == alg_id::RSA_PSS_SHA512.as_ref() => {
                Ok(&RSA_PSS_2048_8192_SHA512)
            }
            _ => Err(Failure::Unsupported),
        };
    }
    if key.oid == RSA_ENCRYPTION && no_params(key) && no_params(sig) {
        return match (sig.oid, hash) {
            (RSA_ENCRYPTION | SHA_256_WITH_RSA_ENCRYPTION, ID_SHA_256) => {
                Ok(&RSA_PKCS1_2048_8192_SHA256)
            }
            (RSA_ENCRYPTION | SHA_384_WITH_RSA_ENCRYPTION, ID_SHA_384) => {
                Ok(&RSA_PKCS1_2048_8192_SHA384)
            }
            (RSA_ENCRYPTION | SHA_512_WITH_RSA_ENCRYPTION, ID_SHA_512) => {
                Ok(&RSA_PKCS1_2048_8192_SHA512)
            }
            _ => Err(Failure::Unsupported),
        };
    }
    if key.oid == ID_EC_PUBLIC_KEY && sig.parameters.is_none() {
        let curve = key
            .parameters
            .as_ref()
            .ok_or(Failure::Malformed)?
            .decode_as::<ObjectIdentifier>()?;
        return match (sig.oid, hash, curve) {
            (ECDSA_WITH_SHA_256, ID_SHA_256, SECP_256_R_1) => Ok(&ECDSA_P256_SHA256_ASN1),
            (ECDSA_WITH_SHA_384, ID_SHA_384, SECP_384_R_1) => Ok(&ECDSA_P384_SHA384_ASN1),
            _ => Err(Failure::Unsupported),
        };
    }
    Err(Failure::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smime::envelope;
    use cms::signed_data::SignedData;

    #[test]
    fn a_repeated_signing_certificate_is_ambiguous_even_if_identical() {
        let input = envelope::read(include_bytes!("examples/opaque.eml")).unwrap();
        let data = ContentInfo::from_der(&input.cms)
            .unwrap()
            .content
            .decode_as::<SignedData>()
            .unwrap();
        let id = &data.signer_infos.0.as_slice()[0].sid;
        let der = data.certificates.unwrap().0.as_slice()[0].to_der().unwrap();
        assert!(certificate(&der, id).is_ok());
        assert_eq!(
            certificate(&der.repeat(2), id).unwrap_err(),
            Failure::Malformed
        );
    }

    #[test]
    fn reject_excessive_nesting_and_collection_lengths() {
        let mut nested = vec![5, 0];
        for _ in 0..18 {
            nested = Any::new(Tag::Sequence, nested).unwrap().to_der().unwrap();
        }
        assert_eq!(bounded_der(&nested, 0), Err(Failure::Limit));
        assert_eq!(bounded_der(&[5, 0].repeat(129), 0), Err(Failure::Limit));
    }
}
