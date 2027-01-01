//! Exercise removal through the real list and reader projection.
use super::*;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

#[test]
fn label_rows_that_stay_keep_the_lists_the_reader_shows() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let app = AppWindow::new().unwrap();
    let reader = ReaderRef::main(&app);
    let label = |id: i64, name: &str| flectar_mail_core::models::Label {
        id,
        name: name.into(),
        color: "#6b7280".into(),
        keyword: format!("label{id}"),
        position: id,
        owner_account_id: None,
        is_auto: false,
        list_visibility: Default::default(),
    };
    let labels = [label(1, "News"), label(2, "Work")];
    let mut message = super::tests::message(7);
    message.labels = vec![1];
    let ids = |rows: &ModelRc<MailLabelRow>, applied: bool| {
        rows.iter()
            .filter(|row| row.applied == applied)
            .map(|row| row.id)
            .collect::<Vec<_>>()
    };

    apply_label_rows(&reader, &labels, Some(&message), "");
    let ui = app.global::<ReaderUi>();
    let (chips, picker) = (ui.get_mail_labels(), ui.get_mail_label_results());
    assert_eq!(ids(&chips, true), [1]);
    assert_eq!(
        (ids(&picker, true), ids(&picker, false)),
        (vec![1], vec![2])
    );

    // A refresh of the mail list projects the same rows again. The window
    // keeps its lists, so nothing in the reader is built or painted again.
    apply_label_rows(&reader, &labels, Some(&message), "");
    assert!(ui.get_mail_labels() == chips);
    assert!(ui.get_mail_label_results() == picker);

    // A label the message gets shows in the same lists.
    message.labels = vec![1, 2];
    apply_label_rows(&reader, &labels, Some(&message), "");
    assert!(ui.get_mail_labels() == chips);
    assert!(ui.get_mail_label_results() == picker);
    assert_eq!(ui.get_selected_mail_label_count(), 2);
    assert_eq!(ids(&chips, true), [1, 2]);
    assert_eq!(ids(&picker, true), [1, 2]);

    // So does a closed reader, which has no chips.
    apply_label_rows(&reader, &labels, None, "");
    assert!(ui.get_mail_labels() == chips);
    assert_eq!(chips.row_count(), 0);
    assert_eq!(ids(&picker, false), [1, 2]);
}

#[derive(Default)]
struct Case {
    name: &'static str,
    old: Vec<i32>,
    refreshed: Vec<i32>,
    opened: Option<i32>,
    expected: Option<i32>,
    dropped: Vec<i32>,
    collapsed: Option<i32>,
    starred_only: bool,
    /// Rows the refresh returns unstarred.
    unstarred: Vec<i32>,
    paginated: bool,
    /// The loaded rows afterwards, for a paginated case.
    listed: Vec<i32>,
    clear_selection: bool,
    /// The last loaded row is the open message's, listed on its own.
    old_apart: bool,
    /// What the refresh found of the open message past its rows: its row,
    /// or that the list no longer has it. None when it did not look.
    looked: Option<bool>,
    /// It was found as read, so the search no longer lists it.
    read_since: bool,
    /// The refreshed rows replace the loaded ones, so the list goes on
    /// after them.
    replaced: bool,
    /// The open message ends up listed on its own.
    apart: bool,
    /// The list shows a search.
    searching: bool,
}

