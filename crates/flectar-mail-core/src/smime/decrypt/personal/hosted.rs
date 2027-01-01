//! Only scripts/test-smime-windows-identity.ps1 installs the temporary
//! certificates, on a disposable hosted machine.
use super::super::{DecryptionError, envelope, parse, select, tests::binary};
use crate::replaced_worker_tests::{body_state, core_with_message};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, time::Duration};

#[tokio::test]
#[ignore = "requires two personal certificates on the hosted Windows runner"]
async fn installed_certificates() {
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let dir = PathBuf::from(std::env::var_os("MAIL_IDENTITY_DIR").unwrap());
    let expected = fs::read(dir.join("content.eml")).unwrap();
    let fingerprint = |file| format!("{:X}", Sha256::digest(fs::read(dir.join(file)).unwrap()));
    let old = fingerprint("old.der");
    let renewal = fingerprint("renewal.der");
    assert_ne!(old, renewal);
    let (_profile, core, _, row) = core_with_message().await;
    let initial = body_state(&core, row).await;
    let original = dir.join("original.eml");
    let path = original.to_str().unwrap().to_owned();
    core.db
        .write(move |conn| {
            // A missing POP3 original cannot cause a network request.
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'pop3' WHERE id = 1",
                [],
            )?;
            conn.execute(
                "UPDATE messages SET raw_path = ?1 WHERE id = ?2",
                rusqlite::params![path, row],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    assert_eq!(
        core.prepare_smime_decryption(row).await.err(),
        Some(DecryptionError::OriginalUnavailable)
    );
    fs::copy(dir.join("serial.eml"), &original).unwrap();
    assert_eq!(
        core.prepare_smime_decryption(row).await.err(),
        Some(DecryptionError::AccountMismatch)
    );
    core.db
        .write(|conn| {
            conn.execute(
                "UPDATE accounts SET email = 'inbox@example.test' WHERE id = 1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let busy = super::KEY_SLOT.try_acquire().unwrap();
    let request = core.prepare_smime_decryption(row).await.unwrap();
    assert_eq!(request.open(&old).await.err(), Some(DecryptionError::Busy));
    drop(busy);
    let request = core.prepare_smime_decryption(row).await.unwrap();
    assert_eq!(request.certificates().len(), 1);
    assert_eq!(request.certificates()[0].fingerprint, old);
    let opened = request.open(&old).await.unwrap();
    assert!(opened.mime() == expected);
    assert_eq!(opened.preview().unwrap().text.trim(), "Only a test.");

    let request = core.prepare_smime_decryption(row).await.unwrap();
    let result = request
        .open_with(&old, |opened| async {
            let preview = opened.preview().unwrap();
            core.db
                .write(move |conn| {
                    conn.execute("UPDATE messages SET is_draft=1 WHERE id=?1", [row])?;
                    Ok(())
                })
                .await
                .unwrap();
            preview
        })
        .await;
    assert_eq!(result.err(), Some(DecryptionError::Changed));
    core.db
        .write(move |conn| {
            conn.execute("UPDATE messages SET is_draft=0 WHERE id=?1", [row])?;
            Ok(())
        })
        .await
        .unwrap();

    let raw = fs::read(dir.join("stream.eml")).unwrap();
    fs::write(&original, &raw).unwrap();
    for selected in [&old, &renewal] {
        let request = core.prepare_smime_decryption(row).await.unwrap();
        let [first, second] = request.certificates() else {
            panic!("expected both certificates")
        };
        assert_eq!(first.fingerprint, renewal);
        assert_eq!(second.fingerprint, old);
        assert!(first.not_after > second.not_after);
        assert!(!first.issuer.is_empty() && !first.serial.is_empty());
        assert_ne!(first.serial, second.serial);
        assert!(request.open(selected).await.unwrap().mime() == expected);
    }
    assert!(core.message_original(row).await.unwrap() == raw);
    println!("Opened the original with both the archived, expired certificate and its renewal");

    // A provider failure and a bad content tag have the same outcome.
    let (_, encoded) = envelope::ciphertext(&raw).unwrap();
    let message = parse(&raw).unwrap();
    let cert = fs::read(dir.join("old.der")).unwrap();
    let wrapped = select(message.recipients.value(), &cert).unwrap();
    for field in [message.tag.as_ref(), wrapped.as_bytes()] {
        let offset = encoded
            .windows(field.len())
            .position(|w| w == field)
            .unwrap();
        let mut changed = encoded.clone();
        changed[offset] ^= 1;
        fs::write(&original, binary(&changed)).unwrap();
        let request = core.prepare_smime_decryption(row).await.unwrap();
        assert_eq!(
            request.open(&old).await.err(),
            Some(DecryptionError::Failed)
        );
    }

    // The test runner removes only the old certificate after discovery.
    // The renewal could still decrypt the content. Never choose it silently.
    fs::write(&original, &raw).unwrap();
    let pending = core.prepare_smime_decryption(row).await.unwrap();
    assert_eq!(pending.certificates().len(), 2);
    fs::write(dir.join("selected"), []).unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !dir.join("removed").exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        pending.open(&old).await.err(),
        Some(DecryptionError::Unavailable)
    );
    let again = core.prepare_smime_decryption(row).await.unwrap();
    assert_eq!(again.certificates().len(), 1);
    assert!(again.open(&renewal).await.unwrap().mime() == expected);
    assert!(core.message_original(row).await.unwrap() == raw);
    assert_eq!(body_state(&core, row).await, initial);
    println!(
        "Refused the changed tag, changed wrapped key and removed certificate. Reopened by explicit choice."
    );
}
