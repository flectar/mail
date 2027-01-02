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
    ActionKind, ActionTarget, AddPasswordAccountArgs, Address, AuthKind, ConnectionSecurity,
    MailConnectionSettings, MailProtocol, PerformActionArgs, Provider, QueueSendArgs,
    SaveDraftArgs, View, now_ms,
};
use rusqlite::params;
use std::sync::Arc;
use std::time::Duration;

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
    assert!(config.sends_mail());
    let connection = &config.settings.connection;
    assert_eq!(connection.incoming_security, ConnectionSecurity::Tls);
    assert_eq!(connection.smtp_security, ConnectionSecurity::Tls);
    assert_eq!(connection.trusted_certificate_pem, CERT);

    // It stays an Exchange account.
    let imap = AddPasswordAccountArgs {
        mail_protocol: MailProtocol::Imap,
        ews_url: String::new(),
        incoming_host: "imap.example.com".into(),
        incoming_port: 993,
        ..args("", "s3cret")
    };
    let error = core.add_account_password(imap).await.unwrap_err();
    assert!(error.to_string().contains("switch"), "{error}");
}

/// A core with an Exchange account on a fake server answering from
/// `mailbox`, synced once.
struct Started {
    _server: FakeExchange,
    _directory: tempfile::TempDir,
    core: Core,
    account_id: i64,
}

async fn started(mailbox: &Mailbox) -> Started {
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
    Started {
        _server: server,
        _directory: directory,
        core,
        account_id: account.id,
    }
}

/// Agents read an account as up to date once its worker noted a complete sync.
#[tokio::test]
async fn an_account_is_up_to_date_for_agents_once_it_synced() {
    use crate::agents::sync::AgentSyncState;

    let started = started(&Mailbox::new()).await;
    let folders = started.core.list_folders(Some(started.account_id)).await;
    let folders = folders.unwrap().iter().map(|folder| folder.id).collect();
    let sync = started.core.agent_sync(started.account_id, folders).await;
    let sync = sync.unwrap();
    assert_eq!(sync.state, AgentSyncState::UpToDate);
    assert!(sync.last_complete_sync >= Some(started.core.sync_baseline.of(started.account_id)));
    assert!(sync.folders_not_synced.is_empty());
}

/// A complete sync with the old server tells agents nothing of the new one.
#[tokio::test]
async fn an_edited_account_needs_a_new_complete_sync_for_agents() {
    let started = started(&Mailbox::new()).await;
    let before = started.core.sync_baseline.of(started.account_id);
    started
        .core
        .add_account_password(args(&started._server.url(), "s3cret"))
        .await
        .unwrap();
    assert!(started.core.sync_baseline.of(started.account_id) > before);
}

impl Started {
    /// Takes `kind` on `target`, as the user does.
    async fn act(&self, kind: ActionKind, target: ActionTarget) {
        self.core
            .perform_action(PerformActionArgs {
                kind,
                target,
                params: None,
            })
            .await
            .unwrap();
    }

    /// Syncs the account, which carries out the changes queued first.
    async fn sync(&self) {
        self.core
            .sync_accounts(Some(&[self.account_id]))
            .await
            .unwrap();
    }

