use super::*;
use crate::accounts::credentials::{self, DevelopmentFileCredentialStore, Slot};
use crate::config::Paths;
use crate::mail_import::{
    Destination, MailImportProgress, MailImportRequest, MailSource, scan_folder,
};
use crate::models::{AuthKind, Provider};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    let paths = Paths::for_tests(directory.path());
    let credentials = Arc::new(DevelopmentFileCredentialStore::for_profile(&paths));
    let core = crate::Core::start_mail_ui_with_credentials(paths, credentials)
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
async fn a_move_keeps_different_messages_with_the_same_date_sender_subject_and_size() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    for (folder, job, destination) in [
        ("Inbox", 1, Destination::Account(accounts.pop3)),
        ("Trips", 2, Destination::Local),
    ] {
        let files = tempfile::tempdir().unwrap();
        let alert = format!(
            "From - Fri Jan  5 10:00:00 2024\r\n\
             From: service@alerts.example\r\nSubject: Alert\r\n\
             Date: Fri, 05 Jan 2024 10:00:00 +0000\r\n\r\nJob {job}.\r\n\r\n"
        );
        std::fs::write(files.path().join(folder), alert).unwrap();
        import(
            &accounts.core,
            &scan_folder(files.path()).unwrap(),
            destination,
        )
        .await;
    }
    let source = accounts.message(accounts.pop3, "Alert").await.unwrap();
    let target = accounts.message(accounts.local, "Alert").await.unwrap();
    let trips = accounts.folder(accounts.local, "Trips").await;
    accounts
        .core
        .transfer_mail(ActionTarget::Messages(vec![source]), trips, true)
        .await
        .unwrap();

    let report = accounts.report().await;
    assert_eq!((report.moved, report.failed), (0, 1));
    assert!(report.error.is_some());
    for (id, body) in [(source, "Job 1."), (target, "Job 2.")] {
        let raw = accounts.core.message_original(id).await.unwrap();
        assert!(String::from_utf8_lossy(&raw).contains(body));
    }
}

#[tokio::test]
async fn a_move_to_pop3_requires_an_identical_original_even_with_a_message_id() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let source = accounts
        .message(accounts.local, "Older trip")
        .await
        .unwrap();
    let inbox = accounts.folder(accounts.pop3, "Inbox").await;
    let mail = ActionTarget::Messages(vec![source]);
    accounts
        .core
        .transfer_mail(mail.clone(), inbox, false)
        .await
        .unwrap();
    assert_eq!(accounts.report().await.copied, 1);
    let target = accounts.message(accounts.pop3, "Older trip").await.unwrap();
    let path = original_path(&accounts.core, target).await;
    let raw = std::fs::read_to_string(&path).unwrap();

    // Neither a different body nor a missing file is a confirmed copy.
    std::fs::write(&path, raw.replace("Hello.", "Other.")).unwrap();
    for missing in [false, true] {
        if missing {
            std::fs::remove_file(&path).unwrap();
        }
        accounts
            .core
            .transfer_mail(mail.clone(), inbox, true)
            .await
            .unwrap();
        let report = accounts.report().await;
        assert_eq!((report.moved, report.failed), (0, 1));
        assert_eq!(
            accounts.core.message_original(source).await.unwrap(),
            raw.as_bytes()
        );
        assert_eq!(accounts.transfer_files(), 0);
    }

    std::fs::write(&path, raw).unwrap();
    accounts
        .core
        .transfer_mail(mail, inbox, true)
        .await
        .unwrap();
    assert_eq!(accounts.report().await.moved, 1);
    assert_eq!(accounts.message(accounts.local, "Older trip").await, None);
    assert_eq!(accounts.mail(accounts.pop3).await.len(), 3);
}

