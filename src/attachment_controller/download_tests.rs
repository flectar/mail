//! A download asks where to save and leaves the preview alone (#1860). All
//! files go to one folder, and one opens in another program (#1593).
use super::*;
use crate::documents::{DocumentProvider, ImportedDocument};
use crate::mail_scope::Scope;
use crate::mail_window_tests::Event;
use crate::reader_window_tests::{InFolder, Inbox, inbox_with_events, list, show_in_main, until};
use crate::{ExternalUrlOpener, Notice, ReaderWindows};
use flectar_mail_core::models::AttachmentMeta;
use std::path::{Path, PathBuf};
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
    open_message_with(&[])
}

/// The same with `more` files: their number, name and type.
fn open_message_with(
    more: &[(i64, &'static str, &'static str)],
) -> (Inbox, mpsc::Receiver<Event>, Arc<Dialogs>) {
    let (inbox, events) = inbox_with_events();
    let photo = inbox._dir.path().join("photo.jpg");
    image::RgbImage::new(4, 2).save(&photo).unwrap();
    let archive = inbox._dir.path().join("site.zip");
    std::fs::write(&archive, b"PK\x05\x06").unwrap();
    let paths = [photo, archive].map(|path| path.to_string_lossy().into_owned());
    let more: Vec<_> = more
        .iter()
        .map(|&(id, name, media)| {
            let path = inbox._dir.path().join(format!("cached-{id}"));
            std::fs::write(&path, format!("file {id}")).unwrap();
            (id, name, media, path.to_string_lossy().into_owned())
        })
        .collect();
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
            for (id, name, media, path) in more {
                conn.execute(
                    "INSERT INTO attachments (id, message_id, filename, mime_type, size, is_inline, file_path)
                     VALUES (?1, 1, ?2, ?3, 7, 0, ?4)",
                    (id, name, media, path),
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
        key: (0, 71, Doing::Save),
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

const SIGNATURE: &str = "application/pgp-signature";

fn names(ui: &MailAttachments<'_>) -> Vec<String> {
    ui.get_rows().iter().map(|row| row.name.into()).collect()
}

/// Everything goes to one folder. Two files with one name both arrive, the
/// file that was there stays, and one that can't be had doesn't keep the
/// others from it.
#[test]
fn all_files_are_saved_in_one_folder_and_the_notice_names_one_that_fails() {
    let more = [
        (73, "signature.asc", SIGNATURE),
        (74, "site.zip", "application/zip"),
    ];
    let (inbox, events, _) = open_message_with(&more);
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("photo.jpg"), "mine").unwrap();
    let main = ReaderRef::main(&inbox.app);
    let save_to = |folder: &Path| {
        let documents = Arc::new(InFolder(folder.to_owned()));
        register(&main, &inbox.state, inbox.runtime.handle(), documents);
    };
    save_to(folder.path());
    let ui = inbox.app.global::<MailAttachments>();
    assert!(ui.get_to_folder());
    // The signature stands last.
    assert_eq!(
        names(&ui),
        [
            "photo.jpg",
            "site.zip",
            "plan.zip",
            "site.zip",
            "signature.asc"
        ]
    );

    ui.invoke_command("download-all".into(), "71".into());
    let notice = inbox.app.global::<Notice>();
    until(&inbox, &events, || {
        notice.get_message().key == "Could not save the file: {}"
    });
    let told = notice.get_message().argument;
    assert!(told.starts_with("plan.zip ("), "{told}");
    let read = |name: &str| std::fs::read(folder.path().join(name)).unwrap();
    assert_eq!(read("photo.jpg"), b"mine");
    assert_eq!(&read("photo (2).jpg")[..2], b"\xff\xd8");
    assert_eq!(read("site.zip"), b"PK\x05\x06");
    assert_eq!(read("site (2).zip"), b"file 74");
    assert_eq!(read("signature.asc"), b"file 73");
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 5);

    // A folder that is gone takes none of them. The notice before stays until
    // it is closed.
    notice.invoke_dismiss();
    save_to(&folder.path().join("unplugged"));
    ui.invoke_command("download-all".into(), "71".into());
    until(&inbox, &events, || {
        notice.get_message().argument.starts_with("photo.jpg")
    });
    let told = notice.get_message().argument;
    assert!(told.starts_with("photo.jpg ("), "{told}");
    assert!(told.contains("site.zip, plan.zip, …"), "{told}");
}

/// Digital signatures alone are told apart, as they stay below the text.
#[test]
fn only_signatures_are_told_apart_from_files() {
    let file = |id, name: &str, media: &str| AttachmentMeta {
        id,
        filename: Some(name.into()),
        mime_type: Some(media.into()),
        size: Some(1_258_291),
        is_inline: false,
        in_body: false,
        holds_files: false,
        inside_message: false,
    };
    let (inbox, _events, _) = open_message();
    let main = ReaderRef::main(&inbox.app);
    let ui = inbox.app.global::<MailAttachments>();
    let show = |files: Vec<AttachmentMeta>| {
        let mut message = inbox.state.borrow().messages[0].clone();
        message.attachments = files;
        project(&main, &message, false);
        ui.set_above(true);
        (ui.get_only_signatures(), ui.get_shown_above())
    };
    let report = file(1, "report.pdf", "application/pdf");
    for media in [
        SIGNATURE,
        "application/pkcs7-signature",
        "application/x-pkcs7-signature; name=smime.p7s",
    ] {
        let signature = file(2, "signature", media);
        assert_eq!(show(vec![signature.clone()]), (true, false), "{media}");
        assert_eq!(show(vec![signature, report.clone()]), (false, true));
        assert_eq!(names(&ui), ["report.pdf", "signature"]);
    }
    assert!(!show(Vec::new()).1);

    let budget = file(4, "budget.numbers", "");
    let scan = file(5, "scan", "application/pdf");
    show(vec![report, file(3, "README", ""), budget, scan]);
    let rows: Vec<_> = ui.get_rows().iter().collect();
    assert_eq!((&*rows[2].format, &*rows[3].format), ("NUMBERS", "PDF"));
    assert_eq!((&*rows[0].format, &*rows[1].format), ("PDF", ""));
    assert_eq!(rows[0].size, crate::number_format::bytes(1_258_291));
    assert!(rows[0].openable && !rows[1].openable);
}

/// "Open" gives another program a copy to read, and only of the kinds on the
/// list, whatever asks for it.
#[test]
fn a_file_opens_as_a_copy_and_one_of_another_kind_does_not() {
    let more = [
        (73, "notes.txt", "text/plain"),
        (74, "setup.exe", "application/pdf"),
    ];
    let (inbox, events, _) = open_message_with(&more);
    let ui = inbox.app.global::<MailAttachments>();
    let notice = inbox.app.global::<Notice>();
    let copies = inbox.core.file_core().temporary_folder();
    let opened = || -> Vec<PathBuf> {
        let folders = std::fs::read_dir(&copies).into_iter().flatten().flatten();
        folders
            .filter_map(|folder| std::fs::read_dir(folder.path()).ok()?.next()?.ok())
            .map(|copy| copy.path())
            .collect()
    };

    for refused in ["74", "71"] {
        ui.invoke_command("open".into(), refused.into());
    }
    wait(&inbox, &events);
    assert!(opened().is_empty() && !notice.get_shown());

    ui.invoke_command("open".into(), "73".into());
    until(&inbox, &events, || !opened().is_empty());
    wait(&inbox, &events);
    let copy = opened().remove(0);
    assert_eq!(copy.file_name().unwrap(), "notes.txt");
    assert_eq!(std::fs::read(&copy).unwrap(), b"file 73");
    assert!(std::fs::metadata(&copy).unwrap().permissions().readonly());
    assert!(!ui.get_open() && !notice.get_shown());

    // One that no program takes goes at once, and the notice says why.
    crate::attachment_open::SYSTEM.set(Some(|_| Err("no program".to_owned().into())));
    ui.invoke_command("open".into(), "73".into());
    until(&inbox, &events, || notice.get_shown());
    assert_eq!(notice.get_message().key, "Could not open the file: {}");
    assert_eq!(notice.get_message().argument, "no program");
    assert_eq!(opened(), [copy]);
}
