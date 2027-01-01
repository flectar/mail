//! OpenSSL supplies a private key operation only in the manual certificate
//! workflow. The reader also checks these messages with the native policy.
use super::*;
use crate::{models::Address, smime};
use std::{fs, path::PathBuf, process::Command};

struct Provider {
    directory: PathBuf,
    leaf: Vec<u8>,
    issuer: Vec<Vec<u8>>,
    key: &'static str,
}

impl SigningIdentity for Provider {
    fn certificate_der(&self) -> &[u8] {
        &self.leaf
    }

    fn intermediates(&self) -> &[Vec<u8>] {
        &self.issuer
    }

    fn sign_sha256(&self, algorithm: SigningAlgorithm, attributes: &[u8]) -> Result<Vec<u8>> {
        assert_eq!(
            algorithm == SigningAlgorithm::EcdsaP256Sha256,
            self.key == "ec"
        );
        fs::write(self.directory.join("attributes.bin"), attributes).unwrap();
        let result = Command::new("openssl")
            .current_dir(&self.directory)
            .args([
                "dgst",
                "-sha256",
                "-sign",
                &format!("{}.key", self.key),
                "attributes.bin",
            ])
            .output()
            .unwrap();
        assert!(result.status.success());
        Ok(result.stdout)
    }
}

#[test]
#[ignore = "requires fresh, isolated certificates on the hosted runner"]
fn outgoing_mail() {
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let dir = PathBuf::from(std::env::var_os("MAIL_SIGN_DIR").unwrap());
    let recipients = [Address {
        name: None,
        email: "team@example.test".into(),
    }];
    let hidden = [Address {
        name: None,
        email: "hidden@example.test".into(),
    }];
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let mail = || tests::mail(&recipients, &hidden);
    for name in ["normal", "ec"] {
        let mut provider = Provider {
            directory: dir.clone(),
            leaf: fs::read(dir.join(format!("{name}.der"))).unwrap(),
            issuer: vec![fs::read(dir.join("issuer.der")).unwrap()],
            key: name,
        };
        // OpenSSL has just validated this exact pair against the isolated
        // root and both CRLs. The system store remains untouched.
        let (id, wire) = sign_with(mail(), &provider, now, |leaf, issuers| {
            assert_eq!(leaf, provider.leaf);
            assert_eq!(issuers, provider.issuer);
            CertificateStatus::Accepted
        })
        .unwrap();
        assert_eq!(id, "<stable@example.test>");
        let checked = smime::check_with(&wire, |leaf, issuers| {
            assert_eq!(leaf, provider.leaf);
            assert_eq!(issuers, provider.issuer);
            CertificateStatus::Accepted
        })
        .unwrap();
        assert!(matches!(
            checked.from,
            smime::Address::Single { listed: true, .. }
        ));
        assert_eq!(checked.signing_time, Some(now.as_secs() as i64));
        assert_eq!(checked.certificate_status, CertificateStatus::Accepted);
        let preview = checked.preview.unwrap();
        assert!(preview.text.contains("Café schedule."));
        assert_eq!(preview.attachments, ["plan.bin"]);
        fs::write(dir.join(format!("sent-{name}.eml")), &wire).unwrap();
        fs::write(dir.join(format!("sent-{name}.mime")), checked.signed).unwrap();
        println!("SMIME outgoing {name} verified");
        if name == "normal" {
            provider.key = "server";
            assert_eq!(
                sign_with(mail(), &provider, now, |_, _| CertificateStatus::Accepted),
                Err(SigningError::Failed)
            );
        }
    }
}
