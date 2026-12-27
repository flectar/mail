//! The folders by date that the queue makes in an Archive.

use super::stand_in::{Mailboxes, Server, Ways, stored};
use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::archive_by_date::{ArchiveBy, ArchiveChoice};
use crate::models::{ActionKind, ActionTarget, PerformActionArgs};
use crate::sync::engine::AccountHandle;
use crate::{Core, config::Paths, db::testutil};
use std::sync::Arc;

/// The middle of June 2026, so that no time zone moves it to another month.
const JUNE_2026: i64 = 1_781_524_800_000;

/// The mail at the start: a message in the Inbox, and an Archive with "."
/// between folder names.
fn mailboxes() -> Mailboxes {
    Mailboxes::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        ("Archive".into(), (1, Vec::new())),
    ])
}

struct Accounts {
    core: Core,
    /// Each with the conversation in its Inbox.
    accounts: Vec<(AccountConfig, i64)>,
    _directory: tempfile::TempDir,
}

/// Two accounts that archive by month, each with a message in its Inbox. No
/// sync runs.
async fn accounts() -> Accounts {
    let directory = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                   SELECT 2, 'other@test.dev', provider, auth_kind, username, incoming_host,
                          incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                          settings_json
                   FROM accounts WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, role) VALUES (2, 2, 'INBOX', 'inbox');
                 INSERT INTO folders (id, account_id, path, role)
                   VALUES (3, 1, 'Archive', 'archive'), (4, 2, 'Archive', 'archive');
                 UPDATE folders SET uidvalidity = 7, delimiter = '.';",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut accounts = Vec::new();
    for account in [1, 2] {
        core.set_archive_by(account, ArchiveBy::Month)
            .await
            .unwrap();
        let added = core.db.write(move |conn| {
            let (thread, message) = testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE threads SET account_id = ?2 WHERE id = ?1",
                [thread, account],
            )?;
            conn.execute(
                "UPDATE messages SET account_id = ?2, folder_id = ?2, uid = 5, date = ?3,
                                     internal_date = ?3, message_id = 'plans@test.dev'
                 WHERE id = ?1",
                [message, account, JUNE_2026],
            )?;
            Ok((repo::accounts::get_config(conn, account)?.unwrap(), thread))
        });
        accounts.push(added.await.unwrap());
    }
    Accounts {
        core,
        accounts,
        _directory: directory,
    }
}

impl Accounts {
    async fn act(&self, kind: ActionKind, account: usize) {
        self.core
            .perform_action(PerformActionArgs {
                kind,
                target: ActionTarget::Threads(vec![self.accounts[account].1]),
                params: None,
            })
            .await
            .unwrap();
    }

    /// Carries out what waits of an account on its `server`.
    async fn run(&self, account: usize, server: &Server) -> Result<ActionSliceResult> {
        let mut session = server.connect().await;
        execute_due(
            &self.core.sync_ctx(),
            &self.accounts[account].0,
            &mut session,
            None,
        )
        .await
    }

