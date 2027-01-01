//! Certificate exceptions (#891): a server certificate that an account's
//! owner accepted although it names other servers, as when a hosting
//! provider serves its own certificate for every domain it hosts.
//!
//! An exception waives the name check and nothing else, for one certificate
//! on one host and port. The certificate still has to chain to a trusted
//! root and be within its validity period, as the operating system or the
//! account's imported certificates judge it, and a different certificate,
//! including a renewed one, is refused until it is accepted in turn.
//! Certificates that pass the usual checks never need one, so an exception
//! doesn't restrict the server to the accepted certificate (RFC 9525 6.6).

use crate::error::{CoreError, Result};
use crate::models::CertificateException;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use std::fmt;
use std::sync::Arc;

/// The most exceptions one account keeps: its incoming and outgoing servers
/// need two, and a few more cover servers it moved between.
const MOST_EXCEPTIONS: usize = 16;
/// The most names an exception keeps, and the longest organization or issuer
/// it keeps: a shared hosting certificate can name hundreds of domains.
const MOST_NAMES: usize = 64;
const MOST_TEXT: usize = 1024;

/// What a server's certificate says about itself, shown before the user
/// decides whether to accept it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentedCertificate {
    /// SHA-256 of the certificate (DER), as lowercase hex.
    pub sha256: String,
    /// The DNS names it's issued for.
    pub names: Vec<String>,
    /// The organization it's issued to, when it names one.
    pub organization: Option<String>,
    /// Who issued it: the issuer's common name, with its organization.
    pub issuer: String,
    /// The start and end of its validity period, in seconds since 1970.
    pub not_before: Option<i64>,
    pub not_after: Option<i64>,
    /// A certification path for the certificate, its own first, then each
    /// intermediate, then the root: each one's subject and issuer, and the
    /// root's subject alone. WebPKI builds it for display from the
    /// certificates the server sent, up to the roots bundled with the app or
    /// the account's imported certificates, so a certificate the server sent
    /// that isn't on that path isn't listed. The connection was judged by
    /// the system's verifier or the account's imported certificates, which
    /// may have taken another path. `anchor` says where this one ends.
    pub path: Vec<PathCertificate>,
    pub anchor: PathAnchor,
}

/// Where the certification path shown ends, which is all the app knows of
/// its root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathAnchor {
    /// At a root of the list bundled with the app.
    Bundled,
    /// At one of the account's imported certificates. When the server's
    /// certificate is itself one of them, the path is that certificate alone,
    /// shown without an issuer.
    Imported,
    /// No path to either was found: the path is the server's certificate
    /// alone.
    NotFound,
}

/// One certificate of a server's certification path. A root has no issuer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCertificate {
    pub subject: String,
    pub issuer: Option<String>,
}

