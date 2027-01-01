//! RFC 8551 §3.4 and RFC 5083 §2. Only open authenticated envelopes.
//! Anyone with a recipient's public certificate can send such a message.

use super::{Failure, envelope, signature, signer};
use cms::{
    content_info::CmsVersion,
    enveloped_data::{KeyTransRecipientInfo, RecipientIdentifier},
};
use der::{
    Any, Decode, Encode, EncodingRules, ErrorKind, Header, Reader, SliceReader, Tag, TagNumber,
    Tagged,
    asn1::{ContextSpecific, ObjectIdentifier, OctetString, OctetStringRef, SequenceRef},
    oid::db::{
        rfc5911::{
            ID_AES_128_GCM, ID_AES_256_GCM, ID_CT_AUTH_ENVELOPED_DATA, ID_DATA, ID_ENVELOPED_DATA,
            ID_SIGNED_DATA,
        },
        rfc5912::{ID_MGF_1, ID_P_SPECIFIED, ID_RSAES_OAEP, ID_SHA_256, RSA_ENCRYPTION},
    },
};
use ring::aead;
use spki::AlgorithmIdentifierOwned;
use x509_cert::{Certificate, ext::pkix::SubjectKeyIdentifier};
use zeroize::Zeroizing;

#[cfg(any(windows, test))]
mod personal;
#[cfg(windows)]
pub use personal::{DecryptionRequest, PersonalCertificate};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecryptionError {
    Limit,
    Malformed,
    Unsupported,
    /// The outer CMS type is SignedData. No signature has been checked.
    SignedData,
    /// Older EnvelopedData. Never retry without the content check.
    LegacyEnvelope,
    WrongUsage,
    /// Fetching the original failed before certificate discovery.
    OriginalUnavailable,
    /// The account, message or allowed address changed after discovery.
    Changed,
    /// A native key operation is still running in this or another window.
    Busy,
    NotRecipient,
    /// A certificate matches the message but has no address on this account.
    AccountMismatch,
    Cancelled,
    Unavailable,
    Failed,
}

type Result<T> = std::result::Result<T, DecryptionError>;