#[tokio::test]
async fn a_move_checks_the_destination_again_at_the_remove_stage() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    let trips = accounts.folder(accounts.local, "Trips").await;
    // After upload but before removal, lose one reference and point the
    // other at a different, readable original.
    accounts
        .core
        .db
        .write(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER lose_copy AFTER UPDATE OF stage ON mail_transfers
                 WHEN NEW.stage = 'remove' BEGIN
                   UPDATE messages SET raw_path = CASE WHEN subject = 'Itinerary' THEN
                     (SELECT raw_path FROM messages
                      WHERE account_id = NEW.source_account_id AND subject = 'Receipt')
                   END
                   WHERE folder_id = NEW.target_folder_id AND message_id = NEW.rfc_message_id;
                 END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    accounts
        .core
        .transfer_mail(
            ActionTarget::Messages(vec![receipt, itinerary]),
            trips,
            true,
        )
        .await
        .unwrap();

    let report = accounts.report().await;
    assert_eq!((report.moved, report.failed), (0, 2));
    assert_eq!(
        accounts.message(accounts.pop3, "Receipt").await,
        Some(receipt)
    );
    assert_eq!(
        accounts.message(accounts.pop3, "Itinerary").await,
        Some(itinerary)
    );
    let changed = accounts.message(accounts.local, "Itinerary").await.unwrap();
    assert_eq!(
        accounts.core.message_original(changed).await.unwrap(),
        accounts.core.message_original(receipt).await.unwrap()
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

/// An archive that waits for its message to be sent has yet to reach the
/// server, which has the original where it was until then.
#[tokio::test]
async fn the_original_goes_no_sooner_than_a_move_that_waits() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let account = accounts.pop3;
    let receipt = accounts.message(account, "Receipt").await.unwrap();
    let trips = accounts.folder(accounts.local, "Trips").await;
    let due = now_ms() + 3_600_000;
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'imap' WHERE id = ?1",
                [account],
            )?;
            let none = serde_json::json!({});
            for (kind, at) in [("archive", due), ("star", due + 1)] {
                repo::actions::enqueue(conn, account, kind, Some(receipt), None, &none, Some(at))?;
            }
            Ok(())
        })
        .await
        .unwrap();

    accounts
        .core
        .transfer_mail(ActionTarget::Messages(vec![receipt]), trips, true)
        .await
        .unwrap();
    assert_eq!(accounts.report().await.moved, 1);
    let removal: Option<i64> = accounts
        .core
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT not_before FROM pending_actions WHERE kind = 'remove_transferred'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(removal, Some(due));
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

/// Where this app keeps the original of `message`.
async fn original_path(core: &crate::Core, message: i64) -> std::path::PathBuf {
    core.db
        .read(move |conn| Ok(repo::messages::get_row(conn, message)?.unwrap().raw_path))
        .await
        .unwrap()
        .unwrap()
        .into()
}

/// The names in `folder`, in order.
fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A saved message is the file that arrived: still encrypted if it was, and
/// with the Bcc of mail sent from here. It replaces nothing (#1672).
#[tokio::test]
async fn messages_save_as_they_arrived_and_replace_nothing() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    let encrypted = b"Bcc: secret@example.org\r\nSubject: Receipt\r\n\
        Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=b\r\n\r\n\
        --b\r\nContent-Type: application/octet-stream\r\n\r\n\
        -----BEGIN PGP MESSAGE-----\r\n\xff\x00\r\n-----END PGP MESSAGE-----\r\n--b--\r\n";
    std::fs::write(original_path(&accounts.core, receipt).await, encrypted).unwrap();
    let other = std::fs::read(original_path(&accounts.core, itinerary).await).unwrap();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("Invoice.eml"), "mine").unwrap();

    // One name, in capitals too, and one that a number would make.
    let saved = accounts
        .core
        .save_messages(
            vec![
                (receipt, "Invoice.eml".into()),
                (itinerary, "INVOICE.eml".into()),
                (receipt, "Trip.eml".into()),
                (itinerary, "Trip (2).eml".into()),
                (receipt, "Trip.eml".into()),
            ],
            folder.path(),
            std::future::pending(),
        )
        .await;

    assert!(saved.stopped.is_none(), "{:?}", saved.stopped);
    assert!(saved.missing.is_empty());
    let at = |name: &str| folder.path().join(name);
    assert_eq!(
        saved.files,
        [
            (receipt, at("Invoice (2).eml")),
            (itinerary, at("INVOICE (3).eml")),
            (receipt, at("Trip.eml")),
            (itinerary, at("Trip (2).eml")),
            (receipt, at("Trip (3).eml")),
        ]
    );
    assert_eq!(std::fs::read(at("Invoice.eml")).unwrap(), b"mine");
    for (id, file) in &saved.files {
        let arrived: &[u8] = if *id == receipt { encrypted } else { &other };
        assert_eq!(std::fs::read(file).unwrap(), arrived, "{}", file.display());
    }
    assert_eq!(names_in(folder.path()).len(), 6, "no temporary file stays");
}

