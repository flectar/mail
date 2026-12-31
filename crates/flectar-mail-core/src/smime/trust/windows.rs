//! Evaluate email protection with the current user's Windows chain engine.
//! No imports, online issuer discovery, root updates or status downloads.

use super::CertificateStatus;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{
        CERT_E_CHAINING, CERT_E_REVOCATION_FAILURE, CERT_E_REVOKED, CRYPT_E_NO_REVOCATION_CHECK,
        CRYPT_E_REVOCATION_OFFLINE, CRYPT_E_REVOKED,
    },
    Security::Cryptography::*,
};

// Cache-only URL retrieval does not cover revocation. Request it separately.
const FLAGS: u32 = CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL
    | CERT_CHAIN_DISABLE_AUTH_ROOT_AUTO_UPDATE
    | CERT_CHAIN_DISABLE_AIA
    | CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
    | CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY;

pub(in crate::smime) fn local(leaf: &[u8], issuers: &[Vec<u8>]) -> CertificateStatus {
    let Some(store) = Store::new(issuers) else {
        return CertificateStatus::Unavailable;
    };
    // SAFETY: null selects HCCE_CURRENT_USER. The message cannot set anchors.
    unsafe { evaluate(leaf, &store, null_mut()) }
}

struct Store(HCERTSTORE);

impl Store {
    fn new(issuers: &[Vec<u8>]) -> Option<Self> {
        // SAFETY: the memory provider has no parameters or external backing.
        let handle = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_MEMORY,
                0,
                0,
                CERT_STORE_CREATE_NEW_FLAG,
                null(),
            )
        };
        if handle.is_null() {
            return None;
        }
        let store = Self(handle);
        for issuer in issuers {
            // SAFETY: the store copies the input and owns its copy. No
            // certificate context is requested by the caller.
            let added = unsafe {
                CertAddEncodedCertificateToStore(
                    store.0,
                    X509_ASN_ENCODING,
                    issuer.as_ptr(),
                    issuer.len().try_into().ok()?,
                    CERT_STORE_ADD_ALWAYS,
                    null_mut(),
                )
            };
            if added == 0 {
                return None;
            }
        }
        Some(store)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: the handle returned by CertOpenStore is owned once.
        unsafe { CertCloseStore(self.0, 0) };
    }
}

/// # Safety
/// `engine` must be a live chain engine or the default engine (null).
unsafe fn evaluate(leaf: &[u8], store: &Store, engine: HCERTCHAINENGINE) -> CertificateStatus {
    let mut usage = szOID_PKIX_KP_EMAIL_PROTECTION.cast_mut();
    let mut strong = CERT_STRONG_SIGN_PARA {
        cbSize: size_of::<CERT_STRONG_SIGN_PARA>() as u32,
        dwInfoChoice: CERT_STRONG_SIGN_OID_INFO_CHOICE,
        Anonymous: CERT_STRONG_SIGN_PARA_0 {
            pszOID: szOID_CERT_STRONG_SIGN_OS_1.cast_mut(),
        },
    };
    let params = CERT_CHAIN_PARA {
        cbSize: size_of::<CERT_CHAIN_PARA>() as u32,
        RequestedUsage: CERT_USAGE_MATCH {
            dwType: USAGE_MATCH_TYPE_AND,
            Usage: CTL_USAGE {
                cUsageIdentifier: 1,
                rgpszUsageIdentifier: &mut usage,
            },
        },
        pStrongSignPara: &mut strong,
        ..Default::default()
    };
    let policy = CERT_CHAIN_POLICY_PARA {
        cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
        ..Default::default()
    };
    let mut status = CERT_CHAIN_POLICY_STATUS {
        cbSize: size_of::<CERT_CHAIN_POLICY_STATUS>() as u32,
        ..Default::default()
    };
    let Ok(len) = leaf.len().try_into() else {
        return CertificateStatus::Unavailable;
    };
    let mut chain = null_mut();
    // SAFETY: leaf, the input-only OIDs and both handles live through the
    // calls. A null time selects now. Release each successful allocation
    // exactly once, including on failure of the next operation.
    unsafe {
        let cert = CertCreateCertificateContext(X509_ASN_ENCODING, leaf.as_ptr(), len);
        if cert.is_null() {
            return CertificateStatus::Unavailable;
        }
        let built = CertGetCertificateChain(
            engine,
            cert,
            null(),
            store.0,
            &params,
            FLAGS,
            null(),
            &mut chain,
        );
        CertFreeCertificateContext(cert);
        if built == 0 || chain.is_null() {
            return CertificateStatus::Unavailable;
        }
        let errors = (*chain).TrustStatus.dwErrorStatus;
        let checked =
            CertVerifyCertificateChainPolicy(CERT_CHAIN_POLICY_BASE, chain, &policy, &mut status);
        // EXCLUDE_ROOT doesn't check the signer if it is itself a root.
        // The first element of the first simple chain is the end certificate.
        let signer_checked = (*chain).cChain > 0
            && (*(*chain).rgpChain)
                .as_ref()
                .filter(|first| first.cElement > 1)
                .and_then(|first| (*first.rgpElement).as_ref())
                .and_then(|signer| signer.pRevocationInfo.as_ref())
                .is_some_and(|info| info.dwRevocationResult == 0);
        CertFreeCertificateChain(chain);
        if checked == 0 {
            return CertificateStatus::Unavailable;
        }
        // A successful call only says that Windows evaluated the policy.
        classify(errors, status.dwError as i32, signer_checked)
    }
}

