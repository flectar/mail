//! Evaluate email protection with the current user's Windows chain engine.
//! No imports, online issuer discovery, root updates or status downloads.

use super::CertificateStatus;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{
        CERT_E_CHAINING, CERT_E_EXPIRED, CERT_E_REVOCATION_FAILURE, CERT_E_REVOKED,
        CERT_E_UNTRUSTEDROOT, CRYPT_E_NO_REVOCATION_CHECK, CRYPT_E_REVOCATION_OFFLINE,
        CRYPT_E_REVOKED,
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
    unsafe { evaluate(leaf, &store, null_mut(), None) }
}

/// Capture only public intermediate certificates from the accepted path.
/// The personal store supplies the leaf. The system supplies its issuers.
pub(in crate::smime) fn signing_chain(leaf: &[u8]) -> Result<Vec<Vec<u8>>, CertificateStatus> {
    let store = Store::new(&[]).ok_or(CertificateStatus::Unavailable)?;
    let mut path = Vec::new();
    // SAFETY: null selects the default current-user chain engine.
    match unsafe { evaluate(leaf, &store, null_mut(), Some(&mut path)) } {
        CertificateStatus::Accepted => Ok(path),
        status => Err(status),
    }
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
            // Every extra is optional. If Windows cannot decode one,
            // it can still build a chain using the remaining issuers.
            // SAFETY: the store copies the input and owns its copy.
            unsafe {
                CertAddEncodedCertificateToStore(
                    store.0,
                    X509_ASN_ENCODING,
                    issuer.as_ptr(),
                    issuer.len().try_into().ok()?,
                    CERT_STORE_ADD_ALWAYS,
                    null_mut(),
                )
            };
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
unsafe fn evaluate(
    leaf: &[u8],
    store: &Store,
    engine: HCERTCHAINENGINE,
    outgoing: Option<&mut Vec<Vec<u8>>>,
) -> CertificateStatus {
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
        let issued = ((*chain).cChain > 0 && !(*chain).rgpChain.is_null())
            .then(|| (*(*chain).rgpChain).as_ref())
            .flatten()
            .filter(|first| first.cElement > 1 && !first.rgpElement.is_null());
        let signer_checked = issued
            .and_then(|first| (*first.rgpElement).as_ref())
            .and_then(|signer| signer.pRevocationInfo.as_ref())
            .is_some_and(|info| info.dwRevocationResult == 0);
        // A successful call only says that Windows evaluated the policy.
        let result = if checked == 0 {
            CertificateStatus::Unavailable
        } else {
            classify(errors, status.dwError as i32, signer_checked)
        };
        let result = match (result, outgoing) {
            (CertificateStatus::RevocationUnknown, _) if issued.is_none() => {
                CertificateStatus::Unavailable
            }
            (CertificateStatus::Accepted, Some(output)) => {
                let path = issued
                    .filter(|_| (*chain).cChain == 1)
                    .and_then(|first| intermediate_bytes(first));
                if let Some(path) = path {
                    *output = path;
                    result
                } else {
                    CertificateStatus::Unavailable
                }
            }
            _ => result,
        };
        CertFreeCertificateChain(chain);
        result
    }
}

/// # Safety
/// `first` and all its elements must belong to a live Windows chain context.
unsafe fn intermediate_bytes(first: &CERT_SIMPLE_CHAIN) -> Option<Vec<Vec<u8>>> {
    // Leaf first, root last. Match the signer's six-intermediate limit.
    if !(2..=8).contains(&first.cElement) || first.rgpElement.is_null() {
        return None;
    }
    let mut path = Vec::new();
    for index in 1..first.cElement - 1 {
        // SAFETY: Windows provides cElement pointers. Each certificate's
        // encoded bytes are borrowed only until we copy them here.
        let der = unsafe {
            let item = (*first.rgpElement.add(index as usize)).as_ref()?;
            let cert = item.pCertContext.as_ref()?;
            if cert.pbCertEncoded.is_null() || !(1..=64 * 1024).contains(&cert.cbCertEncoded) {
                return None;
            }
            std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize)
        };
        path.push(der.to_vec());
    }
    Some(path)
}

