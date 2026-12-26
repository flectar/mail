use rusqlite::params;

use super::*;
use crate::db::repo::threads::ListArgs;
use crate::db::testutil;
use crate::models::{
    ActionKind, ActionParams, ActionTarget, ArchiveFrom, ListOrder, MailGrouping,
    PerformActionArgs, View,
};

/// The middle of a month, so that no time zone moves it to another one.
const JUNE_2026: i64 = 1_781_524_800_000;
const FEBRUARY_2025: i64 = 1_739_620_800_000;

#[test]
fn folders_are_named_after_the_year_and_the_month() {
    assert!(ArchiveBy::OneFolder.names(JUNE_2026).is_empty());
    assert_eq!(ArchiveBy::Year.names(JUNE_2026), ["2026"]);
    assert_eq!(ArchiveBy::Month.names(FEBRUARY_2025), ["2025", "2025-02"]);
}

/// The message's own date counts, unless its sender's clock was wrong.
#[test]
fn a_wrong_date_gives_way_to_the_day_of_arrival() {
    let arrived = Some(JUNE_2026);
    for (date, filed) in [
        (FEBRUARY_2025, FEBRUARY_2025),
        (JUNE_2026 + DAY_MS, JUNE_2026 + DAY_MS),
        (JUNE_2026 + DAY_MS + 1, JUNE_2026),
        (4_070_908_800_000, JUNE_2026),
        (0, JUNE_2026),
        (FIRST_DATE - 1, JUNE_2026),
        (FIRST_DATE, FIRST_DATE),
    ] {
        assert_eq!(filing_date(date, arrived), filed, "{date}");
    }
    // Mail whose arrival nobody noted arrived by now.
    assert_eq!(filing_date(FEBRUARY_2025, None), FEBRUARY_2025);
    assert!(filing_date(i64::MAX, None) <= now_ms());
}

async fn started(sql: &'static str) -> (tempfile::TempDir, Core) {
    let folder = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(crate::config::Paths::for_tests(folder.path()))
        .await
        .unwrap();
    core.db
        .write(move |conn| {
            testutil::seed_account(conn);
            conn.execute_batch(sql)?;
            Ok(())
        })
        .await
        .unwrap();
    (folder, core)
}

