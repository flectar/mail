//! Fresh fixtures for the manual S/MIME certificate workflow. Trust the
//! trial root only in the individual test evaluation.
#[cfg(target_os = "macos")]
use super::macos::tests::policy;
#[cfg(windows)]
use super::windows::tests::policy;
use super::{CertificateStatus::*, local};
use crate::smime::{Address, Failure, check, check_with};

pub(super) fn sample(name: &str) -> Vec<u8> {
    let dir = std::path::PathBuf::from(std::env::var_os("MAIL_TEST_DIR").unwrap());
    std::fs::read(dir.join(name)).unwrap()
}

#[test]
#[ignore = "needs the S/MIME certificate workflow's temporary issuer and revocation records"]
fn mail_certificates() {
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let mut failures = Vec::new();
    for (case, name, expected) in [
        (
            "system",
            "normal",
            if cfg!(windows) {
                UnknownIssuer
            } else {
                Rejected
            },
        ),
        ("no-issuer", "normal", Incomplete),
        ("wrong-domain", "outside", Rejected),
        ("expired", "expired", OutsideDates),
        ("future", "future", OutsideDates),
        ("no-status", "normal", RevocationUnknown),
        ("unbound-offline", "unbound", Unbound),
        #[cfg(windows)]
        ("stale", "normal", RevocationUnknown),
        ("revoked", "revoked", Revoked),
        ("valid", "normal", Accepted),
        ("extra", "normal", Accepted),
        (
            "commitment",
            "commitment",
            if cfg!(windows) { Accepted } else { Rejected },
        ),
        ("no-binding", "unbound", Unbound),
        ("other-address", "normal", Accepted),
    ] {
        let mut raw = sample(&format!("{name}.eml"));
        if case == "other-address" {
            raw = String::from_utf8(raw)
                .unwrap()
                .replacen("pat@example.test", "other@example.test", 1)
                .into_bytes();
        }
        let result = check_with(&raw, |leaf, issuers| {
            assert_eq!(leaf, sample(&format!("{name}.der")));
            assert_eq!(issuers, &[sample("issuer.der")]);
            match case {
                "system" => local(leaf, &[issuers[0].clone(), sample("root.der")]),
                "no-issuer" => policy(case, name, leaf, &[]),
                "extra" => policy(case, name, leaf, &[vec![0], issuers[0].clone()]),
                _ => policy(case, name, leaf, issuers),
            }
        })
        .unwrap();
        if case == "other-address" {
            assert!(matches!(result.from, Address::Single { listed: false, .. }));
        }
        assert!(result.preview.unwrap().text.contains("Trial"));
        println!("SMIME {case} {:?}", result.certificate_status);
        if result.certificate_status != expected {
            failures.push(case);
        }
    }
    for (name, reason) in [
        ("critical", Failure::Unsupported),
        ("server", Failure::WrongUsage),
        ("encryption", Failure::WrongUsage),
    ] {
        let result = check(&sample(&format!("{name}.eml"))).unwrap_err();
        println!("SMIME {name} {result:?}");
        assert_eq!(result, reason);
    }
    for name in ["normal", "ec"] {
        let result = check_with(&sample(&format!("sent-{name}.eml")), |leaf, issuers| {
            assert_eq!(leaf, sample(&format!("{name}.der")));
            assert_eq!(issuers, &[sample("issuer.der")]);
            policy("valid", name, leaf, issuers)
        })
        .unwrap();
        println!("SMIME outgoing {name} {:?}", result.certificate_status);
        assert_eq!(result.certificate_status, Accepted);
    }
    assert!(
        failures.is_empty(),
        "unexpected mail policy results {failures:?}"
    );
}
