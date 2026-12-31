//! TLS trust for every connection the app makes, mail protocols and HTTP:
//! the operating system's certificate verifier, certificates a user imported
//! for one account, the certificates a user accepted for one of its servers
//! despite their names, and the development switch that disables
//! verification.

use crate::error::{CoreError, Result};
use crate::models::{CertificateException, DheServer};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    AlertDescription, CertificateError, DigitallySignedStruct, PeerIncompatible, SignatureScheme,
};
use std::sync::{Arc, LazyLock};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Test escape hatch: FLECTAR_MAIL_TLS_INSECURE=1 disables certificate
/// verification (e.g. a self-signed Dovecot in an end-to-end test). Release
/// builds ignore it, so nothing in the environment can turn the checks off
/// for real accounts; those trust a server's own certificate per account.
pub fn insecure() -> bool {
    cfg!(debug_assertions)
        && std::env::var("FLECTAR_MAIL_TLS_INSECURE").is_ok_and(|value| value == "1")
}

/// The crypto provider of every mail connection. Several rustls backends can
/// be enabled through the dependency graph, so name one explicitly.
fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Arc::new(rustls::crypto::ring::default_provider())
    });
    PROVIDER.clone()
}

mod exceptions;
pub use exceptions::{
    CertificateMismatch, NameMismatch, PathAnchor, PathCertificate, PresentedCertificate,
    fingerprint, name_mismatch, retain_for_servers, validate as validate_exceptions,
};

mod dhe;
mod ffdhe;
pub use dhe::{
    KeyExchangeFailure, KeyExchangeMismatch, check as check_key_exchange,
    failure as key_exchange_failure, probe as probe_key_exchange,
    retain_for_servers as retain_dhe_servers, validate as validate_dhe_servers,
};

#[cfg(windows)]
mod windows;

#[cfg(any(platform_trust, test))]
mod platform;
#[cfg(platform_trust)]
pub use platform::{PlatformTrust, PlatformTrustError, use_platform_trust};

/// The operating system's certificate verifier, which checks certificates the
/// way the system's own mail and browser apps do: Security.framework and the
/// Keychain on Apple platforms, the CryptoAPI chain engine on Windows, the
/// system CA bundle elsewhere, and on Android the TrustManager, through the
/// checks the platform layer installs (`use_platform_trust`). Certificates
/// installed by an administrator, a company network or antivirus software
/// that inspects encrypted connections are trusted as they are by those apps.
/// Built once, because on Linux it reads the CA bundle from disk.
fn system_verifier() -> Arc<dyn ServerCertVerifier> {
    static VERIFIER: LazyLock<Arc<dyn ServerCertVerifier>> = LazyLock::new(|| {
        let verifier = os_verifier();
        if std::env::var_os("FLECTAR_TEST_LOCALHOST_CERT").is_some() {
            Arc::new(AsLocalhost(verifier))
        } else {
            verifier
        }
    });
    VERIFIER.clone()
}

/// For measurements only, never for a release: takes a trusted certificate for
/// localhost from every server, and no other one.
#[derive(Debug)]
struct AsLocalhost(Arc<dyn ServerCertVerifier>);

