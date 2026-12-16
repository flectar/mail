//! Exchange accounts through the core's account setup, against a fake
//! Exchange server.

use super::test_mailbox::{Item as Mail, Mailbox, ago};
use super::test_server::{CERT, FakeExchange, Setup};
use crate::Core;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::db::repo;
use crate::error::CoreError;
use crate::events::CoreEvent;
use crate::models::{
    ActionKind, ActionParams, ActionTarget, AddPasswordAccountArgs, AuthKind, ConnectionSecurity,
    MailConnectionSettings, MailProtocol, PerformActionArgs, Provider, View, now_ms,
};
use rusqlite::params;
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

    // It stays an Exchange account, whose folders change on its server.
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
        "Flectar Mail doesn't change Exchange mail yet"
    );
}

/// Each message of an account as (folder, subject, read).
async fn mail(core: &Core, account_id: i64) -> Vec<(String, String, bool)> {
    core.db
        .read(move |conn| {
            let mut statement = conn.prepare(
                "SELECT f.path, m.subject, m.is_read FROM messages m
                 JOIN folders f ON f.id = m.folder_id
                 WHERE m.account_id = ?1 ORDER BY f.path",
            )?;
            Ok(statement
                .query_map([account_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

/// The ids of a message of an account and of its thread.
async fn ids(core: &Core, account_id: i64, subject: &'static str) -> (i64, i64) {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT id, thread_id FROM messages WHERE account_id = ?1 AND subject = ?2",
                params![account_id, subject],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

/// What a change to an Exchange account's mail answers.
fn refused<T: std::fmt::Debug>(result: crate::error::Result<T>) {
    assert_eq!(
        result.unwrap_err().to_string(),
        "Flectar Mail doesn't change Exchange mail yet"
    );
}

#[tokio::test]
async fn its_mail_syncs_and_stays_as_the_server_has_it() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(2)));
    mailbox.add_item(Mail {
        is_draft: true,
        is_read: true,
        ..Mail::message("d-1", "f-drafts", "Notes", &ago(1))
    });
    mailbox.add_item(Mail::message("t-1", "f-deleted", "Old offer", &ago(5)));
    let server = FakeExchange::start(Setup {
        answer: mailbox.answer(),
        ..Setup::ntlm()
    })
    .await;
    let directory = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    core.start_accounts_now().await;
    let account = core
        .add_account_password(args(&server.url(), "s3cret"))
        .await
        .unwrap();
    core.sync_accounts(Some(&[account.id])).await.unwrap();
    let account_id = account.id;
    let synced = vec![
        ("Deleted Items".to_owned(), "Old offer".to_owned(), false),
        ("Drafts".to_owned(), "Notes".to_owned(), true),
        ("Inbox".to_owned(), "Quarterly plan".to_owned(), false),
    ];
    assert_eq!(mail(&core, account_id).await, synced);
    let (plan, plan_thread) = ids(&core, account_id, "Quarterly plan").await;
    let (draft, _) = ids(&core, account_id, "Notes").await;
    let inbox = core
        .db
        .read(move |conn| repo::folders::by_role(conn, account_id, "inbox"))
        .await
        .unwrap()
        .unwrap()
        .id;

    // Each change to the server's mail is turned down whole.
    for kind in [ActionKind::Archive, ActionKind::MarkRead, ActionKind::Trash] {
        refused(
            core.perform_action(PerformActionArgs {
                kind,
                target: ActionTarget::Threads(vec![plan_thread]),
                params: None,
            })
            .await,
        );
    }
    refused(
        core.perform_action(PerformActionArgs {
            kind: ActionKind::MarkRead,
            target: ActionTarget::Messages(vec![plan]),
            params: None,
        })
        .await,
    );
    refused(core.empty_trash(Some(account_id)).await);
    refused(
        core.mark_all_read(View::Inbox, None, Some(account_id), None, None, None)
            .await,
    );
    refused(core.delete_draft(draft).await);
    // Copied into, or moved out of, only from this device's own.
    refused(
        core.transfer_mail(ActionTarget::Messages(vec![plan]), inbox, false)
            .await,
    );
    // Blocking the sender leaves the mail where it is.
    core.block_sender("ana@example.test").await.unwrap();
    // A snooze is this device's own.
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Snooze,
        target: ActionTarget::Threads(vec![plan_thread]),
        params: Some(ActionParams {
            wake_at: Some(now_ms() + 3_600_000),
            target_folder_id: None,
            label_id: None,
        }),
    })
    .await
    .unwrap();
    core.sync_accounts(Some(&[account_id])).await.unwrap();
    assert_eq!(mail(&core, account_id).await, synced);
    let waiting = core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE account_id = ?1 AND state <> 'done'",
                [account_id],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(waiting, 0);

    // Its mail copies to an account whose mail this device keeps, but
    // doesn't move there.
    let kept = core
        .db
        .write(|conn| {
            let account_id = repo::accounts::insert(
                conn,
                &repo::accounts::NewAccount {
                    email: "me@example.com",
                    display_name: None,
                    avatar_url: None,
                    provider: Provider::Generic,
                    auth_kind: AuthKind::Password,
                    mail_protocol: MailProtocol::Pop3,
                    username: "me",
                    jmap_url: "",
                    jmap_account_id: None,
                    ews_url: "",
                    incoming_host: "pop.example.com",
                    incoming_port: 995,
                    smtp_host: "smtp.example.com",
                    smtp_port: 465,
                },
                &crate::db::testutil::account_settings(),
            )?;
            Ok(repo::folders::by_role(conn, account_id, "inbox")?
                .unwrap()
                .id)
        })
        .await
        .unwrap();
    refused(
        core.transfer_mail(ActionTarget::Messages(vec![plan]), kept, true)
            .await,
    );
    let mut events = core.bus.subscribe();
    assert_eq!(
        core.transfer_mail(ActionTarget::Messages(vec![plan]), kept, false)
            .await
            .unwrap(),
        1
    );
    let report = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(CoreEvent::TransfersFinished(report)) = events.recv().await {
                return report;
            }
        }
    })
    .await
    .expect("the copy ended");
    assert_eq!(report.failed, 0, "{report:?}");
    let copied = core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT subject FROM messages WHERE folder_id = ?1",
                [kept],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(copied, "Quarterly plan");
    assert_eq!(mail(&core, account_id).await, synced);
}