fn classify(errors: u32, policy: i32, signer_checked: bool) -> CertificateStatus {
    use CertificateStatus::*;
    const UNKNOWN: u32 = CERT_TRUST_REVOCATION_STATUS_UNKNOWN | CERT_TRUST_IS_OFFLINE_REVOCATION;

    if errors & CERT_TRUST_IS_REVOKED != 0 || matches!(policy, CRYPT_E_REVOKED | CERT_E_REVOKED) {
        Revoked
    } else if errors & !(UNKNOWN | CERT_TRUST_IS_PARTIAL_CHAIN) != 0
        || !matches!(
            policy,
            0 | CERT_E_CHAINING
                | CERT_E_REVOCATION_FAILURE
                | CRYPT_E_NO_REVOCATION_CHECK
                | CRYPT_E_REVOCATION_OFFLINE
        )
    {
        Rejected
    } else if errors & CERT_TRUST_IS_PARTIAL_CHAIN != 0 || policy == CERT_E_CHAINING {
        Incomplete
    } else if errors != 0 || policy != 0 || !signer_checked {
        RevocationUnknown
    } else {
        Accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CertificateStatus::*;
    use windows_sys::Win32::Foundation::CERT_E_UNTRUSTEDROOT;

    #[test]
    fn only_a_clear_chain_and_policy_with_status_can_pass() {
        assert_eq!(classify(0, 0, true), Accepted);
        assert_eq!(classify(0, 0, false), RevocationUnknown);
        assert_eq!(classify(0, CERT_E_UNTRUSTEDROOT, true), Rejected);
        assert_eq!(classify(0, CRYPT_E_REVOKED, false), Revoked);
        let offline = CERT_TRUST_IS_OFFLINE_REVOCATION | CERT_TRUST_REVOCATION_STATUS_UNKNOWN;
        for (error, expected) in [
            (0, RevocationUnknown),
            (CERT_TRUST_IS_PARTIAL_CHAIN, Incomplete),
            (CERT_TRUST_IS_UNTRUSTED_ROOT, Rejected),
            (CERT_TRUST_HAS_WEAK_SIGNATURE, Rejected),
            (CERT_TRUST_IS_EXPLICIT_DISTRUST, Rejected),
            (CERT_TRUST_IS_NOT_TIME_VALID, Rejected),
            (CERT_TRUST_IS_REVOKED, Revoked),
        ] {
            assert_eq!(
                classify(error | offline, CRYPT_E_REVOCATION_OFFLINE, false),
                expected
            );
        }
    }

    #[test]
    fn a_root_supplied_with_a_message_confers_no_trust() {
        let checked = crate::smime::check(include_bytes!("../examples/cades.eml")).unwrap();
        assert_eq!(checked.certificate_status, Rejected);
    }
}
