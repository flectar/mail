//! Exchange accounts through the core's account setup, against a fake
//! Exchange server.

use super::test_server::{CERT, FakeExchange, Setup};
use crate::Core;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::error::CoreError;
use crate::models::{
    AddPasswordAccountArgs, ConnectionSecurity, MailConnectionSettings, MailProtocol,
};
use std::sync::Arc;

fn args(ews_url: &str, password: &str) -> AddPasswordAccountArgs {
    AddPasswordAccountArgs {
        email: "ana@example.com".into(),
        display_name: None,
        username: "EXAMPLE\\ana".into(),
        password: password.into(),
        mail_protocol: MailProtocol::Exchange,
        jmap_url: String::new(),
        ews_url: ews_url.into(),
        incoming_host: String::new(),
        incoming_port: 0,
        smtp_host: String::new(),
        smtp_port: 0,
        smtp_password: None,
        connection: MailConnectionSettings {
            trusted_certificate_pem: CERT.into(),
            ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
        },
    }
}

#[tokio::test]
async fn an_account_is_added_once_its_web_services_take_the_password() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let directory = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();

    // Refused before anything connects.
    let plain = server.url().replace("https://", "http://");
    let error = core
        .add_account_password(args(&plain, "s3cret"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("https://"), "{error}");
    let with_imap = AddPasswordAccountArgs {
        incoming_host: "imap.example.com".into(),
        incoming_port: 993,
        ..args(&server.url(), "s3cret")
    };
    let error = core.add_account_password(with_imap).await.unwrap_err();
    assert!(error.to_string().contains("no IMAP"), "{error}");
    assert!(server.seen().is_empty());

    let error = core
        .add_account_password(args(&server.url(), "wrong"))
        .await
        .unwrap_err();
    assert!(matches!(error, CoreError::Auth(_)), "{error:?}");
    assert!(core.list_account_configs().await.unwrap().is_empty());

    // The form's IMAP and SMTP security don't apply: its web services take
    // HTTPS alone.
    let unencrypted = AddPasswordAccountArgs {
        connection: MailConnectionSettings {
            trusted_certificate_pem: CERT.into(),
            ..MailConnectionSettings::new(ConnectionSecurity::None, ConnectionSecurity::None)
        },
        ..args(&format!(" {} ", server.url()), "s3cret")
    };
    let account = core.add_account_password(unencrypted).await.unwrap();
    let configs = core.list_account_configs().await.unwrap();
    let [config] = configs.as_slice() else {
        panic!("{configs:?}");
    };
    assert_eq!(config.id, account.id);
    assert_eq!(config.mail_protocol, MailProtocol::Exchange);
    assert_eq!(config.ews_url, server.url());
    assert_eq!(config.username, "EXAMPLE\\ana");
    assert!(!config.sends_mail());
    let connection = &config.settings.connection;
    assert_eq!(connection.incoming_security, ConnectionSecurity::Tls);
    assert_eq!(connection.smtp_security, ConnectionSecurity::Tls);
    assert_eq!(connection.trusted_certificate_pem, CERT);

    // It stays an Exchange account, and its mail waits for sync.
    let imap = AddPasswordAccountArgs {
        mail_protocol: MailProtocol::Imap,
        ews_url: String::new(),
        incoming_host: "imap.example.com".into(),
        incoming_port: 993,
        ..args("", "s3cret")
    };
    let error = core.add_account_password(imap).await.unwrap_err();
    assert!(error.to_string().contains("switch"), "{error}");
    let error = core
        .create_folder(account.id, None, "Projects".into())
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Flectar Mail doesn't sync Exchange mail yet"
    );
}
