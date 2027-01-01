use super::super::tests::{certificate, encoded, info, message};
use super::*;
use crate::db::testutil::{seed_account, seed_message};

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
        visit(&[])?;
        visit(&certificate(include_bytes!("../../examples/opaque.eml")))?;
        visit(&certificate(include_bytes!("../../examples/other.eml")))?;
        visit(&cert)?;
        visit(&cert)
    })
}

#[tokio::test]
async fn only_the_account_and_confirmed_concrete_senders_can_offer_a_certificate() {
    let (_dir, db, id) = mailbox().await;
    // The address in the message itself grants nothing.
    assert_eq!(pick(&db, id).await.err(), Some(NotRecipient));
    db.write(|conn| {
        conn.execute_batch(
            "INSERT INTO sender_identities (account_id,email,source,verification_status,delivery_status)
             VALUES (1,'*@example.test','provider','accepted','unknown'),
                    (1,'pat@example.test','manual','accepted','unknown'),
                    (1,'pending@example.test','provider','pending','unknown'),
                    (1,'rejected@example.test','provider','accepted','rejected')"
        )?;
        Ok(())
    }).await.unwrap();
    assert_eq!(
        scope(&db, id).await.unwrap().addresses,
        HashSet::from(["me@test.dev".into()])
    );
    assert_eq!(pick(&db, id).await.err(), Some(NotRecipient));
    db.write(|conn| {
        conn.execute(
            "UPDATE sender_identities SET delivery_status = 'confirmed' WHERE source = 'manual'",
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
    let pending = pick(&db, id).await.unwrap();
    db.write(|conn| {
        conn.execute("DELETE FROM sender_identities WHERE source = 'manual'", [])?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(pending.select(&fingerprint).await.err(), Some(Unavailable));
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
        "UPDATE messages SET is_draft = 1",
    ] {
        let request = pick(&db, id).await.unwrap();
        db.write(move |conn| Ok(conn.execute_batch(sql)?))
            .await
            .unwrap();
        assert_eq!(request.select(&fingerprint).await.err(), Some(Unavailable));
    }
    assert_eq!(pick(&db, id).await.err(), Some(Unavailable));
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
        Some(super::super::DecryptionError::Unsupported)
    );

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
