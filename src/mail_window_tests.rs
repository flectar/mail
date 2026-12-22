//! Lists whose open message is further down than one read goes: new mail a
//! notification opens in a long inbox shown oldest first, and a message that
//! much new mail pushes down while it is open. And a list at its top, which
//! new mail leaves as long as it was scrolled.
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

/// Conversations 1 to `count` in one account's inbox, each a message from
/// that time, so the oldest is 1.
fn seed_inbox(runtime: &tokio::runtime::Runtime, core: &CoreMailSource, count: i64) {
    runtime
        .block_on(core.file_core().db.write(move |conn| {
            conn.execute(
                "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                 VALUES (1,'fixture@example.test','generic','password','fixture','imap.example.test',993,'smtp.example.test',465,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                [],
            )?;
            conn.execute(
                "INSERT INTO folders (id,account_id,path,role) VALUES (1,1,'INBOX','inbox')",
                [],
            )?;
            conn.execute(
                "INSERT INTO folders (id,account_id,path,role) VALUES (2,1,'Archive','archive')",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    add_conversations(runtime, core, 1..=count);
}

/// More conversations in that inbox, each a message from the time its id
/// says that a search for its subject finds.
fn add_conversations(
    runtime: &tokio::runtime::Runtime,
    core: &CoreMailSource,
    ids: std::ops::RangeInclusive<i64>,
) {
    runtime
        .block_on(core.file_core().db.write(move |conn| {
            for id in ids {
                conn.execute(
                    "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count)
                     VALUES (?1,1,'window',?1,1)",
                    [id],
                )?;
                conn.execute(
                    "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                     VALUES (?1,1,?1,1,?1,'Window','sender@example.test',?1,1,'cached')",
                    [id],
                )?;
                flectar_mail_core::db::repo::search::index_message(conn, id)?;
            }
            Ok(())
        }))
        .unwrap();
}

/// Let the page worker answer, and hand each page to the list as its wake-up
/// would, until no load is left.
fn settle(app: &AppWindow, runtime: &tokio::runtime::Runtime, state: &Rc<RefCell<InboxState>>) {
    for _ in 0..400 {
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        app.invoke_drain_navigation_updates();
        if !mail_work::loading(&state.borrow()) {
            return;
        }
    }
    panic!("the list never finished loading");
}

fn row_ids(state: &Rc<RefCell<InboxState>>) -> Vec<i32> {
    state.borrow().messages.iter().map(|row| row.id).collect()
}

#[test]
fn a_refresh_leaves_the_label_picker_the_labels_it_found() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let app = AppWindow::new().unwrap();
    app.set_startup_ready(true);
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
    seed_inbox(&runtime, &core, 3);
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
    state.scope = Scope::UNIFIED_INBOX;
    let state = Rc::new(RefCell::new(state));
    mail_work::register(&app, &state, runtime.handle());
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), [3, 2, 1]);
    let listed = || {
        app.global::<ReaderUi>()
            .get_mail_label_results()
            .iter()
            .map(|label| label.name.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(listed(), ["Marketing", "News", "Social", "Pitch"]);

    // The picker searches, and mail arrives while it is open.
    mail_view_model::search_labels(&app, &state, "ne");
    assert_eq!(listed(), ["News"]);
    runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute(
                "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count)
                 VALUES (4,1,'window',4,1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                 VALUES (4,1,4,1,4,'Window','sender@example.test',4,1,'cached')",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    mail_work::refresh(&app, &state, runtime.handle(), true, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), [4, 3, 2, 1]);
    assert_eq!(listed(), ["News"]);

    // Opened again, the picker lists every label.
    mail_view_model::search_labels(&app, &state, "");
    assert_eq!(listed(), ["Marketing", "News", "Social", "Pitch"]);
}

#[test]
fn new_mail_opens_a_long_oldest_first_list_where_it_is() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let app = AppWindow::new().unwrap();
    app.set_startup_ready(true);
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
    seed_inbox(&runtime, &core, 300);
    assert!(core.set_order(Scope::UNIFIED_INBOX, ListOrder::OldestFirst));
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
    state.scope = Scope::UNIFIED_INBOX;
    let state = Rc::new(RefCell::new(state));
    mail_work::register(&app, &state, runtime.handle());

    // A notification opens conversation 300, the newest, which neither the
    // first page nor one read from the list's start reaches.
    {
        let mut state = state.borrow_mut();
        state.pending_selection = Some(300);
        state.pending_selection_opens = true;
    }
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), [300]);
    assert_eq!(state.borrow().selected_id, Some(300));
    assert!(state.borrow().window_start.is_some());
    assert_eq!(state.borrow().server_only_note(), 0);

    // A refresh, such as for more new mail, reads from where the rows start.
    mail_work::refresh(&app, &state, runtime.handle(), true, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), [300]);
    assert_eq!(state.borrow().selected_id, Some(300));

    // The rows before come on request, until the list's start.
    let load_earlier = || {
        let first = mail::cursor_of(&state.borrow().messages[0]);
        let page = runtime
            .block_on(core.load_earlier(Scope::UNIFIED_INBOX, first, 150))
            .unwrap();
        mail_view_model::prepend_mail_page(&app, &state, runtime.handle(), page);
    };
    load_earlier();
    assert_eq!(row_ids(&state), (150..=300).collect::<Vec<_>>());
    assert!(state.borrow().window_start.is_some());
    load_earlier();
    assert_eq!(row_ids(&state), (1..=300).collect::<Vec<_>>());
    assert!(state.borrow().window_start.is_none());

    // Mail that is gone by the time its notification is opened leaves an
    // empty reader, after one read from the start and one try at the row.
    {
        let mut state = state.borrow_mut();
        state.pending_selection = Some(999);
        state.pending_selection_opens = true;
    }
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(state.borrow().selected_id, None);
    assert!(state.borrow().preview_closed);
    assert!(state.borrow().window_start.is_none());
    assert_eq!(row_ids(&state)[0], 1);
}

#[test]
fn much_new_mail_keeps_the_open_conversation() {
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
    seed_inbox(&runtime, &core, 30);
    let inbox = Scope::UNIFIED_INBOX;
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
    state.scope = inbox;
    app.set_emails(ModelRc::from(state.email_rows.clone()));
    app.set_mail_list_entries(ModelRc::from(state.mail_list_entries.clone()));
    let state = Rc::new(RefCell::new(state));
    mail_work::register(&app, &state, runtime.handle());
    let refresh = || {
        mail_work::refresh(&app, &state, runtime.handle(), true, &[]).unwrap();
        settle(&app, &runtime, &state);
    };
    let open = || {
        let state = state.borrow();
        (state.selected_id, state.rendered_id, state.preview_closed)
    };
    let on_its_own = || {
        let state = state.borrow();
        state
            .messages
            .iter()
            .filter(|row| row.detached)
            .map(|row| row.id)
            .collect::<Vec<_>>()
    };
    let rows = |ids: std::ops::RangeInclusive<i32>| ids.rev().collect::<Vec<_>>();

    // The newest page of the inbox, and a conversation opened in it.
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), rows(6..=30));
    mail_view_model::select_message(&app, &state, runtime.handle(), 20).unwrap();
    assert_eq!(open(), (Some(20), Some(20), false));

    // More mail arrives than one read returns. The list shows the newest of
    // it, and the open conversation stays, listed on its own.
    add_conversations(&runtime, &core, 1001..=1300);
    refresh();
    assert_eq!(row_ids(&state), [rows(1101..=1300), vec![20]].concat());
    assert_eq!(on_its_own(), [20]);
    assert_eq!(open(), (Some(20), Some(20), false));
    assert!(state.borrow().next_cursor.is_some());
    assert_eq!(
        (app.get_previous_email_id(), app.get_next_email_id()),
        (-1, -1)
    );

    // So it does as more arrives, above rows that are loaded.
    add_conversations(&runtime, &core, 1301..=1350);
    refresh();
    assert_eq!(row_ids(&state), [rows(1101..=1350), vec![20]].concat());
    assert_eq!(on_its_own(), [20]);
    assert_eq!(open(), (Some(20), Some(20), false));

    // The rows between load before it as the list is scrolled, until they
    // bring it: then it is in its place.
    let load_more = |limit: i64| {
        let cursor = state.borrow().next_cursor.expect("more rows");
        let page = runtime
            .block_on(core.load_page(inbox, "", Some(cursor), limit, false))
            .unwrap();
        mail_view_model::append_mail_page(&app, &state, runtime.handle(), cursor, page).unwrap();
    };
    load_more(100);
    assert_eq!(row_ids(&state), [rows(1001..=1350), vec![20]].concat());
    assert_eq!(on_its_own(), [20]);
    load_more(100);
    assert_eq!(row_ids(&state), [rows(1001..=1350), rows(1..=30)].concat());
    assert!(on_its_own().is_empty());
    assert_eq!(open(), (Some(20), Some(20), false));
    assert_eq!(
        (app.get_previous_email_id(), app.get_next_email_id()),
        (21, 19)
    );

    // A refresh keeps the loaded rows after the ones it read, this one too.
    add_conversations(&runtime, &core, 1351..=1360);
    refresh();
    assert_eq!(row_ids(&state), [rows(1001..=1360), rows(1..=30)].concat());
    assert!(on_its_own().is_empty());
    assert_eq!(open(), (Some(20), Some(20), false));

    // Much new mail again: the rows it was among are not read, and it stays.
    add_conversations(&runtime, &core, 1361..=1700);
    refresh();
    assert_eq!(row_ids(&state), [rows(1501..=1700), vec![20]].concat());
    assert_eq!(on_its_own(), [20]);
    assert_eq!(open(), (Some(20), Some(20), false));

    // A refresh that began before a conversation was opened did not look
    // for it, so the list waits for one that does.
    mail_view_model::select_message(&app, &state, runtime.handle(), 1600).unwrap();
    assert_eq!(open(), (Some(1600), Some(1600), false));
    assert!(on_its_own().is_empty());
    add_conversations(&runtime, &core, 1701..=2000);
    let page = runtime
        .block_on(core.refresh_page(inbox, "", None, 200, None))
        .unwrap();
    assert!(page.open_row.is_none());
    mail_view_model::apply_background_mail_page(&app, &state, runtime.handle(), page, &[]);
    assert_eq!(row_ids(&state), rows(1501..=1700));
    assert!(mail_work::loading(&state.borrow()));
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), [rows(1801..=2000), vec![1600]].concat());
    assert_eq!(on_its_own(), [1600]);
    assert_eq!(open(), (Some(1600), Some(1600), false));

    // Once the conversation leaves the mailbox, the reader closes: there is
    // no row next to it to move on to.
    runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute("UPDATE messages SET folder_id = 2 WHERE id = 1600", [])?;
            Ok(())
        }))
        .unwrap();
    refresh();
    assert_eq!(row_ids(&state), rows(1801..=2000));
    assert_eq!(open(), (None, None, true));

    // Opening another conversation lets a row listed on its own go.
    mail_view_model::select_message(&app, &state, runtime.handle(), 1900).unwrap();
    add_conversations(&runtime, &core, 2001..=2300);
    refresh();
    assert_eq!(on_its_own(), [1900]);
    mail_view_model::select_message(&app, &state, runtime.handle(), 2300).unwrap();
    assert_eq!(row_ids(&state), rows(2101..=2300));
    assert_eq!(open(), (Some(2300), Some(2300), false));

    // A conversation among the loaded rows that leaves the mailbox has a row
    // after it, which the reader moves on to. So it does when a refresh that
    // began before the conversation was opened comes first.
    mail_view_model::select_message(&app, &state, runtime.handle(), 2250).unwrap();
    runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute("UPDATE messages SET folder_id = 2 WHERE id = 2250", [])?;
            Ok(())
        }))
        .unwrap();
    let page = runtime
        .block_on(core.refresh_page(inbox, "", None, 200, None))
        .unwrap();
    mail_view_model::apply_background_mail_page(&app, &state, runtime.handle(), page, &[]);
    assert_eq!(open(), (Some(2250), Some(2250), false));
    settle(&app, &runtime, &state);
    assert_eq!(open(), (Some(2249), Some(2249), false));
    assert!(on_its_own().is_empty());
    assert!(!row_ids(&state).contains(&2250));

    // A search keeps its open conversation the same way, for as long as it
    // finds it.
    state.borrow_mut().query = "window".into();
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), rows(2276..=2300));
    mail_view_model::select_message(&app, &state, runtime.handle(), 2290).unwrap();
    assert_eq!(open(), (Some(2290), Some(2290), false));
    add_conversations(&runtime, &core, 2301..=2500);
    refresh();
    assert_eq!(row_ids(&state), [rows(2401..=2500), vec![2290]].concat());
    assert_eq!(on_its_own(), [2290]);
    assert_eq!(open(), (Some(2290), Some(2290), false));
    runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute("UPDATE messages SET subject = 'Other' WHERE id = 2290", [])?;
            flectar_mail_core::db::repo::search::index_message(conn, 2290)?;
            Ok(())
        }))
        .unwrap();
    refresh();
    assert_eq!(row_ids(&state), rows(2401..=2500));
    assert_eq!(open(), (None, None, true));

    // A tab that returns behind Settings has yet to show its conversation,
    // which is kept all the same.
    mail_view_model::select_message(&app, &state, runtime.handle(), 2450).unwrap();
    state.borrow_mut().rendered_id = None;
    add_conversations(&runtime, &core, 2501..=2700);
    refresh();
    assert_eq!(row_ids(&state), [rows(2601..=2700), vec![2450]].concat());
    assert_eq!(on_its_own(), [2450]);
    assert_eq!(open(), (Some(2450), None, false));
}