impl PresentedCertificate {
    /// Read what's shown of `certificate`, a certificate that WebPKI parsed,
    /// with a certification path from the `intermediates` the server sent,
    /// to the roots bundled with the app or the account's `imported`
    /// certificates, at `now`.
    fn read(
        certificate: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        imported: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Self {
        Self::read_with(
            certificate,
            intermediates,
            webpki_roots::TLS_SERVER_ROOTS,
            imported,
            now,
        )
    }

    /// `read`, with `bundled` standing for the roots bundled with the app.
    fn read_with(
        certificate: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        bundled: &[TrustAnchor<'_>],
        imported: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Self {
        let summary = Summary::read(certificate.as_ref()).unwrap_or_default();
        let own = PathCertificate {
            subject: summary.subject.clone(),
            issuer: Some(summary.issuer.clone()),
        };
        let (path, anchor) = if imported
            .iter()
            .any(|trusted| trusted.as_ref() == certificate.as_ref())
        {
            // Trusted as it is, as a CA certificate that a server presents
            // as its own may be: nothing above it is needed.
            let own = PathCertificate {
                issuer: None,
                ..own
            };
            (vec![own], PathAnchor::Imported)
        } else {
            match verified_path(certificate, intermediates, bundled, imported, now) {
                Some((rest, anchor)) => (std::iter::once(own).chain(rest).collect(), anchor),
                None => (vec![own], PathAnchor::NotFound),
            }
        };
        let names = webpki::EndEntityCert::try_from(certificate)
            .map(|parsed| parsed.valid_dns_names().map(str::to_owned).collect())
            .unwrap_or_default();
        Self {
            sha256: sha256(certificate.as_ref()),
            names,
            organization: summary.organization,
            issuer: summary.issuer,
            not_before: summary.not_before,
            not_after: summary.not_after,
            path,
            anchor,
        }
    }

    /// The SHA-256 fingerprint as certificate viewers show it: uppercase
    /// hex, in pairs separated by colons.
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.sha256)
    }

    /// An exception that accepts this certificate for the server at `host`
    /// and `port`.
    pub fn exception(&self, host: &str, port: u16) -> CertificateException {
        CertificateException {
            host: host.to_owned(),
            port,
            sha256: self.sha256.clone(),
            names: self.names.iter().take(MOST_NAMES).cloned().collect(),
            organization: self.organization.as_deref().map(shortened),
            issuer: shortened(&self.issuer),
            not_after: self.not_after,
        }
    }
}

/// `text` cut to `MOST_TEXT` bytes, at a character boundary.
fn shortened(text: &str) -> String {
    let mut end = text.len().min(MOST_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// The intermediates and root that `certificate` verifies along, as WebPKI
/// builds the path from `intermediates` to the `bundled` roots or the
/// account's `imported` certificates, and which of them the root is. Only
/// for display: the system's verifier judged the certificate, and may trust
/// other roots.
fn verified_path(
    certificate: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    bundled: &[TrustAnchor<'_>],
    imported: &[CertificateDer<'_>],
    now: UnixTime,
) -> Option<(Vec<PathCertificate>, PathAnchor)> {
    let parsed = webpki::EndEntityCert::try_from(certificate).ok()?;
    let imported: Vec<TrustAnchor<'_>> = imported
        .iter()
        .filter_map(|root| webpki::anchor_from_trusted_cert(root).ok())
        .collect();
    let roots: Vec<TrustAnchor<'_>> = imported.iter().chain(bundled).cloned().collect();
    let provider = super::provider();
    let path = parsed
        .verify_for_usage(
            provider.signature_verification_algorithms.all,
            &roots,
            intermediates,
            now,
            webpki::KeyUsage::server_auth(),
            None,
            None,
        )
        .ok()?;
    let mut shown: Vec<PathCertificate> = path
        .intermediate_certificates()
        .map(|intermediate| {
            let summary = Summary::read(intermediate.der().as_ref()).unwrap_or_default();
            PathCertificate {
                subject: summary.subject,
                issuer: Some(summary.issuer),
            }
        })
        .collect();
    shown.push(PathCertificate {
        subject: described(path.anchor().subject.as_ref()),
        issuer: None,
    });
    // A root both bundled and imported is named as the account's.
    let anchor = if imported.contains(path.anchor()) {
        PathAnchor::Imported
    } else {
        PathAnchor::Bundled
    };
    Some((shown, anchor))
}

/// `sha256`, lowercase hex, as uppercase pairs separated by colons.
pub fn fingerprint(sha256: &str) -> String {
    sha256
        .as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair).to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

/// A server's certificate that passed every check but the name: it is issued
/// for other names than the server's, and no exception accepts it. Carried
/// in the TLS error, so that the user can be offered to accept it.
#[derive(Clone)]
pub struct NameMismatch {
    pub certificate: PresentedCertificate,
    /// The server name the connection was for.
    pub expected: String,
    /// The account had accepted another certificate for this server: the
    /// server's certificate changed.
    pub changed: bool,
}

impl fmt::Display for NameMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the certificate is issued for {}, not {:?}",
            names_text(&self.certificate.names),
            self.expected
        )
    }
}

// rustls shows its error's source through Debug.
impl fmt::Debug for NameMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for NameMismatch {}

fn names_text(names: &[String]) -> String {
    if names.is_empty() {
        "no server names".to_owned()
    } else {
        names.join(", ")
    }
}

/// A connection to one of an account's servers that failed for
/// [`NameMismatch`], with the server it was for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateMismatch {
    /// "IMAP", "POP3" or "SMTP".
    pub protocol: &'static str,
    pub host: String,
    pub port: u16,
    pub certificate: PresentedCertificate,
    /// The account had accepted another certificate for this server.
    pub changed: bool,
}

impl fmt::Display for CertificateMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.changed {
            return write!(
                f,
                "{} {}:{}: the server's certificate changed since you trusted it. To trust the new one, review it in the account's settings.",
                self.protocol, self.host, self.port
            );
        }
        write!(
            f,
            "{} {}:{}: the server's certificate is issued for {}, not {}. It may belong to the company that hosts the server, or someone may be impersonating it. If your provider says its servers use this certificate, you can trust it in the account's settings.",
            self.protocol,
            self.host,
            self.port,
            names_text(&self.certificate.names),
            self.host
        )
    }
}

impl CertificateMismatch {
    /// The exception that accepts this certificate for its server.
    pub fn exception(&self) -> CertificateException {
        self.certificate.exception(&self.host, self.port)
    }
}

/// The certificate a handshake failed over, if it failed for
/// [`NameMismatch`].
pub fn name_mismatch(error: &std::io::Error) -> Option<&NameMismatch> {
    let rustls::Error::InvalidCertificate(CertificateError::Other(other)) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())?
    else {
        return None;
    };
    other.0.downcast_ref::<NameMismatch>()
}

/// The certificates `exceptions` accept for the server at `host` and
/// `port`, as SHA-256 digests.
pub(super) fn accepted(
    exceptions: &[CertificateException],
    host: &str,
    port: u16,
) -> Vec<[u8; 32]> {
    exceptions
        .iter()
        .filter(|exception| exception.is_for(host, port))
        .filter_map(|exception| digest(&exception.sha256))
        .collect()
}

/// Refuse exceptions that no certificate the app showed could have made, as
/// from a damaged backup or a synced record.
pub fn validate(exceptions: &[CertificateException]) -> Result<()> {
    let invalid = || CoreError::Tls("A certificate exception of this account is invalid.".into());
    if exceptions.len() > MOST_EXCEPTIONS {
        return Err(invalid());
    }
    for exception in exceptions {
        if exception.host.is_empty()
            || exception.host.len() > 253
            || exception.port == 0
            || digest(&exception.sha256).is_none()
            || exception.names.len() > MOST_NAMES
            || exception.names.iter().any(|name| name.len() > 253)
            || exception
                .organization
                .as_ref()
                .is_some_and(|name| name.len() > MOST_TEXT)
            || exception.issuer.len() > MOST_TEXT
        {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Keep the exceptions for the servers the account has: one for a server
/// it no longer uses would come back into force if it went back to it.
pub fn retain_for_servers(exceptions: &mut Vec<CertificateException>, servers: &[(&str, u16)]) {
    exceptions.retain(|exception| {
        servers
            .iter()
            .any(|(host, port)| !host.is_empty() && exception.is_for(host, *port))
    });
}

fn sha256(der: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, der)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `sha256` as bytes, when it's 64 lowercase hex digits.
fn digest(sha256: &str) -> Option<[u8; 32]> {
    let bytes = sha256.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut digest = [0; 32];
    for (byte, pair) in digest.iter_mut().zip(bytes.chunks(2)) {
        let value = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            _ => None,
        };
        *byte = (value(pair[0])? << 4) | value(pair[1])?;
    }
    Some(digest)
}

/// A name that `certificate` is issued for, to check its chain against
/// when only the name failed.
fn own_name(certificate: &CertificateDer<'_>) -> Option<ServerName<'static>> {
    let parsed = webpki::EndEntityCert::try_from(certificate).ok()?;
    let names: Vec<&str> = parsed.valid_dns_names().collect();
    ServerName::try_from(name_covered(&names)?).ok()
}

/// One of `names` that isn't a wildcard, or else one name the first
/// wildcard covers.
fn name_covered(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|name| !name.contains('*'))
        .map(|name| (*name).to_owned())
        .or_else(|| {
            names
                .iter()
                .find_map(|name| name.strip_prefix("*."))
                .map(|parent| format!("name.{parent}"))
        })
}

fn is_name_mismatch(error: &rustls::Error) -> bool {
    matches!(
        error,
        rustls::Error::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
        )
    )
}

/// The verifier of a connection to one of an account's servers: the
/// account's usual checks, and the exceptions it holds for that server.
/// `imported` are the account's imported certificates, which the
/// certification path shown may end at.
pub(super) fn verifier(
    inner: Arc<dyn ServerCertVerifier>,
    accepted: Vec<[u8; 32]>,
    imported: Vec<CertificateDer<'static>>,
) -> Arc<dyn ServerCertVerifier> {
    Arc::new(ExceptionVerifier {
        inner,
        accepted,
        imported,
    })
}

#[derive(Debug)]
struct ExceptionVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    /// SHA-256 digests of the certificates accepted for this server.
    accepted: Vec<[u8; 32]>,
    imported: Vec<CertificateDer<'static>>,
}

