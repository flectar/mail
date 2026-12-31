use super::*;
use crate::config::Paths;
use crate::db::testutil;
use crate::models::{ActionKind, ActionTarget, PerformActionArgs};
use rusqlite::params;
use std::path::PathBuf;

/// A core over the stores in `dir`, whose account has a message with two
/// files on this device.
async fn start(dir: &Path) -> (Core, i64, i64, [(i64, PathBuf); 2]) {
    let core = Core::start_mail_ui(Paths::for_tests(dir)).await.unwrap();
    let (thread, message) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            Ok(testutil::seed_message(
                conn,
                "sender@example.com",
                "Report",
                false,
            ))
        })
        .await
        .unwrap();
    let files = [
        file(&core, message, "plan.pdf").await,
        file(&core, message, "photo.jpg").await,
    ];
    (core, thread, message, files)
}

/// A file of `message`, here as it is once somebody opened it.
async fn file(core: &Core, message: i64, name: &'static str) -> (i64, PathBuf) {
    let id = core
        .db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO attachments (message_id, filename, size) VALUES (?1, ?2, 4)",
                params![message, name],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();
    (id, store(core, message, id, name).await)
}

async fn store(core: &Core, message: i64, id: i64, name: &str) -> PathBuf {
    core.store_attachment_file(id, message, 1, Some(name.into()), None, b"file")
        .await
        .unwrap()
        .into()
}

async fn delete(core: &Core, message: i64) {
    core.db
        .write(move |conn| crate::db::repo::messages::delete(conn, message))
        .await
        .unwrap();
}

/// Waits until the folders of the files at `paths` are gone.
async fn gone(paths: &[&PathBuf]) {
    for _ in 0..5_000 {
        if paths.iter().all(|path| !path.parent().unwrap().exists()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        // The store works on threads of its own, in real time also where the
        // clock is paused.
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the files stayed: {paths:?}");
}

/// Waits until the loop went through everything told to it so far: a file
/// whose row is gone is told last, and goes last.
async fn looked(core: &Core) {
    let folder = core.paths.attachments_dir(1).join("900000");
    std::fs::create_dir_all(&folder).unwrap();
    core.attachment_cache.look_at(900_000);
    gone(&[&folder.join("last")]).await;
}

#[tokio::test]
async fn the_files_of_a_deleted_message_go_with_it() {
    let temp = tempfile::tempdir().unwrap();
    let (core, _, message, files) = start(temp.path()).await;
    let (_, other) = core
        .db
        .write(|conn| {
            Ok(testutil::seed_message(
                conn,
                "sender@example.com",
                "Other",
                false,
            ))
        })
        .await
        .unwrap();
    let (_, kept) = file(&core, other, "kept.pdf").await;
    delete(&core, message).await;
    gone(&[&files[0].1, &files[1].1]).await;
    looked(&core).await;
    assert!(kept.exists());
}

/// Trash is a folder like any other, and Undo brings the message back. Neither
/// touches the rows of its files, and nor does a deletion that is rolled back.
#[tokio::test]
async fn the_files_of_a_message_stay_while_it_moves_or_comes_back() {
    let temp = tempfile::tempdir().unwrap();
    let (core, thread, message, files) = start(temp.path()).await;
    core.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Trash', 'trash')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core.perform_action(PerformActionArgs {
        kind: ActionKind::Trash,
        target: ActionTarget::Threads(vec![thread]),
        params: None,
    })
    .await
    .unwrap();
    looked(&core).await;
    assert!(files.iter().all(|(_, path)| path.exists()));
    assert!(core.undo_last().await.unwrap());
    core.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            crate::db::repo::messages::delete(&tx, message)?;
            Ok(tx.rollback()?)
        })
        .await
        .unwrap();
    looked(&core).await;
    assert!(files.iter().all(|(_, path)| path.exists()));
}

/// The same message in two folders of an IMAP account, or in two accounts, is
/// two messages here, each with files of its own.
#[tokio::test]
async fn another_copy_of_a_deleted_message_keeps_its_files() {
    let temp = tempfile::tempdir().unwrap();
    let (core, _, message, files) = start(temp.path()).await;
    let (_, copy) = core
        .db
        .write(|conn| {
            Ok(testutil::seed_message(
                conn,
                "sender@example.com",
                "Report",
                false,
            ))
        })
        .await
        .unwrap();
    let (id, path) = file(&core, copy, "plan.pdf").await;
    delete(&core, message).await;
    gone(&[&files[0].1, &files[1].1]).await;
    looked(&core).await;
    assert_eq!(
        core.get_attachment(id).await.unwrap(),
        path.to_str().unwrap()
    );
}