#[test]
fn a_conversation_before_a_list_opened_further_down_returns_to_its_place() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let app = AppWindow::new().unwrap();
    app.set_startup_ready(true);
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
    seed_inbox(&runtime, &core, 600);
    assert!(core.set_order(Scope::UNIFIED_INBOX, ListOrder::OldestFirst));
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
    state.scope = Scope::UNIFIED_INBOX;
    let state = Rc::new(RefCell::new(state));
    mail_work::register(&app, &state, runtime.handle());
    let rows = |ids: std::ops::RangeInclusive<i32>| ids.collect::<Vec<_>>();
    let on_its_own = || {
        let state = state.borrow();
        state
            .messages
            .iter()
            .filter(|row| row.detached)
            .map(|row| row.id)
            .collect::<Vec<_>>()
    };

    // A notification opens conversation 300, further down than one read from
    // the list's start goes, so the list starts at its row.
    {
        let mut state = state.borrow_mut();
        state.pending_selection = Some(300);
        state.pending_selection_opens = true;
    }
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), rows(300..=499));
    assert_eq!(state.borrow().selected_id, Some(300));
    assert!(state.borrow().window_start.is_some());

    // The conversation gets older than the rows shown, as when its newest
    // message is deleted: it is as old as conversation 100 now. It stays
    // open, listed on its own.
    runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute("UPDATE messages SET date = 100 WHERE id = 300", [])?;
            conn.execute(
                "UPDATE threads SET last_message_at = 100 WHERE id = 300",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    mail_work::refresh(&app, &state, runtime.handle(), true, &[]).unwrap();
    settle(&app, &runtime, &state);
    assert_eq!(row_ids(&state), [rows(301..=500), vec![300]].concat());
    assert_eq!(on_its_own(), [300]);
    assert_eq!(state.borrow().selected_id, Some(300));

    // The rows before come on request, and bring it: then it is in its
    // place.
    let load_earlier = |limit: i64| {
        let first = mail::cursor_of(&state.borrow().messages[0]);
        let page = runtime
            .block_on(core.load_earlier(Scope::UNIFIED_INBOX, first, limit))
            .unwrap();
        mail_view_model::prepend_mail_page(&app, &state, runtime.handle(), page);
    };
    load_earlier(150);
    assert_eq!(
        row_ids(&state),
        [rows(150..=299), rows(301..=500), vec![300]].concat()
    );
    assert_eq!(on_its_own(), [300]);
    assert!(state.borrow().window_start.is_some());
    load_earlier(200);
    assert_eq!(
        row_ids(&state),
        [rows(1..=100), vec![300], rows(101..=299), rows(301..=500)].concat()
    );
    assert!(on_its_own().is_empty());
    assert!(state.borrow().window_start.is_none());
    assert_eq!(state.borrow().selected_id, Some(300));
}