impl ServerCertVerifier for ExceptionVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let error = match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => return Ok(verified),
            Err(error) if is_name_mismatch(&error) => error,
            Err(error) => return Err(error),
        };
        // Only the name failed, as far as the verifier went before it
        // stopped. Check everything else, by asking again for a name the
        // certificate is issued for.
        let Some(own_name) = own_name(end_entity) else {
            return Err(error);
        };
        self.inner
            .verify_server_cert(end_entity, intermediates, &own_name, ocsp_response, now)?;
        let digest = ring::digest::digest(&ring::digest::SHA256, end_entity.as_ref());
        if self
            .accepted
            .iter()
            .any(|accepted| accepted.as_slice() == digest.as_ref())
        {
            // rustls checks proof of possession of the certificate's key in
            // verify_tls{12,13}_signature.
            return Ok(ServerCertVerified::assertion());
        }
        Err(rustls::Error::InvalidCertificate(CertificateError::Other(
            rustls::OtherError(Arc::new(NameMismatch {
                certificate: PresentedCertificate::read(
                    end_entity,
                    intermediates,
                    &self.imported,
                    now,
                ),
                expected: server_name.to_str().into_owned(),
                changed: !self.accepted.is_empty(),
            })),
        )))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.inner.requires_raw_public_keys()
    }

    fn root_hint_subjects(&self) -> Option<&[rustls::DistinguishedName]> {
        self.inner.root_hint_subjects()
    }
}

/// The parts of an X.509 certificate (RFC 5280 4.1) shown beside its names,
/// which WebPKI doesn't expose. Read only from certificates WebPKI already
/// parsed, so a part that doesn't read as expected is left out.
#[derive(Debug, Default, PartialEq, Eq)]
struct Summary {
    /// The subject's common name, with its organization.
    subject: String,
    organization: Option<String>,
    issuer: String,
    not_before: Option<i64>,
    not_after: Option<i64>,
}

pub(super) const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
pub(super) const OID: u8 = 0x06;
/// The `[0]` that holds a certificate's version.
const VERSION: u8 = 0xa0;
/// id-at-commonName and id-at-organizationName (RFC 5280 A.1).
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const ORGANIZATION: &[u8] = &[0x55, 0x04, 0x0a];

impl Summary {
    fn read(der: &[u8]) -> Option<Self> {
        let (certificate, _) = expect(der, SEQUENCE)?;
        let (mut tbs, _) = expect(certificate, SEQUENCE)?;
        if tbs.first() == Some(&VERSION) {
            tbs = element(tbs)?.2;
        }
        // serialNumber and signature come before the issuer.
        let (_, _, tbs) = element(tbs)?;
        let (_, _, tbs) = element(tbs)?;
        let (issuer, tbs) = expect(tbs, SEQUENCE)?;
        let (validity, tbs) = expect(tbs, SEQUENCE)?;
        let (subject, _) = expect(tbs, SEQUENCE)?;
        let (not_before, validity) = time(validity)?;
        let (not_after, _) = time(validity)?;
        Some(Self {
            subject: described(subject),
            organization: attribute(subject, ORGANIZATION),
            issuer: described(issuer),
            not_before,
            not_after,
        })
    }
}

/// A distinguished name as its common name, with its organization.
fn described(name: &[u8]) -> String {
    match (attribute(name, COMMON_NAME), attribute(name, ORGANIZATION)) {
        (Some(common), Some(organization)) if common != organization => {
            format!("{common} ({organization})")
        }
        (Some(common), _) => common,
        (None, Some(organization)) => organization,
        (None, None) => String::new(),
    }
}

/// The first DER element of `input`: its tag, its contents, and what
/// follows it.
pub(super) fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    // Tags above 30 take more bytes, and no element read here has one.
    if tag & 0x1f == 0x1f {
        return None;
    }
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let (bytes, rest) = rest.split_at(count);
        let length = bytes
            .iter()
            .fold(0usize, |length, byte| (length << 8) | usize::from(*byte));
        (length, rest)
    };
    if rest.len() < length {
        return None;
    }
    let (contents, rest) = rest.split_at(length);
    Some((tag, contents, rest))
}

pub(super) fn expect(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (found, contents, rest) = element(input)?;
    (found == tag).then_some((contents, rest))
}

