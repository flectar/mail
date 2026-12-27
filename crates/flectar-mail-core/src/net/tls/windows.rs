//! The system's checks on Windows, which let go of what they keep.

use super::*;
use rustls_platform_verifier::Verifier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long after a check the memory for the next ones stays. Most checks come
/// together, as the accounts connect, and later connections resume a session.
const KEEP: Duration = Duration::from_secs(60);

/// Checks certificates with Windows. That takes more than 2 MB, which Windows
/// would keep for good. Here it goes a minute after the check that needed it.
#[derive(Debug)]
pub(super) struct WindowsVerifier(Arc<Held>);

#[derive(Debug)]
struct Held {
    verifier: Verifier,
    /// Whether a task waits to let go of it.
    waiting: AtomicBool,
}

/// Lets go as the task ends, also when its runtime shuts down before.
struct LetGo(Arc<Held>);

impl Drop for LetGo {
    fn drop(&mut self) {
        // In this order: a check from here on starts a task of its own.
        self.0.waiting.store(false, Ordering::SeqCst);
        self.0.verifier.release_system_engine();
    }
}

impl WindowsVerifier {
    pub(super) fn new(verifier: Verifier) -> Self {
        Self(Arc::new(Held {
            verifier,
            waiting: AtomicBool::new(false),
        }))
    }

    /// After a check. Without a runtime it stays until a later check has one.
    fn let_go_later(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if !self.0.waiting.swap(true, Ordering::SeqCst) {
            let let_go = LetGo(Arc::clone(&self.0));
            runtime.spawn(async move {
                tokio::time::sleep(KEEP).await;
                drop(let_go);
            });
        }
    }
}

impl ServerCertVerifier for WindowsVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let verified = self.0.verifier.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        self.let_go_later();
        verified
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verifier.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verifier.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.verifier.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::pem::PemObject;

    /// Checks a certificate whose issuer Windows doesn't know.
    fn check(verifier: &WindowsVerifier) {
        let certificate = CertificateDer::from_pem_slice(include_bytes!(
            "../../../tests/fixtures/tls/path-server.pem"
        ))
        .unwrap();
        let name = ServerName::try_from("localhost").unwrap();
        let checked = verifier.verify_server_cert(&certificate, &[], &name, &[], UnixTime::now());
        assert!(matches!(checked, Err(rustls::Error::InvalidCertificate(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn the_memory_for_checks_goes_a_minute_after_one() {
        let verifier = WindowsVerifier::new(Verifier::new(provider()).unwrap());
        for _ in 0..2 {
            check(&verifier);
            check(&verifier);
            assert!(verifier.0.waiting.load(Ordering::SeqCst));
            tokio::time::sleep(KEEP + Duration::from_secs(1)).await;
            assert!(!verifier.0.waiting.load(Ordering::SeqCst));
            assert!(!verifier.0.verifier.release_system_engine());
        }
    }

    #[test]
    fn the_memory_for_checks_goes_with_the_runtime() {
        let verifier = WindowsVerifier::new(Verifier::new(provider()).unwrap());
        check(&verifier);
        assert!(verifier.0.verifier.release_system_engine());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async { check(&verifier) });
        drop(runtime);
        assert!(!verifier.0.waiting.load(Ordering::SeqCst));
        assert!(!verifier.0.verifier.release_system_engine());
    }
}
