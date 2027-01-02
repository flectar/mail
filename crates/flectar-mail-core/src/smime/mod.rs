//! Desktop S/MIME (#263). A signature match with a key from the message
//! is never evidence of a trusted sender. Only an explicit signing or
//! decryption request can invoke the selected identity's private key provider.

mod content;
mod decrypt;
mod envelope;
mod ess;
mod octets;
mod opened;
mod signature;
mod signer;
pub mod signing;
mod trust;
#[cfg(windows)]
mod windows;

#[cfg(any(test, windows))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Cng,
    Legacy,
}

pub use decrypt::{Decrypted, DecryptionError, DecryptionIdentity, KeyError, decrypt};
#[cfg(windows)]
pub use decrypt::{DecryptionRequest, PersonalCertificate};
pub use opened::OpenedMail;
pub use trust::CertificateStatus;

#[cfg(test)]
mod tests;

/// MIME, including transfer encoding, before any parsing. Signed mail inside
/// another message must never confer a result on the enclosing message.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_HEADERS: usize = 128 * 1024;
const PREVIEW_BYTES: usize = 512 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    NoSignature,
    NestedSignature,
    Encrypted,
    Limit,
    Malformed,
    Unsupported,
    MultipleSigners,
    MissingCertificate,
    WrongUsage,
    Unconfirmed,
    Mismatch,
}

type Result<T> = std::result::Result<T, Failure>;

impl From<cms::der::Error> for Failure {
    fn from(error: cms::der::Error) -> Self {
        match error.kind() {
            cms::der::ErrorKind::NestingDepth => Self::Limit,
            _ => Self::Malformed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Missing,
    Ambiguous,
    Unsupported,
    Single { email: String, listed: bool },
}

/// Plain text for reading. Never use this rendering as signature input.
#[derive(Debug, Default)]
pub struct Preview {
    pub text: String,
    pub partial: bool,
    pub attachments: Vec<String>,
}

/// The certificate check and the claims in the message are separate.
/// Neither authenticates the outer mail headers.
/// Times are in seconds since the Unix epoch. Signing time is self-reported.
#[derive(Debug)]
pub struct Signature {
    pub from: Address,
    pub sender: Address,
    pub addresses: Vec<String>,
    pub international_address: bool,
    pub fingerprint: String,
    pub certificate_status: CertificateStatus,
    pub not_before: i64,
    pub not_after: i64,
    pub signing_time: Option<i64>,
    /// Just the MIME entity covered by the signature. Never the outer headers.
    pub signed: Vec<u8>,
    /// A message can have a matching signature but no readable MIME body.
    pub preview: Option<Preview>,
}

/// Check the original .eml. Run on a blocking worker, off the UI thread.
pub fn check(raw: &[u8]) -> Result<Signature> {
    check_with(raw, trust::local)
}

fn check_with(
    raw: &[u8],
    policy: impl FnOnce(&[u8], &[Vec<u8>]) -> CertificateStatus,
) -> Result<Signature> {
    check_envelope(envelope::read(raw)?, policy, content::preview)
}

fn check_envelope(
    envelope: envelope::Envelope<'_>,
    policy: impl FnOnce(&[u8], &[Vec<u8>]) -> CertificateStatus,
    preview: impl FnOnce(&[u8]) -> Result<Option<Preview>>,
) -> Result<Signature> {
    let checked = signature::check(&envelope.cms, envelope.detached)?;
    drop(envelope.cms);
    signer::describe(&envelope.headers, checked, policy, preview)
}