    /// The queued work of the account not done.
    async fn unfinished(&self) -> Vec<(String, Option<String>)> {
        let account_id = self.account_id;
        self.core
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT kind, last_error FROM pending_actions
                     WHERE account_id = ?1 AND state <> 'done' ORDER BY id",
                )?;
                Ok(statement
                    .query_map([account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }
}

/// The subjects of `items`, in order.
fn subjects(items: Vec<Mail>) -> Vec<String> {
    let mut subjects = items
        .into_iter()
        .map(|item| item.subject)
        .collect::<Vec<_>>();
    subjects.sort();
    subjects
}

/// Each message of an account as (folder, subject, read).
async fn mail(core: &Core, account_id: i64) -> Vec<(String, String, bool)> {
    core.db
        .read(move |conn| {
            let mut statement = conn.prepare(
                "SELECT f.path, m.subject, m.is_read FROM messages m
                 JOIN folders f ON f.id = m.folder_id
                 WHERE m.account_id = ?1 ORDER BY f.path, m.subject",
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

#[tokio::test]
async fn changes_to_its_mail_reach_the_server() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(2)));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Weekly digest", &ago(3)));
    mailbox.add_item(Mail {
        from: "bo@example.test".into(),
        ..Mail::message("m-3", "f-inbox", "Team lunch", &ago(1))
    });
    mailbox.add_item(Mail {
        is_draft: true,
        is_read: true,
        ..Mail::message("d-1", "f-drafts", "Notes", &ago(1))
    });
    mailbox.add_item(Mail::message("t-1", "f-deleted", "Old offer", &ago(5)));
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    let (plan, plan_thread) = ids(core, account_id, "Quarterly plan").await;
    let (_, lunch_thread) = ids(core, account_id, "Team lunch").await;
    let (draft, _) = ids(core, account_id, "Notes").await;

    account
        .act(
            ActionKind::MarkRead,
            ActionTarget::Threads(vec![plan_thread]),
        )
        .await;
    account
        .act(ActionKind::Star, ActionTarget::Messages(vec![plan]))
        .await;
    account
        .act(ActionKind::Trash, ActionTarget::Threads(vec![lunch_thread]))
        .await;
    core.delete_draft(draft).await.unwrap();
    account.sync().await;
    let flagged = mailbox.item("m-1").unwrap();
    assert!(flagged.is_read && flagged.flagged);
    assert_eq!(
        subjects(mailbox.items_in("f-deleted")),
        ["Notes", "Old offer", "Team lunch"]
    );

    core.empty_trash(Some(account_id)).await.unwrap();
    core.mark_all_read(View::Inbox, None, Some(account_id), None, None, None)
        .await
        .unwrap();
    account.sync().await;
    assert!(mailbox.items_in("f-deleted").is_empty());
    let deleted = mailbox.deletions();
    assert_eq!(deleted.len(), 3);
    assert!(
        deleted.iter().all(|(_, how)| how == "SoftDelete"),
        "{deleted:?}"
    );
    assert!(mailbox.item("m-2").unwrap().is_read);

    // Blocking a sender moves their mail in the Inbox to Junk Email.
    core.block_sender("ana@example.test").await.unwrap();
    account.sync().await;
    assert_eq!(
        subjects(mailbox.items_in("f-junk")),
        ["Quarterly plan", "Weekly digest"]
    );
    assert_eq!(account.unfinished().await, []);
    assert_eq!(
        mail(core, account_id).await,
        vec![
            ("Junk Email".to_owned(), "Quarterly plan".to_owned(), true),
            ("Junk Email".to_owned(), "Weekly digest".to_owned(), true),
        ]
    );
}

#[tokio::test]
async fn mail_sent_from_here_goes_once_and_its_copy_on_the_server_is_it() {
    let mailbox = Mailbox::new();
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    let address = |email: &str| Address {
        name: None,
        email: email.into(),
    };
    let draft_id = core
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id,
            from: None,
            to: vec![address("bo@example.test")],
            cc: Vec::new(),
            bcc: vec![address("cy@example.test")],
            subject: "Quarterly plan".into(),
            body_text: "The numbers are in.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    let queued = core
        .queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(now_ms()),
            remind_at: None,
        })
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(20),
        core.wait_for_send(queued.action_id),
    )
    .await
    .expect("the send ended")
    .unwrap();
    let sent = mailbox.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].saved);
    assert_eq!(sent[0].bcc, ["cy@example.test"]);
    assert!(sent[0].mime.contains("The numbers are in."));
    assert!(
        !sent[0]
            .mime
            .to_ascii_lowercase()
            .contains("cy@example.test"),
        "{}",
        sent[0].mime
    );

    // The copy the server filed is the message sent here, which changes
    // reach.
    account.sync().await;
    assert_eq!(
        mail(core, account_id).await,
        vec![("Sent Items".to_owned(), "Quarterly plan".to_owned(), true)]
    );
    let [copy] = <[Mail; 1]>::try_from(mailbox.items_in("f-sent")).unwrap();
    account
        .act(ActionKind::Star, ActionTarget::Messages(vec![draft_id]))
        .await;
    account.sync().await;
    assert!(mailbox.item(&copy.id).unwrap().flagged);
    assert_eq!(mailbox.sent().len(), 1);
    assert_eq!(account.unfinished().await, []);
}

