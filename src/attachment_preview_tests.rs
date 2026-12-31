//! An open preview of an attachment belongs to its message and its profile, in
//! the main window and in a message's own. A page of a PDF is drawn with the
//! pixels it is shown with, in Files as well.
use super::*;
use crate::mail_window_tests::Event;
use crate::pdf_preview::{Page, Shown, Size, Zoom, stand_in::StandIn};
use crate::reader_window_tests::{
    Inbox, inbox_with_events, list, show_in_main, show_in_window, until,
};
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use std::sync::mpsc;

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

/// Three pages of A4 paper, the second on its side.
fn size_of(index: u32) -> Size {
    let (width, height) = if index == 1 {
        (1440.0, 1018.0)
    } else {
        (1018.0, 1440.0)
    };
    Size { width, height }
}

fn blank_page(index: u32, shown: Shown) -> Page {
    let size = size_of(index);
    let (width, height) = size.pixels(shown);
    Page {
        pixels: slint::SharedPixelBuffer::new(width, height),
        size,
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
    let _pdfium =
        StandIn::new(|index, shown| Box::pin(async move { Ok(blank_page(index, shown)) }));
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
                _ => {
                    assert_eq!(ui.get_pages(), 3);
                    assert!(ui.get_image().size().width > 4);
                }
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
    let _pdfium =
        StandIn::new(|index, shown| Box::pin(async move { Ok(blank_page(index, shown)) }));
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
    let _pdfium = StandIn::new(move |index, shown| {
        pages.lock().unwrap().push(index);
        Box::pin(async move { Ok(blank_page(index, shown)) })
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

/// What the stand-in for PDFium was asked for: the page, how it is shown and
/// whether anyone still waits for it.
#[derive(Clone, Default)]
struct Asked(Arc<std::sync::Mutex<Vec<(u32, Shown)>>>);
impl Asked {
    fn pages(&self) -> Vec<u32> {
        self.0.lock().unwrap().iter().map(|asked| asked.0).collect()
    }
    fn last(&self) -> (u32, Shown) {
        *self.0.lock().unwrap().last().unwrap()
    }
}

/// Draws each page at once, and notes what it was asked for.
fn drawing(asked: &Asked) -> StandIn {
    let asked = asked.0.clone();
    StandIn::new(move |index, shown| {
        asked.lock().unwrap().push((index, shown));
        Box::pin(async move { Ok(blank_page(index, shown)) })
    })
}

/// Lets `time` pass in the app and its windows, laid out as `window` shows them.
fn pass(inbox: &Inbox, events: &mpsc::Receiver<Event>, window: &slint::Window, time: u64) {
    // Which takes a busy computer longer than some of the times here.
    let before = std::time::Instant::now();
    window.take_snapshot().unwrap();
    eprintln!("picture of the window: {} ms", before.elapsed().as_millis());
    let started = std::time::Instant::now();
    loop {
        moment(inbox, events);
        if started.elapsed() >= Duration::from_millis(time) {
            break;
        }
    }
    window.take_snapshot().unwrap();
}

/// Waits until the page is `drawn` again, however long the computer takes for
/// it, and then as long as another drawing would need to begin.
fn redrawn(
    inbox: &Inbox,
    events: &mpsc::Receiver<Event>,
    window: &slint::Window,
    drawn: impl Fn() -> bool,
) {
    window.take_snapshot().unwrap();
    let started = std::time::Instant::now();
    while !drawn() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the page wasn't drawn again"
        );
        moment(inbox, events);
    }
    pass(inbox, events, window, RESTED);
}

/// Runs what is due, without a frame.
fn moment(inbox: &Inbox, events: &mpsc::Receiver<Event>) {
    slint::platform::update_timers_and_animations();
    until(inbox, events, || true);
}

/// Longer than the zoom and the window have to rest.
const RESTED: u64 = 400;

fn scale(window: &slint::Window, scale_factor: f32, width: f32, height: f32) {
    window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor });
    window.set_size(slint::LogicalSize::new(width, height));
}

