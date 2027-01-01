//! RFC 8551 §3.4 and RFC 5083 §2. Only open authenticated envelopes.
//! Anyone with a recipient's public certificate can send such a message.

use super::{Failure, envelope, signature, signer};
use cms::{
    content_info::CmsVersion,
    enveloped_data::{KeyTransRecipientInfo, RecipientIdentifier},
};
use der::{
    AnyRef, Decode, Encode, Reader, SliceReader, Tag, TagNumber, Tagged,
    asn1::{ContextSpecific, ObjectIdentifier, OctetString, OctetStringRef},
    oid::db::{
        rfc5911::{ID_AES_128_GCM, ID_AES_256_GCM, ID_CT_AUTH_ENVELOPED_DATA, ID_DATA},
        rfc5912::{ID_MGF_1, ID_P_SPECIFIED, ID_RSAES_OAEP, ID_SHA_256, RSA_ENCRYPTION},
    },
};
use ring::aead;
use spki::{AlgorithmIdentifierOwned, AlgorithmIdentifierRef};
use x509_cert::{Certificate, ext::pkix::SubjectKeyIdentifier};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecryptionError {
    Limit,
    Malformed,
    Unsupported,
    WrongUsage,
    NotRecipient,
    Cancelled,
    Failed,
}

type Result<T> = std::result::Result<T, DecryptionError>;

impl From<der::Error> for DecryptionError {
    fn from(_: der::Error) -> Self {
        Self::Malformed
    }
}