impl ServerCertVerifier for AsLocalhost {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let name = ServerName::try_from("localhost").expect("a valid name");
        self.0
            .verify_server_cert(end_entity, intermediates, &name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

#[cfg(not(platform_trust))]
fn os_verifier() -> Arc<dyn ServerCertVerifier> {
    match rustls_platform_verifier::Verifier::new(provider()) {
        #[cfg(windows)]
        Ok(verifier) => Arc::new(windows::WindowsVerifier::new(verifier)),
        #[cfg(not(windows))]
        Ok(verifier) => Arc::new(verifier),
        Err(error) => {
            // Only a system CA bundle can be missing, on a minimal Linux
            // install without ca-certificates. Mozilla's roots keep public
            // mail servers reachable there.
            tracing::warn!(%error, "no system certificate store; trusting the bundled Mozilla roots");
            bundled_verifier()
        }
    }
}

#[cfg(platform_trust)]
fn os_verifier() -> Arc<dyn ServerCertVerifier> {
    platform::installed(provider())
}

/// A verifier that trusts Mozilla's root program as bundled with the app.
#[cfg(not(platform_trust))]
fn bundled_verifier() -> Arc<dyn ServerCertVerifier> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .expect("the bundled root store is not empty")
}

#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// An account with imported certificates trusts chains that end at one of
/// its imported certificates, and everything the system trusts. Imported chains are checked by WebPKI with the imported
/// certificates as the only roots, so expiry and server names are still
/// verified.
///
/// Proton Bridge presents a self-signed certificate marked as a CA, which
/// WebPKI refuses as an end-entity certificate. That one case is accepted when
/// the presented certificate is byte-for-byte an imported one: the exact match
/// supplies the endpoint identity, and the name is checked separately.
#[derive(Debug)]
struct AccountVerifier {
    system: Arc<dyn ServerCertVerifier>,
    imported_roots: Arc<WebPkiServerVerifier>,
    imported: Vec<CertificateDer<'static>>,
}

impl AccountVerifier {
    fn is_ca_used_as_end_entity(error: &rustls::Error) -> bool {
        let rustls::Error::InvalidCertificate(CertificateError::Other(other)) = error else {
            return false;
        };
        other
            .0
            .downcast_ref::<webpki::Error>()
            .is_some_and(|error| matches!(error, webpki::Error::CaUsedAsEndEntity))
    }
}

impl ServerCertVerifier for AccountVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let imported_error = match self.imported_roots.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => return Ok(verified),
            Err(error)
                if Self::is_ca_used_as_end_entity(&error)
                    && self
                        .imported
                        .iter()
                        .any(|certificate| certificate.as_ref() == end_entity.as_ref()) =>
            {
                // WebPKI checked validity before reporting CaUsedAsEndEntity.
                // Check the name separately because chain validation failed
                // before the standard verifier reached its name check. rustls
                // verifies proof of possession in verify_tls{12,13}_signature.
                let certificate = rustls::server::ParsedCertificate::try_from(end_entity)?;
                rustls::client::verify_server_name(&certificate, server_name)?;
                return Ok(ServerCertVerified::assertion());
            }
            Err(error) => error,
        };
        self.system
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            .map_err(|system_error| match imported_error {
                // No imported certificate is part of this chain, so the
                // system's finding is the relevant one.
                rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => system_error,
                // The chain ends at an imported certificate but fails another
                // check, such as expiry or the server name.
                imported_error => imported_error,
            })
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.imported_roots
            .verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.imported_roots
            .verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.imported_roots.supported_verify_schemes()
    }
}

fn client_config(verifier: Arc<dyn ServerCertVerifier>) -> rustls::ClientConfig {
    rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        // ring implements both TLS 1.2 and TLS 1.3.
        .expect("the TLS provider supports the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth()
}

/// Which key exchanges a connection offers (#721).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyExchanges {
    /// ECDHE alone, as rustls offers it.
    Standard,
    /// ECDHE first, then DHE with the groups checked in advance, for a
    /// server the account allows DHE.
    WithDhe,
    /// Only DHE with those groups, in TLS 1.2, to find out whether a server
    /// offers it (`dhe::probe`).
    OnlyDhe,
}

fn key_exchanges(dhe_servers: &[DheServer], host: &str, port: u16) -> KeyExchanges {
    if dhe::probing(host, port) {
        KeyExchanges::OnlyDhe
    } else if dhe::allowed(dhe_servers, host, port) {
        KeyExchanges::WithDhe
    } else {
        KeyExchanges::Standard
    }
}