#[tokio::test]
async fn a_message_that_cannot_be_had_leaves_the_rest_saved() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    std::fs::remove_file(original_path(&accounts.core, receipt).await).unwrap();
    let folder = tempfile::tempdir().unwrap();

    let messages = vec![
        (receipt, "Receipt.eml".into()),
        (i64::MAX, "Deleted.eml".into()),
        (itinerary, "Itinerary.eml".into()),
    ];
    let saved = accounts
        .core
        .save_messages(messages, folder.path(), std::future::pending())
        .await;

    assert_eq!(saved.missing, [receipt, i64::MAX]);
    assert!(saved.stopped.is_none());
    assert_eq!(names_in(folder.path()), ["Itinerary.eml"]);
}

#[tokio::test]
async fn a_folder_that_takes_no_files_ends_the_save() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    let gone = folder.path().join("unplugged");

    let messages = vec![
        (receipt, "Receipt.eml".into()),
        (i64::MAX, "Next.eml".into()),
    ];
    let saved = accounts
        .core
        .save_messages(messages, &gone, std::future::pending())
        .await;

    assert!(saved.stopped.is_some());
    assert!(saved.files.is_empty());
    assert!(saved.missing.is_empty(), "the next one was still tried");
}

/// A name of 200 Chinese letters is longer than file systems take, with a
/// number behind it even more so.
#[tokio::test]
async fn messages_with_long_names_are_all_saved() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    let long = format!("{}.eml", "\u{4fe1}".repeat(200));

    let messages = vec![
        (receipt, long.clone()),
        (itinerary, long),
        (receipt, "Receipt.eml".into()),
    ];
    let never = std::future::pending();
    let saved = accounts
        .core
        .save_messages(messages, folder.path(), never)
        .await;

    assert!(saved.stopped.is_none(), "{:?}", saved.stopped);
    assert_eq!(saved.files.len(), 3);
    assert_eq!(names_in(folder.path()).len(), 3);
}

