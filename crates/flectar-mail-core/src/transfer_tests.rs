use super::*;
use crate::config::Paths;
use crate::mail_import::{
    Destination, MailImportProgress, MailImportRequest, MailSource, scan_folder,
};
use crate::models::{AuthKind, Provider};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::{broadcast, watch};

fn message(id: &str, subject: &str, status: &str) -> String {
    format!(
        "From ana@example.org Fri Jan  5 10:00:00 2024\r\n\
         From: Ana <ana@example.org>\r\nTo: me@example.com\r\nSubject: {subject}\r\n\
         Date: Fri, 05 Jan 2024 10:00:00 +0000\r\nMessage-ID: <{id}@example.org>\r\n\
         X-Mozilla-Status: {status}\r\n\r\nHello.\r\n\r\n"
    )
}

/// Mail of a POP3 account, which this app keeps itself, and local mail with
/// a folder to transfer it to.
struct Accounts {
    _directory: tempfile::TempDir,
    core: crate::Core,
    pop3: i64,
    local: i64,
    events: broadcast::Receiver<CoreEvent>,
}

async fn import(core: &crate::Core, source: &MailSource, destination: Destination) -> i64 {
    let (progress, _) = watch::channel(MailImportProgress::default());
    core.import_mail(
        MailImportRequest {
            source: source.clone(),
            folders: (0..source.folders.len()).collect(),
            destination,
            parent_folder: None,
            loose_folder_name: "Imported".into(),
            own_addresses: Vec::new(),
        },
        progress,
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap()
    .account_id
}

/// A POP3 account with a read and starred receipt and an unread itinerary
/// in its Inbox, and no local mail yet.
async fn pop3_mail(directory: &tempfile::TempDir) -> (crate::Core, i64) {
    let core = crate::Core::start_mail_ui(Paths::for_tests(directory.path()))
        .await
        .unwrap();
    let pop3 = core
        .db
        .write(|conn| {
            repo::accounts::insert(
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
            )
        })
        .await
        .unwrap();
    let files = tempfile::tempdir().unwrap();
    let write = |name: &str, contents: String| {
        std::fs::write(files.path().join(name), contents).unwrap();
    };
    // Read and starred, and unread.
    write(
        "Inbox",
        message("a", "Receipt", "0005") + &message("b", "Itinerary", "0000"),
    );
    import(
        &core,
        &scan_folder(files.path()).unwrap(),
        Destination::Account(pop3),
    )
    .await;
    (core, pop3)
}

async fn accounts(directory: tempfile::TempDir) -> Accounts {
    let (core, pop3) = pop3_mail(&directory).await;
    let local_files = tempfile::tempdir().unwrap();
    std::fs::write(
        local_files.path().join("Trips"),
        message("z", "Older trip", "0001"),
    )
    .unwrap();
    let local = import(
        &core,
        &scan_folder(local_files.path()).unwrap(),
        Destination::Local,
    )
    .await;
    let events = core.bus.subscribe();
    Accounts {
        _directory: directory,
        core,
        pop3,
        local,
        events,
    }
}

impl Accounts {
    async fn folder(&self, account_id: i64, path: &'static str) -> i64 {
        self.core
            .db
            .read(move |conn| {
                Ok(repo::folders::list(conn, Some(account_id))?
                    .into_iter()
                    .find(|folder| folder.path == path)
                    .map(|folder| folder.id))
            })
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no folder {path}"))
    }

    async fn message(&self, account_id: i64, subject: &'static str) -> Option<i64> {
        self.core
            .db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT id FROM messages WHERE account_id = ?1 AND subject = ?2",
                        params![account_id, subject],
                        |row| row.get(0),
                    )
                    .optional()?)
            })
            .await
            .unwrap()
    }

    /// (folder, subject, read, starred, date) of each of an account's
    /// messages.
    async fn mail(&self, account_id: i64) -> Vec<(String, String, bool, bool, i64)> {
        self.core
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT f.path, m.subject, m.is_read, m.is_starred, m.date
                     FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.account_id = ?1 ORDER BY f.path, m.subject",
                )?;
                Ok(statement
                    .query_map([account_id], |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    /// What became of the next run of transfers.
    async fn report(&mut self) -> TransferReport {
        let wait = async {
            loop {
                if let Ok(CoreEvent::TransfersFinished(report)) = self.events.recv().await {
                    return report;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait)
            .await
            .expect("the transfers ended")
    }

    async fn transfers(&self) -> i64 {
        self.core
            .db
            .read(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM mail_transfers", [], |row| row.get(0))?)
            })
            .await
            .unwrap()
    }

    fn transfer_files(&self) -> usize {
        std::fs::read_dir(self.core.paths.transfers_dir()).map_or(0, |files| files.count())
    }
}

/// 2024-01-05 10:00 UTC, the messages' date.
const DATE: i64 = 1_704_448_800_000;

#[tokio::test]
async fn a_move_to_another_account_keeps_the_message_and_its_state() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let trips = accounts.folder(accounts.local, "Trips").await;

    let transferring = accounts
        .core
        .transfer_mail(ActionTarget::Messages(vec![receipt]), trips, true)
        .await
        .unwrap();

    assert_eq!(transferring.started, 1);
    assert_eq!(
        accounts.report().await,
        TransferReport {
            moved: 1,
            ..TransferReport::default()
        }
    );
    assert_eq!(
        accounts.mail(accounts.local).await,
        [
            ("Trips".into(), "Older trip".into(), true, false, DATE),
            ("Trips".into(), "Receipt".into(), true, true, DATE),
        ],
        "the copy keeps its date and its read and starred states"
    );
    assert_eq!(
        accounts.mail(accounts.pop3).await,
        [("Inbox".into(), "Itinerary".into(), false, false, DATE)],
        "the original goes once the copy is in place"
    );
    assert_eq!(accounts.transfers().await, 0);
    assert_eq!(accounts.transfer_files(), 0);
}

#[tokio::test]
async fn mail_goes_to_another_account_only_as_both_folders_allow() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let inbox = accounts.folder(accounts.pop3, "Inbox").await;
    let trips = accounts.folder(accounts.local, "Trips").await;
    let transfer = |is_move| {
        let mail = ActionTarget::Messages(vec![receipt]);
        accounts.core.transfer_mail(mail, trips, is_move)
    };
    let allow = |folder: i64, right: &'static str, allowed: bool| {
        accounts.core.db.write(move |conn| {
            conn.execute(
                &format!("UPDATE folders SET {right} = ?2 WHERE id = ?1"),
                params![folder, allowed],
            )?;
            Ok(())
        })
    };

    allow(trips, "can_add_mail", false).await.unwrap();
    for is_move in [false, true] {
        let refused = transfer(is_move).await;
        assert!(
            matches!(refused, Err(CoreError::NotAllowed(ActionKind::Copy))),
            "{refused:?}"
        );
    }
    allow(trips, "can_add_mail", true).await.unwrap();
    // Mail that has to stay where it is can still be copied.
    allow(inbox, "can_remove_mail", false).await.unwrap();
    let refused = transfer(true).await;
    assert!(
        matches!(refused, Err(CoreError::NotAllowed(ActionKind::Move))),
        "{refused:?}"
    );
    assert_eq!(transfer(false).await.unwrap().started, 1);
    assert_eq!(
        accounts.report().await,
        TransferReport {
            copied: 1,
            ..TransferReport::default()
        }
    );
}