#[test]
fn new_mail_leaves_a_list_at_its_top_as_long_as_it_was_scrolled() {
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
    seed_inbox(&runtime, &core, 30);
    let inbox = Scope::UNIFIED_INBOX;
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
    state.scope = inbox;
    app.set_emails(ModelRc::from(state.email_rows.clone()));
    app.set_mail_list_entries(ModelRc::from(state.mail_list_entries.clone()));
    let state = Rc::new(RefCell::new(state));
    mail_work::register(&app, &state, runtime.handle());
    let list = app.global::<TabsUi>();
    let start_over = || {
        mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
        settle(&app, &runtime, &state);
    };
    // More mail arrives, and the list hears of it.
    let arrive = |ids: std::ops::RangeInclusive<i64>| {
        add_conversations(&runtime, &core, ids);
        mail_work::refresh(&app, &state, runtime.handle(), true, &[]).unwrap();
        settle(&app, &runtime, &state);
    };
    let load_more = |limit: i64| {
        let cursor = state.borrow().next_cursor.expect("more rows");
        let page = runtime
            .block_on(core.load_page(inbox, "", Some(cursor), limit, false))
            .unwrap();
        mail_view_model::append_mail_page(&app, &state, runtime.handle(), cursor, page).unwrap();
    };
    let on_its_own = || {
        let state = state.borrow();
        state
            .messages
            .iter()
            .filter(|row| row.detached)
            .map(|row| row.id)
            .collect::<Vec<_>>()
    };
    let rows = |ids: std::ops::RangeInclusive<i32>| ids.rev().collect::<Vec<_>>();

    // A list until its rows are laid out: they may all show, so new mail
    // makes it longer.
    start_over();
    assert_eq!(row_ids(&state), rows(6..=30));
    arrive(31..=35);
    assert_eq!(row_ids(&state), rows(6..=35));

    // The whole inbox, at its top, with rows further below than the list
    // asks for more. New mail shows at the top, and the rows it pushes past
    // the list's end leave it. They load again where the list goes on.
    load_more(25);
    assert_eq!(row_ids(&state), rows(1..=35));
    assert!(state.borrow().next_cursor.is_none());
    list.set_list_near_end(false);
    arrive(36..=40);
    assert_eq!(row_ids(&state), rows(6..=40));
    load_more(25);
    assert_eq!(row_ids(&state), rows(1..=40));
    assert!(state.borrow().next_cursor.is_none());

    // The newest page of a longer inbox stays a page.
    add_conversations(&runtime, &core, 41..=135);
    start_over();
    assert_eq!(row_ids(&state), rows(111..=135));
    arrive(136..=145);
    assert_eq!(row_ids(&state), rows(121..=145));
    load_more(25);
    assert_eq!(row_ids(&state), rows(96..=145));

    // A scrolled list keeps the rows it shows in place, wherever new mail
    // moves them. So does one a tab is about to scroll.
    list.set_list_offset(300.0);
    arrive(146..=155);
    assert_eq!(row_ids(&state), rows(96..=155));
    list.set_list_offset(0.0);
    list.set_list_restore(300.0);
    arrive(156..=165);
    assert_eq!(row_ids(&state), rows(96..=165));
    list.set_list_restore(-1.0);

    // Rows that end where the list asks for more stay too.
    list.set_list_near_end(true);
    arrive(166..=175);
    assert_eq!(row_ids(&state), rows(96..=175));
    list.set_list_near_end(false);

    // A checked row stays, with the rows before it.
    state.borrow_mut().checked_ids.insert(96);
    arrive(176..=185);
    assert_eq!(row_ids(&state), rows(96..=185));
    state.borrow_mut().checked_ids.clear();

    // Back at its top, the list is as long as it was scrolled.
    arrive(186..=195);
    assert_eq!(row_ids(&state), rows(106..=195));

    // The reader's conversation stays in its place while one refresh reads
    // that far, with the rows down to it.
    mail_view_model::select_message(&app, &state, runtime.handle(), 110).unwrap();
    arrive(196..=205);
    assert_eq!(row_ids(&state), rows(110..=205));
    arrive(206..=295);
    assert_eq!(row_ids(&state), rows(110..=295));
    assert!(on_its_own().is_empty());

    // Further down than that, it is listed on its own after the rows the
    // list had.
    arrive(296..=315);
    assert_eq!(row_ids(&state), [rows(130..=315), vec![110]].concat());
    assert_eq!(on_its_own(), [110]);
    assert_eq!(
        (app.get_previous_email_id(), app.get_next_email_id()),
        (-1, -1)
    );
    assert_eq!(state.borrow().rendered_id, Some(110));

    // The rows between load as the list is scrolled, and bring it.
    load_more(100);
    assert_eq!(row_ids(&state), rows(30..=315));
    assert!(on_its_own().is_empty());
    assert!(state.borrow().next_cursor.is_some());

    // Only a mailbox's rows tell where their list goes on, so a search keeps
    // the rows new mail pushes down.
    state.borrow_mut().query = "window".into();
    start_over();
    assert_eq!(row_ids(&state), rows(291..=315));
    mail_view_model::select_message(&app, &state, runtime.handle(), 315).unwrap();
    arrive(316..=325);
    assert_eq!(row_ids(&state), rows(291..=325));
}