fn open_report(inbox: &Inbox, events: &mpsc::Receiver<Event>, reader: &ReaderRef) {
    let ui = reader.global::<MailAttachments>();
    ui.invoke_command("preview".into(), REPORT.into());
    until(inbox, events, || !ui.get_busy());
    assert_eq!((ui.get_status().as_str(), ui.get_pages()), ("", 3));
}

/// The first page is drawn for the room the preview then turns out to have, so
/// it isn't drawn a second time, at any scale of the screen.
#[test]
fn the_first_page_is_drawn_once() {
    let (inbox, events) = inbox_with_events();
    let asked = Asked::default();
    let _pdfium = drawing(&asked);
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    show_in_window(&inbox, 1);
    let mut drawn = 0;
    for (reader, width, height) in [
        (&main, 1280.0, 900.0),
        (&main, 400.0, 800.0),
        (&window, 900.0, 700.0),
    ] {
        for factor in [1.0, 1.5, 2.0] {
            scale(reader.window(), factor, width, height);
            pass(&inbox, &events, reader.window(), 20);
            open_report(&inbox, &events, reader);
            pass(&inbox, &events, reader.window(), RESTED);
            drawn += 1;
            assert_eq!(asked.pages().len(), drawn, "{width} at {factor}");
            let ui = reader.global::<MailAttachments>();
            // The panel, without its padding, the card's line and the gap.
            let room = match width as i32 {
                1280 => 1000.0 - 40.0 - 2.0 - 32.0,
                400 => 400.0 - 24.0 - 2.0 - 16.0,
                _ => 900.0 - 48.0 - 40.0 - 2.0 - 32.0,
            };
            let expected = (room * factor).round() as u32;
            assert_eq!(ui.get_image().size().width, expected, "{width} at {factor}");
            // Its own size is the paper's all the same.
            assert_eq!(
                (ui.get_page_width(), ui.get_page_height()),
                (1018.0, 1440.0)
            );

            // The next page has another shape, and is drawn for that at once.
            ui.invoke_command("page".into(), "1".into());
            until(&inbox, &events, || !ui.get_busy());
            pass(&inbox, &events, reader.window(), RESTED);
            drawn += 1;
            assert_eq!(asked.pages().len(), drawn, "{width} at {factor}");
            assert_eq!(ui.get_image().size().width, expected);
            assert_eq!(
                (ui.get_page_width(), ui.get_page_height()),
                (1440.0, 1018.0)
            );
            ui.invoke_command("close".into(), "".into());
        }
    }
    reader_window::close_all();
}

/// The same in Files, whose detail pane is beside the list or, on a phone, over
/// it.
#[test]
fn files_draws_a_page_once_and_again_for_another_width() {
    let (inbox, events) = inbox_with_events();
    let asked = Asked::default();
    let _pdfium = drawing(&asked);
    with_files(&inbox);
    let app = &inbox.app;
    files_controller::register(
        app,
        &inbox.state,
        inbox.runtime.handle(),
        Arc::new(test_support::NoDocuments),
        inbox._dir.path().join("scratch"),
        ExternalUrlOpener::new(|_| Ok(())),
    );
    // Without an account the window shows its welcome page.
    app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::AccountRow {
            id: 1,
            ..Default::default()
        },
    ])));
    app.set_active_view("files".into());
    let ui = app.global::<FilesUi>();
    ui.invoke_command("load".into(), "".into(), "".into());
    until(&inbox, &events, || !ui.get_busy());
    let row = ui
        .get_rows()
        .iter()
        .position(|row| row.name == "report.pdf");
    let mut drawn = 0;
    for (width, height, factor) in [
        (1280.0, 900.0, 1.0),
        (1280.0, 900.0, 1.5),
        (400.0, 800.0, 2.0),
    ] {
        scale(app.window(), factor, width, height);
        pass(&inbox, &events, app.window(), 20);
        ui.set_selected(row.unwrap() as i32);
        ui.invoke_command("preview".into(), "".into(), "".into());
        until(&inbox, &events, || !ui.get_busy());
        assert_eq!((ui.get_status().as_str(), ui.get_pdf_pages()), ("", 3));
        pass(&inbox, &events, app.window(), RESTED);
        drawn += 1;
        assert_eq!(asked.pages().len(), drawn, "{width} at {factor}");
        let first = ui.get_preview_image().size();
        assert!(first.width > 0);

        // A narrower window draws it again once, without a word.
        app.window()
            .set_size(slint::LogicalSize::new(width - 60.0, height));
        redrawn(&inbox, &events, app.window(), || {
            ui.get_preview_image().size() != first
        });
        drawn += 1;
        assert_eq!(asked.pages().len(), drawn, "{width} at {factor}");
        assert!(!ui.get_busy());
        let narrower = (60.0 * factor) as u32;
        assert!(
            first
                .width
                .abs_diff(ui.get_preview_image().size().width + narrower)
                <= 1
        );

        ui.invoke_command("pdf-page".into(), "1".into(), "".into());
        until(&inbox, &events, || !ui.get_busy());
        pass(&inbox, &events, app.window(), RESTED);
        drawn += 1;
        assert_eq!((asked.pages().len(), ui.get_pdf_page()), (drawn, 1));
        ui.set_preview_open(false);
        ui.invoke_command("release-preview".into(), "".into(), "".into());
        assert_eq!(ui.get_preview_image().size().width, 0);
    }
}

