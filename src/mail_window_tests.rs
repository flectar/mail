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
use std::sync::mpsc;

pub(crate) struct Headless(pub(crate) Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

pub(crate) type Event = Box<dyn FnOnce() + Send>;

/// Hands what comes back to the window's thread to the test.
pub(crate) struct Events(pub(crate) mpsc::Sender<Event>);
impl slint::platform::EventLoopProxy for Events {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(&self, event: Event) -> Result<(), slint::EventLoopError> {
        let sent = self.0.send(event);
        sent.map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

pub(crate) struct WithEvents(pub(crate) Headless, pub(crate) mpsc::Sender<Event>);
impl Platform for WithEvents {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        self.0.create_window_adapter()
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
        Some(Box::new(Events(self.1.clone())))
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
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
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
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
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
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
    );
    state.core = Some(core.clone());
    state.using_core = true;
    state.scope = inbox;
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
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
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
    // the list's start goes, so the list starts at its row. It also does when
    // the list was about to start at the row of another one.
    let notify = |id: i32| {
        {
            let mut state = state.borrow_mut();
            state.pending_selection = Some(id);
            state.pending_selection_opens = true;
        }
        mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
        state.borrow().mail_work.as_ref().unwrap().epoch
    };
    let first_read = notify(310);
    let reads = || state.borrow().mail_work.as_ref().unwrap().epoch - first_read;
    for _ in 0..400 {
        // As far as one read goes, and then from the row on.
        if reads() == 2 {
            break;
        }
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        app.invoke_drain_navigation_updates();
    }
    assert_eq!(reads(), 2);
    notify(300);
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
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
    );
    state.core = Some(core.clone());
    state.using_core = true;
    state.scope = inbox;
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

/// The whole window with a mailbox behind it, drawn as its clock goes on.
/// Conversations 4 to 30 are in the inbox, 1 to 3 in the archive.
struct Mailbox {
    app: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    state: Rc<RefCell<InboxState>>,
    core: CoreMailSource,
    runtime: tokio::runtime::Runtime,
    /// The messages the reader asked the mail store for.
    asked: Rc<RefCell<Vec<i32>>>,
    /// What came back to the window's thread, until [`Mailbox::events_until`].
    events: mpsc::Receiver<Event>,
    _dir: tempfile::TempDir,
}

const ARCHIVE: Scope = Scope::Folder(2);

/// What the window shows: a mailbox, its rows, and the message in the reader
/// with whether that waits for its body.
type Shown = (String, Vec<i32>, Option<(i32, bool)>);

fn newest_first(rows: std::ops::RangeInclusive<i32>) -> Vec<i32> {
    rows.rev().collect()
}

impl Mailbox {
    fn new(runtime: tokio::runtime::Runtime, one_step: Duration) -> Self {
        struct Timed(WithEvents, Rc<Cell<Duration>>);
        impl Platform for Timed {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                self.0.create_window_adapter()
            }
            fn duration_since_start(&self) -> Duration {
                self.1.get()
            }
            fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
                self.0.new_event_loop_proxy()
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let (sender, events) = mpsc::channel();
        let platform = WithEvents(Headless(window.clone()), sender);
        let platform = Timed(platform, Rc::clone(&clock));
        slint::platform::set_platform(Box::new(platform)).unwrap();
        // As in the app, a selected message waits for the frame its row is
        // highlighted in.
        crate::next_frame::report_redraws();
        let app = AppWindow::new().unwrap();
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            ..Default::default()
        }])));
        app.set_active_view("mail".into());
        app.global::<MotionSettings>().set_enabled(false);
        app.window().set_size(slint::PhysicalSize::new(1320, 800));
        app.show().unwrap();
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
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
        );
        state.core = Some(core.clone());
        state.using_core = true;
        app.set_mail_list_entries(ModelRc::from(state.mail_list_entries.clone()));
        let state = Rc::new(RefCell::new(state));
        mail_work::register(&app, &state, runtime.handle());
        state.borrow_mut().mail_work.as_mut().unwrap().one_step = one_step;
        let asked = Rc::new(RefCell::new(Vec::new()));
        let asks = Rc::clone(&asked);
        app.global::<EmailReader>()
            .on_ensure_body(move |id| asks.borrow_mut().push(id));
        let (weak, held, handle) = (app.as_weak(), Rc::clone(&state), runtime.handle().clone());
        app.on_select_scope(move |scope| {
            let scope = scope.parse().unwrap();
            mail_view_model::choose_mailbox(&weak.unwrap(), &held, &handle, scope).unwrap();
        });
        let (weak, held, handle) = (app.as_weak(), Rc::clone(&state), runtime.handle().clone());
        app.on_select_email(move |id| {
            mail_view_model::select_message(&weak.unwrap(), &held, &handle, id).unwrap();
        });
        let mailbox = Self {
            app,
            window,
            clock,
            state,
            core,
            runtime,
            asked,
            events,
            _dir: dir,
        };
        mailbox.write("UPDATE messages SET folder_id = 2 WHERE id <= 3");
        mailbox
    }

    fn write(&self, statement: &'static str) {
        self.runtime
            .block_on(self.core.file_core().db.write(move |conn| {
                conn.execute(statement, [])?;
                Ok(())
            }))
            .unwrap();
    }

    fn ask(&self, scope: Scope, query: &str) {
        let mut state = self.state.borrow_mut();
        state.scope = scope;
        state.query = query.into();
        state.selected_id = None;
        state.preview_closed = false;
    }

    /// As the sidebar does.
    fn choose(&self, scope: Scope) {
        self.app.invoke_select_scope(scope.to_string().into());
    }

    /// As the search field does after each letter.
    fn search(&self, query: &str) {
        self.ask(Scope::UNIFIED_INBOX, query);
        mail_work::search(&self.app, &self.state, self.runtime.handle()).unwrap();
    }

    /// Lets the clock go on and draws the window.
    fn later(&self, by: u64) {
        self.clock.set(self.clock.get() + Duration::from_millis(by));
        slint::platform::update_timers_and_animations();
        self.app.window().request_redraw();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut vec![slint::Rgb8Pixel::default(); 1320 * 800], 1320);
        });
    }

    /// Until the action on the checked row `id` is done.
    fn until_unchecked(&self, id: i32) {
        for _ in 0..400 {
            self.app.invoke_drain_action_updates();
            if !self.state.borrow().checked_ids.contains(&id) {
                return;
            }
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        }
        panic!("row {id} is still checked");
    }

    /// Until the mail store answered, and the message is in the reader.
    fn settle(&self) {
        settle(&self.app, &self.runtime, &self.state);
        crate::next_frame::redraw();
        self.later(1);
    }

    /// Handles what comes back to the window's thread until `done`.
    fn events_until(&self, done: impl Fn() -> bool) {
        while !done() {
            let event = self.events.recv_timeout(Duration::from_secs(60));
            event.expect("nothing comes back")();
        }
    }

    fn shown(&self) -> Shown {
        let reader = self.app.global::<EmailReader>();
        (
            self.app.get_selected_scope().to_string(),
            self.app
                .get_mail_list_entries()
                .iter()
                .filter(|entry| !entry.is_header)
                .map(|entry| entry.email.id)
                .collect(),
            self.app
                .get_has_selected()
                .then(|| (reader.get_message_id(), reader.get_body_pending())),
        )
    }
}

