//! Server certificates judged by OpenHarmony's own chain verifier.
//!
//! NetStack's `OH_NetStack_CreateAndVerifySortedCertChain` (API 26) builds
//! and verifies a server chain against the system and user-installed CA
//! stores. Older releases keep the WebPKI checks the desktop builds use, so a
//! device without the newer symbol still connects with the same roots as
//! before.
//!
//! The core installs this through `use_platform_trust` before the first
//! connection; it checks the server name, the certificate's purpose and the
//! handshake signatures itself, as it does for the Android TrustManager.

use flectar_mail::flectar_mail_core::net::tls::{
    PlatformTrust, PlatformTrustError, use_platform_trust,
};
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use std::{
    ffi::{CString, c_char, c_int},
    sync::{Arc, Once},
};

const NET_SSL_LIBRARY: &str = "libnet_ssl.so";
const CERT_TYPE_DER: c_int = 1;
const RTLD_NOW: c_int = 2;

/// The C shape of `struct NetStack_CertBlob`.
#[repr(C)]
struct CertBlob {
    kind: c_int,
    size: u32,
    data: *mut u8,
}

type CreateAndVerifySortedCertChain = unsafe extern "C" fn(
    cert: *const CertBlob,
    cert_count: usize,
    ca_cert: *const CertBlob,
    hostname: *const c_char,
    out_sorted_chain: *mut *mut CertBlob,
    out_sorted_count: *mut usize,
) -> u32;

struct System {
    verify: CreateAndVerifySortedCertChain,
}

// SAFETY: the function pointer is immutable and callable from any thread.
unsafe impl Send for System {}
unsafe impl Sync for System {}

impl System {
    /// Load NetStack's verifier. The library is kept for the life of the
    /// process; only the function pointer is stored.
    fn load() -> Option<Self> {
        // HarmonyOS NDK libraries are often named with a `.z.so` suffix,
        // while the SDK header names the plain one. Try the symbol in each:
        // an older library without it must not shadow the newer one.
        for name in [NET_SSL_LIBRARY, "libnet_ssl.z.so"] {
            let library = CString::new(name).ok()?;
            // SAFETY: both are NUL-terminated strings and `RTLD_NOW` is the
            // platform's immediate-binding flag, as on Linux.
            let handle = unsafe { libc::dlopen(library.as_ptr(), RTLD_NOW) };
            if handle.is_null() {
                continue;
            }
            // SAFETY: the symbol is looked up in the handle opened above; a
            // missing symbol is reported as null.
            let symbol = unsafe {
                libc::dlsym(
                    handle,
                    c"OH_NetStack_CreateAndVerifySortedCertChain".as_ptr(),
                )
            };
            if symbol.is_null() {
                continue;
            }
            // SAFETY: the symbol implements exactly this C signature.
            let verify: CreateAndVerifySortedCertChain = unsafe { std::mem::transmute(symbol) };
            return Some(Self { verify });
        }
        slint_ohos_backend::ohos_info!(
            "trust: NetStack has no chain verifier on this release; using WebPKI"
        );
        None
    }
}

enum Backend {
    System(System),
    WebPki(Arc<dyn ServerCertVerifier>),
}

/// The certificate checks the core calls for every TLS handshake.
struct OhosTrust {
    backend: Backend,
    /// Used when NetStack's newer verifier is present but cannot run, so a
    /// device quirk cannot take every TLS connection down.
    fallback: Arc<dyn ServerCertVerifier>,
}

impl std::fmt::Debug for OhosTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match &self.backend {
            Backend::System(_) => "OhosTrust(System)",
            Backend::WebPki(_) => "OhosTrust(WebPki)",
        })
    }
}

/// Install the system checks once, before the first connection.
pub(super) fn install() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let trust = OhosTrust::new();
        slint_ohos_backend::ohos_info!(
            "trust: installed OpenHarmony certificate verification ({})",
            trust.backend_name()
        );
        use_platform_trust(Arc::new(trust));
    });
}

impl OhosTrust {
    fn new() -> Self {
        let fallback = webpki_verifier().unwrap_or_else(bundled_verifier);
        if super::device::sdk_api_version() >= 26
            && let Some(system) = System::load()
        {
            return Self {
                backend: Backend::System(system),
                fallback,
            };
        }
        Self {
            backend: Backend::WebPki(Arc::clone(&fallback)),
            fallback,
        }
    }

    fn backend_name(&self) -> &'static str {
        match &self.backend {
            Backend::System(_) => "system",
            Backend::WebPki(_) => "webpki",
        }
    }
}

/// The pre-API-26 checks: the system's bundle when readable, Mozilla's roots
/// otherwise, exactly as the shared TLS code did before this verifier existed.
fn webpki_verifier() -> Option<Arc<dyn ServerCertVerifier>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls_platform_verifier::Verifier::new(provider)
        .ok()
        .map(|verifier| Arc::new(verifier) as Arc<dyn ServerCertVerifier>)
}

fn bundled_verifier() -> Arc<dyn ServerCertVerifier> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
        .build()
        .expect("the bundled root store is not empty")
}

impl PlatformTrust for OhosTrust {
    fn check(
        &self,
        chain: &[&[u8]],
        host: &str,
        ocsp: Option<&[u8]>,
    ) -> std::result::Result<(), PlatformTrustError> {
        let Some((end_entity, intermediates)) = chain.split_first() else {
            return Err(PlatformTrustError::BadEncoding);
        };
        match &self.backend {
            Backend::System(system) => {
                system
                    .check(end_entity, intermediates)
                    .or_else(|error| match error {
                        PlatformTrustError::Unavailable(reason) => {
                            slint_ohos_backend::ohos_info!(
                                "trust: NetStack verifier failed ({}); using WebPKI",
                                reason
                            );
                            webpki_check(
                                self.fallback.as_ref(),
                                end_entity,
                                intermediates,
                                host,
                                ocsp,
                            )
                        }
                        error => Err(error),
                    })
            }
            Backend::WebPki(verifier) => {
                webpki_check(verifier.as_ref(), end_entity, intermediates, host, ocsp)
            }
        }
    }
}

