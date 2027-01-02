//! User-selected signing with a current Windows personal certificate.
//! Both discovery and signing are blocking. Run them off the UI thread.

use super::{Result, SigningAlgorithm, SigningError, SigningIdentity, cng};
use crate::{
    mime::OutgoingMessage,
    smime::{
        CertificateStatus, Provider, signer, trust,
        windows::{self as store, KEY_SLOT, Purpose, StoreError},
    },
};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::{
    Foundation::{NTE_SILENT_CONTEXT, NTE_USER_CANCELLED},
    Security::Cryptography::{
        BCRYPT_PKCS1_PADDING_INFO, BCRYPT_SHA256_ALGORITHM, NCRYPT_PAD_PKCS1_FLAG,
        NCRYPT_SILENT_FLAG, NCryptSignHash,
    },
};

#[cfg(test)]
mod hosted;

impl From<StoreError> for SigningError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Limit => Self::Limit,
            StoreError::Unavailable => Self::Unavailable,
        }
    }
}

/// Public metadata for an explicit choice. Match a saved selection by the
/// complete fingerprint within the chosen account and sender address.
pub struct SigningCertificate {
    pub fingerprint: String,
    pub issuer: String,
    pub serial: String,
    pub not_before: i64,
    pub not_after: i64,
    address: String,
    identity: Installed,
    status: CertificateStatus,
}

struct Installed {
    leaf: Vec<u8>,
    issuers: Vec<Vec<u8>>,
}

/// Read the current user's store without acquiring a key or prompting.
/// Certificates blocked by offline policy retain the reason for display.
pub fn certificates(sender: &str) -> Result<Vec<SigningCertificate>> {
    discover(sender, trust::signing_chain)
}

fn discover(
    sender: &str,
    chain: impl Fn(&[u8]) -> std::result::Result<Vec<Vec<u8>>, CertificateStatus>,
) -> Result<Vec<SigningCertificate>> {
    let address = signer::header_mailbox(sender).ok_or(SigningError::WrongSender)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SigningError::Unavailable)?;
    let mut choices: Vec<SigningCertificate> = Vec::new();
    store::visit(Purpose::Sign, |der, provider| {
        if provider != Provider::Cng {
            return Ok(());
        }
        let Ok(cert) = super::certificate(der) else {
            return Ok(());
        };
        if super::eligible(&cert, &address, now).is_err() {
            return Ok(());
        }
        let fingerprint = format!("{:X}", Sha256::digest(der));
        if choices.iter().any(|c| c.fingerprint == fingerprint) {
            return Ok(());
        }
        if choices.len() == 64 {
            return Err(SigningError::Limit);
        }
        let (status, issuers) = match chain(der) {
            Ok(path) if super::intermediates(&cert, &path).is_ok() => {
                (CertificateStatus::Accepted, path)
            }
            // A path Windows can build may include an issuer the message
            // format cannot carry. Keep the other choices usable.
            Ok(_) => (CertificateStatus::Unavailable, Vec::new()),
            Err(status) => (status, Vec::new()),
        };
        let tbs = cert.tbs_certificate();
        let validity = tbs.validity();
        choices.push(SigningCertificate {
            fingerprint,
            issuer: crate::mime::without_bidi_controls(&tbs.issuer().to_string())
                .chars()
                .filter(|c| !c.is_control())
                .collect(),
            serial: tbs.serial_number().to_string(),
            not_before: validity.not_before.to_unix_duration().as_secs() as i64,
            not_after: validity.not_after.to_unix_duration().as_secs() as i64,
            address: address.clone(),
            identity: Installed {
                leaf: der.to_vec(),
                issuers,
            },
            status,
        });
        Ok(())
    })?;
    choices.sort_unstable_by(|a, b| {
        b.not_after
            .cmp(&a.not_after)
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    Ok(choices)
}

impl SigningCertificate {
    pub fn status(&self) -> CertificateStatus {
        self.status
    }

    /// Consume the choice for one message after the caller authorizes From.
    /// No public entry point exposes the key for signing arbitrary bytes.
    pub fn sign(self, out: OutgoingMessage<'_>) -> Result<(String, Vec<u8>)> {
        self.sign_with(out, trust::local)
    }

    fn sign_with(
        self,
        out: OutgoingMessage<'_>,
        policy: impl FnOnce(&[u8], &[Vec<u8>]) -> CertificateStatus,
    ) -> Result<(String, Vec<u8>)> {
        if !signer::header_mailbox(&out.from.email)
            .is_some_and(|from| from.eq_ignore_ascii_case(&self.address))
        {
            return Err(SigningError::WrongSender);
        }
        if self.status != CertificateStatus::Accepted {
            return Err(SigningError::Policy(self.status));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| SigningError::Unavailable)?;
        super::sign_with(out, &self.identity, now, policy)
    }
}

impl SigningIdentity for Installed {
    fn certificate_der(&self) -> &[u8] {
        &self.leaf
    }

    fn intermediates(&self) -> &[Vec<u8>] {
        &self.issuers
    }

    fn sign_sha256(&self, algorithm: SigningAlgorithm, attributes: &[u8]) -> Result<Vec<u8>> {
        let _slot = KEY_SLOT.try_acquire().map_err(|_| SigningError::Busy)?;
        let hash = Sha256::digest(attributes);
        store::with_key(Purpose::Sign, &self.leaf, |key| {
            let pkcs1 = BCRYPT_PKCS1_PADDING_INFO {
                pszAlgId: BCRYPT_SHA256_ALGORITHM,
            };
            let (padding, flags) = match algorithm {
                SigningAlgorithm::RsaPkcs1Sha256 => {
                    (std::ptr::from_ref(&pkcs1).cast(), NCRYPT_PAD_PKCS1_FLAG)
                }
                SigningAlgorithm::EcdsaP256Sha256 => (std::ptr::null(), 0),
            };
            // One call, including with hardware providers. The signer permits
            // RSA up to 8192 bits and P-256 produces exactly 64 bytes.
            let mut signature = [0u8; 1024];
            let mut count = 0;
            // SAFETY: the CNG handle is live for this operation. Padding
            // matches the selected scheme, and all lengths are in bytes.
            let status = unsafe {
                NCryptSignHash(
                    key,
                    padding,
                    hash.as_ptr(),
                    hash.len() as u32,
                    signature.as_mut_ptr(),
                    signature.len() as u32,
                    &mut count,
                    flags | NCRYPT_SILENT_FLAG,
                )
            };
            match status {
                0 => (),
                NTE_SILENT_CONTEXT => return Err(SigningError::Unavailable),
                NTE_USER_CANCELLED => return Err(SigningError::Cancelled),
                _ => return Err(SigningError::Failed),
            }
            let bytes = signature
                .get(..count as usize)
                .ok_or(SigningError::Failed)?;
            match algorithm {
                SigningAlgorithm::RsaPkcs1Sha256 => Ok(bytes.to_vec()),
                SigningAlgorithm::EcdsaP256Sha256 => cng::p256_der(bytes),
            }
        })
        .ok_or(SigningError::Unavailable)?
    }
}