#[tokio::test]
async fn a_move_to_another_account_leaves_what_a_folder_keeps() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await;
    let trips = accounts.folder(accounts.local, "Trips").await;
    // The receipt is in a second folder, which doesn't let it out.
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO folders (account_id, path, can_remove_mail)
                 SELECT account_id, 'Keeps', 0 FROM messages WHERE id = ?1",
                [receipt],
            )?;
            conn.execute(
                "INSERT INTO message_folders (message_id, folder_id)
                 VALUES (?1, last_insert_rowid())",
                [receipt],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let both = ActionTarget::Messages(vec![receipt, itinerary.unwrap()]);
    assert_eq!(
        accounts
            .core
            .transfer_mail(both, trips, true)
            .await
            .unwrap(),
        Transferring {
            started: 1,
            refused: vec![receipt],
        }
    );
    assert_eq!(
        accounts.report().await,
        TransferReport {
            moved: 1,
            ..TransferReport::default()
        }
    );
    assert_eq!(
        accounts.message(accounts.pop3, "Receipt").await,
        Some(receipt)
    );
    assert_eq!(accounts.message(accounts.pop3, "Itinerary").await, None);
}

#[tokio::test]
async fn mail_moves_to_a_folder_made_on_this_device_before_it_held_any() {
    let directory = tempfile::tempdir().unwrap();
    let (core, pop3) = pop3_mail(&directory).await;
    assert_eq!(core.local_mail().await.unwrap(), None);

    // A folder that can't be made leaves no local mail behind. Its Trash
    // comes with it, so that name is taken.
    for name in ["Trash", "  ", "Bills/2024"] {
        assert!(
            core.create_device_folder(name.into()).await.is_err(),
            "{name:?} is refused"
        );
    }
    assert_eq!(core.local_mail().await.unwrap(), None);

    let kept = core.create_device_folder("Kept".into()).await.unwrap();
    let local = core
        .local_mail()
        .await
        .unwrap()
        .expect("local mail started");
    assert_eq!((local.messages, local.bytes), (0, 0));
    core.create_device_folder("Receipts".into()).await.unwrap();
    assert!(core.create_device_folder("Kept".into()).await.is_err());
    let events = core.bus.subscribe();
    let mut accounts = Accounts {
        _directory: directory,
        core,
        pop3,
        local: local.account_id,
        events,
    };
    let folders = accounts
        .core
        .db
        .read(move |conn| repo::folders::list(conn, Some(local.account_id)))
        .await
        .unwrap();
    let mut paths = folders
        .iter()
        .map(|folder| folder.path.as_str())
        .collect::<Vec<_>>();
    paths.sort_unstable();
    assert_eq!(paths, ["Kept", "Receipts", "Trash"]);

    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    accounts
        .core
        .transfer_mail(ActionTarget::Messages(vec![receipt]), kept, true)
        .await
        .unwrap();
    assert_eq!(
        accounts.report().await,
        TransferReport {
            moved: 1,
            ..TransferReport::default()
        }
    );
    assert_eq!(
        accounts.mail(accounts.local).await,
        [("Kept".into(), "Receipt".into(), true, true, DATE)]
    );
    assert_eq!(
        accounts.mail(accounts.pop3).await,
        [("Inbox".into(), "Itinerary".into(), false, false, DATE)]
    );

    // Its worker runs as after an import: emptying its Trash finishes on
    // this device.
    let moved = accounts.message(accounts.local, "Receipt").await.unwrap();
    accounts
        .core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Messages(vec![moved]),
            params: None,
        })
        .await
        .unwrap();
    accounts
        .core
        .empty_trash(Some(accounts.local))
        .await
        .unwrap();
    let deadline = now_ms() + 10_000;
    while !accounts.mail(accounts.local).await.is_empty() && now_ms() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(accounts.mail(accounts.local).await.is_empty());
}