fn one_thread() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// On which the mail store answers while the window waits.
fn two_threads() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// Another mailbox takes the place of the one shown in one step, with its
/// first message. No event is handled and no frame is drawn before that.
#[test]
fn a_chosen_mailbox_shows_in_one_step() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    let (app, inbox) = (&mail.app, Scope::UNIFIED_INBOX);
    let tabs = app.global::<TabsUi>();
    let of = |scope: Scope, rows, message| (scope.to_string(), rows, message);
    let in_inbox = of(inbox, newest_first(6..=30), Some((30, false)));
    let in_archive = of(ARCHIVE, newest_first(1..=3), Some((3, false)));

    mail.choose(inbox);
    assert_eq!(mail.shown(), in_inbox);
    let replaced = tabs.get_list_replaced();
    mail.choose(ARCHIVE);
    assert_eq!(mail.shown(), in_archive);
    assert_eq!(tabs.get_list_replaced(), replaced + 1);
    assert!(!app.get_mail_page_loading());
    // What wakes the window for the page finds nothing left to do.
    app.invoke_drain_navigation_updates();
    assert_eq!(mail.shown(), in_archive);
    assert_eq!(tabs.get_list_replaced(), replaced + 1);

    // The same mailbox from its oldest message on.
    assert!(mail.core.set_order(inbox, ListOrder::OldestFirst));
    mail.choose(inbox);
    let oldest = of(inbox, (4..=28).collect(), Some((4, false)));
    assert_eq!(mail.shown(), oldest);
    assert!(mail.core.set_order(inbox, ListOrder::NewestFirst));

    // A search the user empties, and a reader the user closed.
    mail.search("");
    assert_eq!(mail.shown(), in_inbox);
    mail.ask(ARCHIVE, "");
    mail.state.borrow_mut().preview_closed = true;
    mail_work::refresh(app, &mail.state, mail.runtime.handle(), false, &[]).unwrap();
    assert_eq!(mail.shown(), of(ARCHIVE, newest_first(1..=3), None));

    // A tab that comes back opens its message.
    mail.ask(inbox, "");
    {
        let mut state = mail.state.borrow_mut();
        state.preview_closed = true;
        state.pending_selection = Some(20);
    }
    mail_work::refresh(app, &mail.state, mail.runtime.handle(), false, &[]).unwrap();
    let opened = of(inbox, newest_first(6..=30), Some((20, false)));
    assert_eq!(mail.shown(), opened);

    // A message that isn't stored shows its snippet until it comes.
    mail.write("UPDATE messages SET body_state = 'none' WHERE id = 3");
    mail.choose(ARCHIVE);
    let snippet = of(ARCHIVE, newest_first(1..=3), Some((3, true)));
    assert_eq!(mail.shown(), snippet);

    // A mailbox without mail, and one that can't be read.
    let trash = Scope::Unified(StandardMailbox::Trash);
    mail.choose(trash);
    assert_eq!(mail.shown(), of(trash, Vec::new(), None));
    assert!(!app.get_mail_page_loading());
    mail.choose(inbox);
    assert_eq!(mail.shown(), in_inbox);
    mail.write("ALTER TABLE threads RENAME TO threads_away");
    mail.choose(ARCHIVE);
    assert_eq!(mail.shown(), of(ARCHIVE, Vec::new(), None));
    assert!(!app.get_mail_page_loading());
    app.hide().unwrap();
}

/// A search for unread mail stops finding the message it opened, which is read
/// by then. The message stays open and listed where it was, until another one
/// opens or it leaves for another reason.
#[test]
fn a_search_for_unread_mail_keeps_the_message_it_opened() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    let app = &mail.app;
    let refresh = |ids: &[i32]| {
        mail_work::refresh(app, &mail.state, mail.runtime.handle(), true, ids).unwrap();
        mail.settle();
    };
    let shown = || {
        let state = mail.state.borrow();
        assert_eq!(state.selected_id, state.rendered_id);
        assert!(!state.messages.iter().any(|row| row.detached));
        (row_ids(&mail.state), state.selected_id)
    };
    mail.write("UPDATE messages SET is_read = id NOT BETWEEN 10 AND 14");
    mail.search("is:unread");
    mail.settle();
    app.invoke_select_email(12);
    mail.settle();
    assert_eq!(shown(), (newest_first(10..=14), Some(12)));

    mail.write("UPDATE messages SET is_read = 1 WHERE id = 12");
    for _ in 0..2 {
        refresh(&[]);
        assert_eq!(shown(), (newest_first(10..=14), Some(12)));
    }
    // A refresh that began before the message opened didn't look for it.
    let begun_for = |open| {
        let read = mail
            .core
            .refresh_page(Scope::UNIFIED_INBOX, "is:unread", None, 200, open);
        mail.runtime.block_on(read).unwrap()
    };
    app.invoke_select_email(11);
    mail.write("UPDATE messages SET is_read = 1 WHERE id = 11");
    let page = begun_for(Some(12));
    mail_view_model::apply_background_mail_page(app, &mail.state, mail.runtime.handle(), page, &[]);
    assert_eq!(shown().1, Some(11));
    mail.settle();
    assert_eq!(shown(), (vec![14, 13, 11, 10], Some(11)));

    // The user files it, and somebody deletes the next one elsewhere.
    mail.write("UPDATE messages SET folder_id = 2 WHERE id = 11");
    refresh(&[11]);
    assert_eq!(shown(), (vec![14, 13, 10], Some(10)));
    mail.write("INSERT INTO folders (id, account_id, path, role) VALUES (9, 1, 'Trash', 'trash')");
    mail.write("UPDATE messages SET folder_id = 9, is_read = 1 WHERE id = 10");
    refresh(&[]);
    assert_eq!(shown(), (vec![14, 13], Some(13)));
    app.hide().unwrap();
}