/// `client_config` offering `key_exchanges`.
fn key_exchange_config(
    verifier: Arc<dyn ServerCertVerifier>,
    key_exchanges: KeyExchanges,
) -> rustls::ClientConfig {
    let (provider, versions): (_, &[&'static rustls::SupportedProtocolVersion]) =
        match key_exchanges {
            KeyExchanges::Standard => return client_config(verifier),
            KeyExchanges::WithDhe => (ffdhe::with_dhe(&provider()), rustls::DEFAULT_VERSIONS),
            KeyExchanges::OnlyDhe => (ffdhe::only_dhe(&provider()), &[&rustls::version::TLS12]),
        };
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)
        .expect("the TLS provider supports these protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    // A server allowed DHE may send no extended master secret (RFC 7627),
    // and without it a resumed TLS 1.2 session can be one an attacker set
    // up with both ends (the triple handshake attack), so every connection
    // makes a full handshake. Tls12Resumption::Disabled alone would only
    // stop tickets: a stored session would still resume by its session ID.
    // So no session is kept at all.
    config.resumption = rustls::client::Resumption::disabled();
    config
}

/// TLS for the app's HTTP clients, with the certificate checks of mail
/// connections. reqwest takes a preconfigured config as it is, so the
/// HTTP/2 and HTTP/1.1 it offers in its own configs are offered here.
pub(crate) fn http_config() -> rustls::ClientConfig {
    let mut config = client_config(system_verifier());
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    config
}

/// The start of every HTTP client of the app: reqwest's builder with these
/// certificate checks (`http_config`). On Android only these checks work,
/// so clippy.toml rejects reqwest's own constructors everywhere else.
///
/// Responses come as servers send them. Only a client that asks for gzip,
/// such as the Gmail API's, gets compressed ones, because reqwest asks for
/// gzip on byte-range requests too and then can't decode the part it gets.
/// It also unpacks a .gz file that a server labels as compressed in transit,
/// and a decoded response loses its Content-Length.
#[allow(clippy::disallowed_methods)]
pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .tls_backend_preconfigured(http_config())
        .no_gzip()
}

/// The system's verifier, or none with the development switch.
fn default_verifier() -> Arc<dyn ServerCertVerifier> {
    if insecure() {
        tracing::warn!("FLECTAR_MAIL_TLS_INSECURE=1: TLS certificate verification is DISABLED");
        Arc::new(NoVerify(provider()))
    } else {
        system_verifier()
    }
}

fn system_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: LazyLock<Arc<rustls::ClientConfig>> =
        LazyLock::new(|| Arc::new(client_config(default_verifier())));
    CONFIG.clone()
}

/// `system_config` for mail servers, whose name mismatches carry the
/// certificate. Kept, like it, for every connection, so that they resume
/// TLS sessions.
fn mail_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
        Arc::new(client_config(exceptions::verifier(
            default_verifier(),
            Vec::new(),
            Vec::new(),
        )))
    });
    CONFIG.clone()
}

/// Parse a bounded PEM bundle and reject private keys or non-certificate data.
pub fn trusted_certificates(pem: &str) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>> {
    use rustls::pki_types::pem::PemObject;
    if pem.is_empty() {
        return Ok(Vec::new());
    }
    if pem.len() > 256 * 1024 || pem.contains("PRIVATE KEY") {
        return Err(CoreError::Tls(
            "Import a public PEM certificate, not a private key (maximum 256 KiB).".into(),
        ));
    }
    let certificates = rustls::pki_types::CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| CoreError::Tls("The imported file is not a valid PEM certificate.".into()))?;
    if certificates.is_empty() {
        return Err(CoreError::Tls(
            "No certificates found in the PEM file.".into(),
        ));
    }
    let mut roots = rustls::RootCertStore::empty();
    for cert in &certificates {
        roots
            .add(cert.clone())
            .map_err(|_| CoreError::Tls("The imported certificate is invalid.".into()))?;
    }
    Ok(certificates)
}

/// The TLS client of an account's mail server at `host` and `port`: the
/// operating system's trust, plus any certificates the user imported for
/// this account, plus the certificates its `exceptions` accept for this
/// server despite their names (#891). DHE key exchange comes after the
/// others when `dhe_servers` allow it for this server (#721), and alone
/// inside a probe of it (`probe_key_exchange`).
pub fn connector(
    pem: &str,
    exceptions: &[CertificateException],
    dhe_servers: &[DheServer],
    host: &str,
    port: u16,
) -> Result<TlsConnector> {
    let accepted = exceptions::accepted(exceptions, host, port);
    let key_exchanges = key_exchanges(dhe_servers, host, port);
    if pem.is_empty() && accepted.is_empty() && key_exchanges == KeyExchanges::Standard {
        return Ok(TlsConnector::from(mail_config()));
    }
    let verifier = if pem.is_empty() {
        default_verifier()
    } else {
        account_verifier(pem)?
    };
    Ok(TlsConnector::from(Arc::new(key_exchange_config(
        exceptions::verifier(verifier, accepted, trusted_certificates(pem)?),
        key_exchanges,
    ))))
}