impl From<Failure> for DecryptionError {
    fn from(error: Failure) -> Self {
        match error {
            Failure::Limit => Self::Limit,
            Failure::Unsupported => Self::Unsupported,
            Failure::WrongUsage => Self::WrongUsage,
            _ => Self::Malformed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    Cancelled,
    Failed,
}

/// A single identity chosen for this account and operation. Never search
/// for another key or change padding in response to a provider error.
pub trait DecryptionIdentity {
    /// Public certificate of this identity, available without unlocking it.
    fn certificate_der(&self) -> &[u8];

    /// Request authorization here. Use RSA-OAEP with SHA-256, MGF1-SHA-256
    /// and an empty label. Write into the supplied modulus-sized buffer
    /// and return the actual byte count. The private key stays in the provider.
    fn unwrap_oaep_sha256(
        &self,
        wrapped: &[u8],
        output: &mut [u8],
    ) -> std::result::Result<usize, KeyError>;
}

/// Sensitive data for the requesting view only. Deliberately no Debug,
/// Clone or serialization. The owned buffer is wiped on drop.
pub struct Decrypted(Zeroizing<Vec<u8>>);

impl Decrypted {
    /// The complete inner MIME entity. Neither the sender nor the outer
    /// headers are authenticated by the content encryption.
    pub fn mime(&self) -> &[u8] {
        &self.0
    }
}

/// Open an original message on a blocking worker, only on explicit request.
/// Check every public parameter before asking for access to the private key.
pub fn decrypt(raw: &[u8], identity: &dyn DecryptionIdentity) -> Result<Decrypted> {
    let encoded = envelope::ciphertext(raw)?;
    let message = parse(&encoded)?;
    let wrapped = select(message.recipients, identity.certificate_der())?;
    let mut buffer = Zeroizing::new(vec![0; wrapped.as_bytes().len()]);
    let count = identity
        .unwrap_oaep_sha256(wrapped.as_bytes(), &mut buffer)
        .map_err(|error| match error {
            KeyError::Cancelled => DecryptionError::Cancelled,
            KeyError::Failed => DecryptionError::Failed,
        })?;
    // Give the same failure for all private operation and content errors.
    if count != message.algorithm.key_len() {
        return Err(DecryptionError::Failed);
    }
    let key = aead::UnboundKey::new(message.algorithm, &buffer[..count])
        .map_err(|_| DecryptionError::Failed)?;
    drop(buffer);
    let mut bytes = Zeroizing::new(message.ciphertext.to_vec());
    aead::LessSafeKey::new(key)
        .open_in_place_separate_tag(
            message.nonce,
            aead::Aad::empty(),
            message.tag,
            &mut bytes,
            0..,
        )
        .map_err(|_| DecryptionError::Failed)?;
    Ok(Decrypted(bytes))
}

struct Message<'a> {
    recipients: &'a [u8],
    algorithm: &'static aead::Algorithm,
    nonce: aead::Nonce,
    ciphertext: &'a [u8],
    tag: aead::Tag,
}

// Borrow the large fields. In particular, keep the original recipient SET
// so a decoder can't collapse two matches or sort an unbounded collection.
fn parse(encoded: &[u8]) -> Result<Message<'_>> {
    let content = AnyRef::from_der(encoded)?.sequence(|r| -> Result<_> {
        if ObjectIdentifier::decode(r)? != ID_CT_AUTH_ENVELOPED_DATA {
            return Err(DecryptionError::Unsupported);
        }
        Ok(ContextSpecific::<AnyRef>::decode_explicit(r, TagNumber(0))?
            .ok_or(DecryptionError::Malformed)?
            .value)
    })?;
    content.sequence(|r| -> Result<_> {
        if CmsVersion::decode(r)? != CmsVersion::V0 || Tag::peek(r)? != Tag::Set {
            // No originatorInfo in this key transport profile.
            return Err(DecryptionError::Unsupported);
        }
        let recipients = AnyRef::decode(r)?.value();
        if recipients.is_empty() {
            return Err(DecryptionError::Malformed);
        }
        if recipients.len() > 512 * 1024 {
            return Err(DecryptionError::Limit);
        }
        let (algorithm, nonce, ciphertext) = r.sequence(|r| -> Result<_> {
            if ObjectIdentifier::decode(r)? != ID_DATA {
                return Err(DecryptionError::Unsupported);
            }
            let (algorithm, nonce) = gcm(AlgorithmIdentifierRef::decode(r)?)?;
            let ciphertext = ContextSpecific::<&OctetStringRef>::decode_implicit(r, TagNumber(0))?
                .ok_or(DecryptionError::Malformed)?
                .value
                .as_bytes();
            Ok((algorithm, nonce, ciphertext))
        })?;
        // Never silently ignore attributes or supply empty AAD in their place.
        if Tag::peek(r)? != Tag::OctetString {
            return Err(DecryptionError::Unsupported);
        }
        let mac = <&OctetStringRef>::decode(r)?;
        let tag = aead::Tag::try_from(mac.as_bytes()).map_err(|_| DecryptionError::Malformed)?;
        if !r.is_finished() {
            return Err(DecryptionError::Unsupported);
        }
        Ok(Message {
            recipients,
            algorithm,
            nonce,
            ciphertext,
            tag,
        })
    })
}

// RFC 5084 §3.2. The omitted tag length is 12, whereas ring requires 16.
fn gcm(id: AlgorithmIdentifierRef<'_>) -> Result<(&'static aead::Algorithm, aead::Nonce)> {
    let algorithm = match id.oid {
        ID_AES_128_GCM => &aead::AES_128_GCM,
        ID_AES_256_GCM => &aead::AES_256_GCM,
        _ => return Err(DecryptionError::Unsupported),
    };
    id.parameters
        .ok_or(DecryptionError::Malformed)?
        .sequence(|r| -> Result<_> {
            let nonce = <&OctetStringRef>::decode(r)?;
            let nonce = aead::Nonce::try_assume_unique_for_key(nonce.as_bytes())
                .map_err(|_| DecryptionError::Unsupported)?;
            if r.is_finished() || usize::from(u8::decode(r)?) != algorithm.tag_len() {
                return Err(DecryptionError::Unsupported);
            }
            Ok((algorithm, nonce))
        })
}