/// The mail of the POP3 account as if it were on the IMAP server at `port`,
/// with no copy of `messages` on this device: they have the UIDs 1, 2 and so
/// on there. The connection isn't encrypted, or its end would be the
/// handshake's.
async fn on_an_imap_server(accounts: &Accounts, port: u16, messages: Vec<i64>) {
    let account = accounts.pop3;
    credentials::store_async(
        accounts.core.credentials.clone(),
        account,
        Slot::Password,
        "secret".into(),
    )
    .await
    .unwrap();
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'imap', incoming_host = '127.0.0.1',
                        incoming_port = ?2, settings_json =
                            json_set(settings_json, '$.connection.incomingSecurity', 'none')
                 WHERE id = ?1",
                params![account, port],
            )?;
            conn.execute(
                "UPDATE folders SET uidvalidity = 7 WHERE account_id = ?1",
                [account],
            )?;
            conn.execute(
                "UPDATE messages SET uid = NULL WHERE account_id = ?1",
                [account],
            )?;
            for (uid, message) in (1..).zip(messages) {
                conn.execute(
                    "UPDATE messages SET raw_path = NULL, uid = ?2 WHERE id = ?1",
                    params![message, uid],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// An IMAP server that has the folder Inbox alone, with the messages
/// `1@there.test` and `2@there.test`, and that ends the connection when it is
/// asked for a message in `breaks`. Its search finds nothing. Returns its port
/// and how many times it was asked for a message.
async fn imap_server(breaks: &'static [u32]) -> (u16, Arc<AtomicUsize>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let fetches = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&fetches);
    tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            let counted = Arc::clone(&counted);
            tokio::spawn(async move {
                let mut stream = BufReader::new(connection);
                stream.write_all(b"* OK ready\r\n").await.unwrap();
                let mut open = false;
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let parts: Vec<_> = line.split_whitespace().collect();
                    let tag = parts[0];
                    let answer = match parts[1] {
                        "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK done\r\n"),
                        // Whatever was open closes, also when it can't open
                        // the other folder (RFC 9051 6.3.2).
                        "SELECT" => {
                            open = line.contains("Inbox");
                            match open {
                                true => format!(
                                    "* 2 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                                     * OK [UIDNEXT 3] next\r\n{tag} OK open\r\n"
                                ),
                                false => format!("{tag} NO [NONEXISTENT] no such folder\r\n"),
                            }
                        }
                        "UID" if !open => format!("{tag} BAD no folder is open\r\n"),
                        "UID" if parts[2] == "SEARCH" => {
                            format!("* SEARCH\r\n{tag} OK done\r\n")
                        }
                        "UID" if line.contains("MESSAGE-ID") => {
                            let mail = [1, 2].map(|uid| {
                                let header = format!("Message-ID: <{uid}@there.test>\r\n\r\n");
                                format!(
                                    "* {uid} FETCH (UID {uid} FLAGS () RFC822.SIZE 100 \
                                     BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n{header})\r\n",
                                    header.len()
                                )
                            });
                            format!("{}{tag} OK done\r\n", mail.concat())
                        }
                        "UID" => {
                            let uid: u32 = parts[3].parse().unwrap();
                            counted.fetch_add(1, Ordering::SeqCst);
                            if breaks.contains(&uid) {
                                return;
                            }
                            let raw = format!("Subject: {uid}\r\n\r\nHello.\r\n");
                            format!(
                                "* {uid} FETCH (UID {uid} BODY[] {{{}}}\r\n{raw})\r\n{tag} OK done\r\n",
                                raw.len()
                            )
                        }
                        _ => format!("{tag} OK done\r\n"),
                    };
                    if stream.write_all(answer.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, fetches)
}

/// When the file this app keeps of a message is gone, its server is asked.
#[tokio::test]
async fn a_message_whose_file_is_gone_comes_from_its_server() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let kept = original_path(&accounts.core, receipt).await;
    let (port, _) = imap_server(&[]).await;
    on_an_imap_server(&accounts, port, vec![receipt]).await;
    let path = kept.to_string_lossy().into_owned();
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                params![receipt, path],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    std::fs::remove_file(&kept).unwrap();
    let folder = tempfile::tempdir().unwrap();

    let messages = vec![(receipt, "Receipt.eml".to_owned())];
    let saved = accounts
        .core
        .save_messages(messages, folder.path(), std::future::pending())
        .await;

    let there = b"Subject: 1\r\n\r\nHello.\r\n";
    assert!(saved.missing.is_empty(), "it wasn't asked for");
    assert_eq!(
        std::fs::read(folder.path().join("Receipt.eml")).unwrap(),
        there
    );
    // Forward as attachment and Show original have it from there too.
    assert_eq!(
        accounts.core.message_original(receipt).await.unwrap(),
        there
    );
}

/// A message whose UID isn't known comes from its server too, also from one
/// whose search doesn't look at Message-IDs.
#[tokio::test]
async fn a_message_comes_from_a_server_that_does_not_search_by_id() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let (port, fetches) = imap_server(&[]).await;
    on_an_imap_server(&accounts, port, vec![receipt]).await;
    let unknown = accounts.core.db.write(move |conn| {
        conn.execute(
            "UPDATE messages SET uid = NULL, message_id = '2@there.test' WHERE id = ?1",
            [receipt],
        )?;
        Ok(())
    });
    unknown.await.unwrap();
    assert_eq!(
        accounts.core.message_original(receipt).await.unwrap(),
        b"Subject: 2\r\n\r\nHello.\r\n"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
}

/// A folder that is gone from the server keeps its own messages from being
/// saved, and not those of the folder that was open before.
#[tokio::test]
async fn a_folder_the_server_refuses_leaves_the_others_saved() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    let (port, _) = imap_server(&[]).await;
    on_an_imap_server(&accounts, port, vec![receipt, itinerary]).await;
    let account = accounts.pop3;
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO folders (account_id, path, uidvalidity) VALUES (?1, 'Trips', 7)",
                [account],
            )?;
            conn.execute(
                "UPDATE messages SET folder_id = ?2 WHERE id = ?1",
                params![itinerary, conn.last_insert_rowid()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let messages = [(receipt, "1.eml"), (itinerary, "2.eml"), (receipt, "3.eml")]
        .map(|(id, name)| (id, name.to_owned()));
    let saved = accounts
        .core
        .save_messages(messages.into(), folder.path(), std::future::pending())
        .await;
    assert_eq!(saved.missing, [itinerary]);
    assert_eq!(names_in(folder.path()), ["1.eml", "3.eml"]);
}

/// A message its server fails at, as a large one that takes longer than the
/// server timeout, doesn't keep the rest of the account's mail from being
/// saved. A server that fails at one after the other is given up on.
#[tokio::test]
async fn a_message_the_server_fails_at_leaves_the_others_saved() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    let (port, fetches) = imap_server(&[2]).await;
    on_an_imap_server(&accounts, port, vec![receipt, itinerary]).await;
    let folder = tempfile::tempdir().unwrap();
    let save = |messages| {
        accounts
            .core
            .save_messages(messages, folder.path(), std::future::pending())
    };

    let messages = [(itinerary, "2.eml"), (receipt, "1.eml")];
    let saved = save(messages.map(|(id, name)| (id, name.to_owned())).into()).await;
    assert_eq!(saved.missing, [itinerary]);
    assert_eq!(names_in(folder.path()), ["1.eml"]);
    assert_eq!(fetches.swap(0, Ordering::SeqCst), 4);

    let saved = save(vec![(itinerary, "2.eml".to_owned()); 20]).await;
    assert_eq!(saved.missing.len(), 20);
    assert_eq!(fetches.load(Ordering::SeqCst), 9);
}

/// Cancel ends the wait for a server that doesn't answer. What is saved by
/// then stays.
#[tokio::test]
async fn a_stopped_save_keeps_what_it_has() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _silent = listener.accept().await;
        drop(stop);
        std::future::pending::<()>().await;
    });
    on_an_imap_server(&accounts, port, vec![receipt]).await;
    let folder = tempfile::tempdir().unwrap();

    let messages = vec![
        (itinerary, "Itinerary.eml".into()),
        (receipt, "Receipt.eml".into()),
        (itinerary, "Next.eml".into()),
    ];
    let stop = async {
        let _ = stopped.await;
    };
    let save = accounts.core.save_messages(messages, folder.path(), stop);
    let saved = tokio::time::timeout(Duration::from_secs(20), save)
        .await
        .expect("it went on waiting");

    assert_eq!(saved.files.len(), 1);
    assert!(saved.missing.is_empty() && saved.stopped.is_none());
    assert_eq!(names_in(folder.path()), ["Itinerary.eml"]);
}