/// `connector` for an account's own HTTPS connections, offering only
/// HTTP/1.1. Exchange's NTLM sign-in holds for a connection, which Windows
/// servers support over HTTP/1.1 and not HTTP/2.
pub fn http1_connector(pem: &str) -> Result<TlsConnector> {
    let mut config = Arc::unwrap_or_clone(account_config(pem)?);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

fn account_config(pem: &str) -> Result<Arc<rustls::ClientConfig>> {
    if pem.is_empty() {
        return Ok(system_config());
    }
    Ok(Arc::new(client_config(account_verifier(pem)?)))
}

/// The verifier of an account with imported certificates, `pem`.
fn account_verifier(pem: &str) -> Result<Arc<dyn ServerCertVerifier>> {
    let imported = trusted_certificates(pem)?;
    let mut roots = rustls::RootCertStore::empty();
    for cert in &imported {
        roots
            .add(cert.clone())
            .map_err(|e| CoreError::Tls(e.to_string()))?;
    }
    let imported_roots = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .map_err(|e| CoreError::Tls(e.to_string()))?;
    Ok(Arc::new(AccountVerifier {
        system: system_verifier(),
        imported_roots,
        imported,
    }))
}

/// What the user can do about a failed handshake, for the end of an error
/// message.
pub fn handshake_advice(error: &std::io::Error) -> &'static str {
    certificate_or_version_advice(error).unwrap_or("Check SSL/TLS versus STARTTLS for this port.")
}

/// Whether an HTTPS request failed in its TLS handshake, such as over a
/// certificate this device doesn't trust, which an HTTP client also counts
/// as a failure to connect. The server was reached, so it isn't a matter of
/// the connection.
pub fn is_handshake_failure(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if error.is::<rustls::Error>() {
            return true;
        }
        // tokio-rustls puts its error in an `io::Error`, which the client
        // may wrap in another, and an `io::Error`'s `source` skips the
        // error it holds.
        cause = match error.downcast_ref::<std::io::Error>() {
            Some(io) => io
                .get_ref()
                .map(|inner| inner as &(dyn std::error::Error + 'static)),
            None => error.source(),
        };
    }
    false
}

/// An HTTPS request whose TLS handshake fails: the server answers it in
/// plain HTTP. No certificate is involved.
#[cfg(test)]
pub(crate) async fn failed_handshake() -> reqwest::Error {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut hello = [0; 512];
        let _ = stream.read(&mut hello).await;
        let _ = stream
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            .await;
    });
    let error = client_builder()
        .build()
        .unwrap()
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .unwrap_err();
    server.abort();
    error
}

/// `handshake_advice` for an HTTPS address, where STARTTLS doesn't apply.
pub fn https_handshake_advice(error: &std::io::Error) -> &'static str {
    certificate_or_version_advice(error)
        .unwrap_or("Check that the server address starts with https:// and names the right port.")
}

/// Advice about the server's certificate, or about the TLS versions and
/// cipher suites it offers, when the failure was about those.
fn certificate_or_version_advice(error: &std::io::Error) -> Option<&'static str> {
    let tls = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>());
    let advice = match tls {
        Some(rustls::Error::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
        )) => "Use the server name shown on its certificate.",
        Some(rustls::Error::InvalidCertificate(CertificateError::Other(other)))
            if other.0.is::<NameMismatch>() =>
        {
            "Use the server name shown on its certificate."
        }
        Some(rustls::Error::InvalidCertificate(
            CertificateError::Expired
            | CertificateError::ExpiredContext { .. }
            | CertificateError::NotValidYet
            | CertificateError::NotValidYetContext { .. },
        )) => {
            "The server certificate is outside its validity period. Check the date and time on this device."
        }
        Some(rustls::Error::InvalidCertificate(_)) => {
            "This device does not trust the server certificate. If antivirus or network security software inspects encrypted connections, trust its certificate on this device or import it for this account. For Proton Bridge, import its exported certificate."
        }
        // The server turned down every TLS version or cipher suite offered,
        // which Chromium reports as ERR_SSL_VERSION_OR_CIPHER_MISMATCH and NSS
        // as "no common encryption algorithm(s)". Servers that offer only TLS
        // 1.0/1.1 or the key exchanges RFC 10015 retired end up here.
        Some(
            rustls::Error::AlertReceived(
                AlertDescription::HandshakeFailure
                | AlertDescription::ProtocolVersion
                | AlertDescription::InsufficientSecurity,
            )
            | rustls::Error::PeerIncompatible(
                PeerIncompatible::ServerDoesNotSupportTls12Or13
                | PeerIncompatible::ServerTlsVersionIsDisabledByOurConfig,
            ),
        ) => {
            "The server and this app have no TLS version or cipher suite in common. Servers that offer only outdated encryption need an update from their administrator."
        }
        _ if dhe::failure(error).is_some() => {
            "Servers that offer only older encryption need an update from their administrator."
        }
        _ => return None,
    };
    Some(advice)
}