#[tokio::test]
async fn a_copy_leaves_the_original_and_is_made_once() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let pop3 = accounts.pop3;
    let trips = accounts.folder(accounts.local, "Trips").await;
    let inbox = accounts.folder(pop3, "Inbox").await;
    let thread = |subject: &'static str| {
        let core = accounts.core.clone();
        async move {
            core.db
                .read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT thread_id FROM messages WHERE account_id = ?1 AND subject = ?2",
                        params![pop3, subject],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap()
        }
    };
    let conversation = ActionTarget::Threads(vec![thread("Itinerary").await]);

    assert_eq!(
        accounts
            .core
            .transfer_mail(conversation.clone(), trips, false)
            .await
            .unwrap()
            .started,
        1
    );
    assert_eq!(
        accounts.report().await,
        TransferReport {
            copied: 1,
            ..TransferReport::default()
        }
    );
    assert_eq!(
        accounts.mail(pop3).await.len(),
        2,
        "a copy leaves the original"
    );

    // The same copy again finds it there.
    accounts
        .core
        .transfer_mail(conversation, trips, false)
        .await
        .unwrap();
    assert_eq!(
        accounts.report().await,
        TransferReport {
            present: 1,
            ..TransferReport::default()
        }
    );
    assert_eq!(accounts.mail(accounts.local).await.len(), 2);

    // Mail already in the folder's account doesn't transfer.
    let receipt = accounts.message(pop3, "Receipt").await.unwrap();
    assert_eq!(
        accounts
            .core
            .transfer_mail(ActionTarget::Messages(vec![receipt]), inbox, true)
            .await
            .unwrap()
            .started,
        0
    );
}

