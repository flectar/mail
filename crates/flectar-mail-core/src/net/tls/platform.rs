//! Server certificates judged by the operating system through the platform
//! layer (`platform_trust`). On Android that is the TrustManager, which
//! follows the app's network security config and fetches nothing online.

use super::exceptions::{OID, SEQUENCE, element, expect};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, ExtendedKeyPurpose, SignatureScheme};
use std::sync::{Arc, OnceLock};

/// Checks a server's certificate chain against the operating system's trust
/// store, as the system's own HTTPS connections do. Only the chain is the
/// platform's to judge. The server name and the handshake signatures are
/// checked here, as for every other verifier, and so is the purpose of the
/// server's certificate, which not every platform checks.
pub trait PlatformTrust: Send + Sync + std::fmt::Debug {
    /// Check `chain`, the server's certificate followed by the intermediates
    /// it sent, all DER, for a connection to `host`, a DNS name or an IP
    /// address. `ocsp` holds the OCSP response the server stapled, if any.
    fn check(
        &self,
        chain: &[&[u8]],
        host: &str,
        ocsp: Option<&[u8]>,
    ) -> std::result::Result<(), PlatformTrustError>;
}

/// Why the platform refused a certificate chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformTrustError {
    /// A certificate's validity period has ended.
    Expired,
    /// A certificate's validity period hasn't started.
    NotValidYet,
    /// The server's certificate was revoked, as its stapled OCSP response says.
    Revoked,
    /// The chain doesn't lead to a trusted root, or breaks another of the
    /// platform's rules, in the platform's own words.
    Untrusted(String),
    /// A certificate isn't valid DER.
    BadEncoding,
    /// The platform's checker couldn't run.
    Unavailable(String),
}

/// The platform's reason for refusing a chain, kept in the TLS error so that
/// logs and error messages show it.
#[derive(Debug)]
struct PlatformRefusal(String);

impl std::fmt::Display for PlatformRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PlatformRefusal {}

/// The platform layer's certificate checks, once it has installed them.
static PLATFORM_TRUST: OnceLock<Arc<dyn PlatformTrust>> = OnceLock::new();

/// Check server certificates with `trust` on every TLS connection, mail
/// protocols and HTTP alike. The platform layer calls this at startup, before
/// the first connection; connections fail until it has. On Android,
/// rustls-platform-verifier asks the system for an online revocation check,
/// which needs a revocation list fetched over plain HTTP when a certificate
/// names no OCSP responder, as Let's Encrypt's and Google's no longer do.
/// Android refuses plain HTTP, and the certificate is reported as revoked.
/// Later calls change nothing.
#[cfg(platform_trust)]
pub fn use_platform_trust(trust: Arc<dyn PlatformTrust>) {
    let _ = PLATFORM_TRUST.set(trust);
}

/// The verifier of the checks the platform layer installs.
#[cfg(platform_trust)]
pub(super) fn installed(provider: Arc<CryptoProvider>) -> Arc<dyn ServerCertVerifier> {
    Arc::new(PlatformVerifier {
        trust: None,
        provider,
    })
}

/// The rustls verifier around a [`PlatformTrust`]: the given one, or else
/// the one the platform layer installed, looked up at each handshake so that
/// clients made before it did use it too.
#[derive(Debug)]
struct PlatformVerifier {
    trust: Option<Arc<dyn PlatformTrust>>,
    provider: Arc<CryptoProvider>,
}

impl PlatformVerifier {
    fn trust(&self) -> std::result::Result<&dyn PlatformTrust, rustls::Error> {
        self.trust
            .as_ref()
            .or_else(|| PLATFORM_TRUST.get())
            .map(|trust| trust.as_ref())
            .ok_or_else(|| {
                rustls::Error::General("the system's certificate checks aren't set up".into())
            })
    }
}