#[tokio::test]
async fn a_file_in_use_goes_once_nothing_uses_it() {
    let temp = tempfile::tempdir().unwrap();
    let (core, _, message, files) = start(temp.path()).await;
    let (id, path) = &files[0];
    let saving = core.hold_attachment(*id);
    let attached = core.hold_attachment(*id);
    delete(&core, message).await;
    gone(&[&files[1].1]).await;
    drop(saving);
    looked(&core).await;
    assert!(path.exists());
    drop(attached);
    gone(&[path]).await;
}

/// SQLite gives the number of the newest attachment to the next one once it
/// is deleted, and that one can have the same name.
#[tokio::test]
async fn a_new_attachment_with_the_number_of_a_deleted_one_keeps_its_file() {
    keeps_its_file("photo.jpg").await;
}

/// The folder its file goes to is none that an attachment can take the name
/// of.
#[tokio::test]
async fn a_new_attachment_keeps_its_file_whatever_the_name() {
    keeps_its_file("new").await;
    keeps_its_file(".new").await;
}

async fn keeps_its_file(name: &'static str) {
    let temp = tempfile::tempdir().unwrap();
    let (core, _, message, files) = start(temp.path()).await;
    let (id, old) = file(&core, message, name).await;
    let held = core.hold_attachment(id);
    delete(&core, message).await;
    gone(&[&files[0].1, &files[1].1]).await;
    let (_, next) = core
        .db
        .write(|conn| {
            Ok(testutil::seed_message(
                conn,
                "sender@example.com",
                "Next",
                false,
            ))
        })
        .await
        .unwrap();
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO attachments (id, message_id, filename, size)
                 VALUES (?1, ?2, ?3, 4)",
                params![id, next, name],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = core
        .store_attachment_file(id, next, 1, Some(name.into()), None, b"next")
        .await
        .unwrap();
    assert_eq!(std::fs::read(&old).unwrap(), b"file", "it is in use");
    assert_eq!(std::fs::read(&path).unwrap(), b"next");
    assert_eq!(core.get_attachment(id).await.unwrap(), path);
    drop(held);
    looked(&core).await;
    assert_eq!(std::fs::read(&path).unwrap(), b"next");
    // Both go with the second message.
    delete(&core, next).await;
    gone(&[&old, &path.into()]).await;
}

#[tokio::test]
async fn a_file_that_comes_after_its_message_went_does_not_stay() {
    let temp = tempfile::tempdir().unwrap();
    let (core, _, message, files) = start(temp.path()).await;
    let (id, path) = &files[0];
    delete(&core, message).await;
    gone(&[path, &files[1].1]).await;
    assert_eq!(store(&core, message, *id, "plan.pdf").await, *path);
    gone(&[path]).await;
}

/// What an older version left goes, and nothing else: not the files of
/// drafts, not those of searches on a server, and none that a message has,
/// however new.
#[tokio::test]
async fn a_look_after_the_start_finds_what_no_message_has() {
    let temp = tempfile::tempdir().unwrap();
    let (core, _, message, files) = start(temp.path()).await;
    let folder = core.paths.attachments_dir(1);
    let place = |name: &str| {
        let path = folder.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"file").unwrap();
        path
    };
    let left = [place("5000/old.pdf"), place("5001/old.pdf")];
    let others = [
        place("drafts/5000/3/offer.pdf"),
        place("remote/5000"),
        place("007/name.pdf"),
        core.paths.attachments_dir(2).join("5002").join("old.pdf"),
    ];
    std::fs::create_dir_all(others[3].parent().unwrap()).unwrap();
    let (_, new) = file(&core, message, "new.pdf").await;

    let ids = core.attachments_with_folders().await;
    assert!(ids.contains(&5000) && ids.contains(&5002) && !ids.contains(&7));
    core.remove_attachment_folders(ids).await;
    assert!(left.iter().all(|path| !path.parent().unwrap().exists()));
    assert!(
        !others[3].parent().unwrap().exists(),
        "an account that is gone"
    );
    assert!(others[..3].iter().all(|path| path.exists()));
    assert!(new.exists() && files.iter().all(|(_, path)| path.exists()));
}

/// The look waits until the accounts have started, and then some.
#[tokio::test(start_paused = true)]
async fn the_look_waits_until_the_first_mail_is_there() {
    let temp = tempfile::tempdir().unwrap();
    let left = Paths::for_tests(temp.path())
        .attachments_dir(1)
        .join("5000")
        .join("old.pdf");
    std::fs::create_dir_all(left.parent().unwrap()).unwrap();
    std::fs::write(&left, b"file").unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    core.notify_ui_ready();
    core.accounts_started
        .subscribe()
        .wait_for(|started| *started)
        .await
        .unwrap();
    tokio::time::sleep(LOOK_AFTER - Duration::from_secs(5)).await;
    assert!(left.exists());
    gone(&[&left]).await;
}
