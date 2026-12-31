//! Use the public S/MIME policy with the user's trust settings. Do not
//! supply an outer header as an identity, install a certificate or fetch.

use super::CertificateStatus;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFError, CFRetained, CFString, CFType,
    kCFErrorDomainOSStatus,
};
use objc2_security::{self as sec, SecCertificate, SecPolicy, SecTrust};
use std::ptr::{NonNull, null_mut};

pub(in crate::smime) fn local(leaf: &[u8], issuers: &[Vec<u8>]) -> CertificateStatus {
    evaluate(leaf, issuers, |_| Some(())).unwrap_or(CertificateStatus::Unavailable)
}

fn certificate(der: &[u8]) -> Option<CFRetained<SecCertificate>> {
    // SAFETY: CFData copies the DER. The default allocator owns the result.
    unsafe { SecCertificate::with_data(None, &CFData::from_bytes(der)) }
}

fn evaluate(
    leaf: &[u8],
    issuers: &[Vec<u8>],
    configure: impl Fn(&SecTrust) -> Option<()>,
) -> Option<CertificateStatus> {
    let certificates = std::iter::once(leaf)
        .chain(issuers.iter().map(Vec::as_slice))
        .map(certificate)
        .collect::<Option<Vec<_>>>()?;
    let certificates = CFArray::from_retained_objects(&certificates);
    // SAFETY: this is the system-defined mail policy identifier, with
    // no custom properties. Address comparisons belong to the reader.
    let mail = unsafe { SecPolicy::with_properties(sec::kSecPolicyAppleSMIME, None) }?;
    let check = |strict| {
        let trust = new_trust(&certificates, &mail, strict)?;
        configure(&trust)?;
        result(&trust, strict)
    };
    match check(true)? {
        // A missing response can mask an expired or untrusted certificate.
        // A second offline evaluation can explain a refusal, never approve.
        CertificateStatus::RevocationUnknown => check(false),
        status => Some(status),
    }
}

fn new_trust(
    certificates: &CFArray<SecCertificate>,
    mail: &SecPolicy,
    strict: bool,
) -> Option<CFRetained<SecTrust>> {
    let mut flags =
        sec::kSecRevocationUseAnyAvailableMethod | sec::kSecRevocationNetworkAccessDisabled;
    if strict {
        flags |= sec::kSecRevocationRequirePositiveResponse;
    }
    // SAFETY: the two arrays hold only the required framework objects,
    // signer first. The out pointer starts null and on success we take
    // ownership of the Create result. No evaluation precedes the fetch ban.
    unsafe {
        let revocation = SecPolicy::new_revocation(flags)?;
        let policies = CFArray::from_objects(&[mail, &revocation]);
        let mut trust = null_mut();
        if SecTrust::create_with_certificates(
            certificates,
            Some(&policies),
            NonNull::from(&mut trust),
        ) != 0
        {
            return None;
        }
        let trust = CFRetained::from_raw(NonNull::new(trust)?);
        (trust.set_network_fetch_allowed(false) == 0).then_some(trust)
    }
}

fn result(trust: &SecTrust, strict: bool) -> Option<CertificateStatus> {
    use CertificateStatus::*;
    // SAFETY: the reference belongs to this worker. The optional error
    // is returned retained. SecTrustCopyResult returns a dictionary with
    // CFString keys and CF values. Check the actual value type as well.
    unsafe {
        let mut error: *mut CFError = null_mut();
        if trust.evaluate_with_error(&mut error) {
            if !strict || trust.certificate_count() < 2 {
                return Some(RevocationUnknown);
            }
            let info =
                CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(trust.result()?);
            let checked = info
                .get(sec::kSecTrustRevocationChecked)
                .and_then(|v| v.downcast::<CFBoolean>().ok())
                .is_some_and(|checked| checked.value());
            return Some(if checked { Accepted } else { RevocationUnknown });
        }
        let error = CFRetained::from_raw(NonNull::new(error)?);
        if error.domain().as_deref()? != kCFErrorDomainOSStatus? {
            return None;
        }
        Some(match i32::try_from(error.code()).ok()? {
            sec::errSecCertificateRevoked => Revoked,
            sec::errSecIncompleteCertRevocationCheck => RevocationUnknown,
            sec::errSecCreateChainFailed => Incomplete,
            sec::errSecNotAvailable | sec::errSecInternalComponent | sec::errSecInternalError => {
                Unavailable
            }
            _ => Rejected,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_cannot_install_its_own_trust_anchor() {
        let checked = crate::smime::check(include_bytes!("../examples/cades.eml")).unwrap();
        assert_eq!(checked.certificate_status, CertificateStatus::Rejected);
    }
}