impl ServerCertVerifier for PlatformVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        // The platform checks validity periods against its own clock.
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let host = match server_name {
            ServerName::DnsName(name) => name.as_ref().to_owned(),
            ServerName::IpAddress(address) => std::net::IpAddr::from(*address).to_string(),
            _ => {
                return Err(rustls::Error::General(format!(
                    "unsupported server name {server_name:?}"
                )));
            }
        };
        let chain: Vec<&[u8]> = std::iter::once(end_entity.as_ref())
            .chain(intermediates.iter().map(|certificate| certificate.as_ref()))
            .collect();
        let ocsp = (!ocsp_response.is_empty()).then_some(ocsp_response);
        self.trust()?
            .check(&chain, &host, ocsp)
            .map_err(|refusal| match refusal {
                PlatformTrustError::Expired => {
                    rustls::Error::InvalidCertificate(CertificateError::Expired)
                }
                PlatformTrustError::NotValidYet => {
                    rustls::Error::InvalidCertificate(CertificateError::NotValidYet)
                }
                PlatformTrustError::Revoked => {
                    rustls::Error::InvalidCertificate(CertificateError::Revoked)
                }
                PlatformTrustError::BadEncoding => {
                    rustls::Error::InvalidCertificate(CertificateError::BadEncoding)
                }
                PlatformTrustError::Untrusted(reason) => rustls::Error::InvalidCertificate(
                    CertificateError::Other(rustls::OtherError(Arc::new(PlatformRefusal(reason)))),
                ),
                PlatformTrustError::Unavailable(reason) => rustls::Error::General(format!(
                    "the system could not check the certificate: {reason}"
                )),
            })?;
        // The platform judged the chain. OpenHarmony's NetStack doesn't look
        // at what the certificate is for, so the purpose is checked here as
        // Android's TrustManager and WebPKI check it, and the name as rustls
        // checks it for any verifier.
        let certificate = rustls::server::ParsedCertificate::try_from(end_entity)?;
        check_purpose(end_entity)?;
        rustls::client::verify_server_name(&certificate, server_name)?;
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
            &self.provider.signature_verification_algorithms,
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
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A certificate's extensions, the `[3]` of its TBSCertificate, and the
/// tags that can follow an extension's OID.
const EXTENSIONS: u8 = 0xa3;
const BOOLEAN: u8 = 0x01;
const OCTET_STRING: u8 = 0x04;
/// id-ce-extKeyUsage (RFC 5280 4.2.1.12), and the purposes in it that
/// Android's TrustManager accepts for a server, as the contents of their
/// OIDs: id-kp-serverAuth, anyExtendedKeyUsage, and the Server Gated
/// Cryptography purposes of Netscape and Microsoft.
const EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const SERVER_PURPOSES: [&[u8]; 4] = [
    &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01],
    &[0x55, 0x1d, 0x25, 0x00],
    &[0x60, 0x86, 0x48, 0x01, 0x86, 0xf8, 0x42, 0x04, 0x01],
    &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x0a, 0x03, 0x03],
];
/// id-kp-clientAuth, which rustls names in its errors.
const CLIENT_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02];

/// What a certificate's extended key usage allows.
#[derive(Debug, PartialEq)]
enum Purposes<'a> {
    /// The certificate has no such extension, so its key may serve any
    /// purpose.
    Any,
    /// The purposes it lists, as the contents of their OIDs.
    Listed(Vec<&'a [u8]>),
}

/// The extended key usage of `der`, a certificate, or None when it doesn't
/// read.
fn purposes(der: &[u8]) -> Option<Purposes<'_>> {
    let (certificate, _) = expect(der, SEQUENCE)?;
    let (mut tbs, _) = expect(certificate, SEQUENCE)?;
    // The extensions come last, and nothing else in the TBSCertificate has
    // their tag.
    while !tbs.is_empty() {
        let (tag, contents, rest) = element(tbs)?;
        tbs = rest;
        if tag != EXTENSIONS {
            continue;
        }
        let (mut extensions, _) = expect(contents, SEQUENCE)?;
        while !extensions.is_empty() {
            let (extension, rest) = expect(extensions, SEQUENCE)?;
            extensions = rest;
            let (id, extension) = expect(extension, OID)?;
            if id != EXTENDED_KEY_USAGE {
                continue;
            }
            // The critical flag comes before the value when it's set.
            let (mut tag, mut value, rest) = element(extension)?;
            if tag == BOOLEAN {
                (tag, value, _) = element(rest)?;
            }
            if tag != OCTET_STRING {
                return None;
            }
            let (mut list, _) = expect(value, SEQUENCE)?;
            let mut listed = Vec::new();
            while !list.is_empty() {
                let (purpose, rest) = expect(list, OID)?;
                listed.push(purpose);
                list = rest;
            }
            return Some(Purposes::Listed(listed));
        }
    }
    Some(Purposes::Any)
}