fn classify(errors: u32, policy: i32, signer_checked: bool) -> CertificateStatus {
    use CertificateStatus::*;
    const UNKNOWN: u32 = CERT_TRUST_REVOCATION_STATUS_UNKNOWN | CERT_TRUST_IS_OFFLINE_REVOCATION;

    if errors & CERT_TRUST_IS_REVOKED != 0 || matches!(policy, CRYPT_E_REVOKED | CERT_E_REVOKED) {
        return Revoked;
    }
    // The policy can report only one error. Check the entire chain
    // before attributing the result solely to dates or a missing issuer.
    let only_status = matches!(
        policy,
        0 | CERT_E_REVOCATION_FAILURE | CRYPT_E_NO_REVOCATION_CHECK | CRYPT_E_REVOCATION_OFFLINE
    );
    match errors & !UNKNOWN {
        CERT_TRUST_IS_NOT_TIME_VALID if only_status || policy == CERT_E_EXPIRED => OutsideDates,
        CERT_TRUST_IS_PARTIAL_CHAIN if only_status || policy == CERT_E_CHAINING => Incomplete,
        // A public root may be missing locally. The check never downloads it.
        CERT_TRUST_IS_UNTRUSTED_ROOT if only_status || policy == CERT_E_UNTRUSTEDROOT => {
            UnknownIssuer
        }
        0 if policy == CERT_E_CHAINING => Incomplete,
        0 if errors == 0 && policy == 0 && signer_checked => Accepted,
        0 if only_status => RevocationUnknown,
        _ => Rejected,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use CertificateStatus::*;

    #[test]
    fn only_a_clear_chain_and_policy_with_status_can_pass() {
        assert_eq!(classify(0, 0, true), Accepted);
        assert_eq!(classify(0, 0, false), RevocationUnknown);
        assert_eq!(classify(0, CERT_E_UNTRUSTEDROOT, true), Rejected);
        assert_eq!(classify(0, CRYPT_E_REVOKED, false), Revoked);
        let dates = CERT_TRUST_IS_NOT_TIME_VALID;
        assert_eq!(classify(dates, CERT_E_EXPIRED, false), OutsideDates);
        assert_eq!(classify(0, CERT_E_EXPIRED, true), Rejected);
        assert_eq!(classify(dates, CERT_E_UNTRUSTEDROOT, false), Rejected);
        assert_eq!(
            classify(dates | CERT_TRUST_IS_UNTRUSTED_ROOT, CERT_E_EXPIRED, false),
            Rejected
        );
        assert_eq!(
            classify(dates | CERT_TRUST_IS_REVOKED, CERT_E_EXPIRED, false),
            Revoked
        );
        let offline = CERT_TRUST_IS_OFFLINE_REVOCATION | CERT_TRUST_REVOCATION_STATUS_UNKNOWN;
        let absent = CERT_TRUST_IS_UNTRUSTED_ROOT | offline;
        assert_eq!(classify(absent, CERT_E_UNTRUSTEDROOT, false), UnknownIssuer);
        assert_eq!(
            classify(
                absent | CERT_TRUST_IS_EXPLICIT_DISTRUST,
                CERT_E_UNTRUSTEDROOT,
                false
            ),
            Rejected
        );
        for (error, expected) in [
            (0, RevocationUnknown),
            (CERT_TRUST_IS_PARTIAL_CHAIN, Incomplete),
            (CERT_TRUST_IS_UNTRUSTED_ROOT, UnknownIssuer),
            (CERT_TRUST_HAS_WEAK_SIGNATURE, Rejected),
            (CERT_TRUST_IS_EXPLICIT_DISTRUST, Rejected),
            (CERT_TRUST_IS_NOT_TIME_VALID, OutsideDates),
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
        // Dates alone would return OutsideDates once this fixture expires.
        let checked = crate::smime::check(include_bytes!("../examples/cades.eml")).unwrap();
        assert!(matches!(
            checked.certificate_status,
            UnknownIssuer | Rejected
        ));
    }

    use super::super::hosted::sample;

    struct Engine(HCERTCHAINENGINE);
    impl Engine {
        fn exclusive(roots: &Store) -> Self {
            let config = CERT_CHAIN_ENGINE_CONFIG {
                cbSize: size_of::<CERT_CHAIN_ENGINE_CONFIG>() as u32,
                hExclusiveRoot: roots.0,
                dwFlags: CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL | CERT_CHAIN_DISABLE_AIA,
                ..Default::default()
            };
            let mut engine = null_mut();
            // SAFETY: a sized configuration, a live root store and a writable handle.
            assert_ne!(
                unsafe { CertCreateCertificateChainEngine(&config, &mut engine) },
                0
            );
            Self(engine)
        }
    }
    impl Drop for Engine {
        fn drop(&mut self) {
            // SAFETY: the process's default engine never passes through this type.
            unsafe { CertFreeCertificateChainEngine(self.0) };
        }
    }

    fn add_list(store: &Store, name: &str) {
        let der = sample(name);
        // SAFETY: the store owns the copy. No context is requested.
        assert_ne!(
            unsafe {
                CertAddEncodedCRLToStore(
                    store.0,
                    X509_ASN_ENCODING,
                    der.as_ptr(),
                    der.len().try_into().unwrap(),
                    CERT_STORE_ADD_ALWAYS,
                    null_mut(),
                )
            },
            0
        );
    }

    pub(in crate::smime) fn signing_chain(leaf: &[u8]) -> Result<Vec<Vec<u8>>, CertificateStatus> {
        let roots = Store::new(&[sample("root.der")]).unwrap();
        let engine = Engine::exclusive(&roots);
        let store = Store::new(&[sample("issuer.der")]).unwrap();
        add_list(&store, "root.crl");
        add_list(&store, "issuer.crl");
        let mut path = Vec::new();
        // SAFETY: the isolated engine and its anchors live through this call.
        match unsafe { evaluate(leaf, &store, engine.0, Some(&mut path)) } {
            Accepted => Ok(path),
            status => Err(status),
        }
    }

    pub(in crate::smime) fn policy(
        case: &str,
        _: &str,
        leaf: &[u8],
        issuers: &[Vec<u8>],
    ) -> CertificateStatus {
        let roots = Store::new(&[sample("root.der")]).unwrap();
        let engine = Engine::exclusive(&roots);
        let store = Store::new(issuers).unwrap();
        if !matches!(case, "no-status" | "unbound-offline") {
            add_list(&store, "root.crl");
            add_list(
                &store,
                if case == "stale" {
                    "stale.crl"
                } else {
                    "issuer.crl"
                },
            );
        }
        // SAFETY: our engine and its anchors live through this call.
        unsafe { evaluate(leaf, &store, engine.0, None) }
    }
}