/// The first value of attribute `oid` in a distinguished name.
fn attribute(mut name: &[u8], oid: &[u8]) -> Option<String> {
    while !name.is_empty() {
        let (mut set, rest) = expect(name, SET)?;
        name = rest;
        while !set.is_empty() {
            let (pair, rest) = expect(set, SEQUENCE)?;
            set = rest;
            let (found, value) = expect(pair, OID)?;
            if found == oid {
                let (tag, contents, _) = element(value)?;
                return text(tag, contents);
            }
        }
    }
    None
}

/// A directory string's text (RFC 5280 4.1.2.4).
fn text(tag: u8, contents: &[u8]) -> Option<String> {
    let text = match tag {
        // UTF8String, PrintableString, IA5String
        0x0c | 0x13 | 0x16 => String::from_utf8(contents.to_vec()).ok()?,
        // TeletexString, read as Latin-1 as most software does
        0x14 => contents.iter().map(|byte| char::from(*byte)).collect(),
        // BMPString
        0x1e => {
            let (pairs, rest) = contents.as_chunks::<2>();
            if !rest.is_empty() {
                return None;
            }
            let units: Vec<u16> = pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
            String::from_utf16(&units).ok()?
        }
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty() && !text.chars().any(hidden)).then(|| text.to_owned())
}

/// A control character, or one that changes how the text around it reads
/// without showing itself: zero-width characters and bidi controls.
fn hidden(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
        )
}

