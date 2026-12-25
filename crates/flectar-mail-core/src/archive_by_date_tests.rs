use rusqlite::params;

use super::*;
use crate::db::testutil;
use crate::models::{ActionKind, ActionTarget, PerformActionArgs};

/// The middle of a month, so that no time zone moves it to another one.
const JUNE_2026: i64 = 1_781_524_800_000;
const FEBRUARY_2025: i64 = 1_739_620_800_000;

#[test]
fn folders_are_named_after_the_year_and_the_month() {
    assert!(ArchiveBy::OneFolder.names(JUNE_2026).is_empty());
    assert_eq!(ArchiveBy::Year.names(JUNE_2026), ["2026"]);
    assert_eq!(ArchiveBy::Month.names(FEBRUARY_2025), ["2025", "2025-02"]);
}

/// A new message of `date` in the Inbox: its conversation and its id.
async fn message(core: &Core, date: i64) -> (i64, i64) {
    core.db
        .write(move |conn| {
            let (thread, message) = testutil::seed_message(conn, "ann@test.dev", "Offer", false);
            conn.execute(
                "UPDATE messages SET date = ?2 WHERE id = ?1",
                params![message, date],
            )?;
            Ok((thread, message))
        })
        .await
        .unwrap()
}

/// The path of the folder that `message` is in.
async fn folder_of(core: &Core, message: i64) -> String {
    core.db
        .read(move |conn| {
            let row = repo::messages::get_row(conn, message)?.unwrap();
            Ok(repo::folders::get(conn, row.folder_id.unwrap())?
                .unwrap()
                .path)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn archived_mail_goes_to_a_folder_made_for_its_month() {
    let folder = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(crate::config::Paths::for_tests(folder.path()))
        .await
        .unwrap();
    // The folders of a POP3 account are on this device only, so making one
    // asks no server.
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute("UPDATE accounts SET mail_protocol = 'pop3'", [])?;
            repo::folders::upsert(conn, 1, "Archive", Some("/"), Some(roles::ARCHIVE))?;
            Ok(())
        })
        .await
        .unwrap();
    let archived = async |date| {
        let (thread, message) = message(&core, date).await;
        core.perform_action(PerformActionArgs {
            kind: ActionKind::Archive,
            target: ActionTarget::Threads(vec![thread]),
            params: None,
        })
        .await
        .unwrap();
        folder_of(&core, message).await
    };

    assert_eq!(archived(JUNE_2026).await, "Archive");
    core.set_archive_by(1, ArchiveBy::Month).await.unwrap();
    assert_eq!(core.archive_by(1).await.unwrap(), ArchiveBy::Month);
    assert_eq!(archived(JUNE_2026).await, "Archive/2026/2026-06");
    // The folder is there by now.
    assert_eq!(archived(JUNE_2026).await, "Archive/2026/2026-06");
    assert_eq!(archived(FEBRUARY_2025).await, "Archive/2025/2025-02");
    core.set_archive_by(1, ArchiveBy::Year).await.unwrap();
    assert_eq!(archived(JUNE_2026).await, "Archive/2026");
}

/// As a rule archives mail that arrives, inside the sync's transaction.
#[tokio::test]
async fn mail_archived_without_a_folder_for_its_date_goes_to_the_archive() {
    let folder = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(crate::config::Paths::for_tests(folder.path()))
        .await
        .unwrap();
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            repo::folders::upsert(conn, 1, "Archive", Some("/"), Some(roles::ARCHIVE))?;
            repo::folders::upsert(conn, 1, "Archive/2026", Some("/"), None)?;
            Ok(())
        })
        .await
        .unwrap();
    core.set_archive_by(1, ArchiveBy::Year).await.unwrap();
    for (date, path) in [(JUNE_2026, "Archive/2026"), (FEBRUARY_2025, "Archive")] {
        let (thread, message) = message(&core, date).await;
        core.db
            .write(move |conn| {
                crate::apply_thread_action(conn, thread, None, ActionKind::Archive, None)
            })
            .await
            .unwrap();
        assert_eq!(folder_of(&core, message).await, path);
    }
}