#[tokio::test]
async fn a_transfer_a_restart_interrupted_carries_on_from_its_stage() {
    let directory = tempfile::tempdir().unwrap();
    // A file no transfer refers to any more.
    let paths = Paths::for_tests(directory.path());
    std::fs::create_dir_all(paths.transfers_dir()).unwrap();
    let stray = paths.transfers_dir().join("7.eml");
    std::fs::write(&stray, "left over").unwrap();
    let mut accounts = accounts(directory).await;
    let pop3 = accounts.pop3;
    let receipt = accounts.message(pop3, "Receipt").await.unwrap();
    let trips = accounts.folder(accounts.local, "Trips").await;
    assert!(!stray.exists(), "a stray file goes when the app starts");

    // A move fetched before the app stopped, from a message since gone
    // from its folder: the upload carries on from the fetched file.
    let original = accounts
        .core
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, receipt)?.unwrap().raw_path))
        .await
        .unwrap()
        .unwrap();
    let staged = paths.transfers_dir().join("1.eml");
    std::fs::copy(&original, &staged).unwrap();
    let staged_path = staged.to_string_lossy().into_owned();
    accounts
        .core
        .db
        .write(move |conn| {
            let id = repo::transfers::insert(
                conn,
                &NewTransfer {
                    source_message_id: receipt,
                    source_account_id: pop3,
                    target_folder_id: trips,
                    is_move: true,
                    rfc_message_id: Some("a@example.org".into()),
                    seen: true,
                    flagged: true,
                    received_at: Some(DATE),
                },
                0,
            )?
            .unwrap();
            repo::transfers::advance(conn, id, Stage::Upload, Some(&staged_path))?;
            conn.execute(
                "UPDATE messages SET raw_path = NULL WHERE id = ?1",
                [receipt],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    accounts.core.transfers.notify_one();

    assert_eq!(
        accounts.report().await,
        TransferReport {
            moved: 1,
            ..TransferReport::default()
        }
    );
    assert!(accounts.message(accounts.local, "Receipt").await.is_some());
    assert!(accounts.message(accounts.pop3, "Receipt").await.is_none());
    assert!(!staged.exists());
}

#[tokio::test]
async fn a_transfer_that_cannot_happen_is_reported_and_leaves_the_original() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let trips = accounts.folder(accounts.local, "Trips").await;
    // The original is gone from this device, and a POP3 server keeps no
    // copy of mail it handed over long ago.
    let original = accounts
        .core
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, receipt)?.unwrap().raw_path))
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(Path::new(&original)).unwrap();

    accounts
        .core
        .transfer_mail(ActionTarget::Messages(vec![receipt]), trips, true)
        .await
        .unwrap();

    let report = accounts.report().await;
    assert_eq!(report.failed, 1);
    assert!(report.error.is_some());
    assert!(accounts.message(accounts.pop3, "Receipt").await.is_some());
    assert!(accounts.message(accounts.local, "Receipt").await.is_none());
    assert_eq!(accounts.transfers().await, 0);
}