/// At a start the open message is read beside the first list, and both show in
/// one step. A tab that had another message of the conversation open doesn't
/// show this one.
#[test]
fn a_start_shows_the_open_message_with_its_list() {
    use crate::startup::FirstMessage;
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    mail.choose(Scope::UNIFIED_INBOX);
    let page = mail.core.load_startup_page(Scope::UNIFIED_INBOX, 25);
    let page = mail.runtime.block_on(page).unwrap().2.unwrap();
    let read = |row: i32, message: Option<i32>| {
        let first = FirstMessage {
            row,
            message,
            colors: crate::message_appearance::EmailAppearance::from_app(&mail.app),
        };
        let _in = mail.runtime.enter();
        let read = first.read(&mail.core, &page)?;
        mail.runtime.block_on(read).unwrap()
    };
    let opens = |before: Option<i32>| {
        let (row, conversation) = read(20, before).unwrap();
        crate::body_prefetch::put(&row, conversation);
        {
            let mut state = mail.state.borrow_mut();
            state.messages = page.messages.clone();
            state.new_list = true;
            state.selected_id = Some(20);
            state.rendered_id = None;
            state.preview_closed = false;
            state.restore_thread_message = before.map(|message| (20, message));
        }
        render_current(&mail.app, &mail.state, mail.runtime.handle()).unwrap();
        mail.shown()
    };
    let with = |message| {
        let inbox = Scope::UNIFIED_INBOX.to_string();
        (inbox, newest_first(6..=30), message)
    };
    assert_eq!(opens(Some(20)), with(Some((20, false))));
    assert_eq!(opens(None), with(Some((20, false))));
    assert_eq!(opens(Some(19)).2, Some((20, true)));

    assert!(read(3, None).is_none(), "not in the list");
    mail.write("UPDATE messages SET body_state = 'none' WHERE id = 20");
    assert!(read(20, None).is_none(), "not stored yet");
    mail.app.hide().unwrap();
}

/// A message that a slow disk still holds back leaves its list alone: that
/// goes to the window at once and without it.
#[test]
fn a_list_goes_ahead_of_a_message_still_being_read() {
    use crate::startup::FirstMessage;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (disk, waits) = tokio::sync::oneshot::channel::<()>();
    let reading = runtime.spawn(async move {
        let _ = waits.await;
        None
    });
    let list = async {
        tokio::time::timeout(
            Duration::from_secs(60),
            FirstMessage::if_read(Some(reading)),
        )
        .await
    };
    assert!(matches!(runtime.block_on(list), Ok(None)));
    assert!(!disk.is_closed(), "the message was still being read");
}

/// A long message takes a while to lay out, which its list doesn't wait for:
/// that shows with what it says of the message, whose body follows.
#[test]
fn a_long_message_shows_after_its_list() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    // 66,000 bytes.
    mail.write(
        "INSERT INTO message_bodies (message_id, html_body)
         VALUES (3, '<p>' || replace(hex(zeroblob(6600)), '0', 'long ') || '</p>')",
    );
    mail.choose(ARCHIVE);
    let snippet = (ARCHIVE.to_string(), newest_first(1..=3), Some((3, true)));
    assert_eq!(mail.shown(), snippet);
    assert_eq!(mail.asked.take(), [3]);
    mail.app.hide().unwrap();
}

/// A message is read once when it opens, whether it has HTML or only text.
#[test]
fn an_opened_message_is_read_once() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    mail.write(
        "INSERT INTO message_bodies (message_id, text_body, html_body)
         VALUES (20, 'Only text', NULL), (10, 'Text', '<p>And HTML</p>')",
    );
    mail.choose(Scope::UNIFIED_INBOX);
    mail.settle();
    mail.asked.take();
    // Neither is beside the one before, which would have been read ahead.
    for (id, has_html) in [(20, false), (10, true)] {
        mail.app.invoke_select_email(id);
        assert_eq!(*mail.asked.borrow(), [id]);
        let row = {
            let state = mail.state.borrow();
            state.messages.iter().find(|row| row.id == id).cloned()
        };
        let row = row.unwrap();
        // The answer, as the window gets it.
        let answer = || {
            let read = mail.core.load_conversation(&row, None);
            let read = mail.runtime.block_on(read).unwrap();
            let shown = &read.messages[read.opening_index()];
            assert_eq!(shown.html.is_some(), has_html);
            mail_view_model::conversation_loaded(&mut mail.state.borrow_mut(), id, read);
            render_current(&mail.app, &mail.state, mail.runtime.handle()).unwrap();
        };
        answer();
        mail.settle();
        assert_eq!(mail.shown().2, Some((id, false)));
        // One that comes again, as after a change to the message, is the last too.
        answer();
        mail.settle();
        assert_eq!(mail.asked.take(), [id]);
    }
    mail.app.hide().unwrap();
}