// Historical mail can still be read after certificate expiration (RFC 9787
// §9.2). This doesn't authorize the certificate for sending new messages.
fn select(recipients: &[u8], certificate: &[u8]) -> Result<OctetString> {
    if certificate.len() > 64 * 1024 {
        return Err(DecryptionError::Limit);
    }
    signature::bounded_der(certificate, 0)?;
    let cert = Certificate::from_der(certificate)?;
    if cert.to_der()? != certificate {
        return Err(DecryptionError::Malformed);
    }
    if signer::mail_usage(&cert)?.is_some_and(|k| !k.key_encipherment()) {
        return Err(DecryptionError::WrongUsage);
    }
    let tbs = cert.tbs_certificate();
    let spki = tbs.subject_public_key_info();
    if spki.algorithm.oid != RSA_ENCRYPTION || !signature::no_params(&spki.algorithm) {
        return Err(DecryptionError::Unsupported);
    }
    let key = spki
        .subject_public_key
        .as_bytes()
        .ok_or(DecryptionError::Malformed)?;
    let len = signature::rsa_modulus_len(key)?;
    let ski = tbs
        .get_extension::<SubjectKeyIdentifier>()?
        .map(|(_, id)| id);
    signature::bounded_der(recipients, 0)?;
    let mut fields = SliceReader::new(recipients)?;
    let mut found = None;
    while !fields.is_finished() {
        let entry = fields.tlv_bytes()?;
        if entry.len() > 64 * 1024 {
            return Err(DecryptionError::Limit);
        }
        // Other recipient mechanisms may coexist with RSA key transport.
        if matches!(entry.first(), Some(0xa1..=0xa4)) {
            continue;
        }
        let info = KeyTransRecipientInfo::from_der(entry)?;
        if info.to_der()? != entry {
            return Err(DecryptionError::Malformed);
        }
        let matches = match (&info.rid, info.version) {
            (RecipientIdentifier::IssuerAndSerialNumber(id), CmsVersion::V0) => {
                tbs.issuer() == &id.issuer && tbs.serial_number() == &id.serial_number
            }
            (RecipientIdentifier::SubjectKeyIdentifier(id), CmsVersion::V2) => {
                !id.0.as_bytes().is_empty() && ski.as_ref() == Some(id)
            }
            _ => return Err(DecryptionError::Malformed),
        };
        if matches && found.replace(info).is_some() {
            return Err(DecryptionError::Malformed);
        }
    }
    let info = found.ok_or(DecryptionError::NotRecipient)?;
    oaep(&info.key_enc_alg)?;
    if info.enc_key.as_bytes().len() != len {
        return Err(DecryptionError::Malformed);
    }
    Ok(info.enc_key)
}

// RFC 3560 §3 and RFC 4055 §4.1. Omitted algorithms default to SHA-1.
// Accept both encodings of the empty label. Never discard a nonempty one.
fn oaep(id: &AlgorithmIdentifierOwned) -> Result<()> {
    if id.oid != ID_RSAES_OAEP {
        return Err(DecryptionError::Unsupported);
    }
    let params = id.parameters.as_ref().ok_or(DecryptionError::Unsupported)?;
    params.sequence(|r| -> Result<_> {
        let hash = ContextSpecific::<AlgorithmIdentifierOwned>::decode_explicit(r, TagNumber(0))?
            .ok_or(DecryptionError::Unsupported)?
            .value;
        let mask = ContextSpecific::<AlgorithmIdentifierOwned>::decode_explicit(r, TagNumber(1))?
            .ok_or(DecryptionError::Unsupported)?
            .value;
        if hash.oid != ID_SHA_256 || !signature::no_params(&hash) || mask.oid != ID_MGF_1 {
            return Err(DecryptionError::Unsupported);
        }
        let inner: AlgorithmIdentifierOwned = mask
            .parameters
            .ok_or(DecryptionError::Unsupported)?
            .decode_as()?;
        if inner.oid != ID_SHA_256 || !signature::no_params(&inner) {
            return Err(DecryptionError::Unsupported);
        }
        if let Some(label) =
            ContextSpecific::<AlgorithmIdentifierOwned>::decode_explicit(r, TagNumber(2))?
        {
            let source = label.value;
            if source.oid != ID_P_SPECIFIED
                || !source
                    .parameters
                    .is_some_and(|p| p.tag() == Tag::OctetString && p.value().is_empty())
            {
                return Err(DecryptionError::Unsupported);
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod hosted;
