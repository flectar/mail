//! RFC 5652 §§5, 11. The outer containers can be streamed BER. Certificates
//! and SignerInfo use DER. Resolve one signer to one checking certificate.

use super::{Failure, Result, trust::Binding};
use cms::{
    content_info::{CmsVersion, ContentInfo},
    der::{
        Any, AnyRef, Decode, Encode, EncodingRules, Reader, SliceReader, Tag, TagNumber, Tagged,
        asn1::{ContextSpecific, ObjectIdentifier},
        oid::db::{rfc5911::*, rfc5912::*, rfc8410::ID_ED_25519},
    },
    signed_data::{SignedAttributes, SignerIdentifier, SignerInfo},
    spki::AlgorithmIdentifierOwned,
    x509_cert::{Certificate, ext::pkix::SubjectKeyIdentifier, time::Time},
};
use ring::{digest, signature};

pub(super) struct Checked {
    pub certificate: Certificate,
    pub issuers: Vec<Vec<u8>>,
    pub binding: Binding,
    pub signed: Vec<u8>,
    pub signing_time: Option<i64>,
}

fn signed_data(encoded: &[u8]) -> Result<ContentInfo> {
    let outer = ContentInfo::from_ber(encoded)?;
    match outer.content_type {
        ID_SIGNED_DATA => (),
        ID_ENVELOPED_DATA | ID_CT_AUTH_ENVELOPED_DATA => return Err(Failure::Encrypted),
        _ => return Err(Failure::Unsupported),
    }
    outer.content.tag().assert_eq(Tag::Sequence)?;
    Ok(outer)
}

fn entity(fields: &mut SliceReader<'_>, detached: Option<Vec<u8>>) -> Result<Vec<u8>> {
    fields.sequence(|r| -> Result<_> {
        if ObjectIdentifier::decode(r)? != ID_DATA {
            return Err(Failure::Unsupported);
        }
        let embedded = super::octets::content(r, der::TagMode::Explicit)?;
        match (embedded, detached) {
            (Some(content), None) => Ok(content),
            (None, Some(bytes)) => Ok(bytes),
            // Never let an opaque signature vouch for a detached part.
            _ => Err(Failure::Malformed),
        }
    })
}

// Only for display inside an already authenticated envelope. Recover the
// very same id-data bytes, without making any claim about their signer.
pub(super) fn attached(encoded: &[u8]) -> Result<Vec<u8>> {
    let outer = signed_data(encoded)?;
    let mut fields =
        SliceReader::new_with_encoding_rules(outer.content.value(), EncodingRules::Ber)?;
    CmsVersion::decode(&mut fields)?;
    // Skip the digest identifiers without allocating or interpreting them.
    // Their verification limit doesn't apply to the authenticated text.
    AnyRef::decode(&mut fields)?.tag().assert_eq(Tag::Set)?;
    entity(&mut fields, None)
}