/// The reader leaves the pictures of a message in their files. Its source has
/// them all the same, and names one that is gone as the message does.
#[test]
fn the_source_of_a_message_has_the_pictures_that_are_in_files() {
    use crate::reader_host::{ReaderKey, html_source, with_html_source};

    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    let path = mail._dir.path().join("photo");
    std::fs::write(&path, [7; 3000]).unwrap();
    let stored = path.to_str().unwrap().to_owned();
    let core = mail.core.file_core();
    mail.runtime
        .block_on(core.db.write(move |conn| {
            conn.execute(
                "INSERT INTO message_bodies (message_id, html_body)
                 VALUES (3, '<p>Look</p><img src=\"cid:photo@x\">')",
                [],
            )?;
            conn.execute(
                "INSERT INTO attachments (message_id, part_id, content_id, mime_type, size,
                                          is_inline, file_path)
                 VALUES (3, '2', 'photo@x', 'image/jpeg', 3000, 1, ?1)",
                [stored],
            )?;
            Ok(())
        }))
        .unwrap();
    mail.choose(ARCHIVE);
    assert_eq!(mail.shown().2, Some((3, false)));

    let key = ReaderKey::Main;
    let shown = crate::reader_host::shown_message(&mail.state, key).unwrap();
    let page = shown.html.as_ref().unwrap();
    assert!(page.short().len() < 200, "{}", page.short());
    assert_eq!(html_source(&mail.state, key), None);

    let source = || {
        let found = Rc::new(RefCell::new(None));
        let tells = Rc::clone(&found);
        with_html_source(&mail.state, mail.runtime.handle(), key, move |source| {
            tells.replace(Some(source));
        });
        mail.events_until(|| found.borrow().is_some());
        found.take().unwrap()
    };
    let whole = mail.runtime.block_on(core.get_body(3)).unwrap();
    let whole = whole.html_body.unwrap();
    assert!(whole.contains("data:image/jpeg;base64,BwcH"), "{whole}");
    assert_eq!(source(), whole);

    // Nothing leads to its server here.
    std::fs::remove_file(path).unwrap();
    assert!(source().contains("src=\"cid:photo@x\""));
    mail.app.hide().unwrap();
}

/// A mailbox that takes too long for that shows placeholders until it comes.
#[test]
fn a_mailbox_that_takes_long_shows_placeholders() {
    let mail = Mailbox::new(one_thread(), Duration::ZERO);
    let (app, inbox) = (&mail.app, Scope::UNIFIED_INBOX);
    let in_inbox = (inbox.to_string(), newest_first(6..=30), Some((30, false)));
    for _ in 0..2 {
        mail.choose(ARCHIVE);
        assert_eq!(mail.shown(), (ARCHIVE.to_string(), Vec::new(), None));
        assert!(app.get_mail_page_loading());
        // The last choice wins.
        mail.choose(inbox);
        assert_eq!(mail.shown(), (inbox.to_string(), Vec::new(), None));
        assert!(app.get_mail_page_loading());
        mail.settle();
        assert_eq!(mail.asked.take().last(), Some(&30));
        assert!(!app.get_mail_page_loading());
        let (scope, rows, message) = mail.shown();
        assert_eq!((scope, rows), (in_inbox.0.clone(), in_inbox.1.clone()));
        assert_eq!(message.map(|(id, _)| id), Some(30));
    }

    // So does what an event leads to: only what the user types keeps the
    // last results.
    mail_view_model::go_to(app, &mail.state, inbox, "window", Some(7));
    assert_eq!(mail.shown(), (inbox.to_string(), Vec::new(), None));
    assert!(app.get_mail_page_loading());
    mail.settle();
    let (scope, rows, message) = mail.shown();
    assert_eq!((scope, rows), (in_inbox.0, in_inbox.1));
    assert_eq!(message.map(|(id, _)| id), Some(7));
    app.hide().unwrap();
}

/// What leads to a message shows its mailbox in one step too, with that
/// message instead of the first.
#[test]
fn a_notification_opens_its_message_with_the_mailbox() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    let app = &mail.app;
    let open = |id: i32| {
        let route = crate::notifications::Route {
            account_id: 1,
            thread_id: Some(id.into()),
            message_id: Some(id.into()),
            event: None,
        };
        crate::notifications::ui::reveal(app, &mail.state, route);
        mail.shown()
    };
    let inbox = Scope::Account {
        account_id: 1,
        mailbox: StandardMailbox::Inbox,
    };
    let of = |rows, id| (inbox.to_string(), newest_first(rows), Some((id, false)));
    mail.choose(ARCHIVE);
    assert_eq!(open(10), of(6..=30, 10));
    // One further down than the first page.
    mail.choose(ARCHIVE);
    assert_eq!(open(4), of(4..=30, 4));
    // The next mailbox opens its first message again.
    mail.choose(ARCHIVE);
    assert_eq!(mail.shown().2, Some((3, false)));

    // From another view, one that the list still has shows with it at once
    // too, first with what the list says of it. The reader has only the
    // header left of the message it showed there.
    assert_eq!(open(10), of(6..=30, 10));
    app.set_active_view("settings".into());
    mail_view_model::leave_mail(app, &mut mail.state.borrow_mut());
    let from_the_list = (inbox.to_string(), newest_first(6..=30), Some((20, true)));
    assert_eq!(open(20), from_the_list);

    // An event finds the message it came from with a search.
    let everywhere = Scope::UNIFIED_INBOX;
    mail_view_model::go_to(app, &mail.state, everywhere, "window", Some(7));
    let found = (
        everywhere.to_string(),
        newest_first(6..=30),
        Some((7, false)),
    );
    assert_eq!(mail.shown(), found);
    assert_eq!(app.get_search_query(), "window");
    app.hide().unwrap();
}