impl From<der::Error> for DecryptionError {
    fn from(error: der::Error) -> Self {
        match error.kind() {
            ErrorKind::NestingDepth => Self::Limit,
            _ => Self::Malformed,
        }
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
    /// The key could not be acquired before any ciphertext was submitted.
    /// Once the provider receives ciphertext, only a required prompt
    /// can give this answer. All other operation failures are Failed.
    Unavailable,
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
    /// Clear temporary copies wherever the provider permits it. Report every
    /// unwrap failure as `Failed` without logging the reason (RFC 8017 §7.1.2).
    fn unwrap_oaep_sha256(
        &self,
        wrapped: &[u8],
        output: &mut [u8],
    ) -> std::result::Result<usize, KeyError>;
}

/// Sensitive data for the requesting view only. Deliberately no Debug,
/// Clone or serialization. The owned buffer is wiped on drop.
pub struct Decrypted {
    bytes: Zeroizing<Vec<u8>>,
    pub(super) outer: mail_parser::Message<'static>,
}

impl Decrypted {
    /// The complete inner MIME entity. Neither the sender nor the outer
    /// headers are authenticated by the content encryption.
    pub fn mime(&self) -> &[u8] {
        &self.bytes
    }
}

/// Open an original message on a blocking worker, only on explicit request.
/// Check every public parameter before asking for access to the private key.
pub fn decrypt(raw: &[u8], identity: &dyn DecryptionIdentity) -> Result<Decrypted> {
    let message = parse(raw)?;
    let wrapped = select(message.recipients.value(), identity.certificate_der())?;
    open(message, &wrapped, identity)
}

fn open(
    message: Message,
    wrapped: &OctetString,
    identity: &dyn DecryptionIdentity,
) -> Result<Decrypted> {
    let mut buffer = Zeroizing::new(vec![0; wrapped.as_bytes().len()]);
    let count = identity
        .unwrap_oaep_sha256(wrapped.as_bytes(), &mut buffer)
        .map_err(|error| match error {
            KeyError::Cancelled => DecryptionError::Cancelled,
            KeyError::Unavailable => DecryptionError::Unavailable,
            KeyError::Failed => DecryptionError::Failed,
        })?;
    // Give the same failure for all private operation and content errors.
    if count != message.algorithm.key_len() {
        return Err(DecryptionError::Failed);
    }
    let key = aead::UnboundKey::new(message.algorithm, &buffer[..count])
        .map_err(|_| DecryptionError::Failed)?;
    drop(buffer);
    let mut bytes = Zeroizing::new(message.ciphertext);
    aead::LessSafeKey::new(key)
        .open_in_place_separate_tag(
            message.nonce,
            aead::Aad::empty(),
            message.tag,
            &mut bytes,
            0..,
        )
        .map_err(|_| DecryptionError::Failed)?;
    Ok(Decrypted {
        bytes,
        outer: message.headers,
    })
}

struct Message {
    headers: mail_parser::Message<'static>,
    recipients: Any,
    algorithm: &'static aead::Algorithm,
    nonce: aead::Nonce,
    ciphertext: Vec<u8>,
    tag: aead::Tag,
}

// RFC 5652 §2. Keep the streamed containers in BER and the original entries
// of the recipient SET intact. Never sort or deduplicate possible matches.
fn parse(raw: &[u8]) -> Result<Message> {
    let opaque = envelope::opaque(raw)?;
    let mut outer = SliceReader::new_with_encoding_rules(&opaque.cms, EncodingRules::Ber)?;
    let content = outer.sequence(|r| -> Result<_> {
        match ObjectIdentifier::decode(r)? {
            ID_SIGNED_DATA => return Err(DecryptionError::SignedData),
            _ if opaque.signed_hint => return Err(DecryptionError::Unsupported),
            ID_CT_AUTH_ENVELOPED_DATA => (),
            ID_ENVELOPED_DATA => return Err(DecryptionError::LegacyEnvelope),
            _ => return Err(DecryptionError::Unsupported),
        }
        Ok(
            ContextSpecific::<&SequenceRef>::decode_explicit(r, TagNumber(0))?
                .ok_or(DecryptionError::Malformed)?
                .value
                .as_bytes(),
        )
    })?;
    outer.finish()?;
    let mut fields = SliceReader::new_with_encoding_rules(content, EncodingRules::Ber)?;
    if CmsVersion::decode(&mut fields)? != CmsVersion::V0 || Tag::peek(&fields)? != Tag::Set {
        // No originatorInfo in this key transport profile.
        return Err(DecryptionError::Unsupported);
    }
    let recipients = signature::field(&mut fields, Tag::Set, 512 * 1024)?;
    if recipients.value().is_empty() {
        return Err(DecryptionError::Malformed);
    }
    let (algorithm, nonce, ciphertext) = fields.sequence(|r| -> Result<_> {
        if ObjectIdentifier::decode(r)? != ID_DATA {
            return Err(DecryptionError::Unsupported);
        }
        let (algorithm, nonce) = r.sequence(gcm)?;
        let ciphertext =
            super::octets::content(r, der::TagMode::Implicit)?.ok_or(DecryptionError::Malformed)?;
        Ok((algorithm, nonce, ciphertext))
    })?;
    // Never silently ignore attributes or supply empty AAD in their place.
    let header = Header::peek(&fields)?;
    if header.tag() != Tag::OctetString || header.is_constructed() {
        return Err(DecryptionError::Unsupported);
    }
    let mac = <&OctetStringRef>::decode(&mut fields)?;
    let tag = aead::Tag::try_from(mac.as_bytes()).map_err(|_| DecryptionError::Malformed)?;
    if !fields.is_finished() {
        return Err(DecryptionError::Unsupported);
    }
    Ok(Message {
        headers: opaque.headers.into_owned(),
        recipients,
        algorithm,
        nonce,
        ciphertext,
        tag,
    })
}

// RFC 5084 §3.2. The omitted tag length is 12, whereas ring requires 16.
fn gcm(fields: &mut SliceReader<'_>) -> Result<(&'static aead::Algorithm, aead::Nonce)> {
    let algorithm = match ObjectIdentifier::decode(fields)? {
        ID_AES_128_GCM => &aead::AES_128_GCM,
        ID_AES_256_GCM => &aead::AES_256_GCM,
        _ => return Err(DecryptionError::Unsupported),
    };
    fields.sequence(|r| -> Result<_> {
        if Header::peek(r)?.is_constructed() {
            return Err(DecryptionError::Unsupported);
        }
        let nonce = <&OctetStringRef>::decode(r)?;
        let nonce = aead::Nonce::try_assume_unique_for_key(nonce.as_bytes())
            .map_err(|_| DecryptionError::Unsupported)?;
        if r.is_finished() || usize::from(u8::decode(r)?) != algorithm.tag_len() {
            return Err(DecryptionError::Unsupported);
        }
        Ok((algorithm, nonce))
    })
}

// Count all entries before decoding any of them. A bad outer length leaves
// no reliable start for the next entry, even for an unrelated recipient.
fn entries(recipients: &[u8]) -> Result<Vec<&[u8]>> {
    let mut fields = SliceReader::new(recipients)?;
    let mut entries = Vec::new();
    while !fields.is_finished() {
        let entry = fields.tlv_bytes()?;
        if entries.len() == 1024 || entry.len() > 64 * 1024 {
            return Err(DecryptionError::Limit);
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn select(recipients: &[u8], certificate: &[u8]) -> Result<OctetString> {
    let (cert, len) = encryption_certificate(certificate)?;
    recipient_key(&decode_recipients(recipients)?, &cert, len)
}

// Historical mail can still be read after certificate expiration (RFC 9787
// §9.2). This doesn't authorize the certificate for sending new messages.
fn encryption_certificate(certificate: &[u8]) -> Result<(Certificate, usize)> {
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
    Ok((cert, len))
}

// Decode the set just once even when several personal certificates are
// available. Keep each original encoding for the strict check on a match.
struct Recipient<'a> {
    encoded: &'a [u8],
    info: KeyTransRecipientInfo,
}

fn decode_recipients(recipients: &[u8]) -> Result<Vec<Recipient<'_>>> {
    let mut decoded = Vec::new();
    for entry in entries(recipients)? {
        // Only key transport uses an untagged SEQUENCE (RFC 5652 §6.2).
        // Key agreement can carry many keys inside one entry. The outer
        // size and count limits have already charged every mechanism.
        if entry.first() != Some(&0x30) {
            continue;
        }
        match signature::bounded_der(entry, 0) {
            Ok(()) => (),
            Err(Failure::Limit) => return Err(DecryptionError::Limit),
            Err(_) => continue,
        }
        let Ok(info) = KeyTransRecipientInfo::from_der(entry) else {
            continue;
        };
        decoded.push(Recipient {
            encoded: entry,
            info,
        });
    }
    Ok(decoded)
}

fn recipient_key(
    recipients: &[Recipient<'_>],
    cert: &Certificate,
    len: usize,
) -> Result<OctetString> {
    let tbs = cert.tbs_certificate();
    let ski = tbs
        .get_extension::<SubjectKeyIdentifier>()?
        .map(|(_, id)| id);
    let mut found = None;
    for Recipient { encoded, info } in recipients {
        let expected = match &info.rid {
            RecipientIdentifier::IssuerAndSerialNumber(id)
                if tbs.issuer() == &id.issuer && tbs.serial_number() == &id.serial_number =>
            {
                CmsVersion::V0
            }
            RecipientIdentifier::SubjectKeyIdentifier(id)
                if !id.0.as_bytes().is_empty() && ski.as_ref() == Some(id) =>
            {
                CmsVersion::V2
            }
            _ => continue,
        };
        if info.version != expected || info.to_der()? != *encoded || found.is_some() {
            return Err(DecryptionError::Malformed);
        }
        found = Some(info);
    }
    let info = found.ok_or(DecryptionError::NotRecipient)?;
    oaep(&info.key_enc_alg)?;
    if info.enc_key.as_bytes().len() != len {
        return Err(DecryptionError::Malformed);
    }
    Ok(info.enc_key.clone())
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
