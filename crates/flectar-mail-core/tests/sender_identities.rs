#[path = "support/core.rs"]
mod test_core;

use flectar_mail_core::Core;
use flectar_mail_core::config::Paths;
use flectar_mail_core::models::SenderIdentitySource;

async fn setup() -> (tempfile::TempDir, Core) {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    let core = test_core::start(paths).await.unwrap();
    core.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO accounts
                   (id,email,display_name,provider,auth_kind,username,incoming_host,incoming_port,
                    smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                 VALUES (1,'me@example.com','Me','generic','password','me','127.0.0.1',1,
                         '127.0.0.1',1,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (tmp, core)
}

fn emails(identities: &[flectar_mail_core::models::SenderIdentity]) -> Vec<&str> {
    identities
        .iter()
        .map(|identity| identity.email.as_str())
        .collect()
}

#[tokio::test]
async fn refresh_returns_every_saved_identity_and_keeps_the_chosen_default() {
    let (_tmp, core) = setup().await;
    core.save_sender_identity(
        1,
        " alias@example.com ".into(),
        Some("Alias".into()),
        Some("desk@example.com".into()),
    )
    .await
    .unwrap();
    core.set_default_sender_identity(1, "ALIAS@example.com".into())
        .await
        .unwrap();

    let refreshed = core.refresh_sender_identities(1).await.unwrap();
    let cached = core.list_sender_identities(1).await.unwrap();
    // Settings and the composer project the refresh result directly, so it
    // must be the persisted list rather than only what the provider reported.
    assert_eq!(refreshed, cached);
    assert_eq!(emails(&refreshed), ["me@example.com", "alias@example.com"]);
    let alias = &refreshed[1];
    assert_eq!(alias.source, SenderIdentitySource::Manual);
    assert_eq!(alias.display_name.as_deref(), Some("Alias"));
    assert_eq!(alias.reply_to_email.as_deref(), Some("desk@example.com"));
    assert!(alias.is_selectable());
    assert_eq!(
        core.default_sender_identity(1).await.unwrap().email,
        "alias@example.com"
    );

    // Refreshing again is idempotent.
    assert_eq!(
        emails(&core.refresh_sender_identities(1).await.unwrap()),
        emails(&cached)
    );

    // Removing the default falls back to the authenticated address.
    core.remove_sender_identity(1, "Alias@Example.com".into())
        .await
        .unwrap();
    let refreshed = core.refresh_sender_identities(1).await.unwrap();
    assert_eq!(emails(&refreshed), ["me@example.com"]);
    assert_eq!(
        core.default_sender_identity(1).await.unwrap().email,
        "me@example.com"
    );
}

#[tokio::test]
async fn the_sign_in_address_sends_with_the_name_the_user_chose() {
    let (_tmp, core) = setup().await;
    core.save_sender_identity(1, "alias@example.com".into(), Some("Alias".into()), None)
        .await
        .unwrap();
    let name = |identities: &[flectar_mail_core::models::SenderIdentity], email: &str| {
        identities
            .iter()
            .find(|identity| identity.email == email)
            .and_then(|identity| identity.display_name.clone())
    };

    core.set_sender_name(1, Some("  Alex Rivera ".into()))
        .await
        .unwrap();
    let identities = core.list_sender_identities(1).await.unwrap();
    assert_eq!(
        name(&identities, "me@example.com").as_deref(),
        Some("Alex Rivera")
    );
    // Other addresses keep their own names.
    assert_eq!(
        name(&identities, "alias@example.com").as_deref(),
        Some("Alias")
    );
    let sender = core.default_sender_identity(1).await.unwrap().address();
    assert_eq!(sender.name.as_deref(), Some("Alex Rivera"));
    assert_eq!(sender.email, "me@example.com");
    // A refresh brings the provider's name back underneath, not over it.
    let refreshed = core.refresh_sender_identities(1).await.unwrap();
    assert_eq!(
        name(&refreshed, "me@example.com").as_deref(),
        Some("Alex Rivera")
    );
    assert_eq!(
        core.provider_sender_name(1).await.unwrap().as_deref(),
        Some("Me")
    );
    let config = core
        .list_account_configs()
        .await
        .unwrap()
        .into_iter()
        .find(|config| config.id == 1)
        .unwrap();
    assert_eq!(config.settings.sender_name.as_deref(), Some("Alex Rivera"));
    // The account keeps its own name in lists.
    assert_eq!(config.display_name.as_deref(), Some("Me"));

    // Clearing goes back to the provider's name.
    core.set_sender_name(1, Some("   ".into())).await.unwrap();
    assert_eq!(
        core.default_sender_identity(1)
            .await
            .unwrap()
            .display_name
            .as_deref(),
        Some("Me")
    );
    core.set_sender_name(1, Some("Alex".into())).await.unwrap();
    core.set_sender_name(1, None).await.unwrap();
    assert_eq!(
        name(
            &core.list_sender_identities(1).await.unwrap(),
            "me@example.com"
        )
        .as_deref(),
        Some("Me")
    );

    // A line break would end the From header early, so a pasted one is a
    // space.
    core.set_sender_name(1, Some("Alex\r\nBcc: x@example.com".into()))
        .await
        .unwrap();
    let sender = core.default_sender_identity(1).await.unwrap().address();
    assert_eq!(sender.name.as_deref(), Some("Alex Bcc: x@example.com"));
    assert!(
        core.set_sender_name(1, Some("a".repeat(257)))
            .await
            .is_err()
    );
    core.set_sender_name(1, Some("é".repeat(256)))
        .await
        .unwrap();
    assert!(
        core.set_sender_name(3, Some("Nobody".into()))
            .await
            .is_err()
    );

    // Exchange names a Microsoft mailbox's mail after its owner, so none is
    // chosen for it, though one could still be cleared.
    core.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO accounts
                   (id,email,display_name,provider,auth_kind,username,incoming_host,incoming_port,
                    smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                 VALUES (2,'me@outlook.example','Me','microsoft','oauth2','me@outlook.example',
                         '127.0.0.1',1,'127.0.0.1',1,0,'graph',
                         '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        core.set_sender_name(2, Some("Alex Rivera".into()))
            .await
            .is_err()
    );
    core.set_sender_name(2, None).await.unwrap();
    assert_eq!(
        name(
            &core.list_sender_identities(2).await.unwrap(),
            "me@outlook.example"
        )
        .as_deref(),
        Some("Me")
    );
}

/// An alias's name pasted with a tab or a line break keeps its words, on
/// one line, as the sign-in address's does.
#[tokio::test]
async fn pasted_alias_names_stay_on_one_line() {
    let (_tmp, core) = setup().await;
    let saved = core
        .save_sender_identity(
            1,
            "sales@example.com".into(),
            Some("Sales\tTeam\r\n".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(saved.display_name.as_deref(), Some("Sales Team"));
}

#[tokio::test]
async fn manual_identities_reject_invalid_input_and_provider_addresses() {
    let (_tmp, core) = setup().await;
    for email in ["", "not-an-address", "*@example.com", "a@b@example.com"] {
        assert!(
            core.save_sender_identity(1, email.into(), None, None)
                .await
                .is_err(),
            "{email:?} was accepted"
        );
    }
    assert!(
        core.save_sender_identity(1, "ok@example.com".into(), None, Some("bad".into()))
            .await
            .is_err()
    );
    // The authenticated address belongs to the provider.
    assert!(
        core.save_sender_identity(1, "ME@example.com".into(), None, None)
            .await
            .is_err()
    );
    assert!(
        core.remove_sender_identity(1, "me@example.com".into())
            .await
            .is_err()
    );
    assert!(
        core.set_default_sender_identity(1, "unknown@example.com".into())
            .await
            .is_err()
    );
    assert_eq!(
        emails(&core.list_sender_identities(1).await.unwrap()),
        ["me@example.com"]
    );
}