/// Refuse a server's certificate whose extended key usage leaves servers out,
/// such as one issued for client authentication or for signing code or
/// email.
fn check_purpose(der: &[u8]) -> std::result::Result<(), rustls::Error> {
    match purposes(der) {
        Some(Purposes::Any) => Ok(()),
        Some(Purposes::Listed(listed)) => {
            if listed
                .iter()
                .any(|purpose| SERVER_PURPOSES.contains(purpose))
            {
                Ok(())
            } else {
                Err(CertificateError::InvalidPurposeContext {
                    required: ExtendedKeyPurpose::ServerAuth,
                    presented: listed.into_iter().map(key_purpose).collect(),
                }
                .into())
            }
        }
        None => Err(CertificateError::BadEncoding.into()),
    }
}

/// A purpose as rustls reports it: client authentication by name, any other
/// as the arcs of its OID.
fn key_purpose(oid: &[u8]) -> ExtendedKeyPurpose {
    if oid == CLIENT_AUTH {
        return ExtendedKeyPurpose::ClientAuth;
    }
    let mut arcs = Vec::new();
    let mut arc = 0usize;
    for byte in oid {
        arc = (arc << 7) | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            if arcs.is_empty() {
                // The first one holds the first two arcs (X.690 8.19.4).
                let first = (arc / 40).min(2);
                arcs.extend([first, arc - first * 40]);
            } else {
                arcs.push(arc);
            }
            arc = 0;
        }
    }
    ExtendedKeyPurpose::Other(arcs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::tls::{handshake_advice, provider, trusted_certificates};

    /// A platform that gives `answer` and remembers what it was asked.
    #[derive(Debug)]
    struct FakeTrust {
        answer: std::result::Result<(), PlatformTrustError>,
        asked: std::sync::Mutex<Vec<Question>>,
    }

    /// What the platform was asked to check.
    #[derive(Debug, PartialEq)]
    struct Question {
        chain: Vec<Vec<u8>>,
        host: String,
        ocsp: Option<Vec<u8>>,
    }

    impl PlatformTrust for FakeTrust {
        fn check(
            &self,
            chain: &[&[u8]],
            host: &str,
            ocsp: Option<&[u8]>,
        ) -> std::result::Result<(), PlatformTrustError> {
            self.asked.lock().unwrap().push(Question {
                chain: chain
                    .iter()
                    .map(|certificate| certificate.to_vec())
                    .collect(),
                host: host.to_owned(),
                ocsp: ocsp.map(<[u8]>::to_vec),
            });
            self.answer.clone()
        }
    }

    fn platform(
        answer: std::result::Result<(), PlatformTrustError>,
    ) -> (Arc<FakeTrust>, PlatformVerifier) {
        let trust = Arc::new(FakeTrust {
            answer,
            asked: Default::default(),
        });
        let verifier = PlatformVerifier {
            trust: Some(trust.clone()),
            provider: provider(),
        };
        (trust, verifier)
    }

    fn fixture(pem: &str) -> CertificateDer<'static> {
        trusted_certificates(pem).unwrap().remove(0)
    }

    const LOCALHOST: &str = include_str!("../../../tests/fixtures/tls/server.pem");
    const OTHER: &str = include_str!("../../../tests/fixtures/tls/wrong-host.pem");
    /// Certificates for localhost: one only for client authentication, and
    /// Proton Bridge's, for servers and clients.
    const FOR_CLIENTS: &str = include_str!("../../../tests/fixtures/tls/client-auth.pem");
    const PROTON_BRIDGE: &str = include_str!("../../../tests/fixtures/tls/proton-bridge.pem");

    fn verify(
        verifier: &PlatformVerifier,
        host: &str,
        ocsp: &[u8],
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        verifier.verify_server_cert(
            &fixture(LOCALHOST),
            &[fixture(OTHER)],
            &ServerName::try_from(host).unwrap(),
            ocsp,
            UnixTime::now(),
        )
    }

    #[test]
    fn the_platform_judges_the_chain_and_rustls_the_name() {
        let (trust, verifier) = platform(Ok(()));
        verify(&verifier, "localhost", &[]).unwrap();
        verify(&verifier, "127.0.0.1", b"stapled").unwrap();
        let wrong_name = verify(&verifier, "mail.example.com", &[]).unwrap_err();
        assert!(
            matches!(
                wrong_name,
                rustls::Error::InvalidCertificate(
                    CertificateError::NotValidForName
                        | CertificateError::NotValidForNameContext { .. }
                )
            ),
            "{wrong_name:?}"
        );
        let asked = trust.asked.lock().unwrap();
        let chain = vec![fixture(LOCALHOST).to_vec(), fixture(OTHER).to_vec()];
        assert_eq!(
            asked[0],
            Question {
                chain: chain.clone(),
                host: "localhost".into(),
                ocsp: None,
            }
        );
        assert_eq!(
            asked[1],
            Question {
                chain,
                host: "127.0.0.1".into(),
                ocsp: Some(b"stapled".to_vec()),
            }
        );
        assert_eq!(asked[2].host, "mail.example.com");
    }

    #[test]
    fn platform_refusals_become_certificate_errors() {
        let refused = |refusal| verify(&platform(Err(refusal)).1, "localhost", &[]).unwrap_err();
        assert_eq!(
            refused(PlatformTrustError::Expired),
            rustls::Error::InvalidCertificate(CertificateError::Expired)
        );
        assert_eq!(
            refused(PlatformTrustError::NotValidYet),
            rustls::Error::InvalidCertificate(CertificateError::NotValidYet)
        );
        assert_eq!(
            refused(PlatformTrustError::Revoked),
            rustls::Error::InvalidCertificate(CertificateError::Revoked)
        );
        assert_eq!(
            refused(PlatformTrustError::BadEncoding),
            rustls::Error::InvalidCertificate(CertificateError::BadEncoding)
        );
        // The platform's own reason stays in the error, and the advice is
        // the one for an untrusted certificate.
        let untrusted = refused(PlatformTrustError::Untrusted(
            "Trust anchor for certification path not found.".into(),
        ));
        assert!(matches!(
            untrusted,
            rustls::Error::InvalidCertificate(CertificateError::Other(_))
        ));
        assert!(
            untrusted
                .to_string()
                .contains("Trust anchor for certification path not found.")
        );
        let failed = std::io::Error::new(std::io::ErrorKind::InvalidData, untrusted);
        assert!(handshake_advice(&failed).contains("antivirus"));
        let unavailable = refused(PlatformTrustError::Unavailable("no Java".into()));
        assert!(matches!(&unavailable, rustls::Error::General(text) if text.contains("no Java")));
    }

    #[test]
    fn a_certificate_for_other_purposes_is_refused_although_the_platform_trusts_it() {
        let (_, verifier) = platform(Ok(()));
        let refused = verifier
            .verify_server_cert(
                &fixture(FOR_CLIENTS),
                &[],
                &ServerName::try_from("localhost").unwrap(),
                &[],
                UnixTime::now(),
            )
            .unwrap_err();
        assert_eq!(
            refused,
            rustls::Error::InvalidCertificate(CertificateError::InvalidPurposeContext {
                required: ExtendedKeyPurpose::ServerAuth,
                presented: vec![ExtendedKeyPurpose::ClientAuth],
            })
        );
        // The advice is the one for an untrusted certificate, not for a name.
        let failed = std::io::Error::new(std::io::ErrorKind::InvalidData, refused);
        assert!(handshake_advice(&failed).contains("does not trust"));
    }

    #[test]
    fn purposes_are_read_from_the_certificate() {
        let server = fixture(LOCALHOST);
        assert_eq!(purposes(&server), Some(Purposes::Any));
        let client = fixture(FOR_CLIENTS);
        assert_eq!(purposes(&client), Some(Purposes::Listed(vec![CLIENT_AUTH])));
        let bridge = fixture(PROTON_BRIDGE);
        assert_eq!(
            purposes(&bridge),
            Some(Purposes::Listed(vec![SERVER_PURPOSES[0], CLIENT_AUTH]))
        );
        check_purpose(&bridge).unwrap();
    }

    /// A DER element of `tag` holding `contents`, which are short.
    fn tlv(tag: u8, contents: &[u8]) -> Vec<u8> {
        let length = u8::try_from(contents.len())
            .ok()
            .filter(|length| *length < 0x80);
        [&[tag, length.expect("short contents")][..], contents].concat()
    }

    /// A certificate with nothing in its TBSCertificate but a version, a
    /// serial number and `extensions`, which is all `purposes` reads.
    fn outline(extensions: &[Vec<u8>]) -> Vec<u8> {
        let mut tbs = [tlv(0xa0, &tlv(0x02, &[2])), tlv(0x02, &[1])].concat();
        if !extensions.is_empty() {
            tbs.extend(tlv(EXTENSIONS, &tlv(SEQUENCE, &extensions.concat())));
        }
        tlv(SEQUENCE, &tlv(SEQUENCE, &tbs))
    }

    /// An extended key usage extension that lists `listed`.
    fn key_usage(critical: bool, listed: &[&[u8]]) -> Vec<u8> {
        let list: Vec<u8> = listed.iter().flat_map(|oid| tlv(OID, oid)).collect();
        let mut extension = tlv(OID, EXTENDED_KEY_USAGE);
        if critical {
            extension.extend(tlv(BOOLEAN, &[0xff]));
        }
        extension.extend(tlv(OCTET_STRING, &tlv(SEQUENCE, &list)));
        tlv(SEQUENCE, &extension)
    }

    #[test]
    fn a_server_certificate_lists_a_purpose_for_servers_or_none() {
        // basicConstraints, critical, of a certificate that isn't a CA.
        let constraints = tlv(
            SEQUENCE,
            &[
                tlv(OID, &[0x55, 0x1d, 0x13]),
                tlv(BOOLEAN, &[0xff]),
                tlv(OCTET_STRING, &tlv(SEQUENCE, &[])),
            ]
            .concat(),
        );
        assert_eq!(purposes(&outline(&[])), Some(Purposes::Any));
        assert_eq!(
            purposes(&outline(std::slice::from_ref(&constraints))),
            Some(Purposes::Any)
        );
        check_purpose(&outline(&[])).unwrap();
        for purpose in SERVER_PURPOSES {
            check_purpose(&outline(&[key_usage(true, &[purpose])])).unwrap();
            check_purpose(&outline(&[
                constraints.clone(),
                key_usage(false, &[CLIENT_AUTH, purpose]),
            ]))
            .unwrap();
        }
        // id-kp-emailProtection
        let email: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x04];
        assert_eq!(
            check_purpose(&outline(&[key_usage(false, &[CLIENT_AUTH, email])])),
            Err(rustls::Error::InvalidCertificate(
                CertificateError::InvalidPurposeContext {
                    required: ExtendedKeyPurpose::ServerAuth,
                    presented: vec![
                        ExtendedKeyPurpose::ClientAuth,
                        ExtendedKeyPurpose::Other(vec![1, 3, 6, 1, 5, 5, 7, 3, 4]),
                    ],
                }
            ))
        );
        // An extension that doesn't read refuses the certificate.
        let broken = tlv(
            SEQUENCE,
            &[
                tlv(OID, EXTENDED_KEY_USAGE),
                tlv(OCTET_STRING, &[SEQUENCE, 0x05, OID]),
            ]
            .concat(),
        );
        assert_eq!(
            check_purpose(&outline(&[broken])),
            Err(rustls::Error::InvalidCertificate(
                CertificateError::BadEncoding
            ))
        );
    }

    #[test]
    fn purposes_are_reported_by_their_arcs() {
        let arcs = |oid| match key_purpose(oid) {
            ExtendedKeyPurpose::Other(arcs) => arcs,
            named => panic!("{named:?}"),
        };
        assert_eq!(arcs(SERVER_PURPOSES[0]), [1, 3, 6, 1, 5, 5, 7, 3, 1]);
        assert_eq!(arcs(SERVER_PURPOSES[1]), [2, 5, 29, 37, 0]);
        assert_eq!(arcs(SERVER_PURPOSES[2]), [2, 16, 840, 1, 113_730, 4, 1]);
        assert_eq!(arcs(SERVER_PURPOSES[3]), [1, 3, 6, 1, 4, 1, 311, 10, 3, 3]);
        assert_eq!(arcs(EXTENDED_KEY_USAGE), [2, 5, 29, 37]);
        assert_eq!(key_purpose(CLIENT_AUTH), ExtendedKeyPurpose::ClientAuth);
    }

    #[test]
    fn nothing_is_trusted_before_the_platform_installs_its_checks() {
        let verifier = PlatformVerifier {
            trust: None,
            provider: provider(),
        };
        let refused = verify(&verifier, "localhost", &[]).unwrap_err();
        assert!(
            matches!(&refused, rustls::Error::General(text) if text.contains("aren't set up")),
            "{refused:?}"
        );
    }
}
