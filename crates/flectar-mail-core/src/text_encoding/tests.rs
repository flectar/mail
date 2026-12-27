use super::*;
use crate::config::Paths;
use crate::mail_import::{
    ChosenFile, Destination, MailImportProgress, MailImportRequest, scan_files,
};
use crate::models::{MessageDetail, TextRepair};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const TEXT: &str = "Dzień dobry, przesyłam zaległą fakturę za styczeń. Proszę o potwierdzenie, \
                    że wszystko się zgadza, i życzę miłego dnia.";
const SUBJECT: &str = "Zaległa płatność za styczeń";

fn polish(text: &str) -> Vec<u8> {
    encoding_rs::WINDOWS_1250.encode(text).0.into_owned()
}

/// A message in Windows-1250 that says it's in `charset`, in its subject as
/// well.
fn message(charset: &str) -> Vec<u8> {
    message_with_id(charset, "bill")
}

fn message_with_id(charset: &str, id: &str) -> Vec<u8> {
    let mut word = String::new();
    for byte in polish(SUBJECT) {
        word.push_str(&format!("={byte:02X}"));
    }
    let header = format!(
        "From: Ana <ana@example.pl>\r\nTo: me@example.com\r\n\
         Date: Mon, 1 Jan 2001 10:00:00 +0000\r\nMessage-ID: <{id}@example.pl>\r\n\
         Subject: =?{charset}?Q?{word}?=\r\n\
         Content-Type: text/plain; charset={charset}\r\n\r\n"
    );
    [header.as_bytes(), &polish(TEXT), b"\r\n"].concat()
}

async fn core() -> (tempfile::TempDir, Core) {
    let directory = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(directory.path()))
        .await
        .unwrap();
    (directory, core)
}

