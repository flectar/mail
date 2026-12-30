//! On-demand S/MIME signature checks (#263). The public key comes from the
//! message. A match with that key is never evidence of a trusted sender.
//! No imports, private keys, network access or changes to the stored message.

mod envelope;
mod signature;
mod signer;

#[cfg(test)]
mod tests;

/// MIME, including transfer encoding, before any parsing. Only the envelope
/// and its signature part are parsed. Signed mail inside a wrapper or another
/// message must never confer a result on the enclosing message.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    NoSignature,
    Encrypted,
    Limit,
    Malformed,
    Unsupported,
    MultipleSigners,
    MissingCertificate,
    WrongUsage,
    Mismatch,
}

type Result<T> = std::result::Result<T, Failure>;

impl From<cms::der::Error> for Failure {
    fn from(_: cms::der::Error) -> Self {
        Self::Malformed
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Address {
    Missing,
    Ambiguous,
    Single { email: String, listed: bool },
}

/// These are claims in the supplied certificate, not an authenticated identity.
/// Times are in seconds since the Unix epoch. Signing time is self-reported.
#[derive(Debug)]
pub struct Signature {
    pub from: Address,
    pub sender: Address,
    pub addresses: Vec<String>,
    pub fingerprint: String,
    pub not_before: i64,
    pub not_after: i64,
    pub signing_time: Option<i64>,
    /// Just the MIME entity covered by the signature. Never the outer headers.
    pub signed: Vec<u8>,
}

/// Check the original .eml. Run on a blocking worker, off the UI thread.
pub fn check(raw: &[u8]) -> Result<Signature> {
    let envelope = envelope::read(raw)?;
    let checked = signature::check(&envelope.cms, envelope.detached)?;
    signer::describe(&envelope.headers, checked)
}
