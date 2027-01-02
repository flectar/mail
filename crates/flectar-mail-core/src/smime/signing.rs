//! Prepare a detached S/MIME signature for a single, explicitly selected
//! identity. The caller owns the delivery envelope and the decision to sign.
//! Never send an unsigned copy on error.

use super::{CertificateStatus, Failure, envelope, signature, signer, trust};
use crate::mime::{OutgoingMessage, build_message_owned};
use der::{
    Decode, Encode,
    asn1::ObjectIdentifier,
    oid::db::rfc5912::{ID_EC_PUBLIC_KEY, RSA_ENCRYPTION, SECP_256_R_1},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use x509_cert::{
    Certificate,
    ext::pkix::{BasicConstraints, KeyUsage},
};

#[cfg(any(test, windows))]
mod cng;
mod detached;
#[cfg(test)]
mod hosted;
mod message;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub mod windows;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningAlgorithm {
    RsaPkcs1Sha256,
    EcdsaP256Sha256,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningError {
    Limit,
    InvalidMessage,
    WrongSender,
    InvalidCertificate,
    WrongUsage,
    Policy(CertificateStatus),
    Unsupported,
    Busy,
    Unavailable,
    Cancelled,
    Failed,
}

type Result<T> = std::result::Result<T, SigningError>;

impl From<der::Error> for SigningError {
    fn from(_: der::Error) -> Self {
        Self::InvalidCertificate
    }
}

impl From<Failure> for SigningError {
    fn from(value: Failure) -> Self {
        match value {
            Failure::Limit => Self::Limit,
            Failure::Unsupported => Self::Unsupported,
            Failure::WrongUsage => Self::WrongUsage,
            _ => Self::InvalidCertificate,
        }
    }
}

/// A snapshot of one personal certificate and its private key provider.
/// The private key never has to leave the provider.
pub trait SigningIdentity {
    fn certificate_der(&self) -> &[u8];

    /// Public issuing certificates in leaf-to-root order, excluding the root.
    fn intermediates(&self) -> &[Vec<u8>] {
        &[]
    }

    /// Hash the DER SET OF signed attributes once with SHA-256 and sign.
    /// Return the RSA signature octets or the DER ECDSA signature.
    fn sign_sha256(&self, algorithm: SigningAlgorithm, attributes: &[u8]) -> Result<Vec<u8>>;
}

/// As in [`build_message_owned`], return the Message-ID and wire bytes.
/// Use only after authorizing the From address for the sending account.
/// Keep the SMTP recipients separately, including blind recipients. There
/// is no Bcc field in either the signed entity or the enclosing message.
pub fn sign(out: OutgoingMessage<'_>, identity: &dyn SigningIdentity) -> Result<(String, Vec<u8>)> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SigningError::Unavailable)?;
    sign_with(out, identity, now, trust::local)
}

fn sign_with(
    out: OutgoingMessage<'_>,
    identity: &dyn SigningIdentity,
    now: Duration,
    policy: impl FnOnce(&[u8], &[Vec<u8>]) -> CertificateStatus,
) -> Result<(String, Vec<u8>)> {
    let sender = signer::header_mailbox(&out.from.email).ok_or(SigningError::WrongSender)?;
    let leaf = identity.certificate_der();
    let issuers = identity.intermediates();
    let cert = certificate(leaf)?;
    let (algorithm, usage) = eligible(&cert, &sender, now)?;
    let chain = intermediates(&cert, issuers)?;
    let status = trust::evaluate(
        trust::Binding::Signer,
        usage.as_ref(),
        policy(leaf, issuers),
    );
    if status != CertificateStatus::Accepted {
        return Err(SigningError::Policy(status));
    }

    // Refuse oversized source bodies before allocating any MIME encodings.
    let body = out
        .body_text
        .len()
        .saturating_add(out.body_html.map_or(0, str::len));
    let bytes = out
        .attachments
        .iter()
        .fold(body, |n, file| n.saturating_add(file.bytes.len()));
    if bytes > super::MAX_MESSAGE {
        return Err(SigningError::Limit);
    }
    let (id, raw) = build_message_owned(out).map_err(|_| SigningError::InvalidMessage)?;
    let prepared = message::prepare(&raw, &sender)?;
    drop(raw);
    let cms = detached::create(&prepared.entity, cert, chain, now, algorithm, identity)?;
    let wire = prepared.attach(&cms)?;
    // Check the actual MIME boundaries, transfer encoding and signature
    // with the receiving path. A changed provider or a stale key selection
    // must not produce a message that can be sent.
    let parsed = envelope::read(&wire).map_err(|_| SigningError::Failed)?;
    let checked =
        signature::check(&parsed.cms, parsed.detached).map_err(|_| SigningError::Failed)?;
    if checked.binding != trust::Binding::Signer || checked.certificate.to_der()? != leaf {
        return Err(SigningError::Failed);
    }
    Ok((id, wire))
}

fn eligible(
    cert: &Certificate,
    sender: &str,
    now: Duration,
) -> Result<(SigningAlgorithm, Option<KeyUsage>)> {
    let tbs = cert.tbs_certificate();
    let (addresses, _) = signer::addresses(cert)?;
    if !addresses.iter().any(|a| a.eq_ignore_ascii_case(sender)) {
        return Err(SigningError::WrongSender);
    }
    let validity = tbs.validity();
    if now.as_secs() < validity.not_before.to_unix_duration().as_secs()
        || now.as_secs() > validity.not_after.to_unix_duration().as_secs()
    {
        return Err(SigningError::Policy(CertificateStatus::OutsideDates));
    }
    let usage = signer::signing_usage(cert)?;
    if is_ca(cert)? {
        return Err(SigningError::WrongUsage);
    }
    let algorithm = algorithm(cert)?;
    Ok((algorithm, usage))
}

fn algorithm(cert: &Certificate) -> Result<SigningAlgorithm> {
    let key = cert.tbs_certificate().subject_public_key_info();
    let bytes = key
        .subject_public_key
        .as_bytes()
        .ok_or(SigningError::InvalidCertificate)?;
    let alg = &key.algorithm;
    match alg.oid {
        RSA_ENCRYPTION
            if signature::no_params(alg) && signature::rsa_modulus_bits(bytes)? >= 2048 =>
        {
            Ok(SigningAlgorithm::RsaPkcs1Sha256)
        }
        ID_EC_PUBLIC_KEY
            if bytes.len() == 65
                && bytes[0] == 4
                && alg
                    .parameters
                    .as_ref()
                    .is_some_and(|p| p.decode_as::<ObjectIdentifier>() == Ok(SECP_256_R_1)) =>
        {
            Ok(SigningAlgorithm::EcdsaP256Sha256)
        }
        _ => Err(SigningError::Unsupported),
    }
}

fn certificate(bytes: &[u8]) -> Result<Certificate> {
    if bytes.len() > 64 * 1024 {
        return Err(SigningError::Limit);
    }
    signature::bounded_der(bytes, 0)?;
    let cert = Certificate::from_der(bytes)?;
    if cert.to_der()? != bytes {
        return Err(SigningError::InvalidCertificate);
    }
    Ok(cert)
}

fn is_ca(cert: &Certificate) -> Result<bool> {
    Ok(cert
        .tbs_certificate()
        .get_extension::<BasicConstraints>()?
        .is_some_and(|(_, bc)| bc.ca))
}

fn intermediates(leaf: &Certificate, chain: &[Vec<u8>]) -> Result<Vec<Certificate>> {
    if chain.len() > 6 {
        return Err(SigningError::Limit);
    }
    let mut result = Vec::new();
    for bytes in chain {
        let child = result.last().unwrap_or(leaf);
        let cert = certificate(bytes)?;
        let tbs = cert.tbs_certificate();
        if tbs.subject() != child.tbs_certificate().issuer()
            || tbs.subject() == tbs.issuer()
            || !is_ca(&cert)?
            || result.contains(&cert)
        {
            return Err(SigningError::InvalidCertificate);
        }
        result.push(cert);
    }
    Ok(result)
}
