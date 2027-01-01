use super::super::{
    RSA_ENCRYPTION,
    tests::{certificate, encoded, info, message, streamed},
};
use super::*;
use crate::db::testutil::{seed_account, seed_message};
use Provider::{Cng, Legacy};

async fn mailbox() -> (tempfile::TempDir, Db, i64) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("mail.db")).unwrap();
    let id = db
        .write(|conn| {
            seed_account(conn);
            Ok(seed_message(conn, "pat@example.test", "Encrypted", false).1)
        })
        .await
        .unwrap();
    (dir, db, id)
}

async fn pick(db: &Db, id: i64) -> Result<DecryptionRequest> {
    let cert = certificate(include_bytes!("../../examples/cades.eml"));
    let raw = encoded(&message(info(&cert, true)));
    prepare(db.clone(), scope(db, id).await?, &raw, |visit| {
        visit(&[], Cng)?;
        visit(
            &certificate(include_bytes!("../../examples/opaque.eml")),
            Cng,
        )?;
        visit(
            &certificate(include_bytes!("../../examples/other.eml")),
            Cng,
        )?;
        visit(&cert, Cng)?;
        visit(&cert, Cng)
    })
}

#[tokio::test]
async fn reading_at_an_approved_address_does_not_depend_on_sending_from_it() {
    let (_dir, db, id) = mailbox().await;
    // The address in the message itself grants nothing.
    assert_eq!(pick(&db, id).await.err(), Some(AccountMismatch));
    db.write(|conn| {
        conn.execute_batch(
            "INSERT INTO sender_identities (account_id,email,source,verification_status,delivery_status)
             VALUES (1,'*@example.test','provider','accepted','unknown'),
                    (1,'pat@example.test','manual','pending','unknown'),
                    (1,'rejected@example.test','provider','accepted','rejected')"
        )?;
        Ok(())
    }).await.unwrap();
    assert_eq!(
        scope(&db, id).await.unwrap().addresses,
        HashSet::from(["me@test.dev".into(), "rejected@example.test".into()])
    );
    assert_eq!(pick(&db, id).await.err(), Some(AccountMismatch));
    db.write(|conn| {
        conn.execute(
            "UPDATE sender_identities SET verification_status = 'accepted' WHERE source = 'manual'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let request = pick(&db, id).await.unwrap();
    assert_eq!(request.certificates().len(), 1);
    let choice = &request.certificates()[0];
    assert_eq!(choice.address, "pat@example.test");
    assert!(choice.not_before < choice.not_after);
    let fingerprint = choice.fingerprint.clone();
    assert_eq!(fingerprint.len(), 64);
    assert_eq!(
        request.select(&fingerprint[..16]).await.err(),
        Some(Unavailable)
    );
    let request = pick(&db, id).await.unwrap();
    db.write(|conn| {
        conn.execute(
            "UPDATE sender_identities SET delivery_status = 'rejected' WHERE source = 'manual'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(request.select(&fingerprint).await.is_ok());
    let pending = pick(&db, id).await.unwrap();
    db.write(|conn| {
        conn.execute("DELETE FROM sender_identities WHERE source = 'manual'", [])?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(pending.select(&fingerprint).await.err(), Some(Changed));
}

#[tokio::test]
async fn the_selection_is_for_one_original_and_one_account() {
    let (_dir, db, id) = mailbox().await;
    db.write(|conn| {
        conn.execute("UPDATE accounts SET email = 'PAT@example.test'", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let request = pick(&db, id).await.unwrap();
    let fingerprint = request.certificates()[0].fingerprint.clone();
    let (_, selected) = request.select(&fingerprint).await.unwrap();
    assert_eq!(
        selected.der,
        certificate(include_bytes!("../../examples/cades.eml"))
    );
    assert_eq!(selected.wrapped.as_bytes(), [b'x'; 256]);

    for sql in [
        "UPDATE messages SET message_id = 'replacement'",
        "UPDATE accounts SET email = 'other@example.test';
         INSERT INTO sender_identities (account_id, email) VALUES (1, 'pat@example.test')",
        "UPDATE accounts SET email = 'former@example.test' WHERE id = 1;
         INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                               incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
         SELECT 2, 'other@example.test', provider, auth_kind, username, incoming_host,
                incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json
         FROM accounts WHERE id = 1;
         INSERT INTO sender_identities (account_id, email) VALUES (2,'pat@example.test');
         UPDATE messages SET account_id = 2",
    ] {
        let request = pick(&db, id).await.unwrap();
        db.write(move |conn| Ok(conn.execute_batch(sql)?))
            .await
            .unwrap();
        assert_eq!(request.select(&fingerprint).await.err(), Some(Changed));
    }
    let request = pick(&db, id).await.unwrap();
    db.write(|conn| Ok(conn.execute_batch("UPDATE messages SET is_draft = 1")?))
        .await
        .unwrap();
    assert_eq!(request.select(&fingerprint).await.err(), Some(Changed));
    assert_eq!(pick(&db, id).await.err(), Some(OriginalUnavailable));
    db.write(|conn| Ok(conn.execute_batch("UPDATE messages SET is_draft = 0")?))
        .await
        .unwrap();
    let request = pick(&db, id).await.unwrap();
    db.write(|conn| Ok(conn.execute_batch("DELETE FROM messages")?))
        .await
        .unwrap();
    assert_eq!(request.select(&fingerprint).await.err(), Some(Changed));
}

#[test]
fn address_keys_match_the_ascii_domain_but_keep_the_whole_mailbox() {
    let key = address_key("Pat+Work@BÜCHER.example").unwrap();
    assert_eq!(key, "pat+work@xn--bcher-kva.example");
    assert_eq!(Some(key), address_key("PAT+WORK@xn--bcher-kva.example"));
    for domain in ["ab--cd.example", "a_b.example"] {
        let address = format!("pat@{domain}");
        assert_eq!(address_key(&address), Some(address));
    }
    assert_eq!(address_key("pat@"), None);
    assert_eq!(address_key("πάτ@example.test"), None);
    assert_eq!(address_key("*@example.test"), None);
}

#[test]
fn only_a_required_prompt_is_distinguished_after_the_key_operation() {
    assert_eq!(windows_key_result(0, 32), Ok(32));
    assert_eq!(
        windows_key_result(0x8009_0022u32 as i32, 99),
        Err(KeyError::Unavailable)
    );
    for code in [0x8009_0005u32 as i32, 0x8009_0016u32 as i32, -1, 1] {
        assert_eq!(windows_key_result(code, 32), Err(KeyError::Failed));
    }
}

#[tokio::test]
async fn a_recipient_without_an_address_is_different_from_no_match() {
    let (_dir, db, id) = mailbox().await;
    let cert = certificate(include_bytes!("../../examples/chain.eml"));
    let raw = encoded(&message(info(&cert, false)));
    let account = scope(&db, id).await.unwrap();
    let result = prepare(db.clone(), account, &raw, |visit| visit(&cert, Cng));
    assert_eq!(result.err(), Some(AccountMismatch));
    let account = scope(&db, id).await.unwrap();
    let result = prepare(db.clone(), account, &raw, |_| Ok(()));
    assert_eq!(result.err(), Some(NotRecipient));
}

#[tokio::test]
async fn matches_with_an_older_provider_or_another_padding_are_unsupported() {
    let (_dir, db, id) = mailbox().await;
    db.write(|conn| Ok(conn.execute_batch("UPDATE accounts SET email = 'pat@example.test'")?))
        .await
        .unwrap();
    let cert = certificate(include_bytes!("../../examples/cades.eml"));
    let raw = encoded(&message(info(&cert, true)));
    let account = scope(&db, id).await.unwrap();
    let result = prepare(db.clone(), account, &raw, |visit| visit(&cert, Legacy));
    assert_eq!(result.err(), Some(Unsupported));

    let mut entry = info(&cert, true);
    entry.key_enc_alg.oid = RSA_ENCRYPTION;
    entry.key_enc_alg.parameters = None;
    let raw = encoded(&message(entry));
    let account = scope(&db, id).await.unwrap();
    let result = prepare(db.clone(), account, &raw, |visit| visit(&cert, Cng));
    assert_eq!(result.err(), Some(Unsupported));
}

#[tokio::test]
async fn two_matching_certificates_are_distinct_choices_even_after_renewal() {
    let (_dir, db, id) = mailbox().await;
    db.write(|conn| Ok(conn.execute_batch("UPDATE accounts SET email = 'pat@example.test'")?))
        .await
        .unwrap();
    let old = certificate(include_bytes!("../../examples/identified.eml"));
    let renewal = certificate(include_bytes!("../../examples/renewal.eml"));
    let raw = encoded(&message(info(&old, true)));
    let account = scope(&db, id).await.unwrap();
    let request = prepare(db.clone(), account, &raw, |visit| {
        visit(
            &certificate(include_bytes!("../../examples/other.eml")),
            Legacy,
        )?;
        visit(&renewal, Cng)?;
        visit(&old, Cng)
    })
    .unwrap();
    let choices = request.certificates();
    assert_eq!(choices.len(), 2);
    assert_ne!(choices[0].fingerprint, choices[1].fingerprint);
    assert!(choices[0].not_after >= choices[1].not_after);
    assert!(!choices[0].issuer.is_empty() && !choices[0].serial.is_empty());
    let fingerprint = format!("{:X}", Sha256::digest(&old));
    let (_, selected) = request.select(&fingerprint).await.unwrap();
    assert_eq!(selected.der, old);
}

#[tokio::test]
async fn the_size_and_envelope_are_checked_before_discovery() {
    let (_dir, db, id) = mailbox().await;
    let account = scope(&db, id).await.unwrap();
    let mail = include_bytes!("../../examples/cades.eml");
    let result = prepare(db.clone(), account, mail, |_| {
        panic!("unexpected store access")
    });
    assert_eq!(
        result.err(),
        Some(super::super::DecryptionError::SignedData)
    );

    let account = scope(&db, id).await.unwrap();
    let data = message(info(&certificate(mail), true));
    let raw = streamed(&data, &[0xa1, 0]); // No key transport recipient.
    let result = prepare(db.clone(), account, &raw, |_| {
        panic!("unexpected store access")
    });
    assert_eq!(result.err(), Some(NotRecipient));

    db.write(|conn| {
        conn.execute(
            "UPDATE messages SET size = ?1",
            [crate::smime::MAX_MESSAGE as i64 + 1],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(scope(&db, id).await.err(), Some(Limit));
}
