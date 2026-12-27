//! A download asks where to save and leaves the preview alone (#1860).
use super::*;
use crate::documents::{DocumentProvider, ImportedDocument};
use crate::mail_scope::Scope;
use crate::mail_window_tests::Event;
use crate::reader_window_tests::{Inbox, inbox_with_events, list, show_in_main, until};
use crate::{ExternalUrlOpener, Notice};
use std::path::PathBuf;
use std::sync::{Mutex, mpsc};
use std::time::Duration;
use tokio::sync::oneshot;

/// A save dialog that is open: the file's name, and where its answer goes.
type Dialog = (String, oneshot::Sender<Result<bool, String>>);

/// Save dialogs that stay open until the test answers them.
#[derive(Default)]
struct Dialogs(Mutex<Vec<Dialog>>);

impl Dialogs {
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn answer(&self, answer: Result<bool, String>) -> String {
        let (name, dialog) = self.0.lock().unwrap().remove(0);
        dialog.send(answer).unwrap();
        name
    }
}

impl DocumentProvider for Dialogs {
    fn import(&self) -> DocumentFuture<Option<ImportedDocument>> {
        Box::pin(async { Ok(None) })
    }

    fn export(&self, _path: PathBuf, name: String) -> DocumentFuture<bool> {
        let (sender, answer) = oneshot::channel();
        self.0.lock().unwrap().push((name, sender));
        Box::pin(async move { answer.await.map_err(|error| error.to_string())? })
    }
}

/// The inbox with a message open that has three files: a photo and an archive,
/// neither with a type of its own, and one that is only on the server.
fn open_message() -> (Inbox, mpsc::Receiver<Event>, Arc<Dialogs>) {
    let (inbox, events) = inbox_with_events();
    let photo = inbox._dir.path().join("photo.jpg");
    image::RgbImage::new(4, 2).save(&photo).unwrap();
    let archive = inbox._dir.path().join("site.zip");
    std::fs::write(&archive, b"PK\x05\x06").unwrap();
    let paths = [photo, archive].map(|path| path.to_string_lossy().into_owned());
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            for (id, name, path) in [
                (70, "photo.jpg", Some(&paths[0])),
                (71, "site.zip", Some(&paths[1])),
                (72, "plan.zip", None),
            ] {
                conn.execute(
                    "INSERT INTO attachments (id, message_id, filename, mime_type, size, is_inline, file_path)
                     VALUES (?1, 1, ?2, 'application/octet-stream', 40, 0, ?3)",
                    (id, name, path),
                )?;
            }
            Ok(())
        }))
        .unwrap();
    let dialogs = Arc::new(Dialogs::default());
    crate::undo::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        ExternalUrlOpener::new(|_| Ok(())),
    );
    register(
        &ReaderRef::main(&inbox.app),
        &inbox.state,
        inbox.runtime.handle(),
        dialogs.clone(),
    );
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    (inbox, events, dialogs)
}

fn wait(inbox: &Inbox, events: &mpsc::Receiver<Event>) {
    let until_then = std::time::Instant::now() + Duration::from_millis(100);
    until(inbox, events, || std::time::Instant::now() > until_then);
}

#[test]
fn a_download_asks_where_to_save_and_opens_nothing() {
    let (inbox, events, dialogs) = open_message();
    let ui = inbox.app.global::<MailAttachments>();
    let notice = inbox.app.global::<Notice>();
    for answer in [Ok(true), Ok(false)] {
        ui.invoke_command("download".into(), "71".into());
        // A double click asks once.
        ui.invoke_command("download".into(), "71".into());
        assert!(!ui.get_open() && !ui.get_busy());
        until(&inbox, &events, || dialogs.count() > 0);
        wait(&inbox, &events);
        assert_eq!(dialogs.count(), 1);
        assert!(!ui.get_open());
        assert_eq!(dialogs.answer(answer), "site.zip");
        wait(&inbox, &events);
        assert!(!ui.get_open() && !notice.get_shown());
    }

    // Another message opens while the dialog is up, and the file still saves.
    ui.invoke_command("download".into(), "71".into());
    until(&inbox, &events, || dialogs.count() == 1);
    ui.invoke_command("close".into(), "".into());
    wait(&inbox, &events);
    dialogs.answer(Err("The disk is full.".into()));
    until(&inbox, &events, || notice.get_shown());
    assert_eq!(notice.get_message().key, "Could not save the file: {}");
    assert_eq!(notice.get_message().argument, "The disk is full.");
    assert!(!ui.get_open());
    notice.invoke_dismiss();

    // The account can't sign in to fetch this one.
    ui.invoke_command("download".into(), "72".into());
    until(&inbox, &events, || notice.get_shown());
    assert_eq!(notice.get_message().key, "Could not save the file: {}");
    assert!(!notice.get_message().argument.is_empty());
    assert!(!ui.get_open());
    assert_eq!(dialogs.count(), 0);
}

#[test]
fn an_open_preview_stays_as_it_was_when_its_file_is_saved() {
    let (inbox, events, dialogs) = open_message();
    let ui = inbox.app.global::<MailAttachments>();
    let notice = inbox.app.global::<Notice>();
    ui.invoke_command("preview".into(), "70".into());
    assert!(ui.get_open());
    until(&inbox, &events, || !ui.get_busy());
    let stays = || {
        assert!(ui.get_open() && !ui.get_busy() && ui.get_is_image());
        assert_eq!(ui.get_name(), "photo.jpg");
        let size = ui.get_image().size();
        assert_eq!((size.width, size.height), (4, 2));
    };
    stays();
    for answer in [Ok(true), Ok(false)] {
        ui.invoke_command("download-current".into(), "".into());
        stays();
        until(&inbox, &events, || dialogs.count() == 1);
        // A phone leaves the screen for its own dialog.
        ui.invoke_command("suspend".into(), "".into());
        stays();
        assert_eq!(dialogs.answer(answer), "photo.jpg");
        wait(&inbox, &events);
        stays();
        assert_eq!(ui.get_status(), "");
    }

    // The notice is behind the preview, so a failure shows in it.
    ui.invoke_command("download-current".into(), "".into());
    until(&inbox, &events, || dialogs.count() == 1);
    dialogs.answer(Err("The disk is full.".into()));
    until(&inbox, &events, || ui.get_status() != "");
    assert_eq!(
        ui.get_status(),
        "Could not save the file: The disk is full."
    );
    stays();
    assert!(!notice.get_shown());

    // With no dialog open, a phone lets go of the preview.
    ui.invoke_command("suspend".into(), "".into());
    assert!(!ui.get_open());
}

#[test]
fn an_open_preview_says_when_its_file_takes_a_while() {
    let (inbox, _events, _dialogs) = open_message();
    let reader = ReaderRef::main(&inbox.app);
    let ui = inbox.app.global::<MailAttachments>();
    ui.set_open(true);
    ui.set_status("Too large to preview.".into());
    let download = Rc::new(Download {
        host: reader.host(),
        app: inbox.app.as_weak(),
        preview: Some(ui.get_revision()),
        downloads: Rc::default(),
        key: (0, 71),
    });
    let unsay_saving = download.say_if_slow();
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_status(), "Too large to preview.");
    std::thread::sleep(SAVING_LINE_AFTER + Duration::from_millis(50));
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_status(), "Saving…");
    unsay_saving();
    assert_eq!(ui.get_status(), "Too large to preview.");
}