#[tokio::test]
async fn mail_moved_to_an_account_kept_here_leaves_the_server() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(2)));
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    let (plan, _) = ids(core, account_id, "Quarterly plan").await;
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
    let mut events = core.bus.subscribe();
    assert_eq!(
        core.transfer_mail(ActionTarget::Messages(vec![plan]), kept, true)
            .await
            .unwrap()
            .started,
        1
    );
    let report = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(CoreEvent::TransfersFinished(report)) = events.recv().await {
                return report;
            }
        }
    })
    .await
    .expect("the move ended");
    assert_eq!(report.failed, 0, "{report:?}");
    account.sync().await;
    assert!(mailbox.item("m-1").is_none());
    assert_eq!(
        mailbox.deletions(),
        [("m-1".to_owned(), "SoftDelete".to_owned())]
    );
    assert!(mail(core, account_id).await.is_empty());
    let moved = core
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
    assert_eq!(moved, "Quarterly plan");
}

/// An account without an archive folder says so. A folder made for it here is
/// the archive at once.
#[tokio::test]
async fn a_folder_made_for_the_archive_takes_mail_at_once() {
    let mailbox = Mailbox::new();
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    let thread = core
        .db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO threads (account_id, subject_norm, last_message_at, message_count)
                 VALUES (?1, 'plans', 1, 1)",
                [account_id],
            )?;
            let thread = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO messages (account_id, thread_id, folder_id, subject, from_addr, date)
                 SELECT ?1, ?2, id, 'Plans', 'ana@example.org', 1 FROM folders
                 WHERE account_id = ?1 AND role = 'inbox'",
                [account_id, thread],
            )?;
            Ok(thread)
        })
        .await
        .unwrap();
    let archive = || {
        core.perform_action(crate::models::PerformActionArgs {
            kind: crate::models::ActionKind::Archive,
            target: crate::models::ActionTarget::Threads(vec![thread]),
            params: None,
        })
    };
    match archive().await.unwrap_err() {
        CoreError::NoArchive(address) => assert_eq!(address, "ana@example.com"),
        error => panic!("{error}"),
    }
    // Not only once a sync has found it.
    core.stop_actor(account_id).await;
    let [name, _] = crate::models::roles::ARCHIVE_NAMES;
    core.create_folder(account_id, None, name.into())
        .await
        .unwrap();
    assert_eq!(archive().await.unwrap().action_ids.len(), 1);
}