/// An IMAP message the server says is larger than this app keeps isn't
/// fetched to move, as its bytes would all be in memory first.
#[tokio::test]
async fn a_message_too_large_to_keep_is_not_fetched_to_move() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let trips = accounts.folder(accounts.local, "Trips").await;
    // As on an IMAP server, with no copy on this device.
    let account = accounts.pop3;
    let size = i64::try_from(crate::MAX_CACHED_MESSAGE_BYTES).unwrap() + 1;
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'imap' WHERE id = ?1",
                [account],
            )?;
            conn.execute(
                "UPDATE messages SET raw_path = NULL, size = ?2 WHERE id = ?1",
                params![receipt, size],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    accounts
        .core
        .transfer_mail(ActionTarget::Messages(vec![receipt]), trips, true)
        .await
        .unwrap();

    let report = accounts.report().await;
    assert_eq!(report.failed, 1);
    assert_eq!(report.error.as_deref(), Some("the message is too large"));
    assert!(accounts.message(accounts.pop3, "Receipt").await.is_some());
    assert!(accounts.message(accounts.local, "Receipt").await.is_none());
}

#[tokio::test]
async fn forwarded_messages_attach_as_they_arrived_without_their_bcc() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    // A copy of mail sent from here keeps the addresses it was blind copied to.
    let raw_path: String = accounts
        .core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT raw_path FROM messages WHERE id = ?1",
                params![receipt],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    let original = std::fs::read(&raw_path).unwrap();
    let mut with_bcc = b"Bcc: secret@example.org,\r\n  other@example.org\r\n".to_vec();
    with_bcc.extend_from_slice(&original);
    std::fs::write(&raw_path, &with_bcc).unwrap();

    let chosen = accounts
        .core
        .forwarded_messages(ActionTarget::Messages(vec![itinerary, receipt]))
        .await
        .unwrap();
    assert_eq!(
        chosen
            .iter()
            .map(|message| (
                message.message_id,
                message.account_id,
                message.subject.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            (itinerary, accounts.pop3, "Itinerary"),
            (receipt, accounts.pop3, "Receipt")
        ]
    );
    let thread: i64 = accounts
        .core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                params![receipt],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    let conversation = accounts
        .core
        .forwarded_messages(ActionTarget::Threads(vec![thread]))
        .await
        .unwrap();
    assert_eq!(conversation.len(), 1);
    assert_eq!(conversation[0].message_id, receipt);
    assert_eq!(conversation[0].thread_id, Some(thread));

    let mut originals = accounts.core.forwarded_originals(vec![receipt]).await;
    assert_eq!(originals.len(), 1);
    let (id, file) = originals.remove(0);
    assert_eq!(id, receipt);
    let path = file.unwrap();
    assert!(path.starts_with(accounts.core.paths.temp_dir()));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "the message as it arrived, without its Bcc field"
    );
    // The file goes with its path.
    let kept = path.to_path_buf();
    drop(path);
    assert!(!kept.exists());
}

/// Show original shows the message as it arrived, every header field
/// included, the Bcc of mail sent from here too (#253).
#[tokio::test]
async fn a_message_shows_its_original_with_every_header_field() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let raw_path: String = accounts
        .core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT raw_path FROM messages WHERE id = ?1",
                params![receipt],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    let mut original = b"Bcc: secret@example.org\r\n".to_vec();
    original.extend_from_slice(&std::fs::read(&raw_path).unwrap());
    std::fs::write(&raw_path, &original).unwrap();

    assert_eq!(
        accounts.core.message_original(receipt).await.unwrap(),
        original
    );
    assert!(accounts.core.message_original(i64::MAX).await.is_err());
}