pub(super) fn check(encoded: &[u8], detached: Option<Vec<u8>>) -> Result<Checked> {
    let outer = signed_data(encoded)?;
    let mut fields =
        SliceReader::new_with_encoding_rules(outer.content.value(), EncodingRules::Ber)?;
    CmsVersion::decode(&mut fields)?;
    let algorithms = field(&mut fields, Tag::Set, 128)?;
    if algorithms.value().is_empty() {
        return Err(Failure::NoSignature);
    }
    let signed = entity(&mut fields, detached)?;
    if Tag::peek(&fields)? != TagNumber(0).context_specific(true) {
        return Err(Failure::MissingCertificate);
    }
    let certs = field(&mut fields, TagNumber(0).context_specific(true), 512 * 1024)?;
    let has_revocations = Tag::peek(&fields)? == TagNumber(1).context_specific(true);
    if has_revocations {
        // We cannot give a positive result using only the local cache
        // when there is additional revocation information to evaluate.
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
    if signer.to_der()? != single {
        return Err(Failure::Malformed);
    }
    let expected = match signer.sid {
        SignerIdentifier::SubjectKeyIdentifier(_) => CmsVersion::V3,
        SignerIdentifier::IssuerAndSerialNumber(_) => CmsVersion::V1,
    };
    if signer.version != expected {
        return Err(Failure::Unsupported);
    }
    let mut list = SliceReader::new(algorithms.value())?;
    let mut present = false;
    while !list.is_finished() {
        let algorithm = AlgorithmIdentifierOwned::decode(&mut list)?;
        if same_digest(&signer.digest_alg, &algorithm) {
            if signer.signature_algorithm.oid == ID_ED_25519 && algorithm.parameters.is_some() {
                return Err(Failure::Malformed);
            }
            present = true;
        }
    }
    if !present {
        return Err(Failure::Malformed);
    }
    let Certificates {
        candidates,
        issuers,
    } = certificates(certs.value(), &signer.sid)?;
    let input = prepare(&signer, &signed)?;
    let (certificate, binding) = select(candidates, &signer, &input)?;
    let signing_time = input.signing_time;
    Ok(Checked {
        certificate,
        issuers,
        binding: if has_revocations {
            Binding::Restricted
        } else {
            binding
        },
        signed,
        signing_time,
    })
}

pub(super) fn field(input: &mut SliceReader<'_>, tag: Tag, limit: usize) -> Result<Any> {
    let header = cms::der::Header::peek(input)?;
    header.tag().assert_eq(tag)?;
    if u32::from(header.length()) as usize > limit {
        return Err(Failure::Limit);
    }
    Ok(Any::decode(input)?)
}

// Bound nesting and collection lengths before decoding owned ASN.1 sets.
// The outer MIME size limit alone wouldn't bound the cost of sorting a set.
pub(super) fn bounded_der(input: &[u8], depth: usize) -> Result<()> {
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

#[derive(Debug)]
struct Certificates {
    candidates: Vec<Certificate>,
    issuers: Vec<Vec<u8>>,
}

// RFC 8550 §§2.2.1, 2.3. Extra certificates may use unrelated formats.
// Charge every entry to the limits, including ones we cannot decode.
fn certificates(bytes: &[u8], id: &SignerIdentifier) -> Result<Certificates> {
    let mut certs = SliceReader::new(bytes)?;
    let mut found = Vec::new();
    let mut issuers = Vec::new();
    let mut seen = Vec::new();
    let mut count = 0;
    while !certs.is_finished() {
        let der = certs.tlv_bytes()?;
        count += 1;
        if count > 16 || der.len() > 64 * 1024 {
            return Err(Failure::Limit);
        }
        if der.first() != Some(&0x30) || seen.contains(&der) {
            continue;
        }
        match bounded_der(der, 0) {
            Ok(()) => (),
            Err(Failure::Limit) => return Err(Failure::Limit),
            Err(_) => continue,
        }
        let Ok(cert) = Certificate::from_der(der) else {
            continue;
        };
        let tbs = cert.tbs_certificate();
        let matches = match id {
            SignerIdentifier::IssuerAndSerialNumber(i) => {
                tbs.issuer() == &i.issuer && tbs.serial_number() == &i.serial_number
            }
            SignerIdentifier::SubjectKeyIdentifier(ski) => {
                seen.push(der);
                matches!(tbs.get_extension::<SubjectKeyIdentifier>(), Ok(Some((_, key))) if &key == ski && !key.0.as_bytes().is_empty())
            }
        };
        if matches {
            if cert.to_der()? != der
                || (!found.is_empty() && matches!(id, SignerIdentifier::IssuerAndSerialNumber(_)))
            {
                return Err(Failure::Malformed);
            }
            found.push(cert);
        } else if cfg!(any(windows, target_os = "macos", test))
            && cert.to_der().is_ok_and(|bytes| bytes == der)
        {
            // Keep the original DER only for the lifetime of the check.
            // These are candidates for chain building, never trust anchors.
            issuers.push(der.to_vec());
        }
    }
    if found.is_empty() {
        return Err(Failure::MissingCertificate);
    }
    Ok(Certificates {
        candidates: found,
        issuers,
    })
}

pub(super) fn no_params(algorithm: &AlgorithmIdentifierOwned) -> bool {
    algorithm.parameters.as_ref().is_none_or(Any::is_null)
}

fn same_digest(a: &AlgorithmIdentifierOwned, b: &AlgorithmIdentifierOwned) -> bool {
    a.oid == b.oid && no_params(a) && no_params(b)
}

struct Input<'a> {
    bytes: std::borrow::Cow<'a, [u8]>,
    signing_time: Option<i64>,
    certificate_id: Option<&'a Any>,
}

// Hash the body once, independent of how many certificates are tried.
fn prepare<'a>(signer: &'a SignerInfo, data: &'a [u8]) -> Result<Input<'a>> {
    let hash = match signer.digest_alg.oid {
        ID_SHA_256 => &digest::SHA256,
        ID_SHA_384 => &digest::SHA384,
        ID_SHA_512 => &digest::SHA512,
        _ => return Err(Failure::Unsupported),
    };
    if let Some(attrs) = &signer.signed_attrs {
        let mut certificate_id = None;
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
                ID_AA_SIGNING_CERTIFICATE => return Err(Failure::Unsupported),
                ID_AA_SIGNING_CERTIFICATE_V_2 => &mut certificate_id,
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
        let signing_time = time
            .map(|value| {
                Time::from_der(&value.to_der()?).map(|t| t.to_unix_duration().as_secs() as i64)
            })
            .transpose()?;
        // RFC 5652 §5.4: DER SET OF, including the tag, not the [0] wrapper.
        Ok(Input {
            bytes: attrs.to_der()?.into(),
            signing_time,
            certificate_id,
        })
    } else {
        check_direct_content(data)?;
        Ok(Input {
            bytes: data.into(),
            signing_time: None,
            certificate_id: None,
        })
    }
}

fn check_direct_content(data: &[u8]) -> Result<()> {
    if !matches!(AnyRef::from_der(data), Ok(value) if value.tag() == Tag::Set) {
        return Ok(());
    }
    if data.len() > 64 * 1024 {
        return Err(Failure::Limit);
    }
    bounded_der(data, 0)?;
    if let Ok(attrs) = SignedAttributes::from_der(data)
        && attrs.iter().any(|a| a.oid == ID_CONTENT_TYPE)
        && attrs.iter().any(|a| a.oid == ID_MESSAGE_DIGEST)
    {
        return Err(Failure::Malformed);
    }
    Ok(())
}

// RFC 8551 §2.6. A key identifier may refer to several certificates.
// Never choose by their order in the message.
fn select(
    candidates: Vec<Certificate>,
    signer: &SignerInfo,
    input: &Input<'_>,
) -> Result<(Certificate, Binding)> {
    let mut found = None;
    let mut failure = Failure::Mismatch;
    for cert in candidates {
        match verify(signer, &cert, input) {
            Ok(_) if found.is_some() => return Err(Failure::Malformed),
            Ok(binding) => found = Some((cert, binding)),
            Err(Failure::Mismatch) => (),
            Err(error) => failure = error,
        }
    }
    found.ok_or(failure)
}

fn verify(signer: &SignerInfo, cert: &Certificate, input: &Input<'_>) -> Result<Binding> {
    let binding = match input.certificate_id {
        Some(value) => super::ess::check(value, cert)?,
        None => Binding::Missing,
    };
    let spki = cert.tbs_certificate().subject_public_key_info();
    let algorithm = verification_algorithm(signer, &spki.algorithm)?;
    let key = spki
        .subject_public_key
        .as_bytes()
        .ok_or(Failure::Malformed)?;
    if spki.algorithm.oid == RSA_ENCRYPTION {
        rsa_modulus_len(key)?;
    }
    signature::UnparsedPublicKey::new(algorithm, key)
        .verify(&input.bytes, signer.signature.as_bytes())
        .map_err(|_| {
            if spki.algorithm.oid == RSA_ENCRYPTION {
                Failure::Mismatch
            } else {
                // ring doesn't distinguish an unusable point from a bad signature.
                Failure::Unconfirmed
            }
        })?;
    Ok(binding)
}

pub(super) fn rsa_modulus_len(key: &[u8]) -> Result<usize> {
    Ok(rsa_modulus_bits(key)?.div_ceil(8))
}

pub(super) fn rsa_modulus_bits(key: &[u8]) -> Result<usize> {
    use der::asn1::UintRef;
    let mut reader = SliceReader::new(key)?;
    let len = reader.sequence(|r| -> Result<_> {
        let n = UintRef::decode(r)?;
        let e = u64::decode(r).map_err(|_| Failure::Unsupported)?;
        // ring's verification limits, with modulus size rounded up to bytes.
        if !(256..=1024).contains(&n.as_bytes().len())
            || n.as_bytes().last().is_none_or(|b| b & 1 == 0)
            || !(3..(1 << 33)).contains(&e)
            || e & 1 == 0
        {
            return Err(Failure::Unsupported);
        }
        Ok(n.as_bytes().len() * 8 - n.as_bytes()[0].leading_zeros() as usize)
    })?;
    reader.finish()?;
    Ok(len)
}

pub(super) const CMS_ALGORITHM_PROTECT: ObjectIdentifier =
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

// RFC 4055 §§2.1, 3.1. The SHA-2 parameters in either digest identifier
// can be NULL or absent. ring expects MGF1 with the same digest and a salt
// the size of that digest. The omitted hash and MGF defaults use SHA-1.
fn pss_parameters(
    sig: &AlgorithmIdentifierOwned,
    digest: &AlgorithmIdentifierOwned,
    salt: u32,
) -> Result<()> {
    let params = sig.parameters.as_ref().ok_or(Failure::Unsupported)?;
    params.sequence(|r| -> Result<_> {
        let hash = ContextSpecific::<AlgorithmIdentifierOwned>::decode_explicit(r, TagNumber(0))?
            .ok_or(Failure::Unsupported)?
            .value;
        let mask = ContextSpecific::<AlgorithmIdentifierOwned>::decode_explicit(r, TagNumber(1))?
            .ok_or(Failure::Unsupported)?
            .value;
        let length = ContextSpecific::<u32>::decode_explicit(r, TagNumber(2))?
            .ok_or(Failure::Unsupported)?
            .value;
        let trailer = ContextSpecific::<u32>::decode_explicit(r, TagNumber(3))?
            .map_or(1, |value| value.value);
        if !same_digest(&hash, digest)
            || mask.oid != ID_MGF_1
            || !same_digest(
                &mask.parameters.ok_or(Failure::Unsupported)?.decode_as()?,
                digest,
            )
            || length != salt
            || trailer != 1
        {
            return Err(Failure::Unsupported);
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
        let (algorithm, salt): (&'static dyn signature::VerificationAlgorithm, u32) = match hash {
            ID_SHA_256 => (&RSA_PSS_2048_8192_SHA256, 32),
            ID_SHA_384 => (&RSA_PSS_2048_8192_SHA384, 48),
            ID_SHA_512 => (&RSA_PSS_2048_8192_SHA512, 64),
            _ => return Err(Failure::Unsupported),
        };
        pss_parameters(sig, &signer.digest_alg, salt)?;
        return Ok(algorithm);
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
            (ECDSA_WITH_SHA_384, ID_SHA_384, SECP_256_R_1) => Ok(&ECDSA_P256_SHA384_ASN1),
            (ECDSA_WITH_SHA_256, ID_SHA_256, SECP_384_R_1) => Ok(&ECDSA_P384_SHA256_ASN1),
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
    fn issuer_and_serial_must_match_only_one_certificate() {
        let input = envelope::read(include_bytes!("examples/opaque.eml")).unwrap();
        let data = ContentInfo::from_der(&input.cms)
            .unwrap()
            .content
            .decode_as::<SignedData>()
            .unwrap();
        let id = &data.signer_infos.0.as_slice()[0].sid;
        let der = data.certificates.unwrap().0.as_slice()[0].to_der().unwrap();
        assert!(certificates(&der, id).is_ok());
        assert_eq!(
            certificates(&der.repeat(2), id).unwrap_err(),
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
    #[test]
    fn only_a_message_is_accepted_as_direct_content() {
        let input = envelope::read(include_bytes!("examples/opaque.eml")).unwrap();
        let data = ContentInfo::from_der(&input.cms)
            .unwrap()
            .content
            .decode_as::<SignedData>()
            .unwrap();
        let attrs = data.signer_infos.0.as_slice()[0]
            .signed_attrs
            .as_ref()
            .unwrap();
        assert_eq!(
            check_direct_content(&attrs.to_der().unwrap()),
            Err(Failure::Malformed)
        );
        assert!(check_direct_content(b"Content-Type: text/plain\r\n\r\nHello").is_ok());
    }
    fn sample(raw: &[u8]) -> SignedData {
        let input = envelope::read(raw).unwrap();
        ContentInfo::from_der(&input.cms)
            .unwrap()
            .content
            .decode_as()
            .unwrap()
    }

    #[test]
    fn try_distinct_certificates_for_a_key_identifier() {
        let data = sample(include_bytes!("examples/identified.eml"));
        let signer = &data.signer_infos.0.as_slice()[0];
        let body = data.encap_content_info.econtent.unwrap();
        let input = prepare(signer, body.value()).unwrap();
        let cert = |data: SignedData| data.certificates.unwrap().0.as_slice()[0].to_der().unwrap();
        let original = cert(sample(include_bytes!("examples/identified.eml")));
        let renewal = cert(sample(include_bytes!("examples/renewal.eml")));
        let other = cert(sample(include_bytes!("examples/other.eml")));
        let try_all = |entries: &[&[u8]]| {
            let candidates = certificates(&entries.concat(), &signer.sid)?;
            select(candidates.candidates, signer, &input)
        };
        let (chosen, _) = try_all(&[&other, &original, &original]).unwrap();
        assert_eq!(chosen.to_der().unwrap(), original);
        assert!(try_all(&[&original, &other]).is_ok());
        assert_eq!(
            try_all(&[&original, &renewal]).unwrap_err(),
            Failure::Malformed
        );
        assert!(try_all(&[&[0x30, 0], &[0xa0, 0], &original]).is_ok());
        assert_eq!(
            try_all(&[&[0x30, 0]]).unwrap_err(),
            Failure::MissingCertificate
        );
    }

    #[test]
    fn pss_accepts_both_sha2_encodings_and_checks_the_salt_and_mask() {
        let data = sample(include_bytes!("examples/pss.eml"));
        let signer = &data.signer_infos.0.as_slice()[0];
        let candidate = certificates(
            &data.certificates.unwrap().0.as_slice()[0].to_der().unwrap(),
            &signer.sid,
        )
        .unwrap();
        let prepared = prepare(
            signer,
            data.encap_content_info.econtent.as_ref().unwrap().value(),
        )
        .unwrap();
        let check = |null, mgf_null, mask_hash, salt: u32| {
            let alg = |oid, with_null: bool| AlgorithmIdentifierOwned {
                oid,
                parameters: with_null.then(Any::null),
            };
            let explicit = |tag, value| {
                ContextSpecific {
                    tag_number: TagNumber(tag),
                    tag_mode: der::TagMode::Explicit,
                    value,
                }
                .to_der()
                .unwrap()
            };
            let mask = AlgorithmIdentifierOwned {
                oid: ID_MGF_1,
                parameters: Some(Any::encode_from(&alg(mask_hash, mgf_null)).unwrap()),
            };
            let mut params = explicit(0, alg(ID_SHA_256, null));
            params.extend(explicit(1, mask));
            params.extend(
                ContextSpecific {
                    tag_number: TagNumber(2),
                    tag_mode: der::TagMode::Explicit,
                    value: salt,
                }
                .to_der()
                .unwrap(),
            );
            let mut variant = signer.clone();
            variant.signature_algorithm.parameters = Some(Any::new(Tag::Sequence, params).unwrap());
            verify(&variant, &candidate.candidates[0], &prepared)
        };
        for a in [true, false] {
            for b in [true, false] {
                assert!(check(a, b, ID_SHA_256, 32).is_ok());
            }
        }
        assert_eq!(check(true, true, ID_SHA_384, 32), Err(Failure::Unsupported));
        assert_eq!(check(true, true, ID_SHA_256, 33), Err(Failure::Unsupported));
    }

    #[test]
    fn the_protected_algorithms_must_agree() {
        let data = sample(include_bytes!("examples/opaque.eml"));
        let signer = &data.signer_infos.0.as_slice()[0];
        let mut params = signer.digest_alg.to_der().unwrap();
        params.extend(
            ContextSpecific {
                tag_number: TagNumber(1),
                tag_mode: der::TagMode::Implicit,
                value: signer.signature_algorithm.clone(),
            }
            .to_der()
            .unwrap(),
        );
        let value = Any::new(Tag::Sequence, params).unwrap();
        assert!(check_protection(&value, signer).is_ok());
        let mut changed = signer.clone();
        changed.signature_algorithm.oid = ID_RSASSA_PSS;
        assert_eq!(check_protection(&value, &changed), Err(Failure::Malformed));
    }
}