/// A new message of `date` in the folder with this id: its conversation and
/// its id.
async fn message(core: &Core, date: i64, folder: i64) -> (i64, i64) {
    core.db
        .write(move |conn| {
            let (thread, message) = testutil::seed_message(conn, "ann@test.dev", "Offer", false);
            conn.execute(
                "UPDATE messages SET date = ?2, internal_date = ?2, folder_id = ?3 WHERE id = ?1",
                params![message, date, folder],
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

/// Does `kind` to the conversation, and returns how many changes that queued.
async fn act(core: &Core, thread: i64, kind: ActionKind, from: ArchiveFrom) -> usize {
    core.perform_action(PerformActionArgs {
        kind,
        target: ActionTarget::Threads(vec![thread]),
        params: Some(ActionParams {
            archive_from: from,
            ..Default::default()
        }),
    })
    .await
    .unwrap()
    .action_ids
    .len()
}

/// The folders of a POP3 account are on this device only.
#[tokio::test]
async fn archived_mail_goes_to_a_folder_made_for_its_month() {
    let (_folder, core) = started(
        "UPDATE accounts SET mail_protocol = 'pop3';
         INSERT INTO folders (id, account_id, path, delimiter, role)
           VALUES (2, 1, 'Archive', '/', 'archive');",
    )
    .await;
    let archived = async |date| {
        let (thread, message) = message(&core, date, 1).await;
        act(&core, thread, ActionKind::Archive, ArchiveFrom::Inbox).await;
        folder_of(&core, message).await
    };

    assert_eq!(archived(JUNE_2026).await, "Archive");
    core.set_archive_by(1, ArchiveBy::Month).await.unwrap();
    assert_eq!(core.archive_by(1).await.unwrap().by, ArchiveBy::Month);
    assert_eq!(archived(JUNE_2026).await, "Archive/2026/2026-06");
    // The folder is there by now.
    assert_eq!(archived(JUNE_2026).await, "Archive/2026/2026-06");
    assert_eq!(archived(FEBRUARY_2025).await, "Archive/2025/2025-02");
    core.set_archive_by(1, ArchiveBy::Year).await.unwrap();
    assert_eq!(archived(JUNE_2026).await, "Archive/2026");
}

/// An IMAP account with some folders in its Archive.
const DIVIDED: &str = "INSERT INTO folders (id, account_id, path, delimiter, role, parent_id)
    VALUES (2, 1, 'Archive', '.', 'archive', NULL), (3, 1, 'Archive.2026', '.', NULL, 2),
           (4, 1, 'Archive.2026.2026-06', '.', NULL, 3), (5, 1, 'Archive.Taxes', '.', NULL, 2),
           (6, 1, 'Archive.Taxes.2026', '.', NULL, 5), (7, 1, 'Archive.2026.2025-06', '.', NULL, 3),
           (8, 1, 'Archive.Tax2026', '.', NULL, 2), (9, 1, 'Projects', '.', NULL, NULL),
           (10, 1, 'Projects.2026', '.', NULL, 9);";

/// Also when a rule archives mail that arrives, inside the sync's
/// transaction: that does the same.
#[tokio::test]
async fn mail_waits_in_the_archive_for_a_folder_the_server_does_not_have() {
    let (_folder, core) = started(DIVIDED).await;
    core.set_archive_by(1, ArchiveBy::Month).await.unwrap();
    for (date, path, waits) in [
        (JUNE_2026, "Archive.2026.2026-06", None),
        (FEBRUARY_2025, "Archive", Some(r#"["2025","2025-02"]"#)),
    ] {
        let (thread, message) = message(&core, date, 1).await;
        let wanted = core
            .db
            .write(move |conn| {
                crate::apply_thread_action(conn, thread, None, ActionKind::Archive, None)?;
                Ok(conn.query_row(
                    "SELECT json_extract(payload, '$.archiveIn') FROM pending_actions
                     WHERE message_id = ?1",
                    [message],
                    |row| row.get::<_, Option<String>>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(folder_of(&core, message).await, path);
        assert_eq!(wanted.as_deref(), waits);
    }
}

/// The conversations that the Archive lists and that a search in it finds,
/// and how many its badge counts.
async fn in_archive(core: &Core) -> (Vec<i64>, Vec<i64>, i64) {
    let ids = |threads: Vec<crate::models::ThreadSummary>| {
        let mut ids: Vec<_> = threads.into_iter().map(|thread| thread.id).collect();
        ids.sort_unstable();
        ids
    };
    let found = core.search_chronological("in:archive".into(), Some(1), 100);
    let found = ids(found.await.unwrap());
    let (listed, counted) = core
        .db
        .read(|conn| {
            let args = ListArgs {
                view: View::Done,
                tab: None,
                account_id: Some(1),
                account_ids: None,
                folder_id: None,
                cursor: None,
                limit: 100,
                order: ListOrder::NewestFirst,
            };
            let counts = repo::counts::mailbox_badge_counts(conn, MailGrouping::Conversations)?;
            Ok((repo::threads::list(conn, &args)?.threads, counts[0].archive))
        })
        .await
        .unwrap();
    (ids(listed), found, counted)
}

/// The Archive takes in the folders by date once the account has had them,
/// also after it goes back to one folder. The user's own division of the
/// Archive stays out.
#[tokio::test]
async fn the_archive_lists_the_mail_in_its_folders_by_date() {
    let (_folder, core) = started(DIVIDED).await;
    let mut threads = Vec::new();
    for folder in 2..=10 {
        threads.push(message(&core, JUNE_2026, folder).await.0);
    }
    let (archive, by_date) = (vec![threads[0]], threads[..3].to_vec());
    assert_eq!(in_archive(&core).await, (archive.clone(), archive, 1));
    for by in [ArchiveBy::Year, ArchiveBy::Month, ArchiveBy::OneFolder] {
        core.set_archive_by(1, by).await.unwrap();
        let shown = (by_date.clone(), by_date.clone(), 3);
        assert_eq!(in_archive(&core).await, shown, "{by:?}");
    }
}

#[tokio::test]
async fn mail_in_a_folder_by_date_is_archived_already() {
    let (_folder, core) = started(DIVIDED).await;
    core.set_archive_by(1, ArchiveBy::Year).await.unwrap();
    let (thread, filed) = message(&core, FEBRUARY_2025, 4).await;
    for from in [
        ArchiveFrom::Inbox,
        ArchiveFrom::Wherever,
        ArchiveFrom::Folder(4),
    ] {
        assert_eq!(act(&core, thread, ActionKind::Archive, from).await, 0);
    }
    let from = ArchiveFrom::Inbox;
    assert_eq!(act(&core, thread, ActionKind::Unarchive, from).await, 1);
    assert_eq!(folder_of(&core, filed).await, "INBOX");
}

/// Only a refusal takes the mail to the Archive at once. After what else a
/// server answers, a folder that is there already is looked for too.
#[test]
fn what_is_no_refusal_is_tried_again() {
    let text = || "no".to_owned();
    for error in [CoreError::Jmap(text()), CoreError::Exchange(text())] {
        assert!(matches!(waits(&error), Waits::ForNow), "{error:?}");
        assert!(answered(&error), "{error:?}");
    }
    for error in [
        CoreError::ImapRefused("NO [NOPERM] No".into()),
        CoreError::JmapRefused(text()),
        CoreError::ExchangeRefused(text()),
        CoreError::Other(text()),
    ] {
        assert!(matches!(waits(&error), Waits::No), "{error:?}");
        assert!(answered(&error), "{error:?}");
    }
    let gone = CoreError::Network(text());
    assert!(matches!(waits(&gone), Waits::ForNow) && !answered(&gone));
    assert!(matches!(waits(&CoreError::Offline), Waits::Unreached));
}

/// Why this device's server refused a folder says nothing about the server
/// that an account from a backup meets.
#[tokio::test]
async fn a_refusal_is_not_in_a_backup() {
    let (_dir, core) = started("").await;
    let config = core.db.read(|conn| repo::accounts::get_config(conn, 1));
    let mut config = config.await.unwrap().unwrap();
    config.settings.archive_by = ArchiveBy::Month;
    config.settings.archive_refused = Some("No".into());
    let saved = crate::models::PortableAccountConfig::from(&config).settings;
    assert_eq!(saved.archive_refused, None);
    assert_eq!(saved.archive_by, ArchiveBy::Month);
}

/// A folder of the same name was left out of sync before. Its mail can be out
/// of date for agents until the sync that follows.
#[tokio::test]
async fn a_folder_synced_again_needs_a_new_sync_for_agents() {
    let (_dir, core) =
        started("INSERT INTO folders (id, account_id, path) VALUES (2, 1, '2026');").await;
    let ctx = core.sync_ctx();
    let send = || send_all_to(&ctx, 1, "[\"2026\"]".into(), 2);
    let before = core.sync_baseline.of(1);
    // The next change is later than the start.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    send().await.unwrap();
    assert_eq!(core.sync_baseline.of(1), before);
    core.set_folder_synced(2, false).await.unwrap();
    send().await.unwrap();
    assert!(core.sync_baseline.of(1) > before);
}