#[tokio::test]
async fn deleting_an_exchange_folder_keeps_an_unrelated_folder_with_the_same_path_prefix() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("work", super::test_mailbox::ROOT, "Work");
    mailbox.add_folder("child", "work", "Receipts");
    mailbox.add_folder("other", super::test_mailbox::ROOT, "Work / Notes");
    mailbox.add_item(Mail::message("note", "other", "Keep", &ago(2)));
    let account = started(&mailbox).await;
    let (core, id) = (&account.core, account.account_id);
    let root = core
        .db
        .read(move |conn| Ok(repo::ews::by_ews_id(conn, id, "work")?.unwrap()))
        .await
        .unwrap();
    core.delete_folder(root).await.unwrap();
    assert!(mailbox.folder("work").is_none());
    assert!(mailbox.folder("other").is_some());
    core.db
        .read(move |conn| {
            assert!(repo::ews::by_ews_id(conn, id, "work")?.is_none());
            assert!(repo::ews::by_ews_id(conn, id, "child")?.is_none());
            let other = repo::ews::by_ews_id(conn, id, "other")?.unwrap();
            assert_eq!(repo::folders::messages_in(conn, other)?.len(), 1);
            assert!(
                repo::ews::tree(conn, id)?
                    .iter()
                    .any(|f| f.ews_id == "other")
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn renaming_a_top_level_exchange_folder_with_a_slash_keeps_it_at_the_top() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("work", super::test_mailbox::ROOT, "Work");
    mailbox.add_folder("other", super::test_mailbox::ROOT, "Work / Notes");
    mailbox.add_folder("child", "other", "Receipts");
    let account = started(&mailbox).await;
    let (core, id) = (&account.core, account.account_id);
    let root = core
        .db
        .read(move |conn| Ok(repo::ews::by_ews_id(conn, id, "other")?.unwrap()))
        .await
        .unwrap();
    core.rename_folder(root, "Team".into()).await.unwrap();
    assert_eq!(mailbox.folder("other").unwrap().name, "Team");
    let check = || async {
        core.db
            .read(move |conn| {
                let folder = |remote| {
                    let local = repo::ews::by_ews_id(conn, id, remote).unwrap().unwrap();
                    repo::folders::get(conn, local).unwrap().unwrap()
                };
                assert_eq!(folder("work").path, "Work");
                assert_eq!(folder("other").path, "Team");
                assert_eq!(folder("other").parent_id, None);
                assert_eq!(folder("child").path, "Team / Receipts");
                assert_eq!(folder("child").parent_id, Some(root));
                Ok(())
            })
            .await
            .unwrap();
    };
    check().await;
    account.sync().await;
    check().await;
}

#[tokio::test]
async fn its_folders_are_made_renamed_and_deleted_on_the_server() {
    let mailbox = Mailbox::new();
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    let folder = |path: &'static str| async move {
        core.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT id FROM folders WHERE account_id = ?1 AND path = ?2",
                        params![account_id, path],
                        |row| row.get::<_, i64>(0),
                    )
                    .ok())
            })
            .await
            .unwrap()
    };

    core.create_folder(account_id, None, "Projects".into())
        .await
        .unwrap();
    let projects = folder("Projects").await.unwrap();
    core.create_folder(account_id, Some(projects), "2026".into())
        .await
        .unwrap();
    let year = folder("Projects / 2026").await.unwrap();
    let [made] = <[_; 1]>::try_from(mailbox.folders_named("Projects")).unwrap();
    let [inside] = <[_; 1]>::try_from(mailbox.folders_named("2026")).unwrap();
    assert_eq!(inside.parent, made.id);
    // A name the server has there already, or one with the separator in
    // it, is turned down.
    let taken = core
        .create_folder(account_id, None, "projects".into())
        .await
        .unwrap_err();
    assert!(taken.to_string().contains("exists"), "{taken}");
    assert!(
        core.create_folder(account_id, None, "A / B".into())
            .await
            .is_err()
    );

    core.rename_folder(projects, "Work".into()).await.unwrap();
    assert_eq!(mailbox.folder(&made.id).unwrap().name, "Work");
    assert_eq!(folder("Work").await, Some(projects));
    assert_eq!(folder("Work / 2026").await, Some(year));
    // The sync finds it as it is.
    account.sync().await;
    assert_eq!(folder("Work").await, Some(projects));

    core.delete_folder(projects).await.unwrap();
    assert!(mailbox.folder(&made.id).is_none() && mailbox.folder(&inside.id).is_none());
    assert_eq!(folder("Work").await, None);
    assert_eq!(folder("Work / 2026").await, None);
    account.sync().await;
    assert_eq!(folder("Work").await, None);
}

/// A folder isn't deleted while the server still has mail in it that was moved
/// out of it here.
#[tokio::test]
async fn a_folder_is_not_deleted_while_mail_is_leaving_it() {
    let mailbox = Mailbox::new();
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    core.create_folder(account_id, None, "Projects".into())
        .await
        .unwrap();
    let [made] = <[_; 1]>::try_from(mailbox.folders_named("Projects")).unwrap();
    mailbox.add_item(Mail::message("p-1", &made.id, "Kept", &ago(2)));
    account.sync().await;
    let (kept, _) = ids(core, account_id, "Kept").await;
    let [projects, inbox] = core
        .db
        .read(move |conn| {
            let folders = repo::folders::list(conn, Some(account_id))?;
            let id = |path: &str| {
                folders
                    .iter()
                    .find(|folder| folder.path == path)
                    .unwrap()
                    .id
            };
            let inbox = repo::folders::by_role(conn, account_id, "inbox")?.unwrap();
            Ok([id("Projects"), inbox.id])
        })
        .await
        .unwrap();

    mailbox.refuse("MoveItem", "ErrorInsufficientResources");
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Move,
        target: ActionTarget::Messages(vec![kept]),
        params: Some(crate::models::ActionParams {
            target_folder_id: Some(inbox),
            ..Default::default()
        }),
    })
    .await
    .unwrap();
    let refused = core.delete_folder(projects).await;
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    assert!(mailbox.folder(&made.id).is_some());
    let deadline = now_ms() + 30_000;
    while !account.unfinished().await.is_empty() && now_ms() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    core.delete_folder(projects).await.unwrap();
    assert!(mailbox.folder(&made.id).is_none());
    assert_eq!(subjects(mailbox.items_in("f-inbox")), ["Kept"]);
}