    /// The folder the account's message is in here.
    async fn here(&self, account: usize) -> String {
        let thread = self.accounts[account].1;
        self.core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT f.path FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.thread_id = ?1",
                    [thread],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    async fn choice(&self, account: usize) -> ArchiveChoice {
        let id = self.accounts[account].0.id;
        self.core.archive_by(id).await.unwrap()
    }
}

/// The names of the mailboxes with mail on the server.
fn there(server: &Server) -> Vec<String> {
    let mailboxes = server.mailboxes().into_iter();
    let filled = mailboxes.filter(|(_, (_, mail))| !mail.is_empty());
    filled.map(|(name, _)| name).collect()
}

/// Without a connection the mail is archived at once. The folder is made when
/// the server is back, and the mail goes from the Inbox right into it.
#[tokio::test]
async fn a_missing_folder_is_made_when_the_move_goes_out() {
    let on = accounts().await;
    on.act(ActionKind::Archive, 0).await;
    assert_eq!(on.here(0).await, "Archive");

    let server = Server::start(mailboxes()).await;
    on.run(0, &server).await.unwrap();
    let month = "Archive.2026.2026-06";
    assert_eq!(there(&server), [month]);
    assert_eq!(on.here(0).await, month);
    let commands = server.commands();
    let moves = commands.iter().filter(|it| it.starts_with("UID MOVE"));
    assert_eq!(moves.count(), 1, "{commands:?}");
    assert!(
        commands
            .iter()
            .any(|it| it.starts_with("SUBSCRIBE") && it.contains(month)),
        "{commands:?}"
    );
    assert_eq!(on.choice(0).await.refused, None);

    assert!(on.core.undo_last().await.unwrap());
    on.run(0, &server).await.unwrap();
    assert_eq!(there(&server), ["INBOX"]);
    assert_eq!(on.here(0).await, "INBOX");
}

#[tokio::test]
async fn mail_taken_back_or_moved_on_needs_no_folder() {
    let on = accounts().await;
    let server = Server::start(mailboxes()).await;
    on.act(ActionKind::Archive, 0).await;
    assert!(on.core.undo_last().await.unwrap());
    assert_eq!(on.here(0).await, "INBOX");
    on.act(ActionKind::Archive, 0).await;
    on.act(ActionKind::Unarchive, 0).await;
    while on.run(0, &server).await.unwrap().processed > 0 {}
    assert_eq!(there(&server), ["INBOX"]);
    assert_eq!(server.mailboxes().len(), 2);
}

/// The mail ends in the Archive, Folders can say why, and the other account's
/// mail is none the worse for it.
#[tokio::test]
async fn a_refused_folder_leaves_the_mail_in_the_archive() {
    let on = accounts().await;
    on.act(ActionKind::Archive, 0).await;
    on.act(ActionKind::Archive, 1).await;
    let refusing = Ways {
        answers: vec![("CREATE", "NO [NOPERM] No folders in here")],
        ..Ways::default()
    };
    let refusing = Server::with(mailboxes(), refusing).await;
    let other = Server::start(mailboxes()).await;
    on.run(0, &refusing).await.unwrap();
    on.run(1, &other).await.unwrap();
    assert_eq!(there(&refusing), ["Archive"]);
    assert_eq!(on.here(0).await, "Archive");
    let refused = on.choice(0).await.refused.unwrap();
    assert!(refused.contains("No folders in here"), "{refused}");
    assert_eq!(there(&other), ["Archive.2026.2026-06"]);
    assert_eq!(on.here(1).await, "Archive.2026.2026-06");
    assert_eq!(on.choice(1).await.refused, None);
}

#[tokio::test]
async fn a_folder_another_device_made_is_used() {
    let on = accounts().await;
    on.act(ActionKind::Archive, 0).await;
    let mut mailboxes = mailboxes();
    mailboxes.insert("Archive.2026".into(), (1, Vec::new()));
    let server = Server::start(mailboxes).await;
    on.run(0, &server).await.unwrap();
    assert_eq!(there(&server), ["Archive.2026.2026-06"]);
    assert_eq!(on.choice(0).await.refused, None);
}

/// A server that hangs up each time it is to make a folder doesn't hold up
/// the mail for good.
#[tokio::test]
async fn a_connection_that_breaks_each_time_ends_in_the_archive() {
    let on = accounts().await;
    on.act(ActionKind::Archive, 0).await;
    let server = Server::start(mailboxes()).await;
    for _ in 0..3 {
        server.now(|ways| {
            ways.answers = vec![("CREATE", "NO [NOPERM] No")];
            ways.gone_after = Some("CREATE");
        });
        on.run(0, &server).await.unwrap_err();
        assert_eq!(there(&server), ["INBOX"]);
    }
    on.run(0, &server).await.unwrap();
    assert_eq!(there(&server), ["Archive"]);
    assert_eq!(on.here(0).await, "Archive");
}

/// A server that is busy is asked three times before the mail stays in the
/// Archive (RFC 5530).
#[tokio::test]
async fn a_server_that_cannot_make_a_folder_right_now_is_asked_again() {
    for reply in [
        "NO [UNAVAILABLE] Storage is down",
        "NO [INUSE] Someone else is at it",
    ] {
        for (busy, home) in [(2, "Archive.2026.2026-06"), (3, "Archive")] {
            let on = accounts().await;
            on.act(ActionKind::Archive, 0).await;
            let server = Server::start(mailboxes()).await;
            server.now(|ways| ways.answers = vec![("CREATE", reply)]);
            for _ in 0..busy {
                on.run(0, &server).await.unwrap_err();
                assert_eq!(there(&server), ["INBOX"]);
            }
            server.now(|ways| ways.answers.clear());
            on.run(0, &server).await.unwrap();
            assert_eq!(there(&server), [home], "{reply}");
            assert_eq!(on.here(0).await, home);
            assert_eq!(on.choice(0).await.refused.is_some(), home == "Archive");
        }
    }
}

/// The folder is there, so the mail goes into it even if the server won't
/// subscribe to it now.
#[tokio::test]
async fn a_folder_that_cannot_be_subscribed_to_is_used() {
    let on = accounts().await;
    on.act(ActionKind::Archive, 0).await;
    let server = Server::start(mailboxes()).await;
    server.now(|ways| ways.answers = vec![("SUBSCRIBE", "NO [UNAVAILABLE] Later")]);
    on.run(0, &server).await.unwrap();
    assert_eq!(there(&server), ["Archive.2026.2026-06"]);
    assert_eq!(on.choice(0).await.refused, None);
}

/// A folder of this name could have been left out of sync. The worker that
/// runs hears that it syncs again.
#[tokio::test]
async fn the_worker_hears_of_a_folder_that_syncs_again() {
    let on = accounts().await;
    let month = "Archive.2026.2026-06";
    let left_out = on.core.db.write(move |conn| {
        let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
        settings.unsynced_folders = [month.to_owned(), "Lists".to_owned()].into();
        repo::accounts::set_settings(conn, 1, &settings)?;
        Ok(settings)
    });
    let (handle, heard) = AccountHandle::for_test_settings(1, left_out.await.unwrap());
    on.core.handles.write().await.insert(1, handle);
    on.act(ActionKind::Archive, 0).await;
    let server = Server::start(mailboxes()).await;
    on.run(0, &server).await.unwrap();
    assert_eq!(there(&server), [month]);
    let unsynced = heard.borrow().unsynced_folders.clone();
    assert_eq!(unsynced, ["Lists".to_owned()].into());
}