/// What the last letters found stays on the screen until what the next one
/// finds is there. Only a search that takes long shows placeholders.
#[test]
fn the_last_results_stay_while_the_user_types() {
    let mail = Mailbox::new(one_thread(), Duration::ZERO);
    let (app, state, inbox) = (&mail.app, &mail.state, Scope::UNIFIED_INBOX);
    let tabs = app.global::<TabsUi>();
    let subjects = "UPDATE messages SET subject = 'Winter' WHERE id = 7";
    mail.write(subjects);
    mail.runtime
        .block_on(
            mail.core
                .file_core()
                .db
                .write(|conn| flectar_mail_core::db::repo::search::index_message(conn, 7)),
        )
        .unwrap();
    let rows = |shown: Shown| (shown.1, shown.2.map(|(id, _)| id));
    let all = (newest_first(6..=30), Some(30));

    // Nothing shows yet that could stay.
    mail.search("wi");
    assert_eq!(rows(mail.shown()), (Vec::new(), None));
    assert!(app.get_mail_page_loading());
    mail.settle();
    let found = rows(mail.shown());
    assert_eq!(found, all);

    // The next letter leaves them there, but nothing acts on them.
    let replaced = tabs.get_list_replaced();
    mail.search("win");
    assert!(row_ids(state).is_empty());
    assert_eq!(rows(mail.shown()), found);
    mail.later(60);
    // Nor does the letter after it start the wait over.
    mail.search("wint");
    mail.later(39);
    assert_eq!(rows(mail.shown()), found);
    // A row the user checks meanwhile isn't checked in what comes.
    state.borrow_mut().check(7);
    mail.settle();
    assert_eq!(rows(mail.shown()), (vec![7], Some(7)));
    assert_eq!(tabs.get_list_replaced(), replaced + 1);
    assert!(state.borrow().checked_ids.is_empty());

    // A search that takes longer than that shows placeholders meanwhile.
    mail.search("win");
    mail.later(100);
    assert!(app.get_mail_page_loading());
    assert_eq!(rows(mail.shown()), (Vec::new(), None));
    mail.settle();
    assert_eq!(rows(mail.shown()), all);

    // One that finds the open message first leaves it in the reader, and
    // reads it again.
    mail.asked.borrow_mut().clear();
    mail.search("wind");
    assert_eq!(rows(mail.shown()), all);
    mail.settle();
    let without_7 = newest_first(5..=30).into_iter().filter(|id| *id != 7);
    assert_eq!(rows(mail.shown()), (without_7.collect(), Some(30)));
    assert!(mail.asked.borrow().contains(&30));

    // The user scrolled down. The rows stay there until the next ones come,
    // which start at their top.
    let view = format!("{inbox}\nwind\n{}", state.borrow().search_filter);
    mail.later(0);
    tabs.set_list_restore(300.0);
    tabs.set_list_restore_view(view.as_str().into());
    tabs.set_list_restore_request(tabs.get_list_restore_request() + 1);
    for wait in [0, 20, 700, 0] {
        mail.later(wait);
    }
    assert_eq!(
        (tabs.get_list_offset(), tabs.get_list_restore()),
        (300.0, -1.0)
    );
    mail.search("windo");
    mail.later(20);
    assert_eq!(tabs.get_list_offset(), 300.0);
    mail.settle();
    mail.later(20);
    assert_eq!(tabs.get_list_offset(), 0.0);

    // One that fails shows nothing at once, and the next one what it finds.
    mail.write("ALTER TABLE threads RENAME TO threads_away");
    mail.search("window");
    assert!(!rows(mail.shown()).0.is_empty());
    settle(app, &mail.runtime, state);
    assert_eq!(rows(mail.shown()), (Vec::new(), None));
    mail.write("ALTER TABLE threads_away RENAME TO threads");
    mail.search("winte");
    mail.settle();
    assert_eq!(rows(mail.shown()), (vec![7], Some(7)));
    app.hide().unwrap();
}

/// A reply answers the message chosen last. It quotes what the reader shows
/// only once that is this message.
#[test]
fn a_reply_quotes_the_chosen_message() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    let app = &mail.app;
    let core = mail.core.file_core();
    let accounts = mail.runtime.block_on(core.list_accounts()).unwrap();
    mail.state.borrow_mut().connected_accounts = accounts;
    let _composers = crate::composer::install(
        app,
        &mail.state,
        mail.runtime.handle(),
        crate::documents::default_provider(),
        mail._dir.path().into(),
        false,
    );
    let reply = || {
        app.invoke_compose_message_action("reply".into());
        let composer = app.global::<ComposerUi>();
        (composer.get_quote(), composer.get_quote_text())
    };
    mail.choose(Scope::UNIFIED_INBOX);
    let reader = app.global::<ReaderUi>();
    reader.on_plain_text(|_| "What the reader shows".into());
    reader.set_has_plain_text(true);
    let (quote, text) = reply();
    assert_eq!(quote, "reply");
    assert!(text.ends_with("\n> What the reader shows"), "{text}");

    mail.state.borrow_mut().selected_id = Some(29);
    let (quote, text) = reply();
    assert_eq!(quote, "reply");
    assert!(!text.contains("What the reader shows"), "{text}");
    app.hide().unwrap();
}

/// A label's key leaves none of the rows it was pressed for checked, nor the
/// one that had the label already.
#[test]
fn a_label_key_unchecks_the_row_that_had_the_label() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    mail.write("INSERT INTO labels (id, name, keyword) VALUES (90, 'Receipts', 'receipts')");
    mail.write("INSERT INTO message_labels (message_id, label_id) VALUES (29, 90)");
    mail.choose(Scope::UNIFIED_INBOX);
    mail.settle();
    crate::label_keys::register(&mail.app, &mail.state);
    let label = flectar_mail_core::models::Label {
        id: 90,
        name: "Receipts".into(),
        color: String::new(),
        keyword: "receipts".into(),
        position: 0,
        owner_account_id: None,
        is_auto: false,
        list_visibility: Default::default(),
    };
    // The key puts the label on row 30 too, and 0 takes it off both.
    for (key, had) in [(1, 29), (0, 28)] {
        {
            let mut state = mail.state.borrow_mut();
            state.labels = Rc::new(vec![label.clone()]);
            state.checked_ids = [30, had].into();
            let has = |id| {
                let row = state.messages.iter().find(|row| row.id == id);
                row.unwrap().labels.contains(&90)
            };
            assert_eq!((has(30), has(had)), (key == 0, key == 1));
        }
        mail.app.global::<LabelKeys>().invoke_press(key, -1);
        mail.until_unchecked(30);
        assert!(mail.state.borrow().checked_ids.is_empty(), "key {key}");
        mail.settle();
    }
    mail.app.hide().unwrap();
}