impl System {
    fn check(
        &self,
        end_entity: &[u8],
        intermediates: &[&[u8]],
    ) -> std::result::Result<(), PlatformTrustError> {
        let mut blobs = Vec::with_capacity(intermediates.len() + 1);
        blobs.push(CertBlob {
            kind: CERT_TYPE_DER,
            size: u32::try_from(end_entity.len()).map_err(|_| PlatformTrustError::BadEncoding)?,
            data: end_entity.as_ptr().cast_mut(),
        });
        for certificate in intermediates {
            blobs.push(CertBlob {
                kind: CERT_TYPE_DER,
                size: u32::try_from(certificate.len())
                    .map_err(|_| PlatformTrustError::BadEncoding)?,
                data: certificate.as_ptr().cast_mut(),
            });
        }
        let mut sorted_count = 0usize;
        // No host name: NetStack would check it with X509_check_host, which
        // never matches a certificate's IP addresses, and report a wrong name
        // as a refusal like any other. The core checks the name after this,
        // and reports a wrong one as such, so that a certificate the user
        // accepted for the server can apply. NetStack uses the host name for
        // nothing else but the trust anchors and pins of a network security
        // config, which this app doesn't have.
        //
        // SAFETY: every blob points at `chain` for the duration of the call;
        // `out_sorted_chain` is null, as the header allows, so NetStack
        // allocates no sorted chain to free, while `out_sorted_count` stays
        // non-null as the API requires. `ca_cert` null means the system and
        // user-installed stores, and a null host name skips the name check.
        let code = unsafe {
            (self.verify)(
                blobs.as_ptr(),
                blobs.len(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                &mut sorted_count,
            )
        };
        if code == 0 {
            Ok(())
        } else {
            Err(refusal(code))
        }
    }
}

fn webpki_check(
    verifier: &dyn ServerCertVerifier,
    end_entity: &[u8],
    intermediates: &[&[u8]],
    host: &str,
    ocsp: Option<&[u8]>,
) -> std::result::Result<(), PlatformTrustError> {
    let end_entity = CertificateDer::from(end_entity.to_vec());
    let intermediates: Vec<CertificateDer<'static>> = intermediates
        .iter()
        .map(|certificate| CertificateDer::from(certificate.to_vec()))
        .collect();
    let server_name =
        ServerName::try_from(host.to_owned()).map_err(|_| PlatformTrustError::BadEncoding)?;
    match verifier.verify_server_cert(
        &end_entity,
        &intermediates,
        &server_name,
        ocsp.unwrap_or(&[]),
        UnixTime::now(),
    ) {
        // WebPKI checks the name after the chain, so a wrong name means the
        // chain passed. The core checks the name itself, as for NetStack.
        Ok(_)
        | Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::NotValidForName
            | rustls::CertificateError::NotValidForNameContext { .. },
        )) => Ok(()),
        Err(error) => Err(webpki_refusal(error)),
    }
}

fn webpki_refusal(error: rustls::Error) -> PlatformTrustError {
    use rustls::CertificateError;
    match error {
        rustls::Error::InvalidCertificate(CertificateError::Expired) => PlatformTrustError::Expired,
        rustls::Error::InvalidCertificate(CertificateError::NotValidYet) => {
            PlatformTrustError::NotValidYet
        }
        rustls::Error::InvalidCertificate(CertificateError::Revoked) => PlatformTrustError::Revoked,
        rustls::Error::InvalidCertificate(CertificateError::BadEncoding) => {
            PlatformTrustError::BadEncoding
        }
        rustls::Error::InvalidCertificate(error) => {
            PlatformTrustError::Untrusted(format!("{error:?}"))
        }
        error => PlatformTrustError::Unavailable(error.to_string()),
    }
}

/// NetStack's `X509_V_ERR_* + 2305000` codes.
fn refusal(code: u32) -> PlatformTrustError {
    match code {
        2305009 => PlatformTrustError::NotValidYet,
        2305010 => PlatformTrustError::Expired,
        2305023 => PlatformTrustError::Revoked,
        2305002 => PlatformTrustError::Untrusted("the issuer certificate is unavailable".into()),
        2305004 | 2305007 => {
            PlatformTrustError::Untrusted("the certificate signature is invalid".into())
        }
        2305006 => PlatformTrustError::Untrusted("the issuer public key is invalid".into()),
        2305024 => PlatformTrustError::Untrusted("the certificate authority is invalid".into()),
        2305027 => PlatformTrustError::Untrusted("the certificate is untrusted".into()),
        401 | 2305999 | 2305001 => {
            PlatformTrustError::Unavailable("NetStack could not verify the certificate".into())
        }
        _ => {
            PlatformTrustError::Untrusted(format!("NetStack refused the certificate (code {code})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netstack_refusals_keep_their_kind() {
        assert_eq!(refusal(2305009), PlatformTrustError::NotValidYet);
        assert_eq!(refusal(2305010), PlatformTrustError::Expired);
        assert_eq!(refusal(2305023), PlatformTrustError::Revoked);
        assert!(matches!(refusal(2305027), PlatformTrustError::Untrusted(_)));
        assert!(matches!(
            refusal(2305999),
            PlatformTrustError::Unavailable(_)
        ));
    }
}