/// Select all takes in the rows the list hasn't loaded, but neither those
/// unchecked nor mail that arrives before the action (#710).
#[test]
fn select_all_takes_in_the_rows_the_list_has_not_loaded() {
    use std::sync::mpsc;
    type Event = Box<dyn FnOnce() + Send>;
    /// Hands what comes back to the window's thread to the test.
    struct Events(mpsc::Sender<Event>);
    impl slint::platform::EventLoopProxy for Events {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            Ok(())
        }
        fn invoke_from_event_loop(&self, event: Event) -> Result<(), slint::EventLoopError> {
            let sent = self.0.send(event);
            sent.map_err(|_| slint::EventLoopError::EventLoopTerminated)
        }
    }
    struct WithEvents(Headless, mpsc::Sender<Event>);
    impl Platform for WithEvents {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            self.0.create_window_adapter()
        }
        fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
            Some(Box::new(Events(self.1.clone())))
        }
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (events, waiting) = mpsc::channel();
    slint::platform::set_platform(Box::new(WithEvents(Headless(window), events))).unwrap();
    let app = AppWindow::new().unwrap();
    app.set_startup_ready(true);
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
    let all = PAGE_SIZE as i64 * 3;
    seed_inbox(&runtime, &core, all);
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
    state.scope = Scope::UNIFIED_INBOX;
    let state = Rc::new(RefCell::new(state));
    mail_work::register(&app, &state, runtime.handle());
    crate::undo::install(&app, &state, runtime.handle(), ExternalUrlOpener::default());
    whole_list::install(&app, &state, runtime.handle());
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    let loaded = row_ids(&state);
    assert_eq!(loaded.len(), PAGE_SIZE);
    let ui = app.global::<WholeListUi>();
    // Lets the runtime work and runs what it hands back, until `done`.
    let until = |done: &dyn Fn() -> bool| {
        for _ in 0..1_000 {
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
            while let Ok(event) = waiting.try_recv() {
                event();
            }
            if done() {
                return;
            }
        }
        panic!("it never got there");
    };
    let archive = || {
        let intent = whole_list::Intent::Action("archive".into());
        whole_list::ask(&app, &state, intent);
    };
    let selected = || i64::from(app.get_mail_selection_count());

    // The loaded rows alone are part of a list that goes on.
    state.borrow_mut().checked_ids.extend(&loaded);
    refresh_rows_only(&app, &state, runtime.handle());
    assert_eq!(selected(), PAGE_SIZE as i64);
    assert!(!ui.get_all() && !ui.get_past_loaded());

    // An action asked for at once waits for the rest of the list.
    whole_list::select(&app, &state, runtime.handle(), loaded.clone());
    refresh_rows_only(&app, &state, runtime.handle());
    assert!(ui.get_all() && ui.get_past_loaded());
    archive();
    assert!(!ui.get_asking());
    until(&|| ui.get_asking());
    assert_eq!(selected(), all);
    assert_eq!(i64::from(ui.get_asked_count()), all);
    assert_eq!(ui.get_action(), "archive");
    assert!(ui.get_undoable());
    ui.set_asking(false);
    ui.invoke_cancel();

    // One is unchecked, and another arrives while the question shows.
    let kept = loaded[3];
    state.borrow_mut().uncheck(kept);
    refresh_rows_only(&app, &state, runtime.handle());
    assert_eq!(selected(), all - 1);
    assert!(!ui.get_all() && ui.get_past_loaded());
    archive();
    assert!(ui.get_asking());
    assert_eq!(i64::from(ui.get_asked_count()), all - 1);
    add_conversations(&runtime, &core, all + 1..=all + 1);
    ui.set_asking(false);
    ui.invoke_confirm();
    assert_eq!(selected(), 0);
    let notice = app.global::<Notice>();
    until(&|| notice.get_shown());
    let message = notice.get_message();
    assert_eq!(message.key, "{} conversations archived.");
    assert_eq!(message.argument, (all - 1).to_string());
    let left = || {
        runtime
            .block_on(core.file_core().db.read(|conn| {
                let mut inbox =
                    conn.prepare("SELECT id FROM messages WHERE folder_id = 1 ORDER BY id")?;
                Ok(inbox
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<Result<Vec<_>, _>>()?)
            }))
            .unwrap()
    };
    assert_eq!(left(), [i64::from(kept), all + 1]);

    // Undo puts them all back.
    assert_eq!(notice.get_action(), "undo");
    notice.invoke_act();
    until(&|| !notice.get_shown());
    assert_eq!(left().len() as i64, all + 1);

    // An action that takes a while says so until it ends.
    crate::undo::working();
    assert!(!notice.get_shown());
    until(&|| {
        slint::platform::update_timers_and_animations();
        notice.get_shown()
    });
    assert_eq!(notice.get_message().key, "Working…");
    crate::undo::worked();
    assert!(!notice.get_shown());
}