/// Local mail with a message in Trash that is being copied to the POP3
/// account, with the next try an hour off, and an Empty Trash asked for
/// meanwhile. Returns the message and the Empty Trash.
async fn emptied_during_a_transfer(accounts: &Accounts) -> (i64, i64) {
    let local = accounts.local;
    let message = accounts.message(local, "Older trip").await.unwrap();
    let inbox = accounts.folder(accounts.pop3, "Inbox").await;
    let core = &accounts.core;
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Trash,
        target: ActionTarget::Messages(vec![message]),
        params: None,
    })
    .await
    .unwrap();
    core.db
        .write(move |conn| {
            let transfer = NewTransfer {
                source_message_id: message,
                source_account_id: local,
                target_folder_id: inbox,
                is_move: true,
                rfc_message_id: Some("z@example.org".into()),
                seen: true,
                flagged: false,
                received_at: Some(DATE),
            };
            let id = repo::transfers::insert(conn, &transfer, now_ms())?.unwrap();
            repo::transfers::retry_at(conn, id, now_ms() + 3_600_000, "offline")
        })
        .await
        .unwrap();
    let emptied = core.empty_trash(Some(local)).await.unwrap().action_ids[0];
    sync::complete_device_actions(&core.sync_ctx(), local)
        .await
        .unwrap();
    assert!(accounts.message(local, "Older trip").await.is_some());
    (message, emptied)
}

async fn retry_transfers(core: &crate::Core) {
    core.db
        .write(|conn| repo::transfers::retry_now(conn))
        .await
        .unwrap();
    core.transfers.notify_one();
}

/// The state and last error of an action.
async fn outcome(core: &crate::Core, action: i64) -> (String, Option<String>) {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT state, last_error FROM pending_actions WHERE id = ?1",
                [action],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

/// Until its copy is in the other account, the message in Trash may be the
/// only one. Empty Trash waits for the copy, and then goes by itself (#1336).
#[tokio::test]
async fn empty_trash_waits_for_a_transfer_out_of_trash() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let (_, emptied) = emptied_during_a_transfer(&accounts).await;
    retry_transfers(&accounts.core).await;

    assert_eq!(accounts.report().await.moved, 1);
    assert!(
        accounts
            .message(accounts.pop3, "Older trip")
            .await
            .is_some()
    );
    assert!(
        accounts
            .message(accounts.local, "Older trip")
            .await
            .is_none()
    );
    let deadline = now_ms() + 10_000;
    while outcome(&accounts.core, emptied).await.0 != "done" && now_ms() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(outcome(&accounts.core, emptied).await.0, "done");
}

/// A transfer out of Trash that fails for good leaves the message in Trash,
/// so the Empty Trash that waited for it fails for the same reason.
#[tokio::test]
async fn empty_trash_fails_with_a_transfer_out_of_trash() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let (message, emptied) = emptied_during_a_transfer(&accounts).await;
    let original = accounts
        .core
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, message)?.unwrap().raw_path))
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(Path::new(&original)).unwrap();
    retry_transfers(&accounts.core).await;

    let report = accounts.report().await;
    assert_eq!(report.failed, 1);
    assert_eq!(
        outcome(&accounts.core, emptied).await,
        ("failed".into(), report.error)
    );
    assert!(
        accounts
            .message(accounts.local, "Older trip")
            .await
            .is_some()
    );
}

