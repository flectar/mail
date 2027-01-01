//! The manual S/MIME certificate workflow supplies an ephemeral identity.
//! OpenSSL stands in for a provider here and is never run by the app.
use super::*;
use std::{fs, path::PathBuf, process::Command};

struct Historical {
    folder: PathBuf,
    certificate: Vec<u8>,
}

impl DecryptionIdentity for Historical {
    fn certificate_der(&self) -> &[u8] {
        &self.certificate
    }

    fn unwrap_oaep_sha256(
        &self,
        wrapped: &[u8],
        output: &mut [u8],
    ) -> std::result::Result<usize, KeyError> {
        fs::write(self.folder.join("wrapped"), wrapped).unwrap();
        let result = Command::new("openssl")
            .current_dir(&self.folder)
            .args([
                "pkeyutl",
                "-decrypt",
                "-inkey",
                "old.key",
                "-in",
                "wrapped",
                "-pkeyopt",
                "rsa_padding_mode:oaep",
                "-pkeyopt",
                "rsa_oaep_md:sha256",
                "-pkeyopt",
                "rsa_mgf1_md:sha256",
            ])
            .output()
            .unwrap();
        let key = Zeroizing::new(result.stdout);
        if !result.status.success() || key.len() > output.len() {
            return Err(KeyError::Failed);
        }
        output[..key.len()].copy_from_slice(&key);
        Ok(key.len())
    }
}

#[test]
#[ignore = "requires the hosted S/MIME certificate workflow"]
fn authenticated_mail() {
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let folder = PathBuf::from(std::env::var_os("MAIL_DECRYPT_DIR").unwrap());
    let expected = fs::read(folder.join("signed.eml")).unwrap();
    let identity = Historical {
        certificate: fs::read(folder.join("old.der")).unwrap(),
        folder,
    };
    for name in [
        "serial-128",
        "identifier-128",
        "stream-128",
        "serial-256",
        "identifier-256",
        "stream-256",
    ] {
        let raw = fs::read(identity.folder.join(format!("{name}.eml"))).unwrap();
        let opened = decrypt(&raw, &identity).unwrap();
        assert!(opened.mime() == expected);
        let view = opened.preview().unwrap();
        assert!(view.signature.is_some());
        assert_eq!(view.text.trim(), "Trial");
        assert_eq!(view.from, "pat@example.test");
        assert!(view.from_listed);
        assert!(!view.confirms("other@example.test"));
        assert_eq!(view.to, "team@example.test");
        assert_eq!(view.cc, "list@example.test");
        let (_, encoded) = envelope::ciphertext(&raw).unwrap();
        assert_eq!(
            encoded.starts_with(&[0x30, 0x80]),
            name.starts_with("stream-")
        );
        let message = parse(&raw).unwrap();
        let wrapped = select(message.recipients.value(), &identity.certificate).unwrap();
        let offset = |bytes: &[u8]| {
            encoded
                .windows(bytes.len())
                .position(|w| w == bytes)
                .unwrap()
        };
        for offset in [
            offset(&message.ciphertext[..16]),
            offset(message.ciphertext.last_chunk::<16>().unwrap()) + 15,
            offset(message.tag.as_ref()),
            offset(message.nonce.as_ref()),
            offset(wrapped.as_bytes()),
        ] {
            let mut changed = encoded.clone();
            changed[offset] ^= 1;
            assert_eq!(
                decrypt(&super::tests::binary(&changed), &identity).err(),
                Some(DecryptionError::Failed)
            );
        }
        println!("{name} matched the signed original and refused all five changed messages");
    }
}