fn zoomed(zoom: f32) -> PageView {
    PageView {
        zoom,
        fitting: false,
        room: PageRoom::default(),
    }
}

#[test]
fn a_page_is_drawn_again_once_its_zoom_rests() {
    let (inbox, events) = inbox_with_events();
    let asked = Asked::default();
    let _pdfium = drawing(&asked);
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    let window = inbox.app.window();
    scale(window, 1.0, 1280.0, 900.0);
    let ui = main.global::<MailAttachments>();
    open_report(&inbox, &events, &main);
    pass(&inbox, &events, window, RESTED);
    let first = ui.get_image().size();
    assert_eq!(asked.pages(), [0]);

    // While it moves the picture stays as it is, scaled by the UI. A computer
    // that is too busy for a quick step rests in between, which draws it.
    let mut quick = true;
    for zoom in [0.5, 0.6, 0.7, 0.8] {
        let step = std::time::Instant::now();
        ui.invoke_page_viewed(zoomed(zoom));
        moment(&inbox, &events);
        quick &= step.elapsed() < Duration::from_millis(100);
        if quick {
            assert_eq!((asked.pages().len(), ui.get_image().size()), (1, first));
        }
    }
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().height == 1152
    });
    if quick {
        assert_eq!(asked.pages(), [0, 0]);
    }
    assert_eq!(asked.last().1.zoom, Zoom::Set(0.8));
    let size = ui.get_image().size();
    assert_eq!((size.width, size.height), (814, 1152));
    assert!(!ui.get_busy() && ui.get_status().is_empty());

    // Nothing is drawn for a view that takes the same pixels.
    let drawn = asked.pages().len();
    ui.invoke_page_viewed(zoomed(0.8001));
    pass(&inbox, &events, window, RESTED);
    assert_eq!(asked.pages().len(), drawn);

    // From twice its size on it has all the pixels a page gets.
    for zoom in [2.0, 3.0] {
        ui.invoke_page_viewed(zoomed(zoom));
        redrawn(&inbox, &events, window, || {
            ui.get_image().size().height == 2880
        });
        assert_eq!(asked.pages().len(), drawn + 1);
        assert_eq!(ui.get_image().size().height, 2880);
    }

    // The next page is drawn at the zoom that was set.
    ui.invoke_page_viewed(zoomed(0.5));
    ui.invoke_command("page".into(), "2".into());
    assert!(ui.get_busy());
    until(&inbox, &events, || !ui.get_busy());
    assert_eq!(
        asked.last(),
        (
            2,
            Shown {
                zoom: Zoom::Set(0.5),
                scale: 1.0
            }
        )
    );
    assert_eq!(ui.get_image().size().height, 720);
}