/// So does a move, from the picker or dragged, with a row whose mail was there
/// already.
#[test]
fn a_move_unchecks_the_row_that_was_there_already() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    mail.choose(Scope::UNIFIED_INBOX);
    mail.settle();
    let folder = Scope::Folder(2);
    for (moving, drags) in [(30, false), (28, true)] {
        let rows = {
            let mut state = mail.state.borrow_mut();
            state.mailboxes = vec![crate::mail_drop_tests::mailbox(folder, 2, "Projects")];
            state.checked_ids = [moving, 29].into();
            let checked = state.messages.iter();
            let checked = checked.filter(|row| [moving, 29].contains(&row.id));
            checked.cloned().collect::<Vec<_>>()
        };
        assert_eq!(rows.len(), 2);
        let filed = rows.iter().map(|row| {
            let folder = if row.id == 29 { 2 } else { 1 };
            (MailTarget::of(row).unwrap(), vec![folder])
        });
        let filed = Filed::of(filed);
        let moved = if drags {
            let payload = dragged_mail(&mail.state.borrow(), moving, 1);
            payload.filed.set(filed).unwrap();
            let handle = mail.runtime.handle();
            perform_mail_drop(&mail.app, &mail.state, handle, &payload, folder, 1, 2)
        } else {
            perform_mail_move(&mail.state, &rows, None, &filed, (folder, 1, 2))
        };
        moved.unwrap();
        mail.until_unchecked(moving);
        let left = mail.state.borrow().checked_ids.clone();
        assert!(left.is_empty(), "dragged {drags}: {left:?}");
        mail.settle();
    }
    mail.app.hide().unwrap();
}

/// A list can be older than the mail. What went elsewhere stays there, and its
/// row goes with a word why.
#[test]
fn a_move_out_of_an_old_list_leaves_what_went_elsewhere() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    let handle = mail.runtime.handle();
    crate::undo::install(&mail.app, &mail.state, handle, ExternalUrlOpener::default());
    mail.write(
        "INSERT INTO folders (id,account_id,path,role)
         VALUES (3,1,'Projects',NULL), (4,1,'Receipts',NULL)",
    );
    mail.write("UPDATE messages SET folder_id = 3 WHERE id IN (29,30)");
    let projects = Scope::Folder(3);
    mail.choose(projects);
    mail.settle();
    assert_eq!(row_ids(&mail.state), [30, 29]);
    mail.write("UPDATE messages SET folder_id = 2 WHERE id = 30");

    let receipts = Scope::Folder(4);
    let rows = {
        let mut state = mail.state.borrow_mut();
        state.mailboxes = vec![crate::mail_drop_tests::mailbox(receipts, 4, "Receipts")];
        state.checked_ids = [30].into();
        let rows = state.messages.iter().filter(|row| row.id == 30);
        rows.cloned().collect::<Vec<_>>()
    };
    let target = MailTarget::of(&rows[0]).unwrap();
    let filed = Filed::of([(target, vec![3])].into_iter());
    perform_mail_move(&mail.state, &rows, Some(projects), &filed, (receipts, 1, 4)).unwrap();
    mail.until_unchecked(30);
    mail.settle();
    assert_eq!(row_ids(&mail.state), [29]);
    let message = mail.app.global::<Notice>().get_message();
    assert_eq!(message.key, "Message action failed: {}");
    assert_eq!(message.argument, "message is no longer available");
    let db = &mail.core.file_core().db;
    let home = db.read(|conn| {
        let sql = "SELECT folder_id FROM messages WHERE id=30";
        Ok(conn.query_row(sql, [], |row| row.get::<_, i64>(0))?)
    });
    assert_eq!(mail.runtime.block_on(home).unwrap(), 2);
    mail.app.hide().unwrap();
}

/// The first words of a message that is still loading would pass for all of it on paper.
#[test]
fn a_message_prints_once_its_body_is_here() {
    let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
    mail.choose(Scope::UNIFIED_INBOX);
    let print_after = |failure: &str| {
        {
            let mut state = mail.state.borrow_mut();
            state.selected_id = Some(29);
            state.conversation_owner_id = None;
            let message = state.messages.iter_mut().find(|message| message.id == 29);
            let message = message.unwrap();
            message.html = None;
            message.body_pending = true;
            message.body_failure = failure.into();
        }
        let reader = crate::reader_host::ReaderKey::Main;
        crate::account_controller::start_printing(&mail.app, &mail.state, mail.runtime.handle(), reader)
    };
    let loading = UiMessage::plain("This message is still loading. Print it again in a moment.");
    assert_eq!(print_after(""), Err(loading));
    let failed = UiMessage::plain("This message couldn't be downloaded.");
    assert_eq!(print_after("unreachable"), Err(failed));
    mail.app.hide().unwrap();
}

/// Select all takes in the rows the list hasn't loaded, but neither those
/// unchecked nor mail that arrives before the action (#710).
#[test]
fn select_all_takes_in_the_rows_the_list_has_not_loaded() {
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
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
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

    // So does the key of a label.
    let label = flectar_mail_core::models::Label {
        id: 90,
        name: "Receipts".into(),
        color: "#6b7280".into(),
        keyword: "Receipts".into(),
        position: 0,
        owner_account_id: Some(1),
        is_auto: false,
        list_visibility: Default::default(),
    };
    crate::label_keys::register(&app, &state);
    state.borrow_mut().labels = Rc::new(vec![label.clone()]);
    let label_keys = app.global::<LabelKeys>();
    label_keys.invoke_press(1, -1);
    assert!(ui.get_asking());
    assert_eq!(i64::from(ui.get_asked_count()), all);
    assert_eq!(
        (ui.get_action().as_str(), ui.get_destination().as_str()),
        ("label", "Receipts")
    );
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

    // A key that can't change the labels says why.
    let row = row_ids(&state)[0];
    let press = |set_keywords| {
        {
            let mut state = state.borrow_mut();
            state.labels = Rc::new(vec![label.clone()]);
            state.messages[0].rights.set_keywords = set_keywords;
        }
        label_keys.invoke_press(1, row);
        assert!(notice.get_shown());
        notice.get_message().key.to_string()
    };
    let refused = "You don't have permission to change this mail.";
    assert_eq!(press(false), refused);
    state.borrow_mut().core = None;
    assert_eq!(press(true), "Could not update label: {}");

    // One that is held down does it once, in the list and in the reader.
    crate::label_keys::attach(&crate::reader_host::ReaderRef::main(&app), &state);
    state.borrow_mut().selected_id = Some(row);
    let in_list = || label_keys.invoke_press(1, row);
    let in_reader = || label_keys.invoke_press_shown(1);
    for press in [&in_list as &dyn Fn(), &in_reader] {
        for held in [true, false] {
            notice.invoke_dismiss();
            assert!(!notice.get_shown());
            crate::label_keys::HELD.set(held);
            press();
            assert_eq!(notice.get_shown(), !held);
        }
    }
}