/// The error of a failed handshake with an account's `protocol` server at
/// `host` and `port`. A certificate issued for other names comes back as
/// such, so that the user can be offered to accept it for this server, and
/// so does a failed key exchange, so that a server offering only DHE can be
/// allowed it.
pub fn handshake_error(
    protocol: &'static str,
    host: &str,
    port: u16,
    error: &std::io::Error,
) -> CoreError {
    if let Some(mismatch) = name_mismatch(error) {
        return CoreError::CertificateNameMismatch(Box::new(CertificateMismatch {
            protocol,
            host: host.to_owned(),
            port,
            certificate: mismatch.certificate.clone(),
            changed: mismatch.changed,
        }));
    }
    match dhe::failure(error) {
        Some(failure) => CoreError::KeyExchange(Box::new(KeyExchangeMismatch {
            protocol,
            host: host.to_owned(),
            port,
            failure,
            detail: error.to_string(),
            asked: false,
        })),
        None => CoreError::Tls(format!(
            "{protocol} {host}:{port}: {error}. {}",
            handshake_advice(error)
        )),
    }
}

/// Complete a TLS handshake on `tcp`, verifying the certificate for `host`.
/// A probe's connection (`probe_key_exchange`) ends as soon as it succeeds,
/// with an error that says the server offers DHE, so nothing is sent over
/// it.
pub async fn handshake(
    connector: &TlsConnector,
    tcp: TcpStream,
    host: &str,
) -> std::io::Result<TlsStream<TcpStream>> {
    use tokio::io::AsyncWriteExt;
    let server_name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid server name: {host}"),
        )
    })?;
    let suites = &connector.config().crypto_provider().cipher_suites;
    let offers_dhe = suites.iter().any(|suite| ffdhe::is_dhe(*suite));
    let probe = suites.iter().all(|suite| ffdhe::is_dhe(*suite));
    let mut tls = match connector.connect(server_name, tcp).await {
        Ok(tls) => tls,
        // rustls reports a server's DHE group that isn't listed as an unoffered
        // group. An ECDHE curve the client didn't offer is reported the same
        // way, and is called older encryption here too: either way the
        // connection fails, and only the wording would differ.
        Err(error) if offers_dhe => return Err(dhe::unchecked_group(error, !probe)),
        Err(error) => return Err(error),
    };
    if probe {
        // A close_notify, so that the server doesn't log a failure.
        let _ = tls.shutdown().await;
        return Err(std::io::Error::other(dhe::DheOffered));
    }
    Ok(tls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(error: rustls::Error) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidData, error)
    }

    fn certificate(error: CertificateError) -> std::io::Error {
        failed(rustls::Error::InvalidCertificate(error))
    }

    /// Serve a certificate issued for localhost by a root only the test
    /// trusts on a local port, for as many connections as come.
    async fn serve_school() -> u16 {
        serve(include_str!(
            "../../tests/fixtures/tls/inspected-server.pem"
        ))
        .await
    }

    /// Serve `certificate` on a local port, for as many connections as come.
    async fn serve(certificate: &str) -> u16 {
        use rustls::pki_types::PrivateKeyDer;
        use rustls::pki_types::pem::PemObject;
        const KEY: &str = include_str!("../../tests/fixtures/tls/server-key.pem");
        let config = rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap()],
                PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap(),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let _ = acceptor.accept(tcp).await;
            }
        });
        port
    }

    /// Connect to the server on `port` as the account's IMAP server
    /// `imap.school.example` with `exceptions`.
    async fn connect_to_school(port: u16, exceptions: &[CertificateException]) -> Result<()> {
        const ROOT: &str = include_str!("../../tests/fixtures/tls/inspection-ca.pem");
        connect_with(ROOT, port, exceptions).await
    }

    /// `connect_to_school` for an account that imported `root`.
    async fn connect_with(
        root: &str,
        port: u16,
        exceptions: &[CertificateException],
    ) -> Result<()> {
        let host = "imap.school.example";
        let connector = connector(root, exceptions, &[], host, port)?;
        let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        handshake(&connector, tcp, host)
            .await
            .map(drop)
            .map_err(|error| handshake_error("IMAP", host, port, &error))
    }

    #[tokio::test]
    async fn an_exception_holds_for_its_port_alone() {
        let port = serve_school().await;
        let error = connect_to_school(port, &[]).await.unwrap_err();
        let CoreError::CertificateNameMismatch(mismatch) = error else {
            panic!("{error}");
        };
        let elsewhere = CertificateException {
            port: port.wrapping_add(1),
            ..mismatch.exception()
        };
        let error = connect_to_school(port, &[elsewhere]).await.unwrap_err();
        let CoreError::CertificateNameMismatch(mismatch) = &error else {
            panic!("{error}");
        };
        assert!(!mismatch.changed);
    }

    #[tokio::test]
    async fn a_certificate_for_a_wildcard_alone_can_be_accepted_for_a_server() {
        const ROOT: &str = include_str!("../../tests/fixtures/tls/path-root.pem");
        let port = serve(include_str!("../../tests/fixtures/tls/wildcard.pem")).await;
        let error = connect_with(ROOT, port, &[]).await.unwrap_err();
        let CoreError::CertificateNameMismatch(mismatch) = &error else {
            panic!("{error}");
        };
        assert_eq!(mismatch.certificate.names, ["*.provider.example"]);
        connect_with(ROOT, port, &[mismatch.exception()])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_certificate_for_other_names_can_be_accepted_for_its_server() {
        let port = serve_school().await;
        let error = connect_to_school(port, &[]).await.unwrap_err();
        let CoreError::CertificateNameMismatch(mismatch) = &error else {
            panic!("{error}");
        };
        assert_eq!(
            (mismatch.protocol, mismatch.host.as_str()),
            ("IMAP", "imap.school.example")
        );
        assert_eq!(mismatch.certificate.names, ["localhost"]);
        assert_eq!(error.code(), "tls");
        assert!(
            error.to_string().contains(
                "the server's certificate is issued for localhost, not imap.school.example"
            ),
            "{error}"
        );
        let accepted = mismatch.exception();
        assert_eq!(accepted.port, mismatch.port);
        connect_to_school(port, std::slice::from_ref(&accepted))
            .await
            .unwrap();
        // With another certificate accepted for this server, the server's
        // certificate changed, and the error says so.
        let replaced = CertificateException {
            sha256: "0".repeat(64),
            ..accepted
        };
        let error = connect_to_school(port, &[replaced]).await.unwrap_err();
        let CoreError::CertificateNameMismatch(mismatch) = &error else {
            panic!("{error}");
        };
        assert!(mismatch.changed);
        assert!(error.to_string().contains("certificate changed"), "{error}");
    }

    #[test]
    fn http_clients_offer_http2_and_http1_with_these_checks() {
        assert_eq!(
            http_config().alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
        client_builder().build().unwrap();
    }

    #[test]
    fn https_advice_leaves_starttls_out() {
        let plaintext = failed(rustls::Error::InvalidMessage(
            rustls::InvalidMessage::InvalidContentType,
        ));
        assert!(https_handshake_advice(&plaintext).contains("https://"));
        let untrusted = certificate(CertificateError::UnknownIssuer);
        assert_eq!(
            https_handshake_advice(&untrusted),
            handshake_advice(&untrusted)
        );
    }

    #[test]
    fn handshake_advice_matches_the_failure() {
        let advice = |error| handshake_advice(&error);
        assert!(advice(certificate(CertificateError::NotValidForName)).contains("server name"));
        assert!(advice(certificate(CertificateError::Expired)).contains("date and time"));
        assert!(advice(certificate(CertificateError::UnknownIssuer)).contains("antivirus"));
        // Platform verifiers report some trust failures, such as an untrusted
        // root on Apple platforms, as other certificate errors.
        let untrusted = CertificateError::Other(rustls::OtherError(Arc::new(
            std::io::Error::other("root certificate is not trusted"),
        )));
        assert!(advice(certificate(untrusted)).contains("antivirus"));
        // A plaintext reply to the TLS hello usually means the port expects
        // STARTTLS, or no TLS at all.
        let plaintext = failed(rustls::Error::InvalidMessage(
            rustls::InvalidMessage::InvalidContentType,
        ));
        assert!(advice(plaintext).contains("STARTTLS"));
        let closed = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "tls handshake eof");
        assert!(advice(closed).contains("STARTTLS"));
        // What rustls reports for a server offering only TLS 1.2 DHE/RSA key
        // exchange or no shared curve (handshake_failure), or only TLS 1.0
        // (protocol_version), as measured against OpenSSL servers.
        for mismatch in [
            rustls::Error::AlertReceived(AlertDescription::HandshakeFailure),
            rustls::Error::AlertReceived(AlertDescription::ProtocolVersion),
            rustls::Error::PeerIncompatible(PeerIncompatible::ServerDoesNotSupportTls12Or13),
        ] {
            assert!(advice(failed(mismatch)).contains("no TLS version or cipher suite in common"));
        }
    }
}