/// A window of another size or on another screen shows the page with other
/// pixels, which the preview itself tells.
#[test]
fn a_page_follows_its_window() {
    let (inbox, events) = inbox_with_events();
    let asked = Asked::default();
    let _pdfium = drawing(&asked);
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    let window = inbox.app.window();
    scale(window, 1.0, 1280.0, 900.0);
    let ui = main.global::<MailAttachments>();
    open_report(&inbox, &events, &main);
    pass(&inbox, &events, window, RESTED);
    assert_eq!((asked.pages().len(), ui.get_image().size().width), (1, 926));

    window.set_size(slint::LogicalSize::new(1020.0, 900.0));
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().width == 898
    });
    assert_eq!((asked.pages().len(), ui.get_image().size().width), (2, 898));
    // Only its height, which a page that scrolls has no use for.
    window.set_size(slint::LogicalSize::new(1020.0, 700.0));
    pass(&inbox, &events, window, RESTED);
    assert_eq!(asked.pages().len(), 2);
    scale(window, 2.0, 1020.0, 700.0);
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().width == 1796
    });
    assert_eq!(
        (asked.pages().len(), ui.get_image().size().width),
        (3, 1796)
    );
}

/// A redraw is silent: it leaves the arrows usable, a page turn or closing the
/// preview ends it, and if it fails the page stays as it was.
#[test]
fn a_redraw_gives_way_to_the_user() {
    /// Tells when nobody waits for a drawing any more.
    struct Waiting(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for Waiting {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let (inbox, events) = inbox_with_events();
    let waiting = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let under_way = || waiting.load(std::sync::atomic::Ordering::SeqCst);
    let drawings = waiting.clone();
    // At half its size a page is never done, and at a quarter it fails.
    let _pdfium = StandIn::new(move |index, shown| {
        drawings.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let waits = Waiting(drawings.clone());
        Box::pin(async move {
            let _waits = waits;
            match shown.zoom {
                Zoom::Set(0.5) => std::future::pending().await,
                Zoom::Set(0.25) => Err("The PDF renderer could not finish this page.".into()),
                _ => Ok(blank_page(index, shown)),
            }
        })
    });
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    let window = inbox.app.window();
    scale(window, 1.0, 1280.0, 900.0);
    let ui = main.global::<MailAttachments>();
    open_report(&inbox, &events, &main);
    pass(&inbox, &events, window, RESTED);
    let first = ui.get_image();

    ui.invoke_page_viewed(zoomed(0.25));
    pass(&inbox, &events, window, RESTED);
    assert_eq!((ui.get_status().as_str(), ui.get_busy()), ("", false));
    assert!(ui.get_image() == first);

    // One drawing at a time.
    ui.invoke_page_viewed(zoomed(0.5));
    redrawn(&inbox, &events, window, || under_way() == 1);
    assert_eq!((under_way(), ui.get_busy()), (1, false));
    ui.invoke_page_viewed(zoomed(0.75));
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().height == 1080
    });
    assert_eq!((under_way(), ui.get_image().size().height), (0, 1080));

    // A page turn.
    ui.invoke_page_viewed(zoomed(0.5));
    redrawn(&inbox, &events, window, || under_way() == 1);
    assert_eq!(under_way(), 1);
    ui.invoke_page_viewed(zoomed(1.0));
    ui.invoke_command("page".into(), "1".into());
    until(&inbox, &events, || !ui.get_busy());
    until(&inbox, &events, || under_way() == 0);
    assert_eq!((ui.get_page(), ui.get_image().size().width), (1, 1440));

    // Closing it, by hand and as its message goes.
    for close in [&|| ui.invoke_command("close".into(), "".into()), &|| {
        show_in_main(&inbox, &row, 3)
    }] as [&dyn Fn(); 2]
    {
        show_in_main(&inbox, &row, 1);
        open_report(&inbox, &events, &main);
        pass(&inbox, &events, window, RESTED);
        ui.invoke_page_viewed(zoomed(0.5));
        redrawn(&inbox, &events, window, || under_way() == 1);
        assert_eq!(under_way(), 1);
        close();
        until(&inbox, &events, || under_way() == 0);
        pass(&inbox, &events, window, RESTED);
        assert_closed(&main);
    }
}