/// The question before a block, the notices after it and the list in Settings
/// show an address as the open message does. What is blocked and unblocked is
/// the address itself.
#[test]
fn a_blocked_address_shows_as_in_the_open_message() {
    use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::window::WindowInner;
    use std::ops::ControlFlow;
    const ADDRESS: &str = "help@\u{430}\u{440}\u{440}\u{4cf}\u{435}.com";
    const SHOWN: &str = "help@xn--80ak6aa92e.com";
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (events, waiting) = mpsc::channel();
    let platform = WithEvents(Headless(window.clone()), events);
    slint::platform::set_platform(Box::new(platform)).unwrap();
    let app = AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(1320, 800));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    // Without an account the window shows the welcome screen, not Settings.
    let account = AccountRow {
        id: 1,
        email: "fixture@example.test".into(),
        ..Default::default()
    };
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![account])));
    app.set_active_view("mail".into());
    app.global::<MotionSettings>().set_enabled(false);
    let runtime = one_thread();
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
    let (favicons, _) = bounded_ui_channel();
    let (avatars, _) = bounded_ui_channel();
    let mut state = InboxState::empty(
        None,
        UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
        None,
        UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
        false,
        false,
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
    );
    state.core = Some(core.clone());
    state.using_core = true;
    let state = Rc::new(RefCell::new(state));
    crate::undo::install(&app, &state, runtime.handle(), ExternalUrlOpener::default());
    crate::block_sender::install(&app, &state, runtime.handle());
    app.show().unwrap();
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
    let labelled = |label: &str| {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                let mut pixels = vec![slint::Rgb8Pixel::default(); 1320 * 800];
                renderer.render(&mut pixels, 1320);
            });
        }
        let root = ItemRc::new_root(WindowInner::from_pub(app.window()).component());
        root.visit_descendants(|item| {
            let found = item.accessible_string_property(AccessibleStringProperty::Label);
            if found.as_deref() == Some(label) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    };
    let blocked = || runtime.block_on(core.blocked_addresses()).unwrap();
    let notice = app.global::<Notice>();
    let told = || {
        let message = notice.get_message();
        (message.key.to_string(), message.argument.to_string())
    };

    // The open message is from this address, with no name.
    app.global::<ReaderUi>()
        .set_selected_address(ADDRESS.into());
    let ui = app.global::<BlockSender>();
    ui.set_available(true);
    ui.invoke_start();
    until(&|| ui.get_stage() == "confirm");
    assert!(labelled(&format!("Future mail from {SHOWN} will go to Spam.")).is_some());
    assert!(labelled(&format!("Block {SHOWN}?")).is_some());
    ui.invoke_confirm();
    until(&|| notice.get_shown());
    assert_eq!(told(), ("Blocked {}.".to_owned(), SHOWN.to_owned()));
    assert_eq!(blocked(), [ADDRESS]);

    // Its menu takes the block back.
    until(&|| ui.get_blocked());
    ui.invoke_start();
    until(&|| told().0 == "Unblocked {}.");
    assert_eq!(told().1, SHOWN);
    assert!(blocked().is_empty());

    // And so does Settings, which lists it.
    until(&|| !ui.get_blocked());
    ui.invoke_start();
    until(&|| ui.get_stage() == "confirm");
    ui.invoke_confirm();
    until(&|| ui.get_addresses().row_count() == 1);
    app.set_settings_tab("Contacts".into());
    app.set_active_view("settings".into());
    assert!(labelled(SHOWN).is_some());
    labelled(&format!("Unblock {SHOWN}"))
        .expect("the address in Settings")
        .accessible_action(&AccessibilityAction::Default);
    until(&|| ui.get_addresses().row_count() == 0);
    assert!(blocked().is_empty());
}

