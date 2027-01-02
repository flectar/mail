//! Only the temporary personal identities installed by the hosted test.
//! A separate engine holds the trial root and both revocation lists.
use super::*;
use crate::{models::Address, smime};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

const FROM: &str = "pat@example.test";

fn policy(leaf: &[u8], issuers: &[Vec<u8>]) -> CertificateStatus {
    trust::trial_policy("valid", "", leaf, issuers)
}

fn select(leaf: &[u8]) -> SigningCertificate {
    let choices = discover(FROM, trust::trial_chain).unwrap();
    let fingerprint = format!("{:X}", Sha256::digest(leaf));
    let choice = choices
        .into_iter()
        .find(|c| c.fingerprint == fingerprint)
        .unwrap();
    assert_eq!(choice.status(), CertificateStatus::Accepted);
    assert_eq!(choice.identity.leaf, leaf);
    choice
}

#[test]
#[ignore = "requires two temporary non-exportable signing keys on a hosted Windows runner"]
fn sign_with_installed_keys() {
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let dir = PathBuf::from(std::env::var_os("MAIL_TEST_DIR").unwrap());
    let recipients = [Address {
        name: None,
        email: "team@example.test".into(),
    }];
    let mail = || super::super::tests::mail(&recipients, &[]);
    let rsa = fs::read(dir.join("cng-rsa.der")).unwrap();
    let ec = fs::read(dir.join("cng-ec.der")).unwrap();
    let issuer = fs::read(dir.join("issuer.der")).unwrap();
    assert!(certificates("other@example.test").unwrap().is_empty());

    // No implicit trust in an installed personal certificate or its issuer.
    let public = certificates(FROM).unwrap();
    assert_eq!(public.len(), 2);
    for c in public {
        assert_ne!(c.status(), CertificateStatus::Accepted);
        let reason = c.status();
        assert_eq!(c.sign(mail()), Err(SigningError::Policy(reason)));
    }
    let mixed = discover(FROM, |leaf| {
        if leaf == rsa {
            Ok(vec![issuer.clone(), issuer.clone()])
        } else {
            trust::trial_chain(leaf)
        }
    })
    .unwrap();
    assert_eq!(mixed.len(), 2);
    for candidate in mixed {
        if candidate.identity.leaf == rsa {
            assert_eq!(candidate.status(), CertificateStatus::Unavailable);
        } else {
            assert_eq!(candidate.identity.leaf, ec);
            assert_eq!(candidate.status(), CertificateStatus::Accepted);
        }
    }

    // Both addresses are in the same certificate. A choice for one sender
    // must not follow the user to a different From.
    let mut switched = mail();
    switched.from.email = "alias@example.test".into();
    assert_eq!(
        select(&rsa).sign_with(switched, policy),
        Err(SigningError::WrongSender)
    );
    assert_eq!(
        select(&rsa).sign_with(mail(), |leaf, issuers| trust::trial_policy(
            "no-status",
            "",
            leaf,
            issuers
        )),
        Err(SigningError::Policy(CertificateStatus::RevocationUnknown))
    );
    let busy = KEY_SLOT.try_acquire().unwrap();
    assert_eq!(
        select(&ec).sign_with(mail(), policy),
        Err(SigningError::Busy)
    );
    drop(busy);
    for (name, leaf) in [("rsa", &rsa), ("ec", &ec)] {
        let c = select(leaf);
        assert_eq!(c.identity.issuers, std::slice::from_ref(&issuer));
        let (_, wire) = c.sign_with(mail(), policy).unwrap();
        let checked = smime::check_with(&wire, |cert, chain| {
            assert_eq!(cert, leaf);
            assert_eq!(chain, std::slice::from_ref(&issuer));
            policy(cert, chain)
        })
        .unwrap();
        assert_eq!(checked.certificate_status, CertificateStatus::Accepted);
        assert!(matches!(
            checked.from,
            smime::Address::Single { listed: true, .. }
        ));
        assert_eq!(checked.preview.unwrap().attachments, ["plan.bin"]);
        fs::write(dir.join(format!("cng-{name}.eml")), &wire).unwrap();
        fs::write(dir.join(format!("cng-{name}.mime")), checked.signed).unwrap();
        println!("CNG {name} signed and checked with one intermediate");
    }

    let wait = |ready: &str, changed: &str| {
        fs::write(dir.join(ready), []).unwrap();
        let start = Instant::now();
        while !dir.join(changed).exists() {
            assert!(start.elapsed() < Duration::from_secs(90));
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let restricted = select(&rsa);
    wait("cng-selected", "cng-restricted");
    let remaining = certificates(FROM).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].identity.leaf, ec);
    assert_eq!(
        restricted.sign_with(mail(), policy),
        Err(SigningError::Unavailable)
    );
    wait("cng-checked", "cng-restored");
    let archive = select(&rsa);
    let remove = select(&ec);
    println!("CNG local usage restriction and restoration checked");
    wait("cng-reselected", "cng-changed");
    assert!(certificates(FROM).unwrap().is_empty());
    assert_eq!(
        archive.sign_with(mail(), policy),
        Err(SigningError::Unavailable)
    );
    assert_eq!(
        remove.sign_with(mail(), policy),
        Err(SigningError::Unavailable)
    );
    println!("CNG archived and removed choices stopped");
}