/// As `drawing`, but a page shown larger than the zoom in `allowed` isn't done
/// before that has grown.
fn drawing_up_to(asked: &Asked, allowed: &tokio::sync::watch::Sender<f32>) -> StandIn {
    let (asked, allowed) = (asked.0.clone(), allowed.subscribe());
    StandIn::new(move |index, shown| {
        asked.lock().unwrap().push((index, shown));
        let mut allowed = allowed.clone();
        Box::pin(async move {
            if let Zoom::Set(zoom) = shown.zoom {
                let _ = allowed.wait_for(|allowed| zoom <= *allowed).await;
            }
            Ok(blank_page(index, shown))
        })
    })
}

/// Whoever goes back to the zoom the page was drawn for keeps that page, also
/// when it was being drawn for another zoom by then.
#[test]
fn a_redraw_ends_when_the_zoom_goes_back() {
    let (inbox, events) = inbox_with_events();
    let (asked, allowed) = (Asked::default(), tokio::sync::watch::Sender::new(1.0));
    let _pdfium = drawing_up_to(&asked, &allowed);
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    let window = inbox.app.window();
    scale(window, 1.0, 1280.0, 900.0);
    let ui = main.global::<MailAttachments>();
    open_report(&inbox, &events, &main);
    pass(&inbox, &events, window, RESTED);
    ui.invoke_page_viewed(zoomed(1.0));
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().height == 1440
    });
    let (before, drawn) = (ui.get_image(), asked.pages().len());
    assert_eq!(before.size().height, 1440);

    ui.invoke_page_viewed(zoomed(1.25));
    redrawn(&inbox, &events, window, || asked.pages().len() > drawn);
    assert_eq!(asked.pages().len(), drawn + 1);
    assert_eq!(asked.last().1.zoom, Zoom::Set(1.25));
    ui.invoke_page_viewed(zoomed(1.0));
    allowed.send_replace(1.25);
    pass(&inbox, &events, window, RESTED);
    assert!(ui.get_image() == before);
    assert_eq!(asked.pages().len(), drawn + 1);

    // The other zoom draws it again, as it was never shown for that.
    ui.invoke_page_viewed(zoomed(1.25));
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().height == 1800
    });
    assert_eq!(asked.pages().len(), drawn + 2);
    assert_eq!(ui.get_image().size().height, 1800);
}

/// The next page is drawn as the page before it was shown when it was asked
/// for. If that has changed by the time it comes, it is drawn once more, also
/// where the page before had just the pixels for it.
#[test]
fn a_page_follows_a_zoom_that_changed_before_it_came() {
    let (inbox, events) = inbox_with_events();
    let (asked, allowed) = (Asked::default(), tokio::sync::watch::Sender::new(1.0));
    let _pdfium = drawing_up_to(&asked, &allowed);
    with_files(&inbox);
    let main = register(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    show_in_main(&inbox, &row, 1);
    let window = inbox.app.window();
    scale(window, 1.0, 1280.0, 900.0);
    let ui = main.global::<MailAttachments>();
    open_report(&inbox, &events, &main);
    pass(&inbox, &events, window, RESTED);
    ui.invoke_page_viewed(zoomed(1.0));
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().height == 1440
    });
    let drawn = asked.pages().len();
    assert_eq!(ui.get_image().size().height, 1440);

    ui.invoke_page_viewed(zoomed(1.5));
    ui.invoke_command("page".into(), "2".into());
    ui.invoke_page_viewed(zoomed(1.0));
    pass(&inbox, &events, window, RESTED);
    assert!(ui.get_busy());
    assert_eq!(asked.pages().len(), drawn + 1);
    assert_eq!((asked.last().0, asked.last().1.zoom), (2, Zoom::Set(1.5)));

    allowed.send_replace(1.5);
    until(&inbox, &events, || !ui.get_busy());
    assert_eq!((ui.get_page(), ui.get_image().size().height), (2, 2160));
    redrawn(&inbox, &events, window, || {
        ui.get_image().size().height == 1440
    });
    assert_eq!(asked.pages().len(), drawn + 2);
    assert_eq!((asked.last().0, asked.last().1.zoom), (2, Zoom::Set(1.0)));
    assert_eq!(ui.get_image().size().height, 1440);
}
