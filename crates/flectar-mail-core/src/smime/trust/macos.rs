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
    // The signer is mandatory. The other entries are optional hints.
    let certificates = std::iter::once(certificate(leaf)?)
        .chain(issuers.iter().filter_map(|der| certificate(der)))
        .collect::<Vec<_>>();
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
        // Only a successful second pass can establish trust in the issuer.
        // It can never confirm revocation status.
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
            if trust.certificate_count() < 2 {
                return Some(Unavailable);
            }
            if !strict {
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
        let mut decision = sec::SecTrustResultType::Invalid;
        if trust.trust_result(NonNull::from(&mut decision)) != 0
            || decision == sec::SecTrustResultType::Invalid
            || error.domain().as_deref()? != kCFErrorDomainOSStatus?
        {
            return None;
        }
        Some(match i32::try_from(error.code()).ok()? {
            sec::errSecCertificateRevoked => Revoked,
            sec::errSecCertificateExpired | sec::errSecCertificateNotValidYet => OutsideDates,
            sec::errSecIncompleteCertRevocationCheck if strict => RevocationUnknown,
            sec::errSecCreateChainFailed => Incomplete,
            sec::errSecIncompleteCertRevocationCheck
            | sec::errSecNotAvailable
            | sec::errSecServiceNotAvailable
            | sec::errSecAllocate
            | sec::errSecIO
            | sec::errSecInternalComponent
            | sec::errSecInternalError => Unavailable,
            _ => Rejected,
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn a_message_cannot_install_its_own_trust_anchor() {
        // Dates alone would return OutsideDates once this fixture expires.
        let checked = crate::smime::check(include_bytes!("../examples/cades.eml")).unwrap();
        assert_eq!(checked.certificate_status, CertificateStatus::Rejected);
    }

    use super::super::hosted::sample;

    fn configure_test(trust: &SecTrust, name: &str, with_ocsp: bool) -> Option<()> {
        let anchors = CFArray::from_retained_objects(&[certificate(&sample("root.der"))?]);
        // SAFETY: this array holds only test certificates and only applies
        // to the current evaluation. Both status objects contain DER OCSP.
        unsafe {
            assert_eq!(trust.set_anchor_certificates(Some((*anchors).as_ref())), 0);
            assert_eq!(trust.set_anchor_certificates_only(true), 0);
            if with_ocsp {
                let answers = CFArray::from_retained_objects(&[
                    CFData::from_bytes(&sample(&format!("{name}.ocsp"))),
                    CFData::from_bytes(&sample("issuer.ocsp")),
                ]);
                assert_eq!(trust.set_ocsp_response(Some(&answers)), 0);
            }
        }
        Some(())
    }

    pub(in crate::smime::trust) fn policy(
        case: &str,
        name: &str,
        leaf: &[u8],
        issuers: &[Vec<u8>],
    ) -> CertificateStatus {
        evaluate(leaf, issuers, |trust| {
            configure_test(
                trust,
                name,
                matches!(
                    case,
                    "valid" | "other-address" | "no-binding" | "revoked" | "extra"
                ),
            )
        })
        .unwrap_or(CertificateStatus::Unavailable)
    }
}