#[test]
fn background_removal_keeps_the_reader_and_visible_selection_in_sync() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    app.set_active_view("mail".into());
    app.set_group_mail_by_date(true);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        ..Default::default()
    }])));
    app.global::<MotionSettings>().set_enabled(false);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let core = runtime
        .block_on(CoreMailSource::start(
            flectar_mail_core::config::Paths::for_tests(dir.path()),
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        ))
        .unwrap();
    let now = Local::now();
    let make_message = |id| {
        let mut message = super::tests::message(id);
        message.folder = "Inbox".into();
        message.subject = format!("Message {id}");
        message.preview = format!("Body of message {id}");
        message.text = Some(message.preview.clone());
        message.html = Some(format!("<p>{}</p>", message.preview));
        message.body_pending = false;
        message.date_ms = if id <= 2 {
            now.timestamp_millis()
        } else {
            (now - chrono::Duration::days(1)).timestamp_millis()
        };
        message.starred = id != 3;
        message
    };
    let cursor = |id| {
        Some(MailCursor::Thread(ThreadCursor {
            last_message_at: make_message(id).date_ms,
            thread_id: i64::from(id),
        }))
    };
    let cases = [
        Case {
            name: "next message in a collapsed group",
            old: vec![1, 2, 3, 4],
            refreshed: vec![1, 3, 4],
            opened: Some(2),
            expected: Some(3),
            collapsed: Some(3),
            clear_selection: true,
            ..Default::default()
        },
        Case {
            name: "batch removal skips missing neighbors",
            old: vec![1, 2, 3, 4],
            refreshed: vec![1, 4],
            opened: Some(2),
            expected: Some(4),
            dropped: vec![2, 3],
            ..Default::default()
        },
        Case {
            name: "last message falls back into a collapsed group",
            old: vec![1, 2, 3],
            refreshed: vec![1, 2],
            opened: Some(3),
            expected: Some(2),
            collapsed: Some(2),
            ..Default::default()
        },
        Case {
            name: "empty mailbox clears the reader",
            old: vec![1],
            opened: Some(1),
            ..Default::default()
        },
        Case {
            name: "a list replaced by new mail closes the reader",
            old: vec![1, 2],
            refreshed: vec![98, 99],
            opened: Some(2),
            ..Default::default()
        },
        Case {
            name: "new arrivals do not steal the selection",
            old: vec![1, 2],
            refreshed: vec![99, 1],
            opened: Some(2),
            expected: Some(1),
            ..Default::default()
        },
        Case {
            name: "filtered neighbors are skipped",
            old: vec![1, 2, 3, 4],
            refreshed: vec![1, 3, 4],
            opened: Some(2),
            expected: Some(4),
            starred_only: true,
            ..Default::default()
        },
        Case {
            name: "removal from the retained pagination tail",
            old: (1..=50).collect(),
            refreshed: (1..=PAGE_SIZE as i32).collect(),
            opened: Some(30),
            expected: Some(31),
            dropped: vec![30],
            paginated: true,
            listed: (1..=50).filter(|id| *id != 30).collect(),
            ..Default::default()
        },
        Case {
            name: "the open message stays listed when it leaves the quick filter",
            old: vec![1, 2, 3, 4],
            refreshed: vec![1, 2, 3, 4],
            opened: Some(2),
            expected: Some(2),
            starred_only: true,
            unstarred: vec![2],
            ..Default::default()
        },
        Case {
            // The deeper read needs the mail workers this test runs without,
            // so the list and reader stay as they were.
            name: "new mail filling the refresh reads further for the open message",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (101..=100 + PAGE_SIZE as i32).collect(),
            opened: Some(20),
            expected: Some(20),
            paginated: true,
            listed: (1..=PAGE_SIZE as i32).collect(),
            ..Default::default()
        },
        Case {
            name: "mail past one read keeps the open message, listed on its own",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (101..=300).collect(),
            opened: Some(20),
            expected: Some(20),
            paginated: true,
            looked: Some(true),
            replaced: true,
            apart: true,
            listed: (101..=300).chain([20]).collect(),
            ..Default::default()
        },
        Case {
            name: "an open message that left while mail arrived closes the reader",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (101..=300).collect(),
            opened: Some(20),
            paginated: true,
            looked: Some(false),
            replaced: true,
            listed: (101..=300).collect(),
            ..Default::default()
        },
        Case {
            // A refresh that looks for it follows. It needs the mail workers
            // this test runs without, so the list and reader stay as they
            // were.
            name: "a refresh begun before the message opened waits for one that looks",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (101..=300).collect(),
            opened: Some(20),
            expected: Some(20),
            paginated: true,
            listed: (1..=PAGE_SIZE as i32).collect(),
            ..Default::default()
        },
        Case {
            name: "a search keeps the open message it still finds",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (101..=300).collect(),
            opened: Some(20),
            expected: Some(20),
            paginated: true,
            looked: Some(true),
            replaced: true,
            apart: true,
            searching: true,
            listed: (101..=300).chain([20]).collect(),
            ..Default::default()
        },
        Case {
            name: "a search begun before the message opened waits for one that looks",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (101..=300).collect(),
            opened: Some(20),
            expected: Some(20),
            paginated: true,
            searching: true,
            listed: (1..=PAGE_SIZE as i32).collect(),
            ..Default::default()
        },
        Case {
            name: "the last row stays in its place when an older one comes in below",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (1..PAGE_SIZE as i32).chain([26]).collect(),
            opened: Some(25),
            expected: Some(25),
            paginated: true,
            looked: Some(true),
            read_since: true,
            replaced: true,
            searching: true,
            listed: (1..=26).collect(),
            ..Default::default()
        },
        Case {
            name: "an open message the user moved goes, wherever the store has it",
            old: (1..=PAGE_SIZE as i32).collect(),
            refreshed: (101..=300).collect(),
            opened: Some(20),
            dropped: vec![20],
            paginated: true,
            looked: Some(true),
            replaced: true,
            listed: (101..=300).collect(),
            ..Default::default()
        },
        Case {
            name: "a message listed on its own stays while the store has it",
            old: (101..=125).chain([20]).collect(),
            old_apart: true,
            refreshed: [130].into_iter().chain(101..=124).collect(),
            opened: Some(20),
            expected: Some(20),
            paginated: true,
            looked: Some(true),
            apart: true,
            listed: [130].into_iter().chain(101..=125).chain([20]).collect(),
            ..Default::default()
        },
        Case {
            name: "a message listed on its own returns to its place with the rows",
            old: (101..=125).chain([20]).collect(),
            old_apart: true,
            refreshed: (101..=120).chain([20]).chain(121..=124).collect(),
            opened: Some(20),
            expected: Some(20),
            paginated: true,
            listed: (101..=120).chain([20]).chain(121..=125).collect(),
            ..Default::default()
        },
        Case {
            name: "a message listed on its own that left has no neighbor to open",
            old: (101..=125).chain([20]).collect(),
            old_apart: true,
            refreshed: [130].into_iter().chain(101..=124).collect(),
            opened: Some(20),
            paginated: true,
            looked: Some(false),
            listed: [130].into_iter().chain(101..=125).collect(),
            ..Default::default()
        },
        Case {
            name: "unrelated removal preserves the open message",
            old: vec![1, 2, 3],
            refreshed: vec![1, 2],
            opened: Some(2),
            expected: Some(2),
            ..Default::default()
        },
        Case {
            name: "a closed reader stays closed",
            old: vec![1, 2, 3],
            refreshed: vec![1, 3],
            ..Default::default()
        },
    ];
    for case in cases {
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        );
        state.core = Some(core.clone());
        state.using_core = true;
        state.messages = case.old.iter().copied().map(make_message).collect();
        if case.old_apart {
            state.messages.last_mut().unwrap().detached = true;
        }
        state.selected_id = case.opened;
        state.preview_closed = case.opened.is_none();
        if case.starred_only {
            state.search_filter = "Starred".into();
        }
        if case.searching {
            state.query = "message".into();
        }
        if case.paginated {
            state.next_cursor = cursor(50);
        }
        app.set_emails(ModelRc::from(state.email_rows.clone()));
        app.set_mail_list_entries(ModelRc::from(state.mail_list_entries.clone()));
        let state = Rc::new(RefCell::new(state));
        render_current(&app, &state, runtime.handle()).unwrap();
        if let Some(id) = case.collapsed {
            let key = mail_group_key(make_message(id).date_ms, now, chrono::Weekday::Mon);
            let mut state_mut = state.borrow_mut();
            assert!(!state_mut.mail_groups.toggle(&key));
            drop(state_mut);
            refresh_rows_only(&app, &state, runtime.handle());
            assert!(
                !state
                    .borrow()
                    .mail_list_entries
                    .iter()
                    .any(|entry| !entry.is_header && entry.email.id == id)
            );
        }
        if case.clear_selection {
            // The pane's rendered id remains authoritative during a refresh.
            state.borrow_mut().selected_id = None;
        }
        apply_background_mail_page(
            &app,
            &state,
            runtime.handle(),
            mail::MailPage {
                account_revision: core.account_revision(),
                order: flectar_mail_core::models::ListOrder::NewestFirst,
                start: None,
                messages: case
                    .refreshed
                    .iter()
                    .copied()
                    .map(make_message)
                    .map(|mut message| {
                        message.starred &= !case.unstarred.contains(&message.id);
                        message
                    })
                    .collect(),
                labels: Vec::new(),
                mailboxes: Vec::new(),
                next_cursor: case.paginated.then(|| cursor(PAGE_SIZE as i32)).flatten(),
                account_count: 0,
                unified_mailboxes: Vec::new(),
                opened: Vec::new(),
                open_row: case.looked.zip(case.opened).map(|(found, id)| {
                    Box::new(mail::OpenRow {
                        id,
                        row: found.then(|| {
                            // The store has the row without the body the
                            // reader loaded.
                            let mut row = make_message(id);
                            row.html = None;
                            row.text = None;
                            row.body_pending = true;
                            row
                        }),
                        read_since: case.read_since,
                    })
                }),
            },
            &case.dropped,
        );
        let state = state.borrow();
        assert_eq!(state.selected_id, case.expected, "{}", case.name);
        assert_eq!(state.rendered_id, case.expected, "{}", case.name);
        assert_eq!(
            app.get_has_selected(),
            case.expected.is_some(),
            "{}",
            case.name
        );
        if let Some(id) = case.expected {
            assert_eq!(
                app.global::<EmailReader>().get_message_id(),
                id,
                "{}",
                case.name
            );
            assert!(
                state.mail_list_entries.iter().any(|entry| {
                    !entry.is_header && entry.email.id == id && entry.email.selected
                }),
                "selected message must be visible: {}",
                case.name
            );
        } else {
            assert!(
                !app.global::<EmailReader>().get_available(),
                "{}",
                case.name
            );
        }
        if case.paginated {
            let goes_on_after = if case.replaced { PAGE_SIZE as i32 } else { 50 };
            assert_eq!(state.next_cursor, cursor(goes_on_after), "{}", case.name);
            assert_eq!(
                state
                    .messages
                    .iter()
                    .map(|message| message.id)
                    .collect::<Vec<_>>(),
                case.listed,
                "{}",
                case.name
            );
        }
        assert_eq!(
            state
                .messages
                .iter()
                .filter(|message| message.detached)
                .map(|message| message.id)
                .collect::<Vec<_>>(),
            case.opened
                .filter(|_| case.apart)
                .into_iter()
                .collect::<Vec<_>>(),
            "{}",
            case.name
        );
        if case.apart {
            let row = state.messages.last().unwrap();
            assert!(row.detached, "{}", case.name);
            // The reader's body stays with the row, and no row is next to it.
            assert!(row.html.is_some() && !row.body_pending, "{}", case.name);
            assert_eq!(app.get_previous_email_id(), -1, "{}", case.name);
            assert_eq!(app.get_next_email_id(), -1, "{}", case.name);
        }
        if case.clear_selection
            && let Some(path) = std::env::var_os("FLECTAR_SELECTION_SCREENSHOT")
        {
            app.window().set_size(slint::PhysicalSize::new(1320, 800));
            app.show().unwrap();
            let mut pixels = vec![slint::Rgb8Pixel::default(); 1320 * 800];
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                app.window().request_redraw();
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, 1320);
                });
            }
            let bytes = pixels
                .iter()
                .flat_map(|pixel| [pixel.r, pixel.g, pixel.b])
                .collect();
            image::RgbImage::from_raw(1320, 800, bytes)
                .unwrap()
                .save(path)
                .unwrap();
        }
    }
}