/// A UTCTime or GeneralizedTime (RFC 5280 4.1.2.5), in seconds since 1970.
fn time(input: &[u8]) -> Option<(Option<i64>, &[u8])> {
    let (tag, contents, rest) = element(input)?;
    let text = std::str::from_utf8(contents).ok()?;
    let full = match tag {
        // A UTCTime's year is 1950 to 2049.
        0x17 => {
            let century = if text.get(..2)? < "50" { "20" } else { "19" };
            format!("{century}{text}")
        }
        0x18 => text.to_owned(),
        _ => return None,
    };
    let parsed = chrono::NaiveDateTime::parse_from_str(&full, "%Y%m%d%H%M%SZ").ok();
    Some((parsed.map(|time| time.and_utc().timestamp()), rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::pem::PemObject;
    use std::time::Duration;

    /// A root that only these tests trust, and a certificate it issued for
    /// localhost and 127.0.0.1.
    const ROOT: &str = include_str!("../../../tests/fixtures/tls/inspection-ca.pem");
    const LEAF: &str = include_str!("../../../tests/fixtures/tls/inspected-server.pem");
    /// A self-signed certificate for localhost, which no root vouches for.
    const SELF_SIGNED: &str = include_str!("../../../tests/fixtures/tls/server.pem");

    fn der(pem: &str) -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()
    }

    fn name(host: &str) -> ServerName<'static> {
        ServerName::try_from(host.to_owned()).unwrap()
    }

    /// A root only these tests trust, an intermediate it issued, and a
    /// certificate for localhost that intermediate issued. The impostor has
    /// the intermediate's subject and another key.
    const PATH_ROOT: &str = include_str!("../../../tests/fixtures/tls/path-root.pem");
    const PATH_INTERMEDIATE: &str =
        include_str!("../../../tests/fixtures/tls/path-intermediate.pem");
    const PATH_IMPOSTOR: &str = include_str!("../../../tests/fixtures/tls/path-impostor.pem");
    const PATH_SERVER: &str = include_str!("../../../tests/fixtures/tls/path-server.pem");
    /// Issued by `PATH_ROOT`: for client authentication only, and for
    /// `*.provider.example` only.
    const CLIENT_AUTH: &str = include_str!("../../../tests/fixtures/tls/client-auth.pem");
    /// Another root only these tests trust, and a certificate with the
    /// intermediate's subject and key that it issued.
    const CROSS_ROOT: &str = include_str!("../../../tests/fixtures/tls/path-cross-root.pem");
    const CROSS_INTERMEDIATE: &str =
        include_str!("../../../tests/fixtures/tls/path-cross-intermediate.pem");
    /// A self-signed certificate marked as a CA, as Proton Bridge presents.
    const PROTON_BRIDGE: &str = include_str!("../../../tests/fixtures/tls/proton-bridge.pem");
    const WILDCARD: &str = include_str!("../../../tests/fixtures/tls/wildcard.pem");

    /// The account verifier with `ROOT` imported, and the given exceptions.
    fn verifier_accepting(accepted: &[&CertificateDer<'_>]) -> Arc<dyn ServerCertVerifier> {
        verifier_with(ROOT, accepted)
    }

    /// The account verifier with `root` imported, and the given exceptions.
    fn verifier_with(root: &str, accepted: &[&CertificateDer<'_>]) -> Arc<dyn ServerCertVerifier> {
        let accepted = accepted
            .iter()
            .map(|certificate| digest(&sha256(certificate)).unwrap())
            .collect();
        verifier(
            super::super::account_verifier(root).unwrap(),
            accepted,
            super::super::trusted_certificates(root).unwrap(),
        )
    }

    fn now() -> UnixTime {
        UnixTime::now()
    }

    fn verify(
        verifier: &Arc<dyn ServerCertVerifier>,
        certificate: &CertificateDer<'_>,
        host: &str,
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        verifier.verify_server_cert(certificate, &[], &name(host), &[], now)
    }

    fn mismatch(error: rustls::Error) -> NameMismatch {
        let rustls::Error::InvalidCertificate(CertificateError::Other(other)) = &error else {
            panic!("not a name mismatch: {error:?}");
        };
        other.0.downcast_ref::<NameMismatch>().unwrap().clone()
    }

    #[test]
    fn a_certificate_for_other_names_comes_back_with_what_it_says() {
        let leaf = der(LEAF);
        let error = verify(
            &verifier_accepting(&[]),
            &leaf,
            "imap.school.example",
            now(),
        )
        .unwrap_err();
        let mismatch = mismatch(error);
        assert_eq!(mismatch.expected, "imap.school.example");
        let certificate = mismatch.certificate;
        assert_eq!(certificate.sha256, sha256(&leaf));
        assert_eq!(certificate.names, ["localhost"]);
        assert_eq!(certificate.issuer, "Flectar Test Inspection CA");
        assert_eq!(certificate.organization, None);
        // notBefore Nov 5 00:06:19 2026, notAfter Oct 12 00:06:19 2126.
        assert_eq!(certificate.not_before, Some(1_793_837_179));
        assert_eq!(certificate.not_after, Some(4_947_437_179));
        assert_eq!(
            certificate.path,
            [
                PathCertificate {
                    subject: "localhost".into(),
                    issuer: Some("Flectar Test Inspection CA".into()),
                },
                PathCertificate {
                    subject: "Flectar Test Inspection CA".into(),
                    issuer: None,
                },
            ]
        );
        assert_eq!(certificate.anchor, PathAnchor::Imported);
        assert!(!mismatch.changed);
        assert_eq!(
            mismatch_text(&certificate),
            "the certificate is issued for localhost, not \"imap.school.example\""
        );
    }

    fn mismatch_text(certificate: &PresentedCertificate) -> String {
        NameMismatch {
            certificate: certificate.clone(),
            expected: "imap.school.example".into(),
            changed: false,
        }
        .to_string()
    }

    #[test]
    fn an_exception_accepts_its_certificate_alone() {
        let leaf = der(LEAF);
        verify(
            &verifier_accepting(&[&leaf]),
            &leaf,
            "imap.school.example",
            now(),
        )
        .unwrap();
        let other = der(SELF_SIGNED);
        let error = verify(
            &verifier_accepting(&[&other]),
            &leaf,
            "imap.school.example",
            now(),
        )
        .unwrap_err();
        let mismatch = mismatch(error);
        assert_eq!(mismatch.certificate.sha256, sha256(&leaf));
        assert!(mismatch.changed);
    }

    #[test]
    fn an_exception_waives_only_the_name() {
        let leaf = der(LEAF);
        let verifier = verifier_accepting(&[&leaf]);
        // After its validity period, the accepted certificate is refused as
        // expired, and nothing is offered to accept.
        let later = UnixTime::since_unix_epoch(Duration::from_secs(5_000_000_000));
        let error = verify(&verifier, &leaf, "imap.school.example", later).unwrap_err();
        assert!(
            matches!(
                error,
                rustls::Error::InvalidCertificate(
                    CertificateError::Expired | CertificateError::ExpiredContext { .. }
                )
            ),
            "{error:?}"
        );
        // A certificate no trusted root vouches for isn't accepted, even
        // when the exception names it.
        let untrusted = der(SELF_SIGNED);
        let error = verify(
            &verifier_accepting(&[&untrusted]),
            &untrusted,
            "imap.school.example",
            now(),
        )
        .unwrap_err();
        // System verifiers report different errors for this self-signed
        // certificate. None should offer a name exception.
        assert!(!is_name_mismatch(&error), "{error:?}");
        let error = std::io::Error::other(error);
        assert!(name_mismatch(&error).is_none(), "{error:?}");
    }

    #[test]
    fn an_exception_preserves_webpki_unknown_issuer() {
        // Trust only the fixture root so the system verifier doesn't
        // determine which error the exception verifier receives.
        let mut roots = rustls::RootCertStore::empty();
        roots.add(der(ROOT)).unwrap();
        let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            super::super::provider(),
        )
        .build()
        .unwrap();
        let untrusted = der(SELF_SIGNED);
        let accepted = vec![digest(&sha256(&untrusted)).unwrap()];
        let verifier = verifier(webpki, accepted, vec![der(ROOT)]);
        // Both certificates are within their validity periods in 2027.
        let at = UnixTime::since_unix_epoch(Duration::from_secs(1_800_000_000));
        verify(&verifier, &der(LEAF), "localhost", at).unwrap();
        let error = verify(&verifier, &untrusted, "imap.school.example", at).unwrap_err();
        assert_eq!(
            error,
            rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer)
        );
    }

    #[test]
    fn an_accepted_certificate_is_refused_before_its_validity_period() {
        let leaf = der(LEAF);
        // 2023, before the certificate's notBefore in November 2026.
        let earlier = UnixTime::since_unix_epoch(Duration::from_secs(1_700_000_000));
        let error = verify(
            &verifier_accepting(&[&leaf]),
            &leaf,
            "imap.school.example",
            earlier,
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                rustls::Error::InvalidCertificate(
                    CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. }
                )
            ),
            "{error:?}"
        );
    }

    #[test]
    fn an_accepted_certificate_for_client_authentication_is_refused() {
        let leaf = der(CLIENT_AUTH);
        let error = verify(
            &verifier_with(PATH_ROOT, &[&leaf]),
            &leaf,
            "imap.school.example",
            now(),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                rustls::Error::InvalidCertificate(
                    CertificateError::InvalidPurpose
                        | CertificateError::InvalidPurposeContext { .. }
                )
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_server_reached_by_address_can_accept_a_certificate_for_names() {
        let leaf = der(LEAF);
        let address = ServerName::IpAddress(std::net::Ipv4Addr::new(127, 0, 0, 2).into());
        let error = verifier_accepting(&[])
            .verify_server_cert(&leaf, &[], &address, &[], now())
            .unwrap_err();
        let mismatch = mismatch(error);
        assert_eq!(mismatch.expected, "127.0.0.2");
        verifier_accepting(&[&leaf])
            .verify_server_cert(&leaf, &[], &address, &[], now())
            .unwrap();
    }

    #[test]
    fn a_certificate_for_a_wildcard_alone_can_be_accepted() {
        let leaf = der(WILDCARD);
        let error = verify(
            &verifier_with(PATH_ROOT, &[]),
            &leaf,
            "imap.school.example",
            now(),
        )
        .unwrap_err();
        assert_eq!(mismatch(error).certificate.names, ["*.provider.example"]);
        verify(
            &verifier_with(PATH_ROOT, &[&leaf]),
            &leaf,
            "imap.school.example",
            now(),
        )
        .unwrap();
    }

    /// The path shown for `PATH_SERVER` sent with `intermediates`, to an
    /// account that imported `imported`.
    fn shown_path(intermediates: &[&str], imported: &str) -> PresentedCertificate {
        let leaf = der(PATH_SERVER);
        let intermediates: Vec<_> = intermediates.iter().map(|pem| der(pem)).collect();
        let verifier = verifier(
            super::super::account_verifier(PATH_ROOT).unwrap(),
            Vec::new(),
            super::super::trusted_certificates(imported).unwrap_or_default(),
        );
        let error = verifier
            .verify_server_cert(
                &leaf,
                &intermediates,
                &name("imap.school.example"),
                &[],
                now(),
            )
            .unwrap_err();
        mismatch(error).certificate
    }

    fn step(subject: &str, issuer: Option<&str>) -> PathCertificate {
        PathCertificate {
            subject: subject.into(),
            issuer: issuer.map(str::to_owned),
        }
    }

    /// What's shown of `PATH_SERVER` sent with `intermediates`, with
    /// `bundled` standing for the roots bundled with the app and `imported`
    /// the account's.
    fn read(intermediates: &[&str], bundled: &[&str], imported: &[&str]) -> PresentedCertificate {
        let intermediates: Vec<_> = intermediates.iter().map(|pem| der(pem)).collect();
        let bundled: Vec<_> = bundled.iter().map(|pem| der(pem)).collect();
        let bundled: Vec<_> = bundled
            .iter()
            .map(|root| webpki::anchor_from_trusted_cert(root).unwrap())
            .collect();
        let imported: Vec<_> = imported.iter().map(|pem| der(pem)).collect();
        PresentedCertificate::read_with(
            &der(PATH_SERVER),
            &intermediates,
            &bundled,
            &imported,
            now(),
        )
    }

    const PATH_ROOT_SUBJECT: &str = "Flectar Test Path Root (Flectar Test)";
    const CROSS_ROOT_SUBJECT: &str = "Flectar Test Cross Root (Flectar Test)";

    #[test]
    fn a_path_to_a_bundled_root_says_so() {
        let certificate = read(&[PATH_INTERMEDIATE], &[PATH_ROOT], &[]);
        assert_eq!(certificate.path.len(), 3);
        assert_eq!(certificate.path[2], step(PATH_ROOT_SUBJECT, None));
        assert_eq!(certificate.anchor, PathAnchor::Bundled);
    }

    #[test]
    fn a_path_to_an_imported_root_says_so() {
        let certificate = read(&[PATH_INTERMEDIATE], &[CROSS_ROOT], &[PATH_ROOT]);
        assert_eq!(certificate.path[2], step(PATH_ROOT_SUBJECT, None));
        assert_eq!(certificate.anchor, PathAnchor::Imported);
        // A root that is both is named as the account's.
        let both = read(&[PATH_INTERMEDIATE], &[PATH_ROOT], &[PATH_ROOT]);
        assert_eq!(both.anchor, PathAnchor::Imported);
    }

    #[test]
    fn of_two_valid_paths_the_one_shown_names_its_own_root() {
        // Each intermediate leads to one root alone.
        let cross = read(&[CROSS_INTERMEDIATE], &[CROSS_ROOT], &[PATH_ROOT]);
        assert_eq!(cross.path[2], step(CROSS_ROOT_SUBJECT, None));
        assert_eq!(cross.anchor, PathAnchor::Bundled);
        let path = read(&[PATH_INTERMEDIATE], &[CROSS_ROOT], &[PATH_ROOT]);
        assert_eq!(path.path[2], step(PATH_ROOT_SUBJECT, None));
        assert_eq!(path.anchor, PathAnchor::Imported);
        // Sent both, whichever path WebPKI takes, the root shown and what
        // it's called agree.
        for intermediates in [
            [PATH_INTERMEDIATE, CROSS_INTERMEDIATE],
            [CROSS_INTERMEDIATE, PATH_INTERMEDIATE],
        ] {
            for (bundled, imported) in [(CROSS_ROOT, PATH_ROOT), (PATH_ROOT, CROSS_ROOT)] {
                let certificate = read(&intermediates, &[bundled], &[imported]);
                let root = &certificate.path[2];
                let expected = if root.subject == PATH_ROOT_SUBJECT {
                    (bundled == PATH_ROOT).then_some(PathAnchor::Bundled)
                } else {
                    assert_eq!(root.subject, CROSS_ROOT_SUBJECT);
                    (bundled == CROSS_ROOT).then_some(PathAnchor::Bundled)
                };
                assert_eq!(certificate.anchor, expected.unwrap_or(PathAnchor::Imported));
            }
        }
    }

    #[test]
    fn an_imported_ca_presented_as_the_servers_own_is_shown_alone() {
        let bridge = der(PROTON_BRIDGE);
        let bundled: Vec<_> = webpki_roots::TLS_SERVER_ROOTS.to_vec();
        let certificate = PresentedCertificate::read_with(
            &bridge,
            &[],
            &bundled,
            std::slice::from_ref(&bridge),
            now(),
        );
        assert_eq!(certificate.path, [step("127.0.0.1", None)]);
        assert_eq!(certificate.anchor, PathAnchor::Imported);
        // Not imported, it has no path.
        let certificate = PresentedCertificate::read_with(&bridge, &[], &bundled, &[], now());
        assert_eq!(certificate.anchor, PathAnchor::NotFound);
    }

    #[test]
    fn an_imported_certificate_presented_for_other_names_is_shown_alone() {
        let own = der(SELF_SIGNED);
        let error = verify(
            &verifier_with(SELF_SIGNED, &[]),
            &own,
            "imap.school.example",
            now(),
        )
        .unwrap_err();
        let certificate = mismatch(error).certificate;
        assert_eq!(certificate.path, [step("localhost", None)]);
        assert_eq!(certificate.anchor, PathAnchor::Imported);
    }

    #[test]
    fn the_path_shown_is_the_one_verified() {
        let verified = [
            step(
                "localhost",
                Some("Flectar Test Intermediate CA (Flectar Test)"),
            ),
            step(
                "Flectar Test Intermediate CA (Flectar Test)",
                Some("Flectar Test Path Root (Flectar Test)"),
            ),
            step("Flectar Test Path Root (Flectar Test)", None),
        ];
        let certificate = shown_path(&[PATH_INTERMEDIATE], PATH_ROOT);
        assert_eq!(certificate.path, verified);
        assert_eq!(certificate.anchor, PathAnchor::Imported);
        // A certificate the server sent that isn't on the path isn't shown,
        // nor is one that takes the intermediate's subject with another key.
        assert_eq!(
            shown_path(&[SELF_SIGNED, PATH_IMPOSTOR, PATH_INTERMEDIATE], PATH_ROOT).path,
            verified
        );
    }

    #[test]
    fn a_path_the_app_cant_rebuild_shows_the_certificate_alone() {
        let certificate = shown_path(&[PATH_INTERMEDIATE], "");
        assert_eq!(
            certificate.path,
            [step(
                "localhost",
                Some("Flectar Test Intermediate CA (Flectar Test)")
            )]
        );
        assert_eq!(certificate.anchor, PathAnchor::NotFound);
    }

    #[test]
    fn an_exception_from_any_certificate_is_valid() {
        let presented = PresentedCertificate {
            sha256: "a".repeat(64),
            names: (0..200)
                .map(|index| format!("host{index}.example"))
                .collect(),
            organization: Some("Ö".repeat(1000)),
            issuer: "é".repeat(1000),
            not_before: None,
            not_after: None,
            path: Vec::new(),
            anchor: PathAnchor::NotFound,
        };
        let exception = presented.exception("imap.school.example", 993);
        validate(std::slice::from_ref(&exception)).unwrap();
        assert_eq!(exception.names.len(), MOST_NAMES);
        assert_eq!(exception.names[63], "host63.example");
        assert_eq!(exception.issuer, "é".repeat(MOST_TEXT / 2));
        assert_eq!(exception.organization, Some("Ö".repeat(MOST_TEXT / 2)));
        assert_eq!(
            shortened(&format!("a{}", "é".repeat(600))).len(),
            MOST_TEXT - 1
        );
    }

    #[test]
    fn a_certificate_for_the_server_needs_no_exception() {
        let leaf = der(LEAF);
        verify(&verifier_accepting(&[]), &leaf, "localhost", now()).unwrap();
        let other = der(SELF_SIGNED);
        verify(&verifier_accepting(&[&other]), &leaf, "localhost", now()).unwrap();
    }

    fn exception(host: &str, port: u16, sha256: &str) -> CertificateException {
        CertificateException {
            host: host.into(),
            port,
            sha256: sha256.into(),
            names: vec!["*.provider.example".into()],
            organization: None,
            issuer: "Provider CA".into(),
            not_after: None,
        }
    }

    #[test]
    fn exceptions_apply_to_their_host_and_port() {
        let leaf = sha256(der(LEAF).as_ref());
        let exceptions = [
            exception("IMAP.School.example", 993, &leaf),
            exception("smtp.school.example", 465, &"0".repeat(64)),
        ];
        assert_eq!(
            accepted(&exceptions, "imap.school.example", 993),
            [digest(&leaf).unwrap()]
        );
        assert!(accepted(&exceptions, "imap.school.example", 143).is_empty());
        assert!(accepted(&exceptions, "mail.school.example", 993).is_empty());
    }

    #[test]
    fn exceptions_are_kept_for_the_accounts_servers() {
        let digest = "a".repeat(64);
        let mut exceptions = vec![
            exception("imap.school.example", 993, &digest),
            exception("smtp.school.example", 465, &digest),
            exception("old.school.example", 993, &digest),
        ];
        retain_for_servers(
            &mut exceptions,
            &[("imap.school.example", 993), ("smtp.school.example", 587)],
        );
        assert_eq!(exceptions, [exception("imap.school.example", 993, &digest)]);
        retain_for_servers(&mut exceptions, &[("", 993)]);
        assert!(exceptions.is_empty());
    }

    #[test]
    fn invalid_exceptions_are_refused() {
        let good = exception("imap.school.example", 993, &"a".repeat(64));
        validate(std::slice::from_ref(&good)).unwrap();
        for bad in [
            CertificateException {
                sha256: "A".repeat(64),
                ..good.clone()
            },
            CertificateException {
                sha256: "a".repeat(40),
                ..good.clone()
            },
            CertificateException {
                port: 0,
                ..good.clone()
            },
            CertificateException {
                host: String::new(),
                ..good.clone()
            },
        ] {
            assert!(validate(&[bad]).is_err());
        }
        assert!(validate(&vec![good; MOST_EXCEPTIONS + 1]).is_err());
    }

    #[test]
    fn a_wildcard_certificate_is_checked_for_a_name_it_covers() {
        assert_eq!(
            name_covered(&["*.icoremail.net", "icoremail.net"]).as_deref(),
            Some("icoremail.net")
        );
        assert_eq!(
            name_covered(&["*.icoremail.net"]).as_deref(),
            Some("name.icoremail.net")
        );
        assert_eq!(name_covered(&[]), None);
    }

    #[test]
    fn fingerprints_show_as_viewers_show_them() {
        assert_eq!(fingerprint("0a1b2c"), "0A:1B:2C");
    }

    #[test]
    fn utc_times_before_1950_are_read_as_this_century() {
        // UTCTime 491231235959Z is 2049, and 500101000000Z is 1950.
        let time_of = |text: &str| {
            let mut element = vec![0x17, text.len() as u8];
            element.extend_from_slice(text.as_bytes());
            time(&element).unwrap().0.unwrap()
        };
        assert_eq!(time_of("491231235959Z"), 2_524_607_999);
        assert_eq!(time_of("500101000000Z"), -631_152_000);
    }

    /// A DER element of `tag` holding `contents`.
    fn tlv(tag: u8, contents: &[u8]) -> Vec<u8> {
        let mut element = vec![tag];
        if contents.len() < 0x80 {
            element.push(contents.len() as u8);
        } else {
            let length = (contents.len() as u32).to_be_bytes();
            let zeros = length.iter().take_while(|byte| **byte == 0).count();
            element.push(0x80 | (4 - zeros) as u8);
            element.extend_from_slice(&length[zeros..]);
        }
        element.extend_from_slice(contents);
        element
    }

    /// A distinguished name of UTF8String `attributes`.
    fn distinguished(attributes: &[(&[u8], &str)]) -> Vec<u8> {
        let mut name = Vec::new();
        for (oid, value) in attributes {
            let pair = [tlv(OID, oid), tlv(0x0c, value.as_bytes())].concat();
            name.extend(tlv(SET, &tlv(SEQUENCE, &pair)));
        }
        tlv(SEQUENCE, &name)
    }

    /// The start of a certificate: its TBS part, unsigned.
    fn unsigned(version: bool, issuer: &[u8], subject: &[u8]) -> Vec<u8> {
        let validity = [tlv(0x17, b"260101000000Z"), tlv(0x18, b"20500101000000Z")].concat();
        let mut tbs = Vec::new();
        if version {
            tbs.extend(tlv(VERSION, &tlv(0x02, &[2])));
        }
        tbs.extend(tlv(0x02, &[1]));
        tbs.extend(tlv(SEQUENCE, &tlv(OID, &[0x2a])));
        tbs.extend_from_slice(issuer);
        tbs.extend(tlv(SEQUENCE, &validity));
        tbs.extend_from_slice(subject);
        tlv(SEQUENCE, &tlv(SEQUENCE, &tbs))
    }

    #[test]
    fn damaged_certificates_never_panic() {
        let leaf = der(LEAF).to_vec();
        assert!(Summary::read(&leaf).is_some());
        for end in 0..leaf.len() {
            let _ = Summary::read(&leaf[..end]);
        }
        for index in 0..leaf.len() {
            for flip in [0x01, 0x80, 0xff] {
                let mut damaged = leaf.clone();
                damaged[index] ^= flip;
                let _ = Summary::read(&damaged);
            }
        }
    }

    #[test]
    fn elements_that_cant_be_read_are_refused() {
        // Five length bytes, a length past the input, and a tag number
        // above 30.
        assert_eq!(element(&[0x30, 0x85, 0, 0, 0, 0, 1, 0]), None);
        assert_eq!(element(&[0x30, 0x05, 1, 2]), None);
        assert_eq!(element(&[0x1f, 0x01, 0]), None);
        assert_eq!(element(&[0x30, 0x80]), None);
        assert_eq!(
            element(&[0x30, 0x81, 0x01, 7]),
            Some((0x30, &[7][..], &[][..]))
        );
    }

    #[test]
    fn text_that_could_mislead_is_left_out() {
        assert_eq!(text(0x1e, &[0, 0x41]).as_deref(), Some("A"));
        // An odd-length BMPString, and an unpaired surrogate.
        assert_eq!(text(0x1e, &[0, 0x41, 0]), None);
        assert_eq!(text(0x1e, &[0xd8, 0]), None);
        assert_eq!(text(0x0c, &[0xff, 0xfe]), None);
        assert_eq!(text(0x14, &[0xe9]).as_deref(), Some("é"));
        assert_eq!(text(0x0c, b"Provider Ltd").as_deref(), Some("Provider Ltd"));
        for misleading in [
            "a\u{7}b",
            "a\u{202E}b",
            "a\u{2067}b",
            "a\u{200B}b",
            "\u{FEFF}ab",
        ] {
            assert_eq!(text(0x0c, misleading.as_bytes()), None, "{misleading:?}");
        }
        let subject = distinguished(&[(ORGANIZATION, "Bank\u{202E}moc.liame")]);
        let read = Summary::read(&unsigned(true, &distinguished(&[]), &subject)).unwrap();
        assert_eq!(read.organization, None);
    }

    #[test]
    fn certificates_are_read_without_a_version_or_names() {
        let issuer = distinguished(&[(COMMON_NAME, "Issuer CA"), (ORGANIZATION, "Issuer Org")]);
        let read = Summary::read(&unsigned(false, &issuer, &distinguished(&[]))).unwrap();
        assert_eq!(read.issuer, "Issuer CA (Issuer Org)");
        assert_eq!(read.subject, "");
        assert_eq!(read.organization, None);
        // UTCTime 2026-01-01, and GeneralizedTime 2050-01-01.
        assert_eq!(read.not_before, Some(1_767_225_600));
        assert_eq!(read.not_after, Some(2_524_608_000));
        let subject = distinguished(&[(ORGANIZATION, "Provider Ltd")]);
        let read = Summary::read(&unsigned(true, &distinguished(&[]), &subject)).unwrap();
        assert_eq!(read.subject, "Provider Ltd");
        assert_eq!(read.organization.as_deref(), Some("Provider Ltd"));
        assert_eq!(read.issuer, "");
    }
}
