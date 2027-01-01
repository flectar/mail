//! A download asks where to save and leaves the preview alone (#1860).
use super::*;
use crate::documents::{DocumentProvider, ImportedDocument};
use crate::mail_scope::Scope;
use crate::mail_window_tests::Event;
use crate::reader_window_tests::{Inbox, inbox_with_events, list, show_in_main, until};
use crate::{ExternalUrlOpener, Notice, ReaderWindows};
use flectar_mail_core::models::AttachmentMeta;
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

    // It goes once the file is asked for again, and doesn't come back.
    ui.invoke_command("download-current".into(), "".into());
    assert_eq!(ui.get_status(), "");
    until(&inbox, &events, || dialogs.count() == 1);
    dialogs.answer(Ok(true));
    wait(&inbox, &events);
    stays();
    assert_eq!(ui.get_status(), "");

    // The preview's own line stays, also after a failure took its place.
    ui.set_status("Too large to preview.".into());
    for (answer, line) in [
        (
            Err("The disk is full.".into()),
            "Could not save the file: The disk is full.",
        ),
        (Ok(true), "Too large to preview."),
    ] {
        ui.invoke_command("download-current".into(), "".into());
        assert_eq!(ui.get_status(), "Too large to preview.");
        until(&inbox, &events, || dialogs.count() == 1);
        dialogs.answer(answer);
        wait(&inbox, &events);
        assert_eq!(ui.get_status(), line);
    }

    // With no dialog open, a phone lets go of the preview.
    ui.invoke_command("suspend".into(), "".into());
    assert!(!ui.get_open());
}

/// The main window with its notice may be behind it, or closed to the tray.
#[test]
fn a_messages_own_window_says_why_its_file_was_not_saved() {
    let (inbox, events, dialogs) = open_message();
    let notice = inbox.app.global::<Notice>();
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    crate::reader_window::load_now(1, &inbox.runtime);
    let window = crate::reader_window::host(1).unwrap().upgrade().unwrap();
    register(
        &window,
        &inbox.state,
        inbox.runtime.handle(),
        dialogs.clone(),
    );
    let ui = window.global::<MailAttachments>();
    let main = inbox.app.global::<MailAttachments>();

    ui.invoke_command("download".into(), "71".into());
    until(&inbox, &events, || dialogs.count() == 1);
    assert!(!ui.get_open());
    dialogs.answer(Err("The disk is full.".into()));
    until(&inbox, &events, || ui.get_open());
    assert_eq!(ui.get_name(), "site.zip");
    assert_eq!(
        ui.get_status(),
        "Could not save the file: The disk is full."
    );
    assert!(!ui.get_busy() && !ui.get_is_image());
    assert!(!notice.get_shown() && !main.get_open());

    // The dialog's own Download tries again. The dialog has nothing else to show.
    ui.invoke_command("download-current".into(), "".into());
    assert!(!ui.get_open());
    until(&inbox, &events, || dialogs.count() == 1);
    assert_eq!(dialogs.answer(Ok(true)), "site.zip");
    wait(&inbox, &events);
    assert!(!ui.get_open());

    // The account can't sign in to fetch this one.
    ui.invoke_command("download".into(), "72".into());
    until(&inbox, &events, || ui.get_open());
    assert_eq!(ui.get_name(), "plan.zip");
    assert!(ui.get_status().starts_with("Could not save the file: "));

    // One more that fails takes its place there.
    ui.invoke_command("download".into(), "71".into());
    until(&inbox, &events, || dialogs.count() == 1);
    dialogs.answer(Err("The disk is full.".into()));
    until(&inbox, &events, || ui.get_name() == "site.zip");
    assert!(ui.get_open());
    assert_eq!(
        ui.get_status(),
        "Could not save the file: The disk is full."
    );
    assert!(!notice.get_shown());
    crate::reader_window::close_all();
}

#[test]
fn an_open_preview_says_when_its_file_takes_a_while() {
    let (inbox, _events, dialogs) = open_message();
    let reader = ReaderRef::main(&inbox.app);
    let ui = inbox.app.global::<MailAttachments>();
    ui.set_open(true);
    ui.set_status("Too large to preview.".into());
    let download = Rc::new(Download {
        host: reader.host(),
        app: inbox.app.as_weak(),
        preview: Some(ui.get_revision()),
        core: inbox.core.file_core(),
        _held: inbox.core.file_core().hold_attachment(71),
        file: AttachmentMeta {
            id: 71,
            filename: None,
            mime_type: None,
            size: None,
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        },
        name: "site.zip".into(),
        downloads: Rc::new(Downloads {
            runtime: inbox.runtime.handle().clone(),
            documents: dialogs,
            hold: Box::new(|_, _, _| {}),
            running: RefCell::default(),
            asking: Cell::new(0),
            failure: RefCell::default(),
            failure_alone: Cell::default(),
        }),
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

/// The message can go while the dialog is open, from here or with a sync. The
/// file goes with it once the dialog is answered.
#[test]
fn a_file_stays_while_its_save_dialog_is_open() {
    let (inbox, events, dialogs) = open_message();
    let ui = inbox.app.global::<MailAttachments>();
    let core = inbox.core.file_core();
    let folder = flectar_mail_core::config::Paths::for_tests(inbox._dir.path())
        .attachments_dir(1)
        .join("71");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("site.zip");
    std::fs::write(&file, b"PK\x05\x06").unwrap();
    let path = file.to_string_lossy().into_owned();
    inbox
        .runtime
        .block_on(core.db.write(move |conn| {
            conn.execute(
                "UPDATE attachments SET file_path = ?1 WHERE id = 71",
                [path],
            )?;
            Ok(())
        }))
        .unwrap();
    ui.invoke_command("download".into(), "71".into());
    until(&inbox, &events, || dialogs.count() == 1);
    inbox
        .runtime
        .block_on(core.db.write(|conn| {
            conn.execute("DELETE FROM attachments WHERE id = 71", [])?;
            Ok(())
        }))
        .unwrap();
    wait(&inbox, &events);
    assert!(file.exists());
    dialogs.answer(Ok(true));
    until(&inbox, &events, || !folder.exists());
}