/// While a hidden window is without its mail view, the message it had open
/// can go, and then the next one too. The window comes back to the one after.
#[test]
fn a_hidden_window_moves_on_from_messages_that_go() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let app = AppWindow::new().unwrap();
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    app.set_active_view("mail".into());
    app.global::<MotionSettings>().set_enabled(false);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let core = runtime
        .block_on(CoreMailSource::start(
            flectar_mail_core::config::Paths::for_tests(dir.path()),
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        ))
        .unwrap();
    let rows = |ids: &[i32]| {
        ids.iter()
            .map(|id| {
                let mut message = super::tests::message(*id);
                message.folder = "Inbox".into();
                message.text = Some(format!("Body of message {id}"));
                message.body_pending = false;
                message
            })
            .collect::<Vec<_>>()
    };
    let (favicons, _) = bounded_ui_channel();
    let (avatars, _) = bounded_ui_channel();
    let mut state = InboxState::empty(
        None,
        UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
        None,
        UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
        false,
        false,
        WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
    );
    state.core = Some(core.clone());
    state.using_core = true;
    state.messages = rows(&[1, 2, 3]);
    state.selected_id = Some(1);
    state.preview_closed = false;
    app.set_emails(ModelRc::from(state.email_rows.clone()));
    app.set_mail_list_entries(ModelRc::from(state.mail_list_entries.clone()));
    let state = Rc::new(RefCell::new(state));
    let opened = |ids: &[i32]| {
        let page = mail::MailPage {
            account_revision: core.account_revision(),
            order: flectar_mail_core::models::ListOrder::NewestFirst,
            start: None,
            messages: rows(ids),
            labels: Vec::new(),
            mailboxes: Vec::new(),
            next_cursor: None,
            account_count: 0,
            unified_mailboxes: Vec::new(),
            open_row: None,
            opened: Vec::new(),
        };
        apply_background_mail_page(&app, &state, runtime.handle(), page, &[]);
        let state = state.borrow();
        (state.selected_id, state.preview_closed)
    };
    render_current(&app, &state, runtime.handle()).unwrap();
    assert_eq!(state.borrow().rendered_id, Some(1));

    app.invoke_release_view();
    assert_eq!(opened(&[2, 3]), (Some(2), false));
    assert_eq!(opened(&[4, 2, 3]), (Some(2), false));
    assert_eq!(opened(&[4, 3]), (Some(3), false));
    app.invoke_restore_view();
    render_current(&app, &state, runtime.handle()).unwrap();
    assert_eq!(state.borrow().rendered_id, Some(3));
    assert_eq!(app.global::<EmailReader>().get_message_id(), 3);

    // With none left to move on to, the reader closes.
    app.invoke_release_view();
    assert_eq!(opened(&[]), (None, true));
}
