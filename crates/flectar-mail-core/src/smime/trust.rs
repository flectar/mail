//! An answer about the selected certificate only. Neither a matching
//! address nor a valid certificate authenticates the outer mail headers.

use x509_cert::ext::pkix::KeyUsage;

#[cfg(all(test, any(windows, target_os = "macos")))]
mod hosted;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub(super) use macos::local;
#[cfg(all(test, windows))]
pub(super) use windows::tests::{policy as trial_policy, signing_chain as trial_chain};
#[cfg(windows)]
pub(super) use windows::{local, signing_chain};

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn local(_: &[u8], _: &[Vec<u8>]) -> CertificateStatus {
    CertificateStatus::NotChecked
}

/// Certificate policy at the time of the check. Never a sender identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateStatus {
    NotChecked,
    Unavailable,
    Incomplete,
    UnknownIssuer,
    OutsideDates,
    Rejected,
    Revoked,
    RevocationUnknown,
    Unbound,
    Accepted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Binding {
    Missing,
    Signer,
    /// Additional path constraints or revocation data need a separate check.
    Restricted,
}

pub(super) fn evaluate(
    binding: Binding,
    usage: Option<&KeyUsage>,
    status: CertificateStatus,
) -> CertificateStatus {
    // Apple's public S/MIME policy accepts signing OR encryption. Its
    // signing policy requires digitalSignature if usage is present. Keep
    // a known revocation even when the certificate fails that requirement.
    if cfg!(target_os = "macos")
        && usage.is_some_and(|k| !k.digital_signature())
        && status != CertificateStatus::Revoked
    {
        return CertificateStatus::Rejected;
    }
    // The certificate identifier in SignerInfo isn't signed. Preserve
    // negative findings, but require a signed certificate hash before
    // reporting that the system accepts this particular certificate.
    use CertificateStatus::{Accepted, RevocationUnknown};
    match (status, binding) {
        (Accepted | RevocationUnknown, Binding::Missing) => CertificateStatus::Unbound,
        (Accepted | RevocationUnknown, Binding::Restricted) => CertificateStatus::Unavailable,
        (status, _) => status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smime::{Failure, check_with};
    use sha2::{Digest, Sha256};

    #[test]
    fn a_commitment_only_key_keeps_the_content_result_and_any_revocation() {
        let raw = include_bytes!("examples/detached.eml");
        let checked = check_with(raw, |_, _| CertificateStatus::Accepted).unwrap();
        let expected = if cfg!(target_os = "macos") {
            CertificateStatus::Rejected
        } else {
            CertificateStatus::Unbound
        };
        assert_eq!(checked.certificate_status, expected);
        assert!(checked.preview.unwrap().text.contains("Project notes."));
        let revoked = check_with(raw, |_, _| CertificateStatus::Revoked).unwrap();
        assert_eq!(revoked.certificate_status, CertificateStatus::Revoked);
    }

    #[test]
    fn only_a_signature_that_identifies_the_certificate_can_report_acceptance() {
        for raw in [
            include_bytes!("examples/direct.eml").as_slice(),
            include_bytes!("examples/identified.eml"),
        ] {
            for status in [
                CertificateStatus::Accepted,
                CertificateStatus::RevocationUnknown,
            ] {
                let checked = check_with(raw, |_, _| status).unwrap();
                assert_eq!(checked.certificate_status, CertificateStatus::Unbound);
            }
            let revoked = check_with(raw, |_, _| CertificateStatus::Revoked).unwrap();
            assert_eq!(revoked.certificate_status, CertificateStatus::Revoked);
        }
        let raw = include_bytes!("examples/cades.eml");
        let mut fingerprint = String::new();
        let checked = check_with(raw, |leaf, issuers| {
            assert!(issuers.is_empty());
            fingerprint = format!("{:X}", Sha256::digest(leaf));
            CertificateStatus::Accepted
        })
        .unwrap();
        assert_eq!(checked.fingerprint, fingerprint);
        assert_eq!(checked.certificate_status, CertificateStatus::Accepted);
        let offline = check_with(raw, |_, _| CertificateStatus::RevocationUnknown).unwrap();
        assert_eq!(
            offline.certificate_status,
            CertificateStatus::RevocationUnknown
        );
    }

    #[test]
    fn policy_sees_the_signer_and_separate_issuer_without_changing_the_content() {
        let raw = include_bytes!("examples/chain.eml");
        for outcome in [
            CertificateStatus::Incomplete,
            CertificateStatus::UnknownIssuer,
            CertificateStatus::Unavailable,
            CertificateStatus::OutsideDates,
            CertificateStatus::Rejected,
            CertificateStatus::Revoked,
        ] {
            let checked = check_with(raw, |leaf, issuers| {
                assert_eq!(issuers.len(), 1);
                assert_ne!(leaf, issuers[0]);
                outcome
            })
            .unwrap();
            assert_eq!(checked.certificate_status, outcome);
            assert!(checked.preview.unwrap().text.starts_with("Grüße."));
        }
    }

    #[test]
    fn only_check_the_chain_after_integrity_and_signing_usage() {
        let changed = include_str!("examples/detached.eml").replace("Project notes.", "Edited.");
        for (raw, expected) in [
            (changed.as_bytes(), Failure::Mismatch),
            (include_bytes!("examples/ecdsa.eml"), Failure::WrongUsage),
            (
                include_bytes!("examples/critical.eml"),
                Failure::Unsupported,
            ),
        ] {
            assert_eq!(
                check_with(raw, |_, _| panic!("unexpected policy call")).unwrap_err(),
                expected
            );
        }
    }
}