/// Import `raw` into Local mail, as from a file, and return its id.
async fn import(core: &Core, raw: &[u8]) -> i64 {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bill.eml");
    std::fs::write(&path, raw).unwrap();
    let source = scan_files(&[ChosenFile::at(path)]).unwrap();
    let (progress, _) = tokio::sync::watch::channel(MailImportProgress::default());
    let report = core
        .import_mail(
            MailImportRequest {
                source,
                folders: vec![0],
                destination: Destination::Local,
                parent_folder: None,
                loose_folder_name: "Imported".into(),
                own_addresses: Vec::new(),
            },
            progress,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
    assert_eq!(report.imported, 1);
    core.db
        .read(|conn| Ok(conn.query_row("SELECT MAX(id) FROM messages", [], |row| row.get(0))?))
        .await
        .unwrap()
}

async fn detail(core: &Core, id: i64) -> MessageDetail {
    core.db
        .read(move |conn| repo::messages::detail(conn, id))
        .await
        .unwrap()
}

/// The conversation of message `id` as it's opened: the subject the list
/// shows, and the message's text.
async fn opened(core: &Core, id: i64) -> (String, String) {
    let thread = detail(core, id).await.thread_id;
    let thread = core.get_thread(thread).await.unwrap();
    let message = thread.messages.into_iter().find(|shown| shown.id == id);
    let text = message.unwrap().text_body.unwrap();
    (thread.thread.subject, text.trim().to_owned())
}

#[tokio::test]
async fn a_repair_is_stored_and_can_be_taken_back() {
    let (_directory, core) = core().await;
    let id = import(&core, &message("iso-8859-1")).await;
    let before = detail(&core, id).await;
    assert_eq!(before.text_repair, TextRepair::Offered);
    assert_ne!(before.subject, SUBJECT);
    core.db
        .write(move |conn| {
            Ok(conn.execute(
                "INSERT INTO message_translations (message_id, target, service, text, created_at)
                 VALUES (?1, 'en', 'test', 'Of the broken letters', 0)",
                [id],
            )?)
        })
        .await
        .unwrap();

    assert!(core.repair_text_encoding(id).await.unwrap());
    // A reply quotes this text and takes this subject.
    let after = detail(&core, id).await;
    assert_eq!(after.text_repair, TextRepair::Repaired);
    assert_eq!(after.subject, SUBJECT);
    assert_eq!(after.text_body.as_deref().unwrap().trim(), TEXT);
    assert!(
        after.snippet.starts_with("Dzień dobry"),
        "{}",
        after.snippet
    );
    let translations: i64 = core
        .db
        .read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM message_translations", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(translations, 0);
    // It's there when the conversation loads again.
    for _ in 0..2 {
        assert_eq!(opened(&core, id).await, (SUBJECT.into(), TEXT.into()));
    }

    core.undo_text_encoding_repair(id).await.unwrap();
    let undone = detail(&core, id).await;
    assert_eq!(undone.text_repair, TextRepair::Offered);
    assert_eq!(undone.subject, before.subject);
    assert_eq!(undone.text_body, before.text_body);
}

#[tokio::test]
async fn a_repair_holds_when_the_message_comes_again() {
    let (_directory, core) = core().await;
    let raw = message("iso-8859-1");
    let id = import(&core, &raw).await;
    assert!(core.repair_text_encoding(id).await.unwrap());
    core.db
        .write(move |conn| Ok(conn.execute("DELETE FROM messages WHERE id = ?1", [id])?))
        .await
        .unwrap();

    let again = import(&core, &raw).await;
    let shown = detail(&core, again).await;
    assert_eq!(shown.subject, SUBJECT);
    assert_eq!(shown.text_body.as_deref().unwrap().trim(), TEXT);
    assert_eq!(shown.text_repair, TextRepair::Repaired);

    core.undo_text_encoding_repair(again).await.unwrap();
    let undone = detail(&core, again).await;
    assert_eq!(undone.text_repair, TextRepair::Offered);
    assert_ne!(undone.subject, SUBJECT);
}

/// A message in two folders is two copies here, and each reads as the user
/// asked for it.
#[tokio::test]
async fn a_copy_in_another_folder_is_repaired_on_its_own() {
    let (_directory, core) = core().await;
    let first = import(&core, &message("iso-8859-1")).await;
    let second = import(&core, &message_with_id("iso-8859-1", "copy")).await;
    assert_ne!(first, second);
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO folders (account_id, path)
                 SELECT account_id, 'Copies' FROM messages WHERE id = ?1",
                [second],
            )?;
            let folder = conn.last_insert_rowid();
            conn.execute(
                "UPDATE messages SET folder_id = ?2,
                     message_id = (SELECT message_id FROM messages WHERE id = ?3)
                 WHERE id = ?1",
                [second, folder, first],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // Whether the message reads repaired when a server hands it over anew.
    let kept = || async {
        core.db
            .read(move |conn| {
                let row = repo::messages::get_row(conn, first)?.unwrap();
                let id = row.message_id.as_deref();
                assert!(id.is_some());
                repo::text_readings::was_repaired(conn, row.account_id, id)
            })
            .await
            .unwrap()
    };
    let reads = |id: i64| {
        let core = &core;
        async move {
            let shown = detail(core, id).await;
            let right = shown.text_body.as_deref().unwrap().trim() == TEXT;
            assert_eq!(shown.subject == SUBJECT, right);
            (right, shown.text_repair)
        }
    };
    let (broken, repaired) = ((false, TextRepair::Offered), (true, TextRepair::Repaired));

    assert!(core.repair_text_encoding(first).await.unwrap());
    assert_eq!(
        (reads(first).await, reads(second).await),
        (repaired, broken)
    );
    assert!(core.repair_text_encoding(second).await.unwrap());
    assert_eq!(
        (reads(first).await, reads(second).await),
        (repaired, repaired)
    );

    core.undo_text_encoding_repair(first).await.unwrap();
    assert_eq!(
        (reads(first).await, reads(second).await),
        (broken, repaired)
    );
    assert!(kept().await);
    core.undo_text_encoding_repair(second).await.unwrap();
    assert_eq!((reads(first).await, reads(second).await), (broken, broken));
    assert!(!kept().await);
}

#[tokio::test]
async fn text_named_right_offers_no_repair() {
    let (_directory, core) = core().await;
    let id = import(&core, &message("windows-1250")).await;
    let shown = detail(&core, id).await;
    assert_eq!(shown.subject, SUBJECT);
    assert_eq!(shown.text_repair, TextRepair::None);
}

/// Mail stored before this was kept offers a repair until one was tried.
#[tokio::test]
async fn older_mail_offers_a_repair_until_none_is_found() {
    let (_directory, core) = core().await;
    let id = import(&core, &message("windows-1250")).await;
    core.db
        .write(move |conn| {
            conn.execute("DELETE FROM text_readings_kept_from", [])?;
            conn.execute(
                "INSERT INTO text_readings_kept_from (below) VALUES (?1)",
                [id + 1],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(detail(&core, id).await.text_repair, TextRepair::Offered);

    assert!(!core.repair_text_encoding(id).await.unwrap());
    let shown = detail(&core, id).await;
    assert_eq!(shown.text_repair, TextRepair::None);
    assert_eq!(shown.text_body.as_deref().unwrap().trim(), TEXT);
}

/// A text that shows its letters right has nothing to gain from its original,
/// however its server laid it out.
#[tokio::test]
async fn a_repair_that_shows_the_same_letters_is_none() {
    let (_directory, core) = core().await;
    let id = import(&core, &message("windows-1250")).await;
    for (stored, better) in [
        (format!("{TEXT}\n\nSent from a phone 1"), false),
        (TEXT.replace('ń', "\u{fffd}"), true),
        (TEXT.replace('ń', "ñ"), true),
    ] {
        core.db
            .write(move |conn| {
                Ok(conn.execute(
                    "UPDATE message_bodies SET text_body = ?2 WHERE message_id = ?1",
                    rusqlite::params![id, stored],
                )?)
            })
            .await
            .unwrap();
        assert_eq!(core.repair_text_encoding(id).await.unwrap(), better);
        let shown = detail(&core, id).await;
        assert_eq!(shown.text_body.as_deref().unwrap().trim() == TEXT, better);
        // The original names its encoding right, so there is nothing to take
        // back, and it stays when the server hands it over anew.
        assert_eq!(shown.text_repair, TextRepair::None);
        let account_id = shown.account_id;
        let kept = core
            .db
            .read(move |conn| {
                repo::text_readings::was_repaired(conn, account_id, Some("bill@example.pl"))
            })
            .await
            .unwrap();
        assert_eq!(kept, better);
    }
}

/// Plain text shows in the reader's own margins and font only while the
/// message has no HTML, through a repair and back.
#[tokio::test]
async fn a_repaired_plain_text_stays_plain_text() {
    let (_directory, core) = core().await;
    let raw = message("iso-8859-1");
    let id = import(&core, &raw).await;
    assert_eq!(kept_html(&core, id).await, None);

    assert!(core.repair_text_encoding(id).await.unwrap());
    let repaired = detail(&core, id).await;
    assert_eq!(repaired.text_body.as_deref().unwrap().trim(), TEXT);
    assert_eq!(kept_html(&core, id).await, None);

    core.undo_text_encoding_repair(id).await.unwrap();
    assert_eq!(kept_html(&core, id).await, None);
}

/// The HTML in the database.
async fn kept_html(core: &Core, id: i64) -> Option<String> {
    core.db
        .read(move |conn| {
            let sql = "SELECT html_body FROM message_bodies WHERE message_id = ?1";
            Ok(conn.query_row(sql, [id], |row| row.get(0))?)
        })
        .await
        .unwrap()
}

/// Plain text kept with the HTML the parser made of it, up to 0.1.0-beta.2,
/// opens as plain text.
#[tokio::test]
async fn plain_text_kept_with_html_made_of_it_opens_without() {
    let (_directory, core) = core().await;
    let id = import(&core, &message("windows-1250")).await;
    let made = format!("<html><head></head><body>{TEXT}<br></body></html>");
    let written = made.clone();
    core.db
        .write(move |conn| {
            conn.execute(
                "UPDATE message_bodies SET html_body = ?2 WHERE message_id = ?1",
                rusqlite::params![id, made],
            )?;
            Ok(conn.execute(
                "INSERT INTO written_bodies (message_id, text_body, html_body)
                 SELECT message_id, text_body, html_body FROM message_bodies WHERE message_id = ?1",
                [id],
            )?)
        })
        .await
        .unwrap();
    assert_eq!(kept_html(&core, id).await, Some(written));
    let shown = detail(&core, id).await;
    assert_eq!(shown.text_body.as_deref().unwrap().trim(), TEXT);
    assert_eq!(shown.html_body, None);
    // What a reply quotes.
    let source = core.get_body_for_compose(id).await.unwrap();
    assert_eq!(source.html_body, None);
}

/// The HTML is what shows, also when the plain text beside it is right.
#[tokio::test]
async fn a_repair_reads_the_letters_of_the_html_too() {
    let (_directory, core) = core().await;
    let part = |kind: &str, text: &str| {
        let header = format!("--b\r\nContent-Type: text/{kind}; charset=windows-1250\r\n\r\n");
        [header.as_bytes(), &polish(text), b"\r\n"].concat()
    };
    let raw = [
        b"From: Ana <ana@example.pl>\r\nMessage-ID: <html@example.pl>\r\n\
          Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n"
            .to_vec(),
        part("plain", TEXT),
        part("html", &format!("<p>{TEXT}</p>")),
        b"--b--\r\n".to_vec(),
    ]
    .concat();
    let id = import(&core, &raw).await;
    assert!(!core.repair_text_encoding(id).await.unwrap());
    core.db
        .write(move |conn| {
            Ok(conn.execute(
                "UPDATE message_bodies SET html_body = replace(html_body, 'ń', char(65533))
                 WHERE message_id = ?1",
                [id],
            )?)
        })
        .await
        .unwrap();
    assert!(core.repair_text_encoding(id).await.unwrap());
    let html = detail(&core, id).await.html_body.unwrap();
    assert!(html.contains("Dzień"), "{html}");
}

/// Without its original, a message stays as it is and still offers it.
#[tokio::test]
async fn a_repair_without_the_original_changes_nothing() {
    let (_directory, core) = core().await;
    let id = import(&core, &message("iso-8859-1")).await;
    let before = detail(&core, id).await;
    let path = core
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, id)?.unwrap().raw_path))
        .await
        .unwrap();
    std::fs::remove_file(path.unwrap()).unwrap();
    assert!(core.repair_text_encoding(id).await.is_err());
    let after = detail(&core, id).await;
    assert_eq!(after.text_body, before.text_body);
    assert_eq!(after.text_repair, TextRepair::Offered);
}
