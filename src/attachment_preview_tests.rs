//! An open preview of an attachment belongs to its message and its profile, in
//! the main window and in a message's own.
use super::*;
use crate::pdf_preview::{Page, stand_in::StandIn};
use crate::reader_window_tests::{
    Inbox, inbox_with_events, list, show_in_main, show_in_window, until,
};
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;

const PHOTO: &str = "1";
const NOTES: &str = "2";
const REPORT: &str = "3";

/// Message 1 of a conversation of two, 1 and 3, with a photo, a text file and
/// a PDF.
fn with_files(inbox: &Inbox) {
    let mut photo = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 3)
        .write_to(&mut photo, image::ImageFormat::Png)
        .unwrap();
    let files = [
        ("photo.png", "image/png", photo.into_inner()),
        ("notes.txt", "text/plain", b"Some notes".to_vec()),
        ("report.pdf", "application/pdf", b"%PDF-1.7".to_vec()),
    ]
    .map(|(name, media, content)| {
        let path = inbox._dir.path().join(name);
        std::fs::write(&path, &content).unwrap();
        (
            name,
            media,
            content.len(),
            path.to_string_lossy().into_owned(),
        )
    });
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute_batch(
                "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                 VALUES (3,1,1,1,3,'Re: Quarterly plan','sender@example.test',3,1,'cached');
                 UPDATE threads SET message_count=2, last_message_at=3 WHERE id=1;",
            )?;
            for (index, (name, media, size, path)) in files.into_iter().enumerate() {
                conn.execute(
                    "INSERT INTO attachments (id,message_id,part_id,filename,mime_type,size,is_inline,file_path)
                     VALUES (?1,1,?1,?2,?3,?4,0,?5)",
                    (index as i64 + 1, name, media, size as i64, path),
                )?;
            }
            Ok(())
        }))
        .unwrap();
}

fn blank_page(index: u32) -> Page {
    Page {
        pixels: slint::SharedPixelBuffer::new(20, 30),
        count: 3,
        index,
    }
}

fn register(inbox: &Inbox) -> ReaderRef {
    let main = ReaderRef::main(&inbox.app);
    attachment_controller::register(
        &main,
        &inbox.state,
        inbox.runtime.handle(),
        Arc::new(test_support::NoDocuments),
    );
    main
}

fn assert_closed(reader: &ReaderRef) {
    let ui = reader.global::<MailAttachments>();
    assert!(!ui.get_open() && !ui.get_busy() && !ui.get_is_image());
    assert_eq!(ui.get_image().size().width, 0);
    assert_eq!((ui.get_text().as_str(), ui.get_pages()), ("", 0));
}

#[test]
fn a_preview_closes_once_another_message_is_shown() {
    let (inbox, events) = inbox_with_events();
    let _pdfium = StandIn::new(|index| Box::pin(async move { Ok(blank_page(index)) }));
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let check = |reader: &ReaderRef, show: &dyn Fn(i64)| {
        let ui = reader.global::<MailAttachments>();
        for file in [PHOTO, NOTES, REPORT] {
            show(1);
            ui.invoke_command("preview".into(), file.into());
            assert!(ui.get_open() && ui.get_busy());
            until(&inbox, &events, || !ui.get_busy());
            assert_eq!(ui.get_status(), "");
            match file {
                PHOTO => assert_eq!(ui.get_image().size().width, 4),
                NOTES => assert_eq!(ui.get_text(), "Some notes"),
                _ => assert_eq!((ui.get_image().size().width, ui.get_pages()), (20, 3)),
            }
            // The same message drawn again leaves it open.
            show(1);
            assert!(ui.get_open());
            show(3);
            assert_closed(reader);

            // One on its way doesn't open over the other message either.
            show(1);
            ui.invoke_command("preview".into(), file.into());
            show(3);
            assert_closed(reader);
            for _ in 0..5 {
                until(&inbox, &events, || true);
            }
            assert_closed(reader);
        }
    };
    check(&main, &|id| show_in_main(&inbox, &row, id));
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    // A preview in one window leaves another window's open.
    show_in_main(&inbox, &row, 1);
    let ui = main.global::<MailAttachments>();
    ui.invoke_command("preview".into(), NOTES.into());
    until(&inbox, &events, || !ui.get_busy());
    check(&window, &|id| show_in_window(&inbox, id));
    assert!(ui.get_open());
    reader_window::close_all();
}

#[test]
fn a_preview_closes_with_its_profile() {
    let (inbox, events) = inbox_with_events();
    let _pdfium = StandIn::new(|index| Box::pin(async move { Ok(blank_page(index)) }));
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    let folder = tempfile::tempdir().unwrap();
    let other = inbox
        .runtime
        .block_on(CoreMailSource::start(
            flectar_mail_core::config::Paths::for_tests(folder.path()),
            Arc::new(DevelopmentFileCredentialStore::new(
                folder.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        ))
        .unwrap();
    let ui = main.global::<MailAttachments>();
    let mine = inbox.state.borrow().core.clone();

    // A page of it is asked for once the profile is another.
    ui.invoke_command("preview".into(), REPORT.into());
    until(&inbox, &events, || !ui.get_busy());
    ui.invoke_command("page".into(), "1".into());
    until(&inbox, &events, || !ui.get_busy());
    assert_eq!((ui.get_page(), ui.get_open()), (1, true));
    inbox.state.borrow_mut().core = Some(other.clone());
    ui.invoke_command("page".into(), "2".into());
    assert_closed(&main);

    // The file arrives once the profile is another.
    inbox.state.borrow_mut().core = mine;
    ui.invoke_command("preview".into(), REPORT.into());
    inbox.state.borrow_mut().core = Some(other);
    until(&inbox, &events, || !ui.get_open());
    assert_closed(&main);
}

/// A page is read from the file each time, which is fetched again if it has
/// gone. What stands in its place meanwhile has to pass the same checks.
#[test]
fn each_page_is_checked_before_it_is_drawn() {
    let (inbox, events) = inbox_with_events();
    let drawn = Arc::new(std::sync::Mutex::new(Vec::new()));
    let pages = drawn.clone();
    let _pdfium = StandIn::new(move |index| {
        pages.lock().unwrap().push(index);
        Box::pin(async move { Ok(blank_page(index)) })
    });
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    let ui = main.global::<MailAttachments>();
    let run = |action: &str, value: &str| {
        ui.invoke_command(action.into(), value.into());
        until(&inbox, &events, || !ui.get_busy());
    };
    run("preview", REPORT);
    run("page", "1");
    assert_eq!(*drawn.lock().unwrap(), [0, 1]);
    let path = inbox._dir.path().join("report.pdf");
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    run("page", "2");
    assert!(ui.get_status().contains("too large to preview"));
    std::fs::write(&path, "<html>").unwrap();
    run("page", "2");
    assert!(ui.get_status().contains("does not look like a PDF"));
    // The page before stays, and the arrows with it.
    assert_eq!((ui.get_page(), ui.get_pages(), ui.get_open()), (1, 3, true));
    std::fs::write(&path, "%PDF-1.7").unwrap();
    run("page", "2");
    assert_eq!((ui.get_page(), ui.get_status().as_str()), (2, ""));
    assert_eq!(*drawn.lock().unwrap(), [0, 1, 2]);
}