/// With a lot of mail to save, a server that is away isn't waited for again
/// for each message. What this device has is still saved.
#[tokio::test]
async fn a_server_that_is_away_is_given_up_on_once() {
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let itinerary = accounts.message(accounts.pop3, "Itinerary").await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(connection);
        }
    });
    on_an_imap_server(&accounts, port, vec![receipt]).await;
    let folder = tempfile::tempdir().unwrap();
    let save = |messages| {
        accounts
            .core
            .save_messages(messages, folder.path(), std::future::pending())
    };

    let saved = save(vec![(receipt, "Receipt.eml".into())]).await;
    assert_eq!(saved.missing, [receipt]);
    // It may be back in a moment.
    assert_eq!(connections.swap(0, Ordering::SeqCst), 3);

    let mut many = vec![(receipt, "Receipt.eml".to_owned()); 20];
    many.push((itinerary, "Itinerary.eml".into()));
    let saved = save(many).await;
    assert_eq!(saved.missing.len(), 20);
    assert_eq!(connections.load(Ordering::SeqCst), 3);
    assert_eq!(names_in(folder.path()), ["Itinerary.eml"]);
}

/// Gmail is only connected to for a message, so it is out of reach after the
/// tries at the first one, as other servers are.
#[tokio::test]
async fn gmail_out_of_reach_is_given_up_on_once() {
    use crate::net::proxy;
    // The proxy in force is the process's (`proxy::test_turns`).
    let _turn = proxy::test_turns::take();
    let accounts = accounts(tempfile::tempdir().unwrap()).await;
    let receipt = accounts.message(accounts.pop3, "Receipt").await.unwrap();
    let account = accounts.pop3;
    let ctx = accounts.core.sync_ctx();
    ctx.tokens
        .store_initial(
            account,
            "token".into(),
            Some(3600),
            Some("refresh".into()),
            "client".into(),
            None,
        )
        .await
        .unwrap();
    accounts
        .core
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail',
                        auth_kind = 'oauth2' WHERE id = ?1",
                [account],
            )?;
            conn.execute(
                "UPDATE messages SET raw_path = NULL, gm_msgid = '1' WHERE id = ?1",
                [receipt],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // Its requests go to a proxy that is away, so none leaves this computer.
    let server = crate::sync::outage::Outage::start().await;
    let manual = proxy::ManualProxy {
        kind: proxy::ProxyKind::Http,
        host: "127.0.0.1".into(),
        port: server.port,
        user: String::new(),
        bypass: String::new(),
    };
    let own = proxy::AccountOverride::Own(proxy::Manual::new(&manual, None));
    proxy::set_account(account, Some(own));
    let folder = tempfile::tempdir().unwrap();

    let saved = accounts
        .core
        .save_messages(
            vec![(receipt, "Receipt.eml".into()); 20],
            folder.path(),
            std::future::pending(),
        )
        .await;
    proxy::set_account(account, None);

    assert_eq!(saved.missing.len(), 20);
    assert_eq!(server.connections(), 3);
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

/// The same goes for a folder that is deleted while mail in it is on its way to
/// another account.
#[tokio::test]
async fn a_folder_stays_until_its_mail_is_in_the_other_account() {
    let mut accounts = accounts(tempfile::tempdir().unwrap()).await;
    let message = accounts
        .message(accounts.local, "Older trip")
        .await
        .unwrap();
    let inbox = accounts.folder(accounts.pop3, "Inbox").await;
    let trips = accounts.folder(accounts.local, "Trips").await;
    let transfer = NewTransfer {
        source_message_id: message,
        source_account_id: accounts.local,
        target_folder_id: inbox,
        is_move: false,
        rfc_message_id: Some("z@example.org".into()),
        seen: true,
        flagged: false,
        received_at: Some(DATE),
    };
    accounts
        .core
        .db
        .write(move |conn| {
            let id = repo::transfers::insert(conn, &transfer, now_ms())?.unwrap();
            repo::transfers::retry_at(conn, id, now_ms() + 3_600_000, "offline")
        })
        .await
        .unwrap();
    let refused = accounts.core.delete_folder(trips).await;
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    assert!(
        accounts
            .message(accounts.local, "Older trip")
            .await
            .is_some()
    );

    retry_transfers(&accounts.core).await;
    assert_eq!(accounts.report().await.copied, 1);
    accounts.core.delete_folder(trips).await.unwrap();
    assert!(
        accounts
            .message(accounts.local, "Older trip")
            .await
            .is_none()
    );
    assert!(
        accounts
            .message(accounts.pop3, "Older trip")
            .await
            .is_some()
    );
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