/// The people suggested for a message and for an event show their addresses
/// as the open message does. Choosing one adds the address itself.
#[test]
fn a_suggested_address_shows_as_in_the_open_message() {
    use flectar_mail_core::models::Address;
    const DOMAIN: &str = "\u{430}\u{440}\u{440}\u{4cf}\u{435}.com";
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (events, waiting) = mpsc::channel();
    slint::platform::set_platform(Box::new(WithEvents(Headless(window), events))).unwrap();
    let app = AppWindow::new().unwrap();
    let runtime = one_thread();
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
    seed_inbox(&runtime, &core, 1);
    // One has a name, and the other's is the address again.
    let people = [
        Address {
            name: Some("Ann".to_owned()),
            email: format!("ann@{DOMAIN}"),
        },
        Address {
            name: Some(format!("anna@{DOMAIN}")),
            email: format!("anna@{DOMAIN}"),
        },
    ];
    runtime
        .block_on(core.file_core().db.write(move |conn| {
            for (person, sent) in people.iter().zip([true, false]) {
                flectar_mail_core::db::repo::contacts::harvest(conn, 1, person, sent, 100)?;
            }
            Ok(())
        }))
        .unwrap();
    let (favicons, _) = bounded_ui_channel();
    let (avatars, _) = bounded_ui_channel();
    let mut state = InboxState::empty(
        None,
        UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
        None,
        UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
        false,
        false,
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
    );
    let accounts = runtime.block_on(core.file_core().list_accounts());
    state.connected_accounts = accounts.unwrap();
    state.core = Some(core);
    state.using_core = true;
    let state = Rc::new(RefCell::new(state));
    let _composers = crate::composer::install(
        &app,
        &state,
        runtime.handle(),
        crate::documents::default_provider(),
        dir.path().into(),
        false,
    );
    let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
    let calendar = Rc::new(RefCell::new(LocalCalendarState::new(today)));
    crate::event_from_message::install(&app, &state, &calendar, runtime.handle());
    // The rows once there are two, each with its name and address.
    let suggested = |rows: &dyn Fn() -> ModelRc<ComposeContact>| {
        for _ in 0..1_000 {
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
            while let Ok(event) = waiting.try_recv() {
                event();
            }
            if rows().row_count() == 2 {
                let shown = |row: ComposeContact| (row.name.to_string(), row.email.to_string());
                return rows().iter().map(shown).collect::<Vec<_>>();
            }
        }
        panic!("nobody was suggested");
    };
    let shown = [
        ("Ann".to_owned(), "ann@xn--80ak6aa92e.com".to_owned()),
        (
            "anna@xn--80ak6aa92e.com".to_owned(),
            "anna@xn--80ak6aa92e.com".to_owned(),
        ),
    ];
    let chosen = format!("Ann <ann@{DOMAIN}>, ");

    // Under To, Cc and Bcc.
    app.invoke_open_compose("".into());
    let composer = app.global::<ComposerUi>();
    composer.invoke_search_contacts("ann".into(), composer.get_account_id(), true);
    assert_eq!(suggested(&|| composer.get_contact_suggestions()), shown);
    assert_eq!(composer.invoke_select_contact(0, "ann".into()), chosen);

    // For an event's guests.
    let form = app.global::<CalendarEditorForm>();
    form.set_attendees("ann".into());
    form.invoke_attendees_edited("ann".into());
    assert_eq!(suggested(&|| form.get_attendee_suggestions()), shown);
    form.invoke_select_attendee(0);
    assert_eq!(form.get_attendees(), chosen);
}

/// The list hears of every row after a change, and draws those that look
/// different: with labels, files and senders' pictures, whose models and
/// images are compared by identity.
#[test]
fn a_refresh_draws_only_the_rows_that_changed() {
    let mailbox = Mailbox::new(one_thread(), Duration::ZERO);
    mailbox.choose(Scope::UNIFIED_INBOX);
    mailbox.settle();
    let label = |id, name: &str| Label {
        id,
        name: name.into(),
        color: "#6b7280".into(),
        keyword: name.into(),
        position: id,
        owner_account_id: Some(1),
        is_auto: false,
        list_visibility: Default::default(),
    };
    let picture = |side: u32| crate::favicon::FaviconImage {
        width: side,
        height: side,
        pixels: vec![255; (side * side * 4) as usize].into(),
    };
    {
        let mut state = mailbox.state.borrow_mut();
        state.labels = Rc::new(vec![label(1, "Work"), label(2, "Trip")]);
        let icons = FaviconImages {
            small: picture(16),
            regular: picture(32),
        };
        Rc::make_mut(&mut state.favicon_icons).insert("example.test".into(), icons);
        for row in &mut state.messages {
            row.domain = "example.test".into();
            row.labels = vec![1, 2];
            row.first_attachment = Some(flectar_mail_core::models::AttachmentMeta {
                id: 1,
                filename: Some("plan.pdf".into()),
                mime_type: Some("application/pdf".into()),
                size: Some(1),
                is_inline: false,
                in_body: false,
                holds_files: false,
                inside_message: false,
            });
            row.attachment_total = 1;
        }
        // The row is found by this below, and the others all have one subject.
        state.messages[2].subject = "Third message".into();
    }
    // Draws what is due, and says between which heights, in pixels.
    let drawn = || {
        slint::platform::update_timers_and_animations();
        let mut heights = None;
        mailbox.window.draw_if_needed(|renderer| {
            renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
            let mut pixels = vec![slint::Rgb8Pixel::default(); 1320 * 800];
            let region = renderer.render(&mut pixels, 1320);
            let (top, size) = (region.bounding_box_origin(), region.bounding_box_size());
            if size.width > 0 && size.height > 0 {
                heights = Some(top.y..top.y + size.height as i32);
            }
        });
        heights
    };
    let refresh = || {
        mail_view_model::refresh_rows_only(&mailbox.app, &mailbox.state, mailbox.runtime.handle());
    };
    refresh();
    // The first frame goes by the buffer's kind before, and the second draws
    // everything.
    for _ in 0..3 {
        mailbox.app.window().request_redraw();
        drawn();
    }
    let rows = mailbox.app.get_mail_list_entries();
    let third = rows.iter().filter(|row| !row.is_header).nth(2).unwrap();
    assert_eq!(third.email.labels.row_count(), 2);
    assert_eq!(third.email.subject, "Third message");
    assert!(third.email.has_favicon && !third.email.selected);

    refresh();
    assert_eq!(drawn(), None);

    use i_slint_core::{
        accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
    };
    use std::ops::ControlFlow;
    let subject = third.email.subject.to_string();
    let root = ItemRc::new_root(WindowInner::from_pub(mailbox.app.window()).component());
    let row = root
        .visit_descendants(|item| {
            let said = item.accessible_string_property(AccessibleStringProperty::Label);
            if said.is_some_and(|said| said.contains(&subject)) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .expect("the third row is on the screen");
    let shape = row.geometry();
    let top = row.map_to_window(shape.origin).y;
    for message in &mut mailbox.state.borrow_mut().messages {
        if message.id == third.email.id {
            message.unread = !message.unread;
        }
    }
    refresh();
    let heights = drawn().expect("the row changed");
    // A line, or the row's surface, may reach a little over its text.
    let near = 4.0;
    assert!(
        heights.start as f32 >= top - near && heights.end as f32 <= top + shape.height() + near,
        "{heights:?} is not in the row at {top}, {} high",
        shape.height()
    );
    assert_eq!(drawn(), None);
}