/// A message moved into the Trash of an account from another one, while Empty
/// Trash waits there, ends it, so the copy is not deleted with the rest.
#[tokio::test]
async fn empty_trash_ends_when_a_transfer_brings_mail_to_trash() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let (_, emptied) = emptied_during_a_transfer(&accounts).await;
    let (core, pop3, local) = (accounts.core.clone(), accounts.pop3, accounts.local);
    let receipt = accounts.message(pop3, "Receipt").await.unwrap();
    let trash = core
        .db
        .read(move |conn| {
            Ok(repo::folders::by_role(conn, local, roles::TRASH)?
                .unwrap()
                .id)
        })
        .await
        .unwrap();
    core.transfer_mail(ActionTarget::Messages(vec![receipt]), trash, true)
        .await
        .unwrap();
    assert_eq!(accounts.report().await.moved, 1);
    let (state, why) = outcome(&core, emptied).await;
    assert_eq!(state, "failed");
    assert!(why.unwrap().contains("Empty Trash again"));
    retry_transfers(&core).await;
    assert_eq!(accounts.report().await.moved, 1);
    assert!(accounts.message(local, "Receipt").await.is_some());
}

/// Empty Trash of a JMAP account picks what it deletes, but can't tell mail
/// that a transfer just brought from the rest. So one that waits ends before
/// the copy is uploaded. The server here takes no connection.
#[tokio::test]
async fn empty_trash_of_a_jmap_account_ends_when_a_transfer_brings_mail() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let (core, pop3) = (accounts.core.clone(), accounts.pop3);
    let receipt = accounts.message(pop3, "Receipt").await.unwrap();
    let emptied = core
        .db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                   incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
                 VALUES (90, 'me@jmap.example', 'generic', 'password', 'me', '127.0.0.1', 1,
                   '127.0.0.1', 1, 0, 'jmap',
                   '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');
                 INSERT INTO folders (id, account_id, path, role, jmap_id)
                   VALUES (900, 90, 'Trash', 'trash', 'trash-remote');",
            )?;
            let emptied = repo::actions::enqueue_empty_trash(conn, 90, 900)?;
            repo::actions::bump_attempt(conn, emptied, now_ms() + 3_600_000, "busy")?;
            Ok(emptied)
        })
        .await
        .unwrap();
    core.transfer_mail(ActionTarget::Messages(vec![receipt]), 900, true)
        .await
        .unwrap();
    // The upload was tried.
    let untried = "SELECT COUNT(*) FROM mail_transfers WHERE error IS NULL";
    let deadline = now_ms() + 20_000;
    while core
        .db
        .read(move |conn| Ok(conn.query_row(untried, [], |row| row.get::<_, i64>(0))?))
        .await
        .unwrap()
        > 0
    {
        assert!(now_ms() < deadline, "the transfer ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(outcome(&core, emptied).await.0, "failed");
    assert!(accounts.message(pop3, "Receipt").await.is_some());
}

/// A transfer out of the Trash of a JMAP account that fails for good leaves
/// the message there, and nothing tells Empty Trash of it any more.
#[tokio::test]
async fn empty_trash_of_a_jmap_account_fails_with_a_transfer_out_of_it() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let (message, emptied) = emptied_during_a_transfer(&accounts).await;
    let local = accounts.local;
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'jmap', email = 'me@jmap.example',
                   (provider, auth_kind, username, incoming_host, incoming_port, smtp_host,
                    smtp_port, settings_json)
                   = (SELECT provider, auth_kind, username, incoming_host, incoming_port,
                        smtp_host, smtp_port, settings_json
                      FROM accounts WHERE mail_protocol = 'pop3')
                 WHERE id = ?1",
                [local],
            )?;
            let transfer: i64 = conn.query_row(
                "SELECT id FROM mail_transfers WHERE source_message_id = ?1",
                [message],
                |row| row.get(0),
            )?;
            repo::transfers::fail(conn, transfer, "refused")
        })
        .await
        .unwrap();
    assert_eq!(
        outcome(&accounts.core, emptied).await,
        ("failed".into(), Some("refused".into()))
    );
}