/// A message taken out of Deleted Items stays there on the server while its
/// move waits for the next try. Emptying the folder waits for it, and then
/// goes by itself (#1336).
#[tokio::test]
async fn empty_trash_waits_for_a_move_out_of_trash() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("t-1", "f-deleted", "Kept", &ago(2)));
    mailbox.add_item(Mail::message("t-2", "f-deleted", "Old offer", &ago(3)));
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    let (kept, _) = ids(core, account_id, "Kept").await;
    let inbox = core
        .db
        .read(move |conn| repo::folders::by_role(conn, account_id, "inbox"))
        .await
        .unwrap()
        .unwrap();

    mailbox.refuse("MoveItem", "ErrorInsufficientResources");
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Move,
        target: ActionTarget::Messages(vec![kept]),
        params: Some(crate::models::ActionParams {
            target_folder_id: Some(inbox.id),
            ..Default::default()
        }),
    })
    .await
    .unwrap();
    core.empty_trash(Some(account_id)).await.unwrap();
    let deadline = now_ms() + 30_000;
    while !account.unfinished().await.is_empty() && now_ms() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(account.unfinished().await, []);
    assert_eq!(subjects(mailbox.items_in("f-inbox")), ["Kept"]);
    assert!(mailbox.items_in("f-deleted").is_empty());
    assert_eq!(mailbox.requests("MoveItem").len(), 2);
}

/// Archiving by month makes the folders when the change goes out. A server
/// that refuses one gets the mail into the Archive.
#[tokio::test]
async fn archiving_by_month_makes_the_folders_on_the_server() {
    use crate::archive_by_date::ArchiveBy;
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", super::test_mailbox::ROOT, "Archive");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(2)));
    let account = started(&mailbox).await;
    let (core, account_id) = (&account.core, account.account_id);
    core.set_archive_by(account_id, ArchiveBy::Month)
        .await
        .unwrap();
    let (thread, date) = core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT thread_id, date FROM messages WHERE account_id = ?1",
                [account_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        })
        .await
        .unwrap();
    let date = chrono::DateTime::from_timestamp_millis(date).unwrap();
    let month = date
        .with_timezone(&chrono::Local)
        .format("%Y-%m")
        .to_string();
    let archive = || account.act(ActionKind::Archive, ActionTarget::Threads(vec![thread]));

    mailbox.refuse("CreateFolder", "ErrorAccessDenied");
    archive().await;
    account.sync().await;
    assert_eq!(mailbox.items_in("f-archive").len(), 1);
    assert!(core.archive_by(account_id).await.unwrap().refused.is_some());

    assert!(core.undo_last().await.unwrap());
    account.sync().await;
    assert_eq!(mailbox.items_in("f-inbox").len(), 1);

    archive().await;
    account.sync().await;
    let [made] = <[_; 1]>::try_from(mailbox.folders_named(&month)).unwrap();
    let [year] = <[_; 1]>::try_from(mailbox.folders_named(&month[..4])).unwrap();
    assert_eq!((made.parent, &*year.parent), (year.id, "f-archive"));
    assert_eq!(mailbox.items_in(&made.id).len(), 1);
    assert_eq!(core.archive_by(account_id).await.unwrap().refused, None);
    assert_eq!(account.unfinished().await, []);

    assert!(core.undo_last().await.unwrap());
    account.sync().await;
    assert_eq!(mailbox.items_in("f-inbox").len(), 1);
}
