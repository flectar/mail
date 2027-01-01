//! Conversations in windows of their own (#254): one window for each
//! conversation, which shows it, acts on it alone, and closes once the
//! conversation leaves.
use super::*;
use crate::email_document::ScannedHtml;
use crate::mail::{Acted, WindowReads};
use crate::mail_window_tests::{Event, Events};
use crate::reader_host::ChangedMail;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use flectar_mail_core::models::{ActionKind, ActionParams, ArchiveFrom};
use flectar_mail_core::repeated_text::RepeatedEnd;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::sync::mpsc;

/// Each window, the main one and every conversation's, has its own.
struct Headless;
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn mixed_message_actions_stay_in_their_reader_window() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let app = AppWindow::new().unwrap();
    let main = ReaderRef::main(&app);
    let detached = ReaderRef::Window {
        window: ReaderWindow::new().unwrap(),
        app: app.clone_strong(),
        id: 1,
    };
    for (host, other) in [(&main, &detached), (&detached, &main)] {
        let renderer = Rc::new(RefCell::new(GpuEmailRenderer::default()));
        renderer.borrow_mut().set_overlay_selection(true);
        let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = opened.clone();
        register_renderer_input_callbacks(
            host,
            &renderer,
            false,
            ExternalUrlOpener::new(move |url| {
                recorded.lock().unwrap().push(url.to_owned());
                Ok(())
            }),
        );
        let mut message = mail::fixture_messages().remove(0);
        message.html_part = true;
        message.body_pending = false;
        message.html = Some(
            "<p dir=auto>مرحبا <a dir=ltr href='https://example.org/'>Ada</a> اليوم</p>\
             <p dir=ltr>Ada replied</p>"
                .into(),
        );
        let untouched = other.ui().get_selected_text();
        let other_zoom = other.email().get_zoom();
        apply_email(host, message, &renderer, false, false).unwrap();
        let reader = host.email();
        reader.invoke_command("zoom-set:125%".into());
        assert_eq!(reader.get_zoom(), 1.25);
        reader.set_reader_mode(true);
        reader.invoke_command("reader-mode".into());
        let items = reader.get_items();
        let rows: Vec<_> = items.iter().collect();
        assert!(
            rows.iter()
                .any(|row| row.rtl && row.name == "مرحبا Ada اليوم")
        );
        assert!(rows.iter().any(|row| !row.rtl && row.name == "Ada replied"));
        let link = rows.iter().find(|row| !row.url.is_empty()).unwrap();
        assert_eq!(link.name, "Ada");
        reader.invoke_open_link(link.url.clone(), link.name.clone());

        // Opening Find from Reader mode returns to the selectable message.
        reader.set_reader_mode(false);
        let find = |direction| {
            reader.invoke_find("ada".into(), direction);
            // The pane tells what the match scrolled to, which paints it.
            let ui = host.ui();
            ui.invoke_email_scroll(-ui.get_email_scroll_y(), ui.get_email_viewport_height());
            std::thread::sleep(Duration::from_millis(25));
            slint::platform::update_timers_and_animations();
        };
        find(0);
        assert_eq!(reader.get_find_status(), "1 / 2");
        assert_eq!(host.ui().get_selected_text(), "Ada");
        let start = reader.get_selection_start();
        let end = reader.get_selection_end();
        assert!(start.valid && end.valid && start.x < end.x);
        assert!(reader.get_selection_rects().row_count() > 0);
        let x = (start.x + end.x) / 2.;
        let y = start.y + start.height / 2.;
        for kind in ["down", "up"] {
            host.ui()
                .invoke_email_pointer_event(x, y, kind.into(), false, false, false, false);
        }
        assert_eq!(
            *opened.lock().unwrap(),
            ["https://example.org/", "https://example.org/"]
        );
        find(1);
        assert_eq!(reader.get_find_status(), "2 / 2");
        assert!(reader.get_selection_start().y > start.y);
        host.ui()
            .invoke_email_key_event("c".into(), true, false, true, false, false, false);
        assert_eq!(host.ui().get_clipboard_request(), "Ada");
        assert!(
            renderer
                .borrow()
                .selected_html()
                .starts_with(r#"<p dir="ltr""#)
        );
        assert_eq!(other.ui().get_selected_text(), untouched);
        assert_eq!(other.email().get_zoom(), other_zoom);
    }
}

#[test]
fn a_found_word_is_marked_in_its_own_message_alone() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let app = AppWindow::new().unwrap();
    let main = ReaderRef::main(&app);
    let detached = ReaderRef::Window {
        window: ReaderWindow::new().unwrap(),
        app: app.clone_strong(),
        id: 1,
    };
    for host in [&main, &detached] {
        let renderer = Rc::new(RefCell::new(GpuEmailRenderer::default()));
        renderer.borrow_mut().set_overlay_selection(true);
        register_renderer_input_callbacks(
            host,
            &renderer,
            false,
            ExternalUrlOpener::new(|_| Ok(())),
        );
        let reader = host.email();
        let open = |id, html: &str, allow_remote_images| {
            let mut message = mail::fixture_messages().remove(0);
            message.id = id;
            message.html_part = true;
            message.body_pending = false;
            message.html = Some(html.to_owned());
            apply_email(host, message, &renderer, false, allow_remote_images).unwrap();
        };
        let find = |status: &str| {
            reader.set_query("harbor".into());
            reader.invoke_find("harbor".into(), 0);
            // The pane tells what the match scrolled to, which paints it.
            let ui = host.ui();
            ui.invoke_email_scroll(-ui.get_email_scroll_y(), ui.get_email_viewport_height());
            std::thread::sleep(Duration::from_millis(25));
            slint::platform::update_timers_and_animations();
            assert_eq!(reader.get_find_status(), status);
            assert_eq!(host.ui().get_selected_text(), "harbor");
            assert!(reader.get_selection_start().valid && reader.get_selection_end().valid);
            assert_eq!(reader.get_selection_rects().row_count(), 1);
        };
        // The find bar stays open, empty, for the next message.
        let nothing_marked = || {
            assert!(reader.get_find_open());
            assert_eq!(reader.get_query(), "");
            assert_eq!(reader.get_find_status(), "");
            assert_eq!(host.ui().get_selected_text(), "");
            assert!(!reader.get_selection_start().valid && !reader.get_selection_end().valid);
            assert_eq!(reader.get_selection_rects().row_count(), 0);
        };
        let first = "<p>The harbor opens at nine.</p>";
        let second = "<p>Two walks this week.</p><p>One by the harbor, one to the harbor.</p>";

        open(1, first, false);
        reader.set_find_open(true);
        find("1 / 1");
        // The same message drawn anew keeps what is selected.
        open(1, first, true);
        assert_eq!(host.ui().get_selected_text(), "harbor");
        assert!(reader.get_selection_start().valid && reader.get_selection_end().valid);
        assert_eq!(reader.get_selection_rects().row_count(), 1);

        open(2, second, false);
        nothing_marked();
        find("1 / 2");
        open(1, first, false);
        nothing_marked();
        find("1 / 1");
        // The same message with other words there, as after it was translated.
        open(1, "<p>Der Hafen macht um neun auf.</p>", true);
        assert_eq!(host.ui().get_selected_text(), "");
        assert!(!host.ui().get_has_selection());
        assert!(!reader.get_selection_start().valid && !reader.get_selection_end().valid);
        assert_eq!(reader.get_selection_rects().row_count(), 0);

        // Nothing is painted while the window is hidden, but what is selected
        // still follows the message.
        open(1, first, false);
        find("1 / 1");
        renderer.borrow_mut().set_suspended(true);
        open(1, first, true);
        assert_eq!(host.ui().get_selected_text(), "harbor");
        assert!(reader.get_selection_start().valid && reader.get_selection_end().valid);
        open(2, second, false);
        nothing_marked();
        assert!(!host.ui().get_has_selection());
        renderer.borrow_mut().set_suspended(false);
    }
}

/// Conversations 1 and 2 in one account's inbox, a message each.
/// Conversation 1 is unread.
fn seed_inbox(runtime: &tokio::runtime::Runtime, core: &CoreMailSource) {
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
            for (id, subject) in [(1, "Quarterly plan"), (2, "Lunch on Friday")] {
                // The list counts a conversation's unread mail on its thread.
                let unread = i32::from(id == 1);
                conn.execute(
                    &format!(
                        "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count,unread_count)
                         VALUES ({id},1,'{subject}',{id},1,{unread})"
                    ),
                    [],
                )?;
                conn.execute(
                    &format!(
                        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                         VALUES ({id},1,{id},1,{id},'{subject}','sender@example.test',{id},{read},'cached')",
                        read = 1 - unread
                    ),
                    [],
                )?;
            }
            Ok(())
        }))
        .unwrap();
}

/// Let the page worker answer until no load is left.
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

/// The window of conversation window `id`.
fn window(id: u64) -> ReaderWindow {
    match reader_window::host(id).and_then(|host| host.upgrade()) {
        Some(ReaderRef::Window { window, .. }) => window,
        _ => panic!("window {id} is not open"),
    }
}

pub(crate) struct Inbox {
    pub(crate) app: AppWindow,
    pub(crate) state: Rc<RefCell<InboxState>>,
    pub(crate) core: CoreMailSource,
    pub(crate) runtime: tokio::runtime::Runtime,
    pub(crate) _dir: tempfile::TempDir,
}

/// As `Headless`, and hands what comes back to the window's thread to the
/// test.
struct WithEvents(mpsc::Sender<Event>);
impl Platform for WithEvents {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Headless.create_window_adapter()
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
        Some(Box::new(Events(self.0.clone())))
    }
}

pub(crate) fn inbox() -> Inbox {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    inbox_on(Headless, &mut runtime)
}

/// The inbox, on whose windows the mail store's answers arrive as the test
/// takes them from the channel.
pub(crate) fn inbox_with_events() -> (Inbox, mpsc::Receiver<Event>) {
    let (events, waiting) = mpsc::channel();
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    runtime.worker_threads(2);
    (inbox_on(WithEvents(events), &mut runtime), waiting)
}

fn inbox_on(platform: impl Platform + 'static, runtime: &mut tokio::runtime::Builder) -> Inbox {
    slint::platform::set_platform(Box::new(platform)).unwrap();
    let app = AppWindow::new().unwrap();
    app.set_startup_ready(true);
    let runtime = runtime.enable_all().build().unwrap();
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
    seed_inbox(&runtime, &core);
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
    state.mark_read = flectar_mail_core::models::MarkRead::AfterFiveSeconds;
    let state = Rc::new(RefCell::new(state));
    mail_work::register(&app, &state, runtime.handle());
    mail_work::refresh(&app, &state, runtime.handle(), false, &[]).unwrap();
    settle(&app, &runtime, &state);
    reader_window::install(
        &app,
        &state,
        runtime.handle(),
        documents::default_provider(),
        ExternalUrlOpener::new(|_| Ok(())),
    );
    Inbox {
        app,
        state,
        core,
        runtime,
        _dir: dir,
    }
}

#[test]
fn conversations_open_in_windows_of_their_own_and_close_once_they_leave() {
    let inbox = inbox();
    let app = &inbox.app;
    let state = &inbox.state;
    let rows = state.borrow().messages.clone();
    assert_eq!(rows.len(), 2);
    let windows = app.global::<ReaderWindows>();
    assert!(windows.get_available());

    // A conversation opens in a window that shows it, and opening it again
    // brings that window forward rather than opening another.
    windows.invoke_open(rows[0].id);
    assert_eq!(reader_window::open_windows(), 1);
    let first = window(1);
    assert_eq!(
        first.global::<ReaderUi>().get_selected_subject(),
        rows[0].subject.as_str()
    );
    assert!(!first.global::<ReaderWindows>().get_available());
    windows.invoke_open(rows[0].id);
    assert_eq!(reader_window::open_windows(), 1);

    // Another conversation has a window of its own, and each keeps its own
    // conversation.
    windows.invoke_open(rows[1].id);
    assert_eq!(reader_window::open_windows(), 2);
    let second = window(2);
    assert_eq!(
        second.global::<ReaderUi>().get_selected_subject(),
        rows[1].subject.as_str()
    );
    assert_eq!(reader_window::row(1).map(|row| row.id), Some(rows[0].id));
    assert_eq!(reader_window::row(2).map(|row| row.id), Some(rows[1].id));

    // The unread conversation's window waits to mark it read, as Settings
    // says, and marking it by hand ends the wait, so it stays as marked. The
    // list shows the newest first, so conversation 1 is in the second window.
    assert!(rows[1].unread && !rows[0].unread);
    assert!(reader_window::waits_to_mark_read(2));
    assert!(!reader_window::waits_to_mark_read(1));
    second.invoke_message_action("mark_unread".into());
    assert!(!reader_window::waits_to_mark_read(2));

    // Archiving its conversation closes the window, and acts on that
    // conversation alone.
    first.invoke_message_action("archive".into());
    assert_eq!(reader_window::open_windows(), 1);
    assert!(reader_window::host(1).is_none());
    assert!(mail_work::actions_pending(&state.borrow()));

    // The window's own close button closes it too.
    second.invoke_request_close();
    assert_eq!(reader_window::open_windows(), 0);
}

/// Settings names the language messages are translated into from the start, and
/// also while the service can't be asked for its own.
#[test]
fn settings_names_the_chosen_language_without_the_service() {
    let (inbox, events) = inbox_with_events();
    let core = inbox.core.file_core();
    let settings = flectar_mail_core::models::TranslationSettings {
        service: flectar_mail_core::translate::LIBRETRANSLATE.into(),
        libretranslate_url: "http://localhost:9".into(),
        target: "de".into(),
        ..Default::default()
    };
    inbox
        .runtime
        .block_on(core.set_translation_settings(settings))
        .unwrap();
    crate::translation::install(&inbox.app, &inbox.state, inbox.runtime.handle());
    let ui = inbox.app.global::<Translation>();
    let german_shows = || {
        let choices = ui.get_target_choices();
        let chosen = usize::try_from(ui.get_target_index()).unwrap();
        choices.row_count() == 2
            && choices
                .row_data(chosen)
                .is_some_and(|name| name == "German")
    };
    assert_eq!(ui.get_target_choices().row_count(), 0);
    crate::translation::core_ready(core);
    until(&inbox, &events, german_shows);

    ui.set_target_choices(ModelRc::default());
    ui.invoke_refresh();
    until(&inbox, &events, german_shows);
}

/// The languages of the server asked last stay when an earlier one, asked
/// before its address was changed, fails after that.
#[test]
fn an_earlier_server_s_late_answer_leaves_the_languages_alone() {
    use std::io::{Read, Write};

    let (inbox, events) = inbox_with_events();
    let core = inbox.core.file_core();
    crate::translation::install(&inbox.app, &inbox.state, inbox.runtime.handle());
    let ui = inbox.app.global::<Translation>();
    let ask = || {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let settings = flectar_mail_core::models::TranslationSettings {
            service: flectar_mail_core::translate::LIBRETRANSLATE.into(),
            libretranslate_url: format!("http://{}", listener.local_addr().unwrap()),
            ..Default::default()
        };
        inbox
            .runtime
            .block_on(core.set_translation_settings(settings))
            .unwrap();
        ui.invoke_refresh();
        let (mut request, _) = listener.accept().unwrap();
        assert!(request.read(&mut [0; 4096]).unwrap() > 0);
        request
    };
    let earlier = ask();
    let mut latest = ask();
    let languages = r#"[{"code":"fr","name":"French"},{"code":"de","name":"German"}]"#;
    write!(
        latest,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{languages}",
        languages.len()
    )
    .unwrap();
    until(&inbox, &events, || ui.get_target_choices().row_count() == 3);

    drop(earlier);
    let late = events.recv_timeout(Duration::from_secs(10)).unwrap();
    late();
    assert_eq!(ui.get_target_choices().row_count(), 3);
}

/// A translation belongs to its message. Every reader that has it open shows
/// that it is under way and how it ended, also after another message, and
/// Cancel in any of them ends it.
#[test]
fn a_translation_under_way_is_shown_and_cancelled_in_every_reader() {
    use flectar_mail_core::translate::{LIBRETRANSLATE, MessageTranslation, TranslationError};

    let inbox = inbox();
    let (app, runtime) = (&inbox.app, &inbox.runtime);
    // A server that takes requests and never answers.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let settings = flectar_mail_core::models::TranslationSettings {
        service: LIBRETRANSLATE.into(),
        libretranslate_url: format!("http://{}", listener.local_addr().unwrap()),
        ..Default::default()
    };
    runtime
        .block_on(inbox.core.file_core().set_translation_settings(settings))
        .unwrap();
    crate::translation::install(app, &inbox.state, runtime.handle());
    let rows = inbox.state.borrow().messages.clone();
    let id = i64::from(rows[0].id);
    app.global::<ReaderWindows>().invoke_open(rows[0].id);
    let main = ReaderRef::main(app);
    let other = reader_window::host(1)
        .and_then(|host| host.upgrade())
        .unwrap();
    crate::translation::project(&main, &rows[0]);
    crate::translation::project(&other, &rows[0]);
    let states =
        || [&main, &other].map(|reader| reader.global::<Translation>().get_state().to_string());

    main.global::<Translation>().invoke_translate();
    let task = crate::translation::under_way(id).unwrap();
    assert_eq!(states(), ["translating", "translating"]);
    crate::translation::project(&main, &rows[1]);
    assert_eq!(states(), ["", "translating"]);
    crate::translation::project(&main, &rows[0]);
    assert_eq!(states(), ["translating", "translating"]);
    main.global::<Translation>().invoke_translate();
    assert_eq!(crate::translation::under_way(id).unwrap().id(), task.id());

    crate::translation::ended(id, task.id(), Err(TranslationError::Unreachable.into()));
    assert_eq!(states(), ["failed", "failed"]);
    task.abort();

    other.global::<Translation>().invoke_translate();
    let task = crate::translation::under_way(id).unwrap();
    // It waits for the server's answer.
    runtime.block_on(async { tokio::time::sleep(Duration::from_millis(50)).await });
    assert!(!task.is_finished());
    main.global::<Translation>().invoke_cancel();
    assert_eq!(states(), ["", ""]);
    assert!(crate::translation::under_way(id).is_none());
    let stops = async {
        while !task.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), stops).await })
        .expect("Cancel ends the work");

    // A result that was on its way already changes nothing.
    let translation = MessageTranslation {
        html: Some("<p>Hello</p>".into()),
        text: None,
        source: Some("de".into()),
        target: "en".into(),
        right_to_left: false,
        partial: false,
        service: "libretranslate".into(),
    };
    crate::translation::ended(id, task.id(), Ok(translation));
    assert_eq!(states(), ["", ""]);
    assert_eq!(crate::translation::shown_html(id), None);
}

/// The buttons that translate name Google while it is the service, in windows that are open
/// already and in those that open later.
#[test]
fn every_reader_hears_that_google_translates() {
    use flectar_mail_core::translate::{DEEPL, GOOGLE};

    let inbox = inbox();
    let app = &inbox.app;
    crate::translation::install(app, &inbox.state, inbox.runtime.handle());
    let rows = inbox.state.borrow().messages.clone();
    let main = ReaderRef::main(app);
    crate::translation::project(&main, &rows[0]);
    let named = |reader: &ReaderRef| reader.global::<Translation>().get_with_google();
    crate::translation::chosen_for_test(app, DEEPL);
    assert!(!named(&main));

    app.global::<ReaderWindows>().invoke_open(rows[0].id);
    let other = reader_window::host(1)
        .and_then(|host| host.upgrade())
        .unwrap();
    crate::translation::project(&other, &rows[0]);
    assert!(!named(&other));
    crate::translation::chosen_for_test(app, GOOGLE);
    assert!(named(&main) && named(&other));

    app.global::<ReaderWindows>().invoke_open(rows[1].id);
    let later = reader_window::host(2)
        .and_then(|host| host.upgrade())
        .unwrap();
    assert!(named(&later));
    crate::translation::chosen_for_test(app, DEEPL);
    assert!(!named(&main) && !named(&other));
}

/// Settings saves the service that was picked in its list, and shows the saved one in it.
#[test]
fn settings_saves_google_when_it_is_picked() {
    use flectar_mail_core::translate::{DEEPL, GOOGLE};
    use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::AccessibleRole;
    use slint::platform::{Key, WindowEvent};

    let inbox = inbox();
    let app = &inbox.app;
    crate::translation::install(app, &inbox.state, inbox.runtime.handle());
    app.window().set_size(slint::PhysicalSize::new(1320, 1600));
    app.set_startup_hydrated(true);
    // Settings has no page before there is an account.
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        ..Default::default()
    }])));
    app.set_settings_tab("Translation".into());
    app.invoke_open_settings();
    app.show().unwrap();
    let picker = || {
        slint::platform::update_timers_and_animations();
        let window = i_slint_core::window::WindowInner::from_pub(app.window());
        ItemRc::new_root(window.component())
            .visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.accessible_role() == AccessibleRole::Combobox
                    && label.as_deref() == Some("Translate with")
                {
                    std::ops::ControlFlow::Break(item.clone())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            })
            .expect("the list of services")
    };
    let shown = || {
        let value = picker().accessible_string_property(AccessibleStringProperty::Value);
        value.unwrap_or_default().to_string()
    };

    // The list of a build without AI leaves out the model alone.
    for offered in [true, false] {
        app.global::<Ai>().set_offered(offered);
        let none = flectar_mail_core::models::TranslationSettings::default();
        let core = inbox.core.file_core();
        inbox
            .runtime
            .block_on(core.set_translation_settings(none))
            .unwrap();
        crate::translation::chosen_for_test(app, "");
        assert_eq!(shown(), "None");
        picker().accessible_action(&AccessibilityAction::Default);
        slint::platform::update_timers_and_animations();
        // Past DeepL and Microsoft Translator.
        for key in [Key::DownArrow, Key::DownArrow, Key::DownArrow, Key::Return] {
            let text = slint::SharedString::from(key);
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        }
        assert_eq!(shown(), "Google Translate");
        let saved = || {
            let settings = inbox.core.file_core();
            inbox.runtime.block_on(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                settings.translation_settings().await.unwrap().service
            })
        };
        assert!((0..1_000).any(|_| saved() == GOOGLE), "{:?}", saved());

        crate::translation::chosen_for_test(app, DEEPL);
        assert_eq!(shown(), "DeepL");
        crate::translation::chosen_for_test(app, GOOGLE);
        assert_eq!(shown(), "Google Translate");
    }
}

#[test]
fn a_notification_selects_its_message_and_follows_the_lists_grouping() {
    let inbox = inbox();
    let core = &inbox.core;
    let runtime = &inbox.runtime;
    runtime.block_on(core.file_core().db.write(|conn| {
        conn.execute(
            "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
             VALUES (3,1,1,1,3,'Re: Quarterly plan','sender@example.test',3,0,'cached')",
            [],
        )?;
        conn.execute(
            "UPDATE threads SET message_count=2, unread_count=2, last_message_at=3 WHERE id=1",
            [],
        )?;
        Ok(())
    })).unwrap();
    let row = |account, thread, message| {
        runtime
            .block_on(core.notification_row(account, thread, message))
            .unwrap()
    };
    assert!(row(2, 1, 3).is_none());
    assert!(row(1, 2, 3).is_none());
    assert!(row(1, 1, 4).is_none());

    let conversation = row(1, 1, 3).unwrap();
    assert_eq!(MailTarget::of(&conversation), Some(MailTarget::Thread(1)));
    inbox.app.global::<ReaderWindows>().invoke_open(1);
    // Stand in for the asynchronous load on this headless platform.
    let loaded = runtime
        .block_on(core.load_conversation(&conversation, Some(1)))
        .unwrap();
    reader_window::with_messages(1, |messages| *messages = loaded.messages).unwrap();
    assert_eq!(reader_window::shown_conversation_message(1), Some(1));
    assert!(reader_window::open_notified(conversation, 3, None));
    assert_eq!(reader_window::open_windows(), 1);
    assert_eq!(reader_window::shown_conversation_message(1), Some(3));
    assert!(!inbox.app.window().is_visible());

    // A single-message window for the first message mustn't claim a click
    // on its reply, or mark both as read.
    core.set_grouping(MailGrouping::Messages);
    inbox.state.borrow_mut().grouping = MailGrouping::Messages;
    assert!(reader_window::open_notified(row(1, 1, 1).unwrap(), 1, None));
    assert!(reader_window::open_notified(row(1, 1, 3).unwrap(), 3, None));
    assert!(reader_window::open_notified(row(1, 1, 3).unwrap(), 3, None));
    assert_eq!(reader_window::open_windows(), 3);
    let target = MailTarget::of(&reader_window::row(3).unwrap()).unwrap();
    assert_eq!(
        target,
        MailTarget::Message {
            id: 3,
            thread_id: 1
        }
    );
    runtime.block_on(core.mark_opened(target)).unwrap();
    // The user isn't told should the server refuse it.
    let automatic = runtime.block_on(core.file_core().db.read(|conn| {
        Ok(conn.query_row(
            "SELECT json_extract(payload, '$.automatic') FROM pending_actions
             WHERE kind = 'mark_read' AND message_id = 3",
            [],
            |row| row.get::<_, Option<bool>>(0),
        )?)
    }));
    assert_eq!(automatic.unwrap(), Some(true));
    assert!(row(1, 1, 1).unwrap().unread);
    assert!(!row(1, 1, 3).unwrap().unread);
    for id in 1..=3 {
        window(id).invoke_request_close();
    }
}

/// The star and the reminder above an open message are the conversation's as
/// they are now. The reader loads a changed conversation again before the list
/// has read the change, so its row is still the one from before (#1392).
#[test]
fn the_star_above_a_message_does_not_wait_for_the_list() {
    let inbox = inbox();
    let (core, runtime) = (&inbox.core, &inbox.runtime);
    runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute_batch(
                "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,message_id,subject,from_addr,date,is_read,is_outgoing,body_state)
                 VALUES (3,1,1,1,3,'sent@example.test','Re: Quarterly plan','fixture@example.test',3,1,1,'cached');
                 UPDATE threads SET message_count=2, last_message_at=3 WHERE id=1;",
            )?;
            Ok(())
        }))
        .unwrap();
    let conversation = inbox
        .state
        .borrow()
        .messages
        .iter()
        .find(|row| row.thread_id == Some(1))
        .cloned()
        .unwrap();
    // The same conversation in a list that shows each message on its own.
    let mut single = conversation.clone();
    single.message_id = Some(3);
    single.is_outgoing = true;
    inbox
        .app
        .global::<ReaderWindows>()
        .invoke_open(conversation.id);
    {
        let mut state = inbox.state.borrow_mut();
        state.selected_id = Some(conversation.id);
        state.preview_closed = false;
    }

    // Loads the conversation again with the row from before the change, as
    // both readers do, and returns what each then shows.
    let shown = |row: &MailMessage| {
        let messages = runtime
            .block_on(core.load_conversation(row, Some(3)))
            .unwrap()
            .messages;
        {
            let mut state = inbox.state.borrow_mut();
            state.conversation_owner_id = Some(conversation.id);
            state.conversation_selected_index = messages.len() - 1;
            state.conversation_messages.clone_from(&messages);
        }
        render_current(&inbox.app, &inbox.state, runtime.handle()).unwrap();
        reader_window::with_messages(1, |shown| *shown = messages).unwrap();
        reader_window::show_again(1);
        let window = window(1);
        [
            (
                inbox.app.global::<ReaderUi>().get_selected_starred(),
                !inbox
                    .app
                    .global::<ReminderUi>()
                    .get_open_remind_time()
                    .is_empty(),
            ),
            (
                window.global::<ReaderUi>().get_selected_starred(),
                !window
                    .global::<ReminderUi>()
                    .get_open_remind_time()
                    .is_empty(),
            ),
        ]
    };
    for row in [&conversation, &single] {
        assert!(!row.starred && row.reply_reminder_at.is_none());
        let target = || MailTarget::of(row).unwrap();
        assert_eq!(shown(row), [(false, false); 2]);

        let star = flectar_mail_core::models::ActionKind::Star;
        let starred = core.perform_on_each(star, vec![target()], None);
        let Ok(Acted::Done { action_ids, .. }) = runtime.block_on(starred).remove(0) else {
            panic!("the star wasn't set");
        };
        assert_eq!(shown(row), [(true, false); 2]);
        runtime.block_on(core.undo_actions(action_ids)).unwrap();
        assert_eq!(shown(row), [(false, false); 2]);

        let at = Local::now().timestamp_millis() + 86_400_000;
        runtime.block_on(core.set_reply_reminder(row, at)).unwrap();
        assert_eq!(shown(row), [(false, true); 2]);
        runtime.block_on(core.dismiss_reply_reminder(row)).unwrap();
        assert_eq!(shown(row), [(false, false); 2]);
    }
    reader_window::close_all();

    // Nor does what its folder allows.
    runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute_batch(
                "UPDATE accounts SET mail_protocol='jmap';
                 UPDATE folders SET jmap_id='inbox', can_set_keywords=0;",
            )?;
            Ok(())
        }))
        .unwrap();
    for row in [&conversation, &single] {
        assert!(row.rights.set_keywords);
        let opened = runtime
            .block_on(core.load_conversation(row, Some(3)))
            .unwrap();
        for message in &opened.messages {
            assert!(!message.rights.set_keywords);
        }
    }
}

/// A scheduled message's window follows its send, whatever the list shows: it
/// tells a new time, why the message hasn't gone out, that the send was
/// cancelled, and that the message was sent (#1397). It follows labels too.
#[test]
fn a_scheduled_messages_window_follows_its_send() {
    follows_its_send(MailGrouping::Messages);
}

#[test]
fn a_scheduled_conversations_window_follows_its_send() {
    follows_its_send(MailGrouping::Conversations);
}

fn follows_its_send(grouping: MailGrouping) {
    use flectar_mail_core::models::QueueSendArgs;
    let inbox = inbox();
    let (core, runtime) = (&inbox.core, &inbox.runtime);
    let write = |sql: &'static str| {
        runtime
            .block_on(core.file_core().db.write(move |conn| {
                conn.execute_batch(sql)?;
                Ok(())
            }))
            .unwrap();
    };
    write(
        "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count)
         VALUES (3,1,'Plans',3,1);
         INSERT INTO messages (id,account_id,thread_id,folder_id,message_id,subject,from_addr,to_json,date,is_read,is_draft,is_outgoing,body_state)
         VALUES (3,1,3,1,'plans@example.test','Plans','fixture@example.test','[{\"name\":null,\"email\":\"ann@example.test\"}]',3,1,1,1,'cached');
         INSERT OR REPLACE INTO sender_identities (account_id,email,is_primary,verification_status)
         VALUES (1,'fixture@example.test',1,'accepted');
         INSERT INTO labels (id,name,color,keyword,position,is_auto,scope,owner_account_id,origin)
         VALUES (7,'Work','#000000','work',0,0,'account',1,'user');",
    );
    let schedule = |days: i64| {
        let at = Local::now().timestamp_millis() + days * 86_400_000;
        runtime
            .block_on(core.file_core().queue_send(QueueSendArgs {
                draft_id: 3,
                send_at: Some(at),
                remind_at: None,
            }))
            .unwrap();
        at
    };
    let first = schedule(1);
    core.set_grouping(grouping);
    {
        let mut state = inbox.state.borrow_mut();
        state.grouping = grouping;
        state.scope = Scope::Scheduled;
    }
    mail_work::refresh(&inbox.app, &inbox.state, runtime.handle(), false, &[]).unwrap();
    settle(&inbox.app, runtime, &inbox.state);
    let row = inbox.state.borrow().messages[0].clone();
    assert_eq!((row.thread_id, row.send_at), (Some(3), Some(first)));
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let id = 1;
    // What the window shows, and what its buttons act on.
    let shown = || {
        reader_window::load_now(id, runtime);
        let window = window(id);
        let send = window.global::<SendLaterUi>();
        assert_eq!(
            window.global::<ReaderUi>().get_selected_is_draft(),
            reader_window::shown_message(id).unwrap().opens_as_draft()
        );
        (
            reader_window::shown_message(id).unwrap().send_at,
            send.get_open_send_time().to_string(),
            send.get_open_send_error().to_string(),
            window.global::<ReaderUi>().get_selected_is_draft(),
        )
    };
    let time = |at| mail_view_model::upcoming_time(at, &Local::now());
    assert_eq!(shown(), (Some(first), time(first), String::new(), true));

    // The list isn't read again, as while the main window shows Settings.
    let second = schedule(3);
    assert_ne!(time(first), time(second));
    assert_eq!(shown(), (Some(second), time(second), String::new(), true));
    // A list that doesn't say when it goes out leaves the window as it is.
    inbox.state.borrow_mut().messages[0].send_at = None;
    reader_window::list_changed();
    assert_eq!(
        reader_window::shown_message(id).unwrap().send_at,
        Some(second)
    );

    write("INSERT INTO message_labels (message_id,label_id) VALUES (3,7)");
    shown();
    assert_eq!(reader_window::row(id).unwrap().labels, [7]);

    write("UPDATE pending_actions SET last_error='no answer', attempts=1 WHERE message_id=3");
    assert_eq!(
        shown(),
        (Some(second), time(second), "no answer".into(), true)
    );

    // Cancelled, it is a draft to edit.
    runtime
        .block_on(core.file_core().cancel_scheduled_send(3))
        .unwrap();
    assert_eq!(shown(), (None, String::new(), String::new(), true));

    // Sent, it isn't one.
    let third = schedule(2);
    assert_eq!(shown().0, Some(third));
    write(
        "UPDATE pending_actions SET state='done' WHERE message_id=3;
         UPDATE messages SET is_draft=0 WHERE id=3;",
    );
    assert_eq!(shown(), (None, String::new(), String::new(), false));
    reader_window::close_all();
}

/// Conversation 1 with its message, draft 3 and the newer draft 4.
fn add_two_drafts(inbox: &Inbox) {
    write(
        inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (3,1,'Drafts','drafts');
         INSERT INTO messages (id,account_id,thread_id,folder_id,message_id,subject,from_addr,to_json,date,is_read,is_draft,is_outgoing,body_state)
         VALUES (3,1,1,3,'first@example.test','First','fixture@example.test','[{\"name\":null,\"email\":\"ann@example.test\"}]',3,1,1,1,'cached'),
                (4,1,1,3,'second@example.test','Second','fixture@example.test','[{\"name\":null,\"email\":\"ann@example.test\"}]',4,1,1,1,'cached');
         UPDATE threads SET message_count=3, last_message_at=4 WHERE id=1;
         INSERT OR REPLACE INTO sender_identities (account_id,email,is_primary,verification_status)
         VALUES (1,'fixture@example.test',1,'accepted');",
    );
}

pub(crate) fn write(inbox: &Inbox, sql: &'static str) {
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute_batch(sql)?;
            Ok(())
        }))
        .unwrap();
}

/// Schedules `draft` for that many days from now, and returns when.
fn schedule(inbox: &Inbox, draft: i64, days: i64) -> i64 {
    let at = Local::now().timestamp_millis() + days * 86_400_000;
    inbox
        .runtime
        .block_on(
            inbox
                .core
                .file_core()
                .queue_send(flectar_mail_core::models::QueueSendArgs {
                    draft_id: draft,
                    send_at: Some(at),
                    remind_at: None,
                }),
        )
        .unwrap();
    at
}

/// Shows `scope` in the main window's list, and returns the row of
/// conversation 1.
pub(crate) fn list(inbox: &Inbox, scope: Scope) -> MailMessage {
    list_conversation(inbox, scope, 1)
}

/// Shows `scope` in the main window's list, and returns the row of
/// conversation `id`.
pub(crate) fn list_conversation(inbox: &Inbox, scope: Scope, id: i64) -> MailMessage {
    inbox.state.borrow_mut().scope = scope;
    mail_work::refresh(&inbox.app, &inbox.state, inbox.runtime.handle(), false, &[]).unwrap();
    settle(&inbox.app, &inbox.runtime, &inbox.state);
    let state = inbox.state.borrow();
    let row = state.messages.iter().find(|row| row.thread_id == Some(id));
    row.cloned().expect("the conversation is listed")
}

/// Lets the runtime work and runs what it hands back, until `done`.
pub(crate) fn until(inbox: &Inbox, events: &mpsc::Receiver<Event>, done: impl Fn() -> bool) {
    for _ in 0..1_000 {
        inbox
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        while let Ok(event) = events.try_recv() {
            event();
        }
        if done() {
            return;
        }
    }
    panic!("it never got there");
}

/// Reads the main window's open conversation again and shows its message
/// `id`, as the app does.
pub(crate) fn show_in_main(inbox: &Inbox, row: &MailMessage, id: i64) {
    let loaded = inbox
        .runtime
        .block_on(inbox.core.load_conversation(row, Some(id)))
        .unwrap();
    let render = || render_current(&inbox.app, &inbox.state, inbox.runtime.handle()).unwrap();
    {
        let mut state = inbox.state.borrow_mut();
        state.selected_id = Some(row.id);
        state.preview_closed = false;
    }
    // Choosing a row lets the conversation shown before go.
    render();
    {
        let mut state = inbox.state.borrow_mut();
        state.conversation_owner_id = Some(row.id);
        state.conversation_selected_index = loaded
            .messages
            .iter()
            .position(|message| i64::from(message.id) == id)
            .unwrap();
        state.conversation_messages = loaded.messages;
    }
    render();
}

/// The same in conversation window 1.
fn show_in_window(inbox: &Inbox, id: i64) {
    reader_window::load_now(1, &inbox.runtime);
    let index = reader_window::with_messages(1, |messages| {
        messages
            .iter()
            .position(|message| i64::from(message.id) == id)
    });
    let index = index.flatten().unwrap();
    window(1).invoke_select_thread_message(index as i32);
    reader_window::load_now(1, &inbox.runtime);
}

/// The source view (#253) is of the message open in the conversation, also
/// when that isn't the newest one, in both readers.
#[test]
fn the_source_is_of_the_message_open_in_the_conversation() {
    let (inbox, events) = inbox_with_events();
    let original = |id: i64| format!("Subject: Quarterly plan\r\n\r\nMessage {id}\r\n");
    let kept = [1, 3].map(|id| {
        let path = inbox._dir.path().join(format!("{id}.eml"));
        std::fs::write(&path, original(id)).unwrap();
        path.to_string_lossy().into_owned()
    });
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute("UPDATE messages SET raw_path=?1 WHERE id=1", [&kept[0]])?;
            conn.execute(
                "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,raw_path,date,is_read,body_state)
                 VALUES (3,1,1,1,3,'Re: Quarterly plan','sender@example.test',?1,3,1,'cached')",
                [&kept[1]],
            )?;
            conn.execute(
                "UPDATE threads SET message_count=2, last_message_at=3 WHERE id=1",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    message_source::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        documents::default_provider(),
    );
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let source = |reader: &ReaderRef| {
        let view = reader.global::<MessageSource>();
        view.invoke_show();
        until(&inbox, &events, || !view.get_loading());
        assert_eq!(view.get_error(), "");
        view.get_text().to_string()
    };

    let main = ReaderRef::main(&inbox.app);
    for id in [3, 1] {
        show_in_main(&inbox, &row, id);
        assert_eq!(source(&main), original(id));
    }
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    for id in [3, 1] {
        show_in_window(&inbox, id);
        assert_eq!(source(&window), original(id));
    }
    reader_window::close_all();
}

/// The hosted trial supplies a temporary Windows identity and a renewal.
#[cfg(windows)]
#[test]
#[ignore = "requires scripts/test-smime-windows-identity.ps1 on a hosted Windows runner"]
fn smime_opens_one_message_in_the_requesting_window() {
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let folder = std::path::PathBuf::from(std::env::var_os("MAIL_IDENTITY_DIR").unwrap());
    let encrypted = std::fs::read_to_string(folder.join("stream.eml")).unwrap();
    let single = std::fs::read_to_string(folder.join("serial.eml")).unwrap();
    let signed = std::fs::read_to_string(folder.join("signed.eml")).unwrap();
    let (inbox, events) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    write(
        &inbox,
        "UPDATE accounts SET email='inbox@example.test' WHERE id=1",
    );
    keep_original(&inbox, 1, &encrypted);
    keep_original(&inbox, 3, &single);
    keep_original(&inbox, 4, &signed);
    message_source::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        documents::default_provider(),
    );
    in_both_readers(&inbox, &row, &[1, 3, 4, 1], |reader, id| {
        let view = reader.global::<MessageSource>();
        assert!(view.get_decrypt_available());
        assert!(view.get_encrypted().text.is_empty());
        assert!(!view.get_encrypted().signed);
        assert_eq!(view.get_encrypted().choices.row_count(), 0);
        if id == 3 && reader.key() != ReaderKey::Main {
            // Retry in the separate reader must repeat discovery for this
            // message, including the choice even though it has one key.
            use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
            use i_slint_core::item_tree::ItemRc;
            use i_slint_core::items::AccessibleRole;
            view.set_encrypted(SmimeReader {
                phase: "timeout".into(),
                ..Default::default()
            });
            view.set_shown(true);
            slint::platform::update_timers_and_animations();
            let tree = i_slint_core::window::WindowInner::from_pub(reader.window());
            let retry = ItemRc::new_root(tree.component())
                .visit_descendants(|item| {
                    if item.accessible_role() == AccessibleRole::Button
                        && item
                            .accessible_string_property(AccessibleStringProperty::Label)
                            .as_deref()
                            == Some("Try again")
                    {
                        return std::ops::ControlFlow::Break(item.clone());
                    }
                    std::ops::ControlFlow::Continue(())
                })
                .expect("Try again after a timeout");
            retry.accessible_action(&AccessibilityAction::Default);
            assert_eq!(view.get_encrypted().phase, "finding");
        } else {
            view.invoke_decrypt_smime();
        }
        until(&inbox, &events, || view.get_encrypted().phase != "finding");
        let choices = view.get_encrypted();
        assert_eq!(choices.phase, "choose");
        assert_eq!(choices.choices.row_count(), if id == 1 { 2 } else { 1 });
        assert!(choices.text.is_empty());
        let old = choices.choices.iter().find(|c| c.expired).unwrap();
        assert_eq!(old.address, "inbox@example.test");
        assert_eq!(old.fingerprint.len(), 64);
        assert!(!old.issuer.is_empty() && !old.serial.is_empty());
        if id == 1 {
            assert!(!choices.choices.row_data(0).unwrap().expired);
        }
        assert_eq!(old.label.replace(' ', ""), old.fingerprint.as_str());
        if id == 3 {
            // Even the only match waits for a choice. Moving away drops it.
            return;
        }
        view.invoke_open_certificate(old.fingerprint.clone());
        view.invoke_open_certificate(old.fingerprint);
        until(&inbox, &events, || view.get_encrypted().phase != "opening");
        let opened = view.get_encrypted();
        assert_eq!(opened.phase, "read");
        assert_eq!(opened.choices.row_count(), 0);
        assert!(view.get_text().is_empty() && view.get_report().raw.is_empty());
        if id == 4 {
            assert!(opened.signed && opened.text.trim() == "Project notes.");
            // The example signs its text, not its outer From. Move directly
            // to another message with this view still open.
            assert!(opened.inner_from.is_empty());
            assert_eq!(opened.signer.addresses, "pat@example.test");
            assert!(!opened.confirmed);
            return;
        }
        assert_eq!(opened.text.trim(), "Only a test.");
        assert!(!opened.signed);
        if reader.key() != ReaderKey::Main {
            assert!(
                inbox
                    .app
                    .global::<MessageSource>()
                    .get_encrypted()
                    .text
                    .is_empty()
            );
        }
        view.invoke_show();
        until(&inbox, &events, || !view.get_loading());
        assert!(view.get_encrypted().text.is_empty());
        assert_eq!(view.get_text().as_str(), encrypted);
        view.invoke_close();
        assert!(view.get_text().is_empty());
    });
    // Use the ordinary composer and reopen its saved drafts. Each has a
    // different marker so an action that didn't run cannot pass this test.
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (3,1,'Drafts','drafts');
        INSERT OR REPLACE INTO sender_identities (account_id,email,is_primary,verification_status)
        VALUES (1,'inbox@example.test',1,'accepted');",
    );
    let core = inbox.core.file_core();
    inbox.state.borrow_mut().connected_accounts =
        inbox.runtime.block_on(core.list_accounts()).unwrap();
    composer::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        documents::default_provider(),
        inbox._dir.path().into(),
        true,
    );
    let main = ReaderRef::main(&inbox.app);
    show_in_main(&inbox, &row, 1);
    let view = main.global::<MessageSource>();
    view.invoke_decrypt_smime();
    until(&inbox, &events, || view.get_encrypted().phase == "choose");
    let choice = view.get_encrypted().choices.row_data(0).unwrap();
    view.invoke_open_certificate(choice.fingerprint);
    until(&inbox, &events, || view.get_encrypted().phase == "read");
    // Keep all four sessions alive until the same save-on-quit pass.
    inbox.app.set_compose_in_window(true);
    let actions = ["reply", "reply_all", "forward", "edit_as_new"];
    for action in actions {
        assert_eq!(view.get_encrypted().text.trim(), "Only a test.");
        composer::compose_from_reader(
            &inbox.app,
            &main,
            action,
            Some(format!("Written for {action}.")),
        );
    }
    composer::save_open_messages(std::time::Duration::from_secs(5));
    let ids = inbox
        .runtime
        .block_on(core.db.read(|conn| {
            let mut query = conn.prepare("SELECT id FROM messages WHERE is_draft=1")?;
            Ok(query
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        }))
        .unwrap();
    assert_eq!(ids.len(), actions.len());
    let mut drafts = Vec::new();
    for id in ids {
        let draft = inbox.runtime.block_on(core.get_draft(id)).unwrap();
        assert!(!draft.body_text.contains("Only a test."));
        assert!(
            !draft
                .body_html
                .as_deref()
                .unwrap_or_default()
                .contains("Only a test.")
        );
        drafts.push(draft.body_text);
    }
    for action in actions {
        assert!(
            drafts
                .iter()
                .any(|text| text.contains(&format!("Written for {action}."))),
            "{action}"
        );
    }
}

#[test]
fn smime_private_views_leave_with_their_account() {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::AccessibleRole;

    let (inbox, _) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    show_in_main(&inbox, &row, 1);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    show_in_window(&inbox, 1);
    let detached = window(1);
    let main = inbox.app.global::<MessageSource>();
    let other = detached.global::<MessageSource>();
    main.set_shown(true);
    main.set_encrypted(SmimeReader {
        phase: "read".into(),
        text: "Private".into(),
        ..Default::default()
    });
    other.set_shown(true);
    other.set_smime_available(true);
    for (phase, offered, expected) in [
        ("opening", false, "Opening the encrypted message"),
        ("changed", false, "This message or account has changed"),
        ("signed", false, "This message isn't encrypted."),
        ("signed", true, "Choose “Check S/MIME signature”"),
        ("read", false, "the sender isn't confirmed"),
    ] {
        other.set_may_be_signed(offered);
        other.set_encrypted(SmimeReader {
            phase: phase.into(),
            ..Default::default()
        });
        slint::platform::update_timers_and_animations();
        let tree = i_slint_core::window::WindowInner::from_pub(detached.window());
        let label = ItemRc::new_root(tree.component())
            .visit_descendants(|item| {
                if item.accessible_role() == AccessibleRole::Groupbox
                    && let Some(label) =
                        item.accessible_string_property(AccessibleStringProperty::Label)
                    && label.contains(expected)
                {
                    return std::ops::ControlFlow::Break(label);
                }
                std::ops::ControlFlow::Continue(())
            })
            .expect("the encrypted reader announces its state");
        assert_eq!(label.contains("Choose “Check S/MIME signature”"), offered);
        assert!(
            label.starts_with("Encrypted message.")
                || label.starts_with("Open encrypted S/MIME message.")
        );
    }
    message_source::account_removed(&inbox.app, &inbox.state, 2);
    assert!(main.get_shown() && other.get_shown());
    message_source::account_removed(&inbox.app, &inbox.state, 1);
    assert!(main.get_encrypted().text.is_empty() && !main.get_shown());
    assert!(other.get_encrypted().phase.is_empty() && !other.get_shown());
    reader_window::close_all();
}

#[test]
fn smime_a_long_signer_leaves_the_message_reachable_in_a_short_reader() {
    use i_slint_core::{
        accessibility::AccessibleStringProperty,
        item_tree::ItemRc,
        items::{AccessibleRole, Flickable},
    };
    use slint::platform::{Key, WindowEvent};
    use std::ops::ControlFlow;

    let (inbox, _) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    show_in_window(&inbox, 1);
    let detached = window(1);
    detached
        .window()
        .set_size(slint::PhysicalSize::new(420, 460));
    let view = detached.global::<MessageSource>();
    let label = "w".repeat(60);
    let address = format!("{label}@{label}.{label}.{label}.test");
    view.set_encrypted(SmimeReader {
        phase: "read".into(),
        signed: true,
        signer: SmimeReport {
            from_address: "other@example.test".into(),
            first_address: address.as_str().into(),
            addresses: address.as_str().into(),
            certificate_status: "unknown".into(),
            ..Default::default()
        },
        from_differs: true,
        text: "Content\n".repeat(80).into(),
        ..Default::default()
    });
    view.set_shown(true);
    slint::platform::update_timers_and_animations();
    let tree = i_slint_core::window::WindowInner::from_pub(detached.window());
    let panel = ItemRc::new_root(tree.component())
        .visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::Groupbox
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|text| text.contains(address.as_str()))
            {
                return ControlFlow::Break(item.clone());
            }
            ControlFlow::Continue(())
        })
        .expect("the full signer stays available to screen readers");
    let viewport = panel
        .visit_descendants(|item| {
            if item.downcast::<Flickable>().is_some() {
                return ControlFlow::Break(item.clone());
            }
            ControlFlow::Continue(())
        })
        .unwrap();
    let height = viewport.geometry().size.height;
    assert!(height > 0. && height >= panel.geometry().size.height / 4.);
    let scroll = viewport.downcast::<Flickable>().unwrap();
    for key in [Key::End, Key::Home] {
        let text = slint::SharedString::from(key);
        detached
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        detached
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
        let offset = scroll.content_y.get_internal().get();
        if key == Key::End {
            assert!((offset + scroll.content_height.get_internal().get() - height).abs() <= 1.);
        } else {
            assert_eq!(offset, 0.);
        }
    }
    reader_window::close_all();
}

#[test]
fn smime_commands_follow_the_open_message_in_both_readers() {
    let (inbox, _) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    write(
        &inbox,
        "INSERT INTO attachments (message_id,filename,mime_type,size)
        VALUES (1,'smime.p7m','application/pkcs7-mime',80),
               (3,'smime.p7s','application/pkcs7-signature',80);
        UPDATE messages SET has_attachments=1 WHERE id IN (1,3);",
    );
    in_both_readers(&inbox, &row, &[1, 3, 4], |reader, id| {
        let view = reader.global::<MessageSource>();
        assert_eq!(view.get_may_be_encrypted(), id == 1);
        assert_eq!(view.get_may_be_signed(), matches!(id, 1 | 3));
        view.set_decrypt_available(true);
        view.set_report(SmimeReport {
            result: "encrypted".into(),
            ..Default::default()
        });
        assert_eq!(view.get_signature_note(), "This message is encrypted.");
        assert_eq!(
            view.invoke_signature_details()
                .contains("Choose “Open encrypted S/MIME message”"),
            id == 1
        );
    });
}

#[test]
fn smime_status_always_distinguishes_the_signature_from_the_sender() {
    let (inbox, _) = inbox_with_events();
    let view = inbox.app.global::<MessageSource>();
    let mut mail = SmimeReader {
        phase: "read".into(),
        ..Default::default()
    };
    assert!(
        view.invoke_opened_status(mail.clone())
            .contains("isn't signed")
    );
    mail.nested_signature = true;
    assert_eq!(
        view.invoke_opened_status(mail.clone()),
        "No S/MIME signature covers the whole message."
    );
    mail.nested_signature = false;
    mail.unconfirmed = true;
    assert!(
        view.invoke_opened_status(mail.clone())
            .contains("couldn't be confirmed")
    );
    mail.unconfirmed = false;
    mail.signed = true;
    mail.signer.first_address = "pat@example.test".into();
    mail.signer.addresses = "pat@example.test, team@example.test".into();
    mail.signer.from_address = "jo@example.test".into();
    for (status, start) in [
        ("accepted", "Signed by"),
        ("unknown", "Signed by"),
        ("rejected", "The certificate is for"),
        ("unbound", "The certificate is for"),
    ] {
        mail.signer.certificate_status = status.into();
        let text = view.invoke_opened_status(mail.clone());
        assert!(text.starts_with(&format!("{start} pat@example.test, not ")));
        assert!(!text.contains("team@example.test"));
        assert!(
            view.invoke_address_details(mail.signer.clone())
                .contains("team@example.test")
        );
    }
    mail.signer.from_address = mail.signer.first_address.clone();
    mail.signer.from_listed = true;
    mail.signer.certificate_status = "unknown".into();
    mail.confirmed = true;
    let text = view.invoke_opened_status(mail);
    assert!(
        text.contains("Signed by pat@example.test.") && text.contains("Revocation not checked.")
    );
}

/// Ask about successive messages in the same conversation. A previous
/// signature's text and details must never turn up on an unsigned message.
#[test]
fn smime_checks_only_the_message_open_in_each_reader() {
    let (inbox, events) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    let signed = include_str!("../crates/flectar-mail-core/src/smime/examples/detached.eml");
    keep_original(&inbox, 1, signed);
    keep_original(&inbox, 3, "From: Bob <bob@example.test>\n\nNo signature\n");
    keep_original(&inbox, 4, &signed.replace("Project notes.", "Edited."));
    message_source::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        documents::default_provider(),
    );
    in_both_readers(&inbox, &row, &[1, 3, 1, 4], |reader, id| {
        let view = reader.global::<MessageSource>();
        assert!(view.get_smime_available());
        assert_eq!(view.get_decrypt_available(), cfg!(windows));
        view.invoke_check_smime();
        until(&inbox, &events, || !view.get_loading());
        assert_eq!(view.get_error(), "");
        assert!(view.get_smime() && view.get_shown());
        let report = view.get_report();
        if id == 1 {
            assert_eq!(report.result, "match");
            assert!(view.get_signature_note().contains("doesn't confirm"));
            let details = view.invoke_signature_details();
            #[cfg(any(windows, target_os = "macos"))]
            assert!(
                details.contains("This computer doesn't trust")
                    || details.contains("This computer doesn't know the certificate's issuer")
            );
            #[cfg(not(any(windows, target_os = "macos")))]
            assert!(details.contains("revocation not checked"));
            assert!(
                details.find("Anyone can make").unwrap()
                    < details.find("pat@example.test").unwrap()
            );
            assert!(view.get_text().contains("Project notes."));
            assert!(!view.get_text().contains("Subject:"));
            assert!(report.from_listed);
            view.set_signed_part(true);
            assert!(
                view.get_signature_note()
                    .contains("subject, sender and date")
            );
            assert!(!view.invoke_part_text().contains("Content-Type:"));
            view.set_raw_part(true);
            assert!(view.invoke_part_text().contains("Content-Type:"));
        } else {
            assert!(!view.get_signed_part() && !view.get_raw_part());
            assert!(report.certificate_status.is_empty());
            assert!(report.addresses.is_empty() && view.get_text().is_empty());
            assert_eq!(report.result, if id == 3 { "none" } else { "mismatch" });
            if id == 4 {
                assert!(view.get_signature_note().contains("doesn't match"));
                assert!(view.invoke_signature_details().contains("Mailing lists"));
            }
        }
        view.invoke_show();
        until(&inbox, &events, || !view.get_loading());
        assert!(!view.get_smime() && !view.get_signed_part());
        assert!(view.get_report().result.is_empty());
        assert!(view.get_text().starts_with("From:"));
    });
}

#[test]
fn smime_decodes_encapsulated_mail_in_both_readers() {
    let (inbox, events) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    message_source::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        documents::default_provider(),
    );
    // A named .p7m without a separate body can be the whole message.
    // A stored media type need not include the original's smime-type.
    write(
        &inbox,
        "INSERT INTO attachments (message_id,filename,mime_type,size)
         VALUES (1,'report.p7m','application/pkcs7-mime',80),
                (3,'smime.p7m','application/pkcs7-mime',80);
         UPDATE messages SET has_attachments=1 WHERE id IN (1,3);",
    );
    let opaque = include_str!("../crates/flectar-mail-core/src/smime/examples/chain.eml")
        .replace("smime.p7m", "report.p7m");
    keep_original(&inbox, 1, &opaque);
    // Both actions appear for the stored type. The original of the
    // second message calls its signed contents encrypted.
    keep_original(&inbox, 3, &opaque.replace("signed-data", "enveloped-data"));
    in_both_readers(&inbox, &row, &[1, 3], |reader, id| {
        let view = reader.global::<MessageSource>();
        assert!(view.get_may_be_signed() && view.get_may_be_encrypted());
        if view.get_decrypt_available() {
            view.invoke_decrypt_smime();
            until(&inbox, &events, || view.get_encrypted().phase != "finding");
            let result = view.get_encrypted();
            assert_eq!(result.phase, if id == 1 { "signed" } else { "failed" });
            assert!(result.text.is_empty() && result.choices.row_count() == 0);
        }
        view.invoke_check_smime();
        until(&inbox, &events, || !view.get_loading());
        if id == 3 {
            assert_eq!(view.get_report().result, "malformed");
            assert!(view.get_text().is_empty() && view.invoke_signature_details().is_empty());
            return;
        }
        assert_eq!(view.get_report().result, "match");
        view.set_signed_part(true);
        let decoded = view.invoke_part_text();
        assert!(decoded.starts_with("Grüße."));
        assert!(decoded.ends_with("notes.pdf"));
        assert!(!decoded.contains("U2FtcGxl"));
        view.set_raw_part(true);
        assert!(view.invoke_part_text().contains("Gr=C3=BC"));
    });
}

/// Keeps `mail` as the original of message `id`.
pub(crate) fn keep_original(inbox: &Inbox, id: i64, mail: &str) {
    let path = inbox._dir.path().join(format!("{id}.eml"));
    std::fs::write(&path, mail).unwrap();
    let path = path.to_string_lossy().into_owned();
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute("UPDATE messages SET raw_path=?1 WHERE id=?2", (path, id))?;
            Ok(())
        }))
        .unwrap();
}

/// Conversation 1 with list mail from Ann, newer list mail from Bob, message
/// 3, and the user's own newest message, 4. Returns its row in the inbox.
fn mail_from_two_lists(inbox: &Inbox) -> MailMessage {
    write(
        inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (2,1,'Sent','sent');
         UPDATE messages SET from_addr='ann@example.test',
             list_unsubscribe='<https://one.example.test/leave>' WHERE id=1;
         INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,list_unsubscribe,date,is_read,is_outgoing,body_state)
         VALUES (3,1,1,1,3,'Re: Quarterly plan','bob@example.test','<https://two.example.test/leave>',3,1,0,'cached'),
                (4,1,1,2,4,'Re: Quarterly plan','fixture@example.test',NULL,4,1,1,'cached');
         UPDATE threads SET message_count=3, last_message_at=4 WHERE id=1;",
    );
    list(inbox, Scope::UNIFIED_INBOX)
}

/// Opens each of `ids` in conversation `row`, in the main window and then in
/// a window of its own, and checks its reader.
fn in_both_readers(inbox: &Inbox, row: &MailMessage, ids: &[i64], check: impl Fn(&ReaderRef, i64)) {
    let main = ReaderRef::main(&inbox.app);
    for id in ids {
        show_in_main(inbox, row, *id);
        check(&main, *id);
    }
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    for id in ids {
        show_in_window(inbox, *id);
        check(&window, *id);
    }
    reader_window::close_all();
}

/// "Create rule…" is for the sender of the message open in the conversation,
/// and from the user's own message for the last one to write to them.
#[test]
fn a_rule_is_for_the_sender_of_the_message_open_in_the_conversation() {
    let (inbox, events) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    inbox.app.show().unwrap();
    mail_rules::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        ExternalUrlOpener::new(|_| Ok(())),
    );
    let rules = inbox.app.global::<MailRules>();
    in_both_readers(&inbox, &row, &[3, 1, 4], |reader, id| {
        reader.global::<MailRules>().invoke_create_from_message();
        until(&inbox, &events, || rules.get_editing());
        let condition = rules.get_conditions().row_data(0).unwrap();
        let sender = if id == 1 {
            "ann@example.test"
        } else {
            "bob@example.test"
        };
        assert_eq!(condition.value, sender, "from message {id}");
        rules.invoke_close();
        // The rule opened in Settings, and mail shows in its own view alone.
        inbox.app.invoke_close_settings();
    });
}

/// "Unsubscribe…" leaves the list of the message open in the conversation,
/// and is there for the messages that name a way to.
#[test]
fn unsubscribing_leaves_the_list_of_the_message_open_in_the_conversation() {
    let (inbox, events) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    unsubscribe::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        ExternalUrlOpener::new(|_| Ok(())),
    );
    // The reader's window attaches to it as it opens.
    in_both_readers(&inbox, &row, &[3, 1, 4], |reader, id| {
        let ui = reader.global::<Unsubscribe>();
        assert_eq!(ui.get_available(), id != 4, "for message {id}");
        if id == 4 {
            return;
        }
        ui.invoke_start();
        until(&inbox, &events, || !ui.get_stage().is_empty());
        let host = if id == 1 {
            "one.example.test"
        } else {
            "two.example.test"
        };
        assert_eq!(ui.get_host(), host, "for message {id}");
        ui.invoke_close();
    });
}

/// "Decrypt / verify OpenPGP…" reads the message open in the conversation.
/// What it says tells the messages apart: one is encrypted in a way it doesn't
/// know, and the original of the others isn't here.
#[test]
fn openpgp_reads_the_message_open_in_the_conversation() {
    let (inbox, events) = inbox_with_events();
    let row = mail_from_two_lists(&inbox);
    keep_original(&inbox, 1, UNKNOWN_ENCRYPTION);
    account_mail_preferences::register(&inbox.app, &inbox.state, inbox.runtime.handle());
    in_both_readers(&inbox, &row, &[3, 1, 4], |reader, id| {
        let ui = reader.preferences();
        until(&inbox, &events, || !ui.get_busy());
        ui.invoke_read_message();
        until(&inbox, &events, || {
            !ui.get_reader_status().starts_with("Opening")
        });
        assert!(ui.get_reader_open());
        assert_eq!(
            ui.get_reader_status()
                .contains("Unsupported encrypted MIME"),
            id == 1,
            "message {id}: {}",
            ui.get_reader_status()
        );
        ui.invoke_close_reader();
    });
}

/// An encrypted message of a version there isn't, which no tool is asked to
/// decrypt.
const UNKNOWN_ENCRYPTION: &str = "Subject: Quarterly plan\r\n\
    Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=\"b\"\r\n\r\n\
    --b\r\nContent-Type: application/pgp-encrypted\r\n\r\nVersion: 2\r\n\
    --b\r\nContent-Type: application/octet-stream\r\n\r\nnothing\r\n--b--\r\n";

/// While a conversation loads, its source and OpenPGP views are of its newest
/// message. They go once it opens on an older one, whichever comes first, and
/// stay when it opens on that one.
#[test]
fn views_asked_for_while_a_conversation_loads_go_when_it_opens_on_another_message() {
    let (inbox, events) = inbox_with_events();
    // The message the conversation opens on from Drafts has the number of the
    // conversation's row.
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (3,1,'Drafts','drafts');
         UPDATE messages SET folder_id=3, is_draft=1, is_outgoing=1 WHERE id=1;",
    );
    add_answer(&inbox);
    let answer = "Subject: Re: Quarterly plan\r\n\r\nThe answer\r\n";
    keep_original(&inbox, 1, "Subject: Quarterly plan\r\n\r\nThe draft\r\n");
    keep_original(&inbox, 5, answer);
    let handle = inbox.runtime.handle();
    message_source::install(
        &inbox.app,
        &inbox.state,
        handle,
        documents::default_provider(),
    );
    account_mail_preferences::register(&inbox.app, &inbox.state, handle);
    let main = ReaderRef::main(&inbox.app);
    let source = main.global::<MessageSource>();
    let openpgp = main.preferences();
    let ask = |reader: &ReaderRef| {
        reader.global::<MessageSource>().invoke_show();
        reader.preferences().invoke_read_message();
    };
    let answered = || !source.get_loading() && !openpgp.get_busy();
    until(&inbox, &events, answered);
    let choose = |row: &MailMessage| {
        {
            let mut state = inbox.state.borrow_mut();
            state.selected_id = Some(row.id);
            state.rendered_id = None;
            state.preview_closed = false;
        }
        render_current(&inbox.app, &inbox.state, handle).unwrap();
        assert_eq!(
            reader_host::shown_conversation_message(&inbox.state, ReaderKey::Main),
            None
        );
    };

    let row = list(&inbox, Scope::Unified(StandardMailbox::Drafts));
    assert_eq!(row.id, 1);
    choose(&row);
    ask(&main);
    until(&inbox, &events, answered);
    assert_eq!(source.get_text(), answer);
    assert!(source.get_shown() && openpgp.get_reader_open());
    open_in_main(&inbox, &row);
    assert_eq!(opened(&inbox, &main).0, 1);
    assert!(!source.get_shown() && !openpgp.get_reader_open());

    choose(&row);
    ask(&main);
    open_in_main(&inbox, &row);
    until(&inbox, &events, answered);
    assert!(!source.get_shown() && !openpgp.get_reader_open());

    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    ask(&window);
    until(&inbox, &events, || {
        reader_host::shown_conversation_message(&inbox.state, window.key()) == Some(1)
            && !window.global::<MessageSource>().get_loading()
            && !window
                .preferences()
                .get_reader_status()
                .starts_with("Opening")
    });
    assert!(!window.global::<MessageSource>().get_shown());
    assert!(!window.preferences().get_reader_open());
    reader_window::close_all();

    let row = list(&inbox, Scope::UNIFIED_INBOX);
    choose(&row);
    main.global::<MessageSource>().invoke_show();
    until(&inbox, &events, answered);
    open_in_main(&inbox, &row);
    assert_eq!(opened(&inbox, &main).0, 5);
    assert!(source.get_shown());
    assert_eq!(source.get_text(), answer);
}

/// Deleting all local data empties what the app read from the store at its
/// start as well: the rules and the blocked senders in Settings, how the
/// lists are ordered and their columns, the saved searches, and the servers
/// for AI and translation. It forgets what it kept of messages by their
/// numbers too.
#[test]
fn nothing_read_at_the_start_outlives_deleting_all_data() {
    let (inbox, events) = inbox_with_events();
    let (app, state) = (&inbox.app, &inbox.state);
    let handle = inbox.runtime.handle();
    mail_rules::install(app, state, handle, ExternalUrlOpener::new(|_| Ok(())));
    block_sender::install(app, state, handle);
    ai_features::install(app, state, handle);
    translation::install(app, state, handle);
    read_receipts::install(app, state, handle);
    let (tasks, _) = bounded_ui_channel();
    register_data_management_callbacks(
        app,
        &flectar_mail_core::config::Paths::for_tests(inbox._dir.path()),
        &documents::default_provider(),
        state,
        handle,
        &UiSender::new(tasks, UiWake::new(app.as_weak(), |_| {})),
        &Rc::new(RefCell::new(contacts::ContactDirectoryState::new(
            Vec::new(),
            true,
        ))),
        &Rc::default(),
        &Rc::default(),
        &Rc::default(),
        &Rc::new(RefCell::new(LocalCalendarState::new(
            Local::now().date_naive(),
        ))),
    );

    let core = inbox.core.file_core();
    let scope = Scope::UNIFIED_INBOX;
    inbox.runtime.block_on(async {
        let rule = core.rule_from_message(1).await.unwrap();
        let rule = flectar_mail_core::models::MailRule {
            actions: vec![flectar_mail_core::models::RuleAction::MarkRead],
            ..rule
        };
        core.save_mail_rule(rule).await.unwrap();
        core.block_sender("spam@example.test").await.unwrap();
        let ai = flectar_mail_core::models::AiSettings {
            url: "http://localhost:9/v1".into(),
            model: "a-model".into(),
            ..Default::default()
        };
        core.set_ai_settings(ai).await.unwrap();
        let translation = flectar_mail_core::models::TranslationSettings {
            service: "libretranslate".into(),
            libretranslate_url: "http://localhost:9".into(),
            ..Default::default()
        };
        core.set_translation_settings(translation).await.unwrap();
        inbox
            .core
            .save_order(scope, ListOrder::OldestFirst)
            .await
            .unwrap();
    });
    inbox.core.set_order(scope, ListOrder::OldestFirst);
    let columns = list_columns::Columns::parse("sender");
    inbox.core.set_columns(scope, columns);
    list(&inbox, scope);
    state
        .borrow_mut()
        .saved_searches
        .push(mail::SavedSearchEntry {
            id: 1,
            name: "Bob".into(),
            query: "from:bob".into(),
            profile_id: None,
            unread: 0,
        });
    mail_rules::refresh();
    block_sender::refresh();
    ai_features::core_ready();
    translation::core_ready(core.clone());
    // What it knows of messages by their numbers, which start again: a
    // translation, a switch between plain text and HTML, and the answer to a
    // request for a receipt.
    let main = ReaderRef::main(app);
    let translated = flectar_mail_core::translate::MessageTranslation {
        html: Some("<p>Hello</p>".into()),
        text: None,
        source: None,
        target: "en".into(),
        right_to_left: false,
        partial: false,
        service: "libretranslate".into(),
    };
    translation::shown(2, Ok(translated));
    main.email().set_message_id(2);
    plain_text_view::switch_shown(&main);
    let receipts = app.global::<ReadReceipts>();
    receipts.set_policy("ask".into());
    let asks = MailMessage {
        id: 2,
        html_part: true,
        receipt: Some(mail::ReceiptAsk {
            message_id: 2,
            request: flectar_mail_core::models::ReceiptRequest {
                to: Vec::new(),
                needs_confirmation: true,
            },
        }),
        ..Default::default()
    };
    read_receipts::project(&main, &asks);
    assert!(receipts.get_available());
    receipts.invoke_ignore();
    let kept = || {
        // The reset puts the policy back as well.
        receipts.set_policy("ask".into());
        read_receipts::project(&main, &asks);
        [
            app.global::<MailRules>().get_rows().row_count() > 0,
            app.global::<BlockSender>().get_addresses().row_count() > 0,
            ai_features::ready(),
            translation::ready(),
            app.get_mail_oldest_first(),
            app.global::<ListColumnsUi>().get_columns().row_count() > 0,
            !state.borrow().saved_searches.is_empty(),
            translation::shown_html(2).is_some(),
            plain_text_view::shows_plain(&asks),
            !receipts.get_available(),
        ]
    };
    until(&inbox, &events, || kept() == [true; 10]);

    app.invoke_delete_all_data();
    until(&inbox, &events, || kept() == [false; 10]);
    assert_eq!(inbox.core.order(scope), ListOrder::NewestFirst);
    assert_eq!(state.borrow().list_order, ListOrder::NewestFirst);
}

/// The tables take the width they need together, and the last one gives it
/// back unless somebody chose another one meanwhile, also in the next session.
#[test]
fn the_last_table_gives_the_lists_old_width_back() {
    use mail_scope::StandardMailbox;
    let (inbox, _events) = inbox_with_events();
    let (app, runtime) = (&inbox.app, &inbox.runtime);
    list_columns::install(app, &inbox.state, runtime.handle());
    let ui = app.global::<ListColumnsUi>();
    let saved = |width, before| {
        for _ in 0..200 {
            let settings = runtime
                .block_on(inbox.core.file_core().get_settings())
                .unwrap();
            let kept = (
                settings.workspace_list_pane_width,
                settings.list_pane_width_before_table,
            );
            if kept == (width, before) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    let go_to = |scope| {
        inbox.state.borrow_mut().scope = scope;
        list_columns::show(app, &inbox.state.borrow());
    };
    let sent = Scope::Unified(StandardMailbox::Sent);
    let width = || app.get_workspace_list_pane_width();
    app.set_workspace_list_pane_width(420.0);
    ui.invoke_show_table(true);
    ui.invoke_make_room(600.0);
    assert!(saved(600, Some(420)));
    ui.invoke_make_room(720.0);
    assert_eq!(width(), 720.0);
    assert!(saved(720, Some(420)), "the width from before them all");

    // One list of two is a table no more, and the other still is.
    go_to(sent);
    ui.invoke_show_table(true);
    ui.invoke_show_table(false);
    assert_eq!(width(), 720.0);
    go_to(Scope::UNIFIED_INBOX);
    assert!(ui.get_columns().row_count() > 0);
    ui.invoke_show_table(false);
    assert_eq!(width(), 420.0);
    assert!(saved(420, None));

    // So does giving every list the view of one without columns.
    ui.invoke_show_table(true);
    ui.invoke_make_room(720.0);
    assert!(saved(720, Some(420)));
    ui.invoke_show_everywhere();
    assert_eq!(width(), 720.0, "they are all tables");
    go_to(sent);
    ui.invoke_show_table(false);
    assert_eq!(width(), 720.0);
    ui.invoke_show_everywhere();
    assert_eq!(width(), 420.0);
    assert!(saved(420, None));

    // After a drag there is nothing to give back.
    ui.invoke_show_table(true);
    ui.set_width_before(0.0);
    app.set_workspace_list_pane_width(800.0);
    ui.invoke_show_table(false);
    assert_eq!(width(), 800.0);
}

/// Sent shows the recipients under the senders' head, and keeps the saved
/// column that names them in other lists.
#[test]
fn a_change_in_sent_keeps_the_recipients_of_other_lists() {
    let (inbox, _events) = inbox_with_events();
    let (app, state) = (&inbox.app, &inbox.state);
    list_columns::install(app, state, inbox.runtime.handle());
    let sent = Scope::Unified(mail_scope::StandardMailbox::Sent);
    let columns = list_columns::Columns::parse("sender:210,recipient:90,subject:0");
    inbox.core.set_columns(sent, columns);
    state.borrow_mut().scope = sent;
    let ui = app.global::<ListColumnsUi>();
    ui.invoke_resize("sender".into(), 150.0);
    assert_eq!(ui.get_columns().row_count(), 2);
    let kept = || inbox.core.columns(Scope::UNIFIED_INBOX).to_string();
    let saved = inbox.core.columns(sent).to_string();
    assert_eq!(saved, "sender:150,recipient:90,subject:0");
    ui.invoke_show_everywhere();
    assert_eq!(kept(), saved);
}

/// The date's column keeps the room of the longest date there can be in its
/// list, on the clock that is chosen.
#[test]
fn a_table_knows_the_longest_dates_of_its_list() {
    let (inbox, _events) = inbox_with_events();
    let (app, state) = (&inbox.app, &inbox.state);
    let ui = app.global::<ListColumnsUi>();
    let longest = |scope| {
        let columns = list_columns::Columns::parse("subject:0,date:120");
        inbox.core.set_columns(scope, columns);
        state.borrow_mut().scope = scope;
        list_columns::show(app, &state.borrow());
        ui.get_longest_dates().to_string()
    };
    let shows = |texts: &str, text: &str| texts.lines().any(|line| line == text);
    app.set_time_format("24h".into());
    crate::date_format::reload(app);
    let received = longest(Scope::UNIFIED_INBOX);
    assert!(shows(&received, "Sep 88, 8888"), "{received}");
    let snoozed = longest(Scope::Snoozed);
    assert!(!shows(&snoozed, "Sep 88, 8888"), "{snoozed}");
    assert!(snoozed.contains("Sep 88, 8888"), "with a time: {snoozed}");
    longest(Scope::UNIFIED_INBOX);
    app.set_time_format("12h".into());
    crate::date_format::reload(app);
    refresh_message_dates(app, state, inbox.runtime.handle());
    let received = ui.get_longest_dates();
    assert!(shows(&received, "88:88 PM"), "{received}");
}

/// Columns that can't be saved are gone in the next session, so it says so.
#[test]
fn a_list_says_that_its_columns_were_not_saved() {
    let (inbox, events) = inbox_with_events();
    let (app, state) = (&inbox.app, &inbox.state);
    crate::undo::install(
        app,
        state,
        inbox.runtime.handle(),
        ExternalUrlOpener::default(),
    );
    list_columns::install(app, state, inbox.runtime.handle());
    state.borrow_mut().scope = Scope::Folder(404);
    app.global::<ListColumnsUi>().invoke_show_table(true);
    let notice = app.global::<Notice>();
    until(&inbox, &events, || notice.get_shown());
    assert_eq!(
        notice.get_message().key,
        "Could not save the columns of this list: {}"
    );
}

/// `reader` tells of each draft in conversation 1 when that one goes out, and
/// its buttons act on the draft it shows. `show` opens a message there.
fn each_draft_has_its_own_send(
    inbox: &Inbox,
    events: &mpsc::Receiver<Event>,
    reader: &ReaderRef,
    show: &dyn Fn(i64),
) {
    let (core, runtime) = (&inbox.core, &inbox.runtime);
    let accounts = runtime.block_on(core.file_core().list_accounts()).unwrap();
    inbox.state.borrow_mut().connected_accounts = accounts;
    let composers = crate::composer::install(
        &inbox.app,
        &inbox.state,
        runtime.handle(),
        documents::default_provider(),
        inbox._dir.path().into(),
        false,
    );
    let buttons = reader.global::<SendLaterUi>();
    let shown = |id| {
        show(id);
        assert_eq!(
            reader_host::shown_conversation_message(&inbox.state, reader.key()),
            Some(id)
        );
        (
            buttons.get_open_send_time().to_string(),
            reader.ui().get_selected_is_draft(),
        )
    };
    let time = |at| mail_view_model::upcoming_time(at, &Local::now());
    // Each scheduled draft, and when it goes out.
    let sends = || {
        let sends = runtime
            .block_on(core.file_core().scheduled_sends())
            .unwrap();
        let mut sends = sends
            .iter()
            .map(|send| (send.draft_id, send.send_at))
            .collect::<Vec<_>>();
        sends.sort_unstable();
        sends
    };
    // The drafts whose send is due.
    let due = || {
        runtime
            .block_on(core.file_core().db.read(|conn| {
                let mut due = conn.prepare(
                    "SELECT message_id FROM pending_actions
                     WHERE kind='send' AND state='pending' AND not_before <= ?1",
                )?;
                Ok(due
                    .query_map([Local::now().timestamp_millis()], |row| {
                        row.get::<_, i64>(0)
                    })?
                    .collect::<Result<Vec<_>, _>>()?)
            }))
            .unwrap()
    };
    let changed = || until(inbox, events, || !inbox.state.borrow().changing_send);
    // Picks another time for the shown draft: at noon, `days` from now.
    let change_time = |days: i64| {
        let at = (Local::now().date_naive() + ChronoDuration::days(days))
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let when = reader.global::<WhenUi>();
        buttons.invoke_change_time();
        assert!(when.get_open());
        when.invoke_choose_custom(at.format("%Y-%m-%d").to_string().into(), 12 * 60);
        changed();
        Local.from_local_datetime(&at).unwrap().timestamp_millis()
    };
    let plain = || (String::new(), true);

    // Only the older draft is scheduled. The newer one shows no time, and
    // nothing done there reaches the older one.
    let first = schedule(inbox, 3, 3);
    assert_eq!(shown(4), plain());
    buttons.invoke_send_now();
    changed();
    assert_eq!((sends(), due()), (vec![(3, first)], vec![]));
    assert_eq!(shown(1), (String::new(), false));
    assert_eq!(shown(3), (time(first), true));
    let first = change_time(5);
    assert_eq!(sends(), [(3, first)]);

    // The newer one goes out first. Each has its own time, and its own
    // actions.
    let second = schedule(inbox, 4, 2);
    assert_eq!(shown(4), (time(second), true));
    assert_eq!(shown(3), (time(first), true));
    let first = change_time(6);
    assert_eq!(sends(), [(3, first), (4, second)]);
    assert_eq!(shown(3), (time(first), true));
    buttons.invoke_send_now();
    changed();
    assert_eq!(due(), [3]);
    // Cancel send opens the draft it cancels, as Continue editing does.
    show(3);
    buttons.invoke_cancel();
    changed();
    assert_eq!(sends(), [(4, second)]);
    assert!(composers.edits_draft(3) && !composers.edits_draft(4));
    assert_eq!(shown(3), plain());
    assert_eq!(shown(4), (time(second), true));
}

#[test]
fn each_draft_in_a_conversations_window_has_its_own_send() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let reader = reader_window::host(1).unwrap().upgrade().unwrap();
    each_draft_has_its_own_send(&inbox, &events, &reader, &|id| show_in_window(&inbox, id));
    reader_window::close_all();
}

#[test]
fn each_draft_in_the_scheduled_view_has_its_own_send() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    schedule(&inbox, 3, 3);
    let row = list(&inbox, Scope::Scheduled);
    let reader = ReaderRef::main(&inbox.app);
    let _picker = when_picker::attach_reader(&reader, &inbox.state, inbox.runtime.handle());
    each_draft_has_its_own_send(&inbox, &events, &reader, &|id| {
        settle(&inbox.app, &inbox.runtime, &inbox.state);
        show_in_main(&inbox, &row, id);
    });
}

/// A conversation opened from Drafts has only its drafts to edit.
#[test]
fn mail_beside_a_draft_opens_as_mail() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    let row = list(&inbox, Scope::Unified(StandardMailbox::Drafts));
    assert!(row.opens_as_draft());
    let loaded = inbox
        .runtime
        .block_on(inbox.core.load_conversation(&row, None))
        .unwrap();
    let drafts = loaded
        .messages
        .iter()
        .map(|message| (message.id, message.opens_as_draft()))
        .collect::<Vec<_>>();
    assert_eq!(drafts, [(1, false), (3, true), (4, true)]);
}

/// Someone's answer in conversation 1, newer than its drafts, which a search
/// for its subject finds.
fn add_answer(inbox: &Inbox) {
    write(
        inbox,
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (5,1,1,1,5,'Re: Quarterly plan','sender@example.test',5,1,'cached');
         UPDATE threads SET message_count=message_count+1, last_message_at=5 WHERE id=1;",
    );
    index(inbox, 5);
}

/// Lets a search find message `id`.
fn index(inbox: &Inbox, id: i64) {
    inbox
        .runtime
        .block_on(
            inbox
                .core
                .file_core()
                .db
                .write(move |conn| flectar_mail_core::db::repo::search::index_message(conn, id)),
        )
        .unwrap();
}

/// Opens `row` in the main window, as a click on it does, and lets it load.
fn open_in_main(inbox: &Inbox, row: &MailMessage) {
    let render = || render_current(&inbox.app, &inbox.state, inbox.runtime.handle()).unwrap();
    {
        let mut state = inbox.state.borrow_mut();
        state.selected_id = Some(row.id);
        state.preview_closed = false;
    }
    render();
    if inbox.state.borrow().conversation_owner_id == Some(row.id) {
        return;
    }
    let loaded = inbox
        .runtime
        .block_on(inbox.core.load_conversation(row, None))
        .unwrap();
    mail_view_model::conversation_loaded(&mut inbox.state.borrow_mut(), row.id, loaded);
    render();
}

/// The message a reader shows, whether that is a draft to edit, and when it
/// goes out.
fn opened(inbox: &Inbox, reader: &ReaderRef) -> (i64, bool, String) {
    let id = reader_host::shown_conversation_message(&inbox.state, reader.key());
    let send = reader.global::<SendLaterUi>().get_open_send_time();
    (
        id.unwrap(),
        reader.ui().get_selected_is_draft(),
        send.to_string(),
    )
}

/// What conversation 1 opens on from `scope`: in the main window, which
/// showed it from another list before, there again once it was read ahead,
/// and in a window of its own.
fn opened_from(inbox: &Inbox, scope: Scope) -> [(i64, bool, String); 3] {
    let row = list(inbox, scope);
    let main = ReaderRef::main(&inbox.app);
    open_in_main(inbox, &row);
    let loaded = opened(inbox, &main);

    let ahead = inbox
        .runtime
        .block_on(inbox.core.load_stored_conversation(&row, Duration::ZERO))
        .unwrap()
        .unwrap();
    crate::body_prefetch::put(&row, ahead);
    inbox.state.borrow_mut().rendered_id = None;
    render_current(&inbox.app, &inbox.state, inbox.runtime.handle()).unwrap();
    let read_ahead = opened(inbox, &main);

    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let key = (1..10)
        .find(|id| reader_window::host(*id).is_some())
        .unwrap();
    reader_window::load_now(key, &inbox.runtime);
    let window = reader_window::host(key).unwrap().upgrade().unwrap();
    let own_window = opened(inbox, &window);
    reader_window::close_all();
    [loaded, read_ahead, own_window]
}

/// A conversation opens on the message its list is about, also when someone
/// has answered since: on its draft from Drafts, elsewhere on its newest mail.
#[test]
fn a_conversation_from_drafts_opens_on_its_draft() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(&inbox, "DELETE FROM messages WHERE id=4");
    add_answer(&inbox);
    let last = (5, false, String::new());
    let draft = (3, true, String::new());
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    assert_eq!(
        opened_from(&inbox, Scope::UNIFIED_INBOX),
        [last.clone(), last.clone(), last.clone()]
    );
    assert_eq!(
        opened_from(&inbox, drafts),
        [draft.clone(), draft.clone(), draft.clone()]
    );
    assert_eq!(
        opened_from(&inbox, Scope::UNIFIED_INBOX),
        [last.clone(), last.clone(), last.clone()]
    );

    // A search made in Drafts looks there, unless it says otherwise.
    index(&inbox, 3);
    let search = |query: &str| inbox.state.borrow_mut().query = query.into();
    search("first");
    assert_eq!(
        opened_from(&inbox, drafts),
        [draft.clone(), draft.clone(), draft]
    );
    let target = |scope| MailTarget::of(&list(&inbox, scope)).unwrap();
    assert_eq!(target(drafts), MailTarget::Drafts(1));
    search("in:drafts first");
    assert_eq!(target(Scope::UNIFIED_INBOX), MailTarget::Drafts(1));
    search("in:anywhere quarterly");
    assert_eq!(
        opened_from(&inbox, drafts),
        [last.clone(), last.clone(), last.clone()]
    );
    assert_eq!(target(drafts), MailTarget::Thread(1));
    search("");

    // What was read ahead for one list isn't opened from another.
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let ahead = inbox
        .runtime
        .block_on(inbox.core.load_stored_conversation(&row, Duration::ZERO))
        .unwrap()
        .unwrap();
    let row = list(&inbox, drafts);
    let mut from_inbox = row.clone();
    from_inbox.label = "MAIL".into();
    crate::body_prefetch::put(&from_inbox, ahead);
    assert!(crate::body_prefetch::take(&row).is_none());

    // A message that was asked for opens, as the one a tab had open.
    {
        let mut state = inbox.state.borrow_mut();
        state.rendered_id = None;
        state.restore_thread_message = Some((row.id, 5));
    }
    open_in_main(&inbox, &row);
    assert_eq!(opened(&inbox, &ReaderRef::main(&inbox.app)), last);
}

/// The list of another mailbox takes the place of the one before in one step,
/// with the same conversation selected. It opens anew on the other message.
#[test]
fn the_open_conversation_follows_the_mailbox_it_is_shown_from() {
    let (inbox, _events) = inbox_with_events();
    add_two_drafts(&inbox);
    write(&inbox, "DELETE FROM messages WHERE id=4");
    add_answer(&inbox);
    inbox
        .state
        .borrow_mut()
        .mail_work
        .as_mut()
        .unwrap()
        .one_step = Duration::from_secs(20);
    // The message is beside the list, which is read along with it.
    inbox.app.global::<TabsUi>().set_compact(false);
    let main = ReaderRef::main(&inbox.app);
    for (scope, shown) in [
        (Scope::UNIFIED_INBOX, 5),
        (Scope::Unified(StandardMailbox::Drafts), 3),
        (Scope::UNIFIED_INBOX, 5),
    ] {
        let handle = inbox.runtime.handle();
        mail_view_model::choose_mailbox(&inbox.app, &inbox.state, handle, scope).unwrap();
        let row = inbox.state.borrow().messages[0].clone();
        assert_eq!(row.thread_id, Some(1));
        assert_eq!(inbox.state.borrow().rendered_id, Some(row.id));
        // It shows in the same step, not its row's preview first.
        assert_eq!(inbox.state.borrow().conversation_owner_id, Some(row.id));
        open_in_main(&inbox, &row);
        assert_eq!(opened(&inbox, &main).0, shown);
    }

    // So it does when a search begun in Drafts finds it elsewhere, and once
    // that is over. One that finds nothing in Drafts leaves the reader empty.
    list(&inbox, Scope::Unified(StandardMailbox::Drafts));
    for (query, shown) in [
        ("", Some(3)),
        ("quarterly", None),
        ("", Some(3)),
        ("in:anywhere quarterly", Some(5)),
        ("", Some(3)),
    ] {
        inbox.state.borrow_mut().query = query.into();
        mail_view_model::search(&inbox.app, &inbox.state, inbox.runtime.handle()).unwrap();
        settle(&inbox.app, &inbox.runtime, &inbox.state);
        let Some(shown) = shown else {
            let state = inbox.state.borrow();
            assert!(state.messages.is_empty() && state.conversation_messages.is_empty());
            assert_eq!((state.rendered_id, state.selected_id), (None, None));
            assert!(!main.ui().get_selected_is_draft());
            assert_eq!(
                main.ui().get_selected_subject(),
                "No conversations match this search"
            );
            continue;
        };
        let row = inbox.state.borrow().messages[0].clone();
        assert_eq!(row.thread_id, Some(1));
        open_in_main(&inbox, &row);
        assert_eq!(opened(&inbox, &main).0, shown);
    }
}

/// A reply that hasn't been sent leaves its conversation to the mail beside it
/// in every list but Drafts, so that this can be archived, starred or answered.
#[test]
fn an_unsent_reply_leaves_its_conversation_to_the_mail() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "UPDATE messages SET is_starred=1 WHERE thread_id=1;
         UPDATE threads SET starred_count=3 WHERE id=1;
         INSERT INTO labels (id,name,color,keyword,position,is_auto,scope,owner_account_id,origin)
         VALUES (7,'Work','#000000','work',0,0,'account',1,'user');
         INSERT INTO message_labels (message_id,label_id) VALUES (1,7);",
    );
    index(&inbox, 1);
    let mail = (1, false, String::new());
    let draft = (4, true, String::new());
    let everywhere = |shown: &(i64, bool, String)| [shown.clone(), shown.clone(), shown.clone()];
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    for scope in [
        Scope::UNIFIED_INBOX,
        Scope::Folder(1),
        Scope::Unified(StandardMailbox::Starred),
        Scope::Label {
            kind: mail_scope::LabelKind::Account,
            id: 7,
        },
    ] {
        let list = scope.to_string();
        assert_eq!(opened_from(&inbox, scope), everywhere(&mail), "{list}");
    }
    assert_eq!(opened_from(&inbox, drafts), everywhere(&draft));
    inbox.state.borrow_mut().query = "in:anywhere quarterly".into();
    assert_eq!(opened_from(&inbox, drafts), everywhere(&mail));
    inbox.state.borrow_mut().query = String::new();

    // So does Reply while the conversation still loads.
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let source = inbox
        .runtime
        .block_on(inbox.core.load_compose_source(&row, None))
        .unwrap()
        .source;
    assert_eq!(source.message_id, 1);
}

/// The cards of a conversation's drafts say so, but for one that is on its way
/// out or scheduled.
#[test]
fn a_draft_that_goes_out_is_no_longer_marked() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let marked = || {
        let loaded = inbox
            .runtime
            .block_on(inbox.core.load_conversation(&row, None))
            .unwrap();
        loaded
            .messages
            .iter()
            .filter(|message| message.is_unsent_draft())
            .map(|message| message.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(marked(), [3, 4]);
    let send = flectar_mail_core::models::QueueSendArgs {
        draft_id: 4,
        send_at: None,
        remind_at: None,
    };
    inbox
        .runtime
        .block_on(inbox.core.file_core().queue_send(send))
        .unwrap();
    assert_eq!(marked(), [3]);
    // One that is tried again by itself is a draft until it is out.
    write(
        &inbox,
        "UPDATE pending_actions SET last_error='no answer', attempts=1 WHERE message_id=4",
    );
    assert_eq!(marked(), [3, 4]);
    write(
        &inbox,
        "UPDATE pending_actions SET state='failed' WHERE message_id=4",
    );
    assert_eq!(marked(), [3, 4]);
    write(
        &inbox,
        "UPDATE pending_actions SET state='pending', last_error=NULL WHERE message_id=4",
    );
    schedule(&inbox, 3, 2);
    assert_eq!(marked(), [0; 0]);
}

/// Every reader offers Continue editing beside mail whose conversation has a
/// draft in Drafts, but not on the draft itself, nor for one that is
/// scheduled or was thrown away.
#[test]
fn continue_editing_is_offered_beside_a_draft_that_can_be_edited() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (4,1,'Trash','trash')",
    );
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let offered = |id| {
        show_in_main(&inbox, &row, id);
        show_in_window(&inbox, id);
        let main = ReaderRef::main(&inbox.app).ui().get_draft_beside();
        let own = reader_window::host(1).unwrap().upgrade().unwrap();
        assert_eq!(own.ui().get_draft_beside(), main);
        main
    };
    assert!(offered(1));
    assert!(!offered(3) && !offered(4));
    assert!(offered(1));
    let newest = || reader_host::draft_beside(&inbox.state, ReaderKey::Main);
    assert_eq!(newest(), Some(4));

    write(&inbox, "UPDATE messages SET folder_id=4 WHERE id=4");
    assert!(offered(1));
    assert_eq!(newest(), Some(3));
    schedule(&inbox, 3, 2);
    assert!(!offered(1));
}

/// Trash opens a conversation on the draft that was thrown away, as that is
/// what it lists there. Elsewhere the mail opens.
#[test]
fn a_draft_thrown_away_opens_from_trash_alone() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (4,1,'Trash','trash');
         UPDATE messages SET folder_id=4 WHERE id=4;",
    );
    let trash = Scope::Unified(StandardMailbox::Trash);
    let thrown_away = (4, true, String::new());
    let mail = (1, false, String::new());
    assert_eq!(
        opened_from(&inbox, trash),
        [thrown_away.clone(), thrown_away.clone(), thrown_away]
    );
    assert_eq!(
        opened_from(&inbox, Scope::UNIFIED_INBOX),
        [mail.clone(), mail.clone(), mail]
    );

    // What was read ahead for Trash isn't opened from the Inbox.
    let row = list(&inbox, trash);
    let ahead = inbox
        .runtime
        .block_on(inbox.core.load_stored_conversation(&row, Duration::ZERO))
        .unwrap()
        .unwrap();
    crate::body_prefetch::put(&row, ahead);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    assert!(crate::body_prefetch::take(&row).is_none());
}

/// Delete in a window of its own is for what it is in the main window: from
/// Trash the part of the conversation in there, and elsewhere the rest.
#[test]
fn delete_in_a_window_is_for_what_its_list_shows() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    add_answer(&inbox);
    add_trash_and_undo(&inbox);
    write(&inbox, "UPDATE messages SET folder_id=4 WHERE id=5");
    let for_good = |reader: &ReaderRef| {
        let limits = reader.global::<MailLimitsUi>().get_selected();
        limits.deletes_for_good
    };
    for (scope, expected) in [
        (Scope::UNIFIED_INBOX, false),
        (Scope::Unified(StandardMailbox::Trash), true),
    ] {
        let row = list(&inbox, scope);
        open_in_main(&inbox, &row);
        assert_eq!(for_good(&ReaderRef::main(&inbox.app)), expected);
        reader_window::close_all();
        inbox.app.global::<ReaderWindows>().invoke_open(row.id);
        let key = (1..10)
            .find(|id| reader_window::host(*id).is_some())
            .unwrap();
        reader_window::load_now(key, &inbox.runtime);
        let own = reader_window::host(key).unwrap().upgrade().unwrap();
        assert_eq!(for_good(&own), expected, "in a window of its own");
        if expected {
            window(key).invoke_message_action("delete_permanently".into());
        }
    }
    let deleted = || {
        inbox
            .runtime
            .block_on(inbox.core.file_core().db.read(|conn| {
                let mut deleted = conn.prepare(
                    "SELECT message_id FROM pending_actions WHERE kind = 'delete_permanently'",
                )?;
                Ok(deleted
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<Result<Vec<_>, _>>()?)
            }))
            .unwrap()
    };
    until(&inbox, &events, || !deleted().is_empty());
    assert_eq!(deleted(), [5]);
}

/// A conversation of drafts alone has nothing else to open on.
#[test]
fn a_conversation_of_drafts_alone_opens_on_the_newest() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "DELETE FROM messages WHERE id=1;
         UPDATE messages SET is_starred=1 WHERE thread_id=1;
         UPDATE threads SET message_count=2, starred_count=2 WHERE id=1;",
    );
    let newest = (4, true, String::new());
    assert_eq!(
        opened_from(&inbox, Scope::Unified(StandardMailbox::Starred)),
        [newest.clone(), newest.clone(), newest]
    );
}

/// A scheduled reply opens as before, with when it goes out.
#[test]
fn a_scheduled_reply_opens_from_the_inbox() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    let at = schedule(&inbox, 3, 2);
    let scheduled = (3, true, mail_view_model::upcoming_time(at, &Local::now()));
    assert_eq!(
        opened_from(&inbox, Scope::UNIFIED_INBOX),
        [scheduled.clone(), scheduled.clone(), scheduled]
    );
}

/// A reply sent at once that may have gone out opens as before too, so that it
/// says so before someone answers twice. Its card isn't marked as a draft, and
/// Reply answers the mail.
#[test]
fn a_reply_that_may_be_out_opens_from_the_inbox() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO pending_actions (id,account_id,kind,message_id,payload,state,created_at)
         VALUES (21,1,'send',3,'{\"uncertain\":true}','failed',1)",
    );
    let uncertain = (3, true, String::new());
    assert_eq!(
        opened_from(&inbox, Scope::UNIFIED_INBOX),
        [uncertain.clone(), uncertain.clone(), uncertain]
    );
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let load = inbox.core.load_conversation(&row, None);
    let messages = inbox.runtime.block_on(load).unwrap().messages;
    let marked = messages.iter().filter(|message| message.is_unsent_draft());
    assert!(marked.map(|message| message.id).eq([4]));
    let source = inbox.core.load_compose_source(&row, None);
    let source = inbox.runtime.block_on(source).unwrap().source;
    assert_eq!(source.message_id, 1);

    // Thrown away, it leaves the conversation to the mail.
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (4,1,'Trash','trash');
         UPDATE messages SET folder_id=4 WHERE id=3;",
    );
    let mail = (1, false, String::new());
    assert_eq!(
        opened_from(&inbox, Scope::UNIFIED_INBOX),
        [mail.clone(), mail.clone(), mail]
    );
}

/// Drafts goes on to the draft that is left once the one it shows is sent, but
/// stays on other mail the user opened there.
#[test]
fn drafts_shows_the_next_draft_once_one_is_sent() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    let main = ReaderRef::main(&inbox.app);
    let row = list(&inbox, drafts);
    open_in_main(&inbox, &row);
    assert_eq!(opened(&inbox, &main), (4, true, String::new()));

    // The reader reads the conversation again with the message it shows.
    let reload = |id| {
        let loaded = inbox
            .runtime
            .block_on(inbox.core.load_conversation(&row, Some(id)))
            .unwrap();
        mail_view_model::conversation_loaded(&mut inbox.state.borrow_mut(), row.id, loaded);
        render_current(&inbox.app, &inbox.state, inbox.runtime.handle()).unwrap();
        opened(&inbox, &main)
    };
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (4,1,'Sent','sent');
         UPDATE messages SET is_draft=0, folder_id=4 WHERE id=4;",
    );
    assert_eq!(reload(4), (3, true, String::new()));

    show_in_main(&inbox, &row, 1);
    assert_eq!(reload(1), (1, false, String::new()));
}

/// A window from Drafts goes on to the next draft as the main window does.
/// Once none is left it stands for the conversation's other mail.
#[test]
fn a_window_from_drafts_goes_on_with_what_is_left() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (4,1,'Sent','sent')",
    );
    let row = list(&inbox, Scope::Unified(StandardMailbox::Drafts));
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    reader_window::load_now(1, &inbox.runtime);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    assert_eq!(opened(&inbox, &window), (4, true, String::new()));

    write(
        &inbox,
        "UPDATE messages SET is_draft=0, folder_id=4 WHERE id=4",
    );
    reader_window::load_now(1, &inbox.runtime);
    assert_eq!(opened(&inbox, &window), (3, true, String::new()));
    let own = reader_window::row(1).unwrap();
    assert_eq!(MailTarget::of(&own), Some(MailTarget::Drafts(1)));
    assert!(!own.rights.archive);
    assert_eq!(own.archives(), None);

    write(
        &inbox,
        "UPDATE messages SET is_draft=0, folder_id=4 WHERE id=3",
    );
    reader_window::load_now(1, &inbox.runtime);
    assert_eq!(opened(&inbox, &window), (3, false, String::new()));
    let own = reader_window::row(1).unwrap();
    assert_eq!(MailTarget::of(&own), Some(MailTarget::Thread(1)));
    assert!(own.rights.archive);
    assert_eq!(own.archives(), Some(ArchiveFrom::Wherever));
}

/// A draft in Trash is newer than the one in Drafts, which opens there all
/// the same, as it is the one that Delete takes.
#[test]
fn drafts_opens_on_a_draft_that_is_there() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (4,1,'Trash','trash');
         UPDATE messages SET folder_id=4 WHERE id=4;",
    );
    let there = (3, true, String::new());
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    let everywhere = [there.clone(), there.clone(), there];
    assert_eq!(opened_from(&inbox, drafts), everywhere);

    // Gmail keeps the label Drafts on a draft in Trash.
    write(
        &inbox,
        "UPDATE accounts SET mail_protocol='gmail', provider='gmail';
         INSERT INTO message_folders (message_id,folder_id) VALUES (4,3), (4,4);",
    );
    assert_eq!(opened_from(&inbox, drafts), everywhere);
}

/// Another folder, or a label, can be named "Drafts" too. Its rows are the
/// conversations they are anywhere else.
#[test]
fn a_folder_or_a_label_named_drafts_lists_conversations() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,delimiter) VALUES (5,1,'Projects/Drafts','/');
         UPDATE messages SET folder_id=5 WHERE id=1;
         INSERT INTO labels (id,name,color,keyword,position,is_auto,scope,owner_account_id,origin)
         VALUES (7,'Drafts','#000000','drafts',0,0,'account',1,'user');
         INSERT INTO message_labels (message_id,label_id) VALUES (1,7);",
    );
    for scope in [
        Scope::Folder(5),
        Scope::Label {
            kind: mail_scope::LabelKind::Account,
            id: 7,
        },
    ] {
        let row = list(&inbox, scope);
        assert_eq!(row.folder, "Drafts");
        assert_eq!(MailTarget::of(&row), Some(MailTarget::Thread(1)));
        assert!(row.rights.archive && !row.in_drafts);
        assert!(!row.is_unsent(), "its people can be saved as contacts");
    }
    assert!(list(&inbox, Scope::Unified(StandardMailbox::Drafts)).is_unsent());
}

/// Drafts offers neither Archive nor Spam nor a copy, and in Gmail no other
/// folder. The keys for them do nothing there.
#[test]
fn drafts_offers_only_where_a_draft_can_go() {
    use crate::mail_drop_tests::mailbox;
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role)
         VALUES (4,1,'Archive','archive'), (5,1,'Trash','trash'), (6,1,'Spam','spam')",
    );
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    let row = list(&inbox, drafts);
    let limits = crate::mail_limits::of(&row);
    assert!(limits.no_archive && limits.no_spam && limits.no_copying);
    assert!(!limits.no_moving && !limits.no_trash && !limits.no_starring);
    // A folder that other mail could be copied to.
    let mut elsewhere = mailbox(Scope::Folder(30), 30, "Travel");
    elsewhere.account_id = 2;
    inbox.state.borrow_mut().mailboxes = vec![elsewhere];
    let handle = inbox.runtime.handle();
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    for action in ["archive", "spam"] {
        perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, action, false).unwrap();
        window(1).invoke_message_action(action.into());
        assert!(reader_window::row(1).is_some());
    }
    let reader = window(1);
    let picker = reader.global::<MovePickerUi>();
    picker.invoke_request("copy".into(), "open".into(), -1);
    assert!(!picker.get_open());
    assert!(!inbox.app.global::<Notice>().get_shown());
    assert_eq!(list(&inbox, drafts).id, row.id);
    // Its received mail can be copied, from the lists that show it.
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    assert!(!crate::mail_limits::of(&row).no_copying);

    write(
        &inbox,
        "UPDATE accounts SET mail_protocol='gmail', provider='gmail'",
    );
    let row = list(&inbox, drafts);
    let limits = crate::mail_limits::of(&row);
    assert!(limits.no_moving && !limits.no_trash);
    assert!(row.drafts_lack("move") && !row.drafts_lack("trash"));
}

/// A draft in Drafts has no archive or spam in any other list either, on a
/// row of its own or of a conversation it is alone in. One in a folder of the
/// user's own is mail like any other there.
#[test]
fn a_draft_offers_neither_archive_nor_spam_in_any_list() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role)
         VALUES (4,1,'Archive','archive'), (5,1,'Projects',NULL), (6,1,'Spam','spam');
         DELETE FROM messages WHERE id IN (1,4);
         UPDATE messages SET is_starred=1 WHERE id=3;
         UPDATE threads SET message_count=1, starred_count=1 WHERE id=1;",
    );
    let starred = Scope::Unified(StandardMailbox::Starred);
    for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
        inbox.core.set_grouping(grouping);
        inbox.state.borrow_mut().grouping = grouping;
        write(&inbox, "UPDATE messages SET folder_id=3 WHERE id=3");
        let row = list(&inbox, starred);
        assert!(!row.in_drafts);
        let limits = crate::mail_limits::of(&row);
        assert!(limits.no_archive && limits.no_spam, "{grouping:?}");
        assert!(!limits.no_moving && !limits.no_trash && !limits.no_starring);
        for action in ["archive", "spam"] {
            let handle = inbox.runtime.handle();
            perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, action, false)
                .unwrap();
        }
        assert!(!inbox.app.global::<Notice>().get_shown());

        let moved = inbox.runtime.block_on(inbox.core.perform_on_each(
            ActionKind::Move,
            vec![MailTarget::of(&row).unwrap()],
            Some(ActionParams {
                target_folder_id: Some(5),
                ..ActionParams::default()
            }),
        ));
        let [Ok(Acted::Done { action_ids, .. })] = &moved[..] else {
            panic!("the draft moves: {moved:?}");
        };
        assert_eq!(action_ids.len(), 1, "{grouping:?}");
        let row = list(&inbox, starred);
        assert_eq!(row.rights, RowRights::ALL);
        assert_eq!(row.archives(), Some(ArchiveFrom::Wherever));
    }
}

/// A window shows its conversation wherever that went since it was opened, so
/// it moves from there, without the reply in Sent.
#[test]
fn a_window_moves_its_conversation_from_where_it_went() {
    use crate::mail_drop_tests::mailbox;
    let inbox = inbox();
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role)
         VALUES (4,1,'Archive','archive'), (5,1,'Projects',NULL), (6,1,'Sent','sent'),
                (7,1,'Receipts',NULL);
         UPDATE messages SET folder_id=5 WHERE id=1;
         INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (3,1,1,6,3,'Re: Quarterly plan','fixture@example.test',3,1,'cached');
         UPDATE threads SET message_count=2 WHERE id=1;",
    );
    let projects = Scope::Folder(5);
    inbox.state.borrow_mut().mailboxes = vec![
        mailbox(projects, 5, "Projects"),
        mailbox(Scope::Folder(7), 7, "Receipts"),
    ];
    let row = list(&inbox, projects);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    write(&inbox, "UPDATE messages SET folder_id=4 WHERE id=1");

    let reader = window(1);
    let picker = reader.global::<MovePickerUi>();
    picker.invoke_request("move".into(), "open".into(), -1);
    assert!(picker.get_open());
    let find = |label: &str| {
        let rows = picker.get_rows();
        rows.iter().find(|row| row.key >= 0 && row.label == label)
    };
    // It left Projects, so it can go back there too.
    assert!(find("Projects").is_some());
    picker.invoke_choose(find("Receipts").unwrap().key);
    let homes = || {
        let sql = "SELECT group_concat(folder_id) FROM
                   (SELECT folder_id FROM messages WHERE thread_id=1 ORDER BY id)";
        let db = &inbox.core.file_core().db;
        let read = db.read(move |conn| Ok(conn.query_row(sql, [], |row| row.get::<_, String>(0))?));
        inbox.runtime.block_on(read).unwrap()
    };
    for _ in 0..400 {
        if homes() != "4,6" {
            break;
        }
        inbox
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
    }
    assert_eq!(homes(), "7,6");
}

/// A saved search opens from the Inbox, so one that began in Drafts names it.
#[test]
fn a_search_saved_in_drafts_looks_there_again() {
    let inbox = inbox();
    crate::saved_searches::install(&inbox.app, &inbox.state, inbox.runtime.handle());
    let ui = inbox.app.global::<SavedSearchUi>();
    let saved = |scope, query: &str| {
        inbox.state.borrow_mut().scope = scope;
        inbox.state.borrow_mut().query = query.into();
        ui.invoke_start_save();
        (ui.get_name().to_string(), ui.get_query().to_string())
    };
    let pair = |name: &str, query: &str| (name.to_owned(), query.to_owned());
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    assert_eq!(saved(drafts, "plan"), pair("plan", "in:drafts (plan)"));
    assert_eq!(
        saved(drafts, "in:anywhere plan"),
        pair("in:anywhere plan", "in:anywhere plan")
    );
    assert_eq!(saved(Scope::UNIFIED_INBOX, "plan"), pair("plan", "plan"));
}

/// Delete in Drafts takes the drafts of a conversation and leaves the mail
/// they answer, from the list and from a window of its own. Undo brings back
/// what went.
#[test]
fn delete_in_drafts_leaves_the_mail_a_draft_answers() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    add_trash_and_undo(&inbox);
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    let notice = inbox.app.global::<Notice>();
    let undone = || {
        until(&inbox, &events, || {
            notice.get_shown() && notice.get_action() == "undo"
        });
        let message = notice.get_message();
        assert_eq!(message.key, "{} messages moved to Trash.");
        assert_eq!(message.argument, "2");
        assert_eq!(homes(&inbox), [1, 4, 4]);
        notice.invoke_act();
        until(&inbox, &events, || homes(&inbox) == [1, 3, 3]);
        until(&inbox, &events, || !notice.get_shown());
    };

    let row = list(&inbox, drafts);
    let handle = inbox.runtime.handle();
    perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, "trash", false).unwrap();
    undone();

    // The window stays with Drafts while the main window shows the Inbox.
    let row = list(&inbox, drafts);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let inbox_row = list(&inbox, Scope::UNIFIED_INBOX);
    assert_eq!(MailTarget::of(&inbox_row), Some(MailTarget::Thread(1)));
    reader_window::list_changed();
    let own = reader_window::row(1).unwrap();
    assert_eq!(MailTarget::of(&own), Some(MailTarget::Drafts(1)));
    window(1).invoke_message_action("trash".into());
    undone();
}

/// Delete in Scheduled takes the scheduled message of a conversation, after
/// the question for one message, and leaves the mail and the drafts beside it,
/// from the list and from a window of its own. Undo brings it back.
#[test]
fn delete_in_scheduled_leaves_the_rest_of_the_conversation() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    add_trash_and_undo(&inbox);
    let notice = inbox.app.global::<Notice>();
    let deleted = || {
        until(&inbox, &events, || inbox.app.get_send_trash_open());
        assert_eq!(inbox.app.get_send_trash_kind(), "message");
        assert_eq!(homes(&inbox), [1, 3, 3]);
        inbox.app.set_send_trash_open(false);
        inbox.app.invoke_send_trash_confirmed();
        until(&inbox, &events, || {
            notice.get_shown() && notice.get_action() == "undo"
        });
        let message = notice.get_message();
        assert_eq!(message.key, "{} messages moved to Trash.");
        assert_eq!(message.argument, "1");
        assert_eq!(homes(&inbox), [1, 4, 3]);
        notice.invoke_act();
        until(&inbox, &events, || homes(&inbox) == [1, 3, 3]);
        until(&inbox, &events, || !notice.get_shown());
    };

    schedule(&inbox, 3, 2);
    let row = list(&inbox, Scope::Scheduled);
    let handle = inbox.runtime.handle();
    perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, "trash", false).unwrap();
    deleted();

    // The window stays with Scheduled while the main window shows the Inbox.
    schedule(&inbox, 3, 2);
    let row = list(&inbox, Scope::Scheduled);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let inbox_row = list(&inbox, Scope::UNIFIED_INBOX);
    assert_eq!(MailTarget::of(&inbox_row), Some(MailTarget::Thread(1)));
    reader_window::list_changed();
    let own = || MailTarget::of(&reader_window::row(1).unwrap());
    assert_eq!(own(), Some(MailTarget::Scheduled(1)));
    reader_window::load_now(1, &inbox.runtime);
    assert_eq!(own(), Some(MailTarget::Scheduled(1)));
    window(1).invoke_message_action("trash".into());
    deleted();
}

/// Trash, and Undo in the notice.
fn add_trash_and_undo(inbox: &Inbox) {
    write(
        inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (4,1,'Trash','trash')",
    );
    crate::undo::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        ExternalUrlOpener::new(|_| Ok(())),
    );
}

/// The folder of each message of conversation 1.
fn homes(inbox: &Inbox) -> Vec<i64> {
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.read(|conn| {
            let mut homes =
                conn.prepare("SELECT folder_id FROM messages WHERE thread_id = 1 ORDER BY id")?;
            Ok(homes
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        }))
        .unwrap()
}

/// A row in Scheduled stands for each scheduled message of its conversation,
/// and the question says how many there are.
#[test]
fn delete_in_scheduled_takes_each_scheduled_message() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    add_trash_and_undo(&inbox);
    schedule(&inbox, 3, 2);
    schedule(&inbox, 4, 5);
    let row = list(&inbox, Scope::Scheduled);
    let handle = inbox.runtime.handle();
    perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, "trash", false).unwrap();
    until(&inbox, &events, || inbox.app.get_send_trash_open());
    assert_eq!(inbox.app.get_send_trash_kind(), "several");
    assert_eq!(inbox.app.get_send_trash_count(), 2);
    inbox.app.invoke_send_trash_confirmed();
    let notice = inbox.app.global::<Notice>();
    until(&inbox, &events, || notice.get_shown());
    assert_eq!(notice.get_message().argument, "2");
    assert_eq!(homes(&inbox), [1, 4, 4]);
}

/// A row in Drafts or Scheduled counts the messages it stands for, as Delete
/// takes them, and a row of another list all of its conversation.
#[test]
fn drafts_and_scheduled_count_what_their_rows_stand_for() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    index(&inbox, 1);
    let drafts = Scope::Unified(StandardMailbox::Drafts);
    // The number, and whether it is read out as that of messages to send
    // rather than of the conversation.
    let count = |scope| {
        let row = list(&inbox, scope);
        let presentation = AccountPresentationSettings::default();
        let rows = mail_view_model::make_rows(
            &[row],
            None,
            &HashSet::new(),
            &HashMap::new(),
            &[],
            &presentation,
        );
        (rows[0].message_count, rows[0].counts_unsent)
    };
    assert_eq!(count(Scope::UNIFIED_INBOX), (3, false));
    assert_eq!(count(drafts), (2, true));
    schedule(&inbox, 3, 2);
    assert_eq!(count(Scope::Scheduled), (1, true));
    assert_eq!(count(drafts), (2, true));
    schedule(&inbox, 4, 5);
    assert_eq!(count(Scope::Scheduled), (2, true));
    inbox.state.borrow_mut().query = "plan".into();
    assert_eq!(count(Scope::Scheduled), (3, false));
}

/// The message can go out while the question is open. Yes then moves nothing,
/// also of the other rows, and says so. Those can be deleted again, and a row
/// whose message was sent stays out of it.
#[test]
fn a_message_sent_before_the_answer_stays_and_so_do_the_others() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    add_trash_and_undo(&inbox);
    write(
        &inbox,
        "UPDATE messages SET thread_id=2 WHERE id=4;
         UPDATE threads SET message_count=2, last_message_at=4 WHERE id=2",
    );
    schedule(&inbox, 3, 2);
    schedule(&inbox, 4, 5);
    let row = list(&inbox, Scope::Scheduled);
    let state = inbox.state.borrow();
    let everything: HashSet<i32> = state.messages.iter().map(|row| row.id).collect();
    drop(state);
    assert_eq!(everything.len(), 2);
    let delete = || {
        inbox.state.borrow_mut().checked_ids = everything.clone();
        let handle = inbox.runtime.handle();
        perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, "trash", true).unwrap();
    };
    let folder_of = |id: i64| {
        let core = inbox.core.file_core();
        let read = core.db.read(move |conn| {
            let folder = "SELECT folder_id FROM messages WHERE id = ?1";
            Ok(conn.query_row(folder, [id], |row| row.get::<_, i64>(0))?)
        });
        inbox.runtime.block_on(read).unwrap()
    };
    let notice = inbox.app.global::<Notice>();
    delete();
    until(&inbox, &events, || inbox.app.get_send_trash_open());
    assert_eq!(inbox.app.get_send_trash_count(), 2);
    write(
        &inbox,
        "UPDATE pending_actions SET state='done' WHERE message_id=3;
         UPDATE messages SET is_draft=0 WHERE id=3;",
    );
    inbox.app.set_send_trash_open(false);
    inbox.app.invoke_send_trash_confirmed();
    until(&inbox, &events, || notice.get_shown());
    assert_eq!(
        notice.get_message().key,
        "This message has already been sent."
    );
    assert_eq!([1, 2, 3, 4].map(folder_of), [1, 1, 3, 3]);
    let core = inbox.core.file_core();
    let sends = inbox.runtime.block_on(core.scheduled_sends()).unwrap();
    assert_eq!(sends.len(), 1, "the other one still goes out");

    // The rows are the ones of before, and the sent message has one of them.
    notice.invoke_dismiss();
    delete();
    until(&inbox, &events, || inbox.app.get_send_trash_open());
    assert_eq!(inbox.app.get_send_trash_count(), 1);
    inbox.app.invoke_send_trash_confirmed();
    until(&inbox, &events, || notice.get_shown());
    assert_eq!(notice.get_message().key, "{} messages moved to Trash.");
    assert_eq!([1, 2, 3, 4].map(folder_of), [1, 1, 3, 4]);

    // Nothing else is left of the row of the sent message.
    let work = inbox.state.borrow().core.clone().unwrap();
    let action = mail_work::Operation::Action("trash".into());
    let operations = vec![(row.id, MailTarget::Scheduled(1), action)];
    mail_work::enqueue(&inbox.state, work, operations).unwrap();
    until(&inbox, &events, || {
        notice.get_message().key == "This message has already been sent."
    });
    assert_eq!([1, 2, 3, 4].map(folder_of), [1, 1, 3, 4]);
}

/// A draft whose send was cancelled while the question was open is still the
/// draft that Yes was about.
#[test]
fn a_draft_cancelled_before_the_answer_goes_to_trash() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    add_trash_and_undo(&inbox);
    schedule(&inbox, 3, 2);
    let row = list(&inbox, Scope::Scheduled);
    let handle = inbox.runtime.handle();
    perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, "trash", false).unwrap();
    until(&inbox, &events, || inbox.app.get_send_trash_open());
    let cancelled = inbox.core.cancel_scheduled_send(3);
    inbox.runtime.block_on(cancelled).unwrap();
    inbox.app.invoke_send_trash_confirmed();
    until(&inbox, &events, || inbox.app.global::<Notice>().get_shown());
    assert_eq!(homes(&inbox), [1, 4, 3]);
}

/// Scheduled offers neither Archive nor Spam, and in Gmail no other folder.
/// The keys for them do nothing there. Marks are the conversation's.
#[test]
fn scheduled_offers_only_where_a_draft_can_go() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role)
         VALUES (4,1,'Archive','archive'), (5,1,'Trash','trash'), (6,1,'Spam','spam')",
    );
    schedule(&inbox, 3, 2);
    for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
        inbox.core.set_grouping(grouping);
        inbox.state.borrow_mut().grouping = grouping;
        let row = list(&inbox, Scope::Scheduled);
        let limits = crate::mail_limits::of(&row);
        assert!(limits.no_archive && limits.no_spam, "{grouping:?}");
        assert!(!limits.no_moving && !limits.no_trash && !limits.no_starring);
        for action in ["archive", "spam"] {
            let handle = inbox.runtime.handle();
            perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, action, false)
                .unwrap();
        }
        assert!(!inbox.app.global::<Notice>().get_shown());
    }
    inbox.core.set_grouping(MailGrouping::Conversations);
    inbox.state.borrow_mut().grouping = MailGrouping::Conversations;

    let row = list(&inbox, Scope::Scheduled);
    let read = inbox.runtime.block_on(inbox.core.perform_on_each(
        ActionKind::MarkRead,
        vec![MailTarget::of(&row).unwrap()],
        None,
    ));
    assert!(matches!(read[..], [Ok(Acted::Done { .. })]), "{read:?}");
    assert!(!list(&inbox, Scope::UNIFIED_INBOX).unread);

    write(
        &inbox,
        "UPDATE accounts SET mail_protocol='gmail', provider='gmail'",
    );
    let limits = crate::mail_limits::of(&list(&inbox, Scope::Scheduled));
    assert!(limits.no_moving && !limits.no_trash);
}

/// A search begun in Scheduled finds mail of every folder, so its rows are
/// whole conversations.
#[test]
fn a_search_from_scheduled_lists_whole_conversations() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    index(&inbox, 1);
    schedule(&inbox, 3, 2);
    let target = || MailTarget::of(&list(&inbox, Scope::Scheduled));
    assert_eq!(target(), Some(MailTarget::Scheduled(1)));
    inbox.state.borrow_mut().query = "plan".into();
    assert_eq!(target(), Some(MailTarget::Thread(1)));
}

/// A window from Scheduled stands for the drafts of the conversation once
/// Cancel send made one of its message, and for the whole conversation once
/// that was sent, also with another draft beside it.
#[test]
fn a_window_from_scheduled_goes_on_with_what_became_of_its_message() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    schedule(&inbox, 3, 2);
    let open = || {
        let row = list(&inbox, Scope::Scheduled);
        inbox.app.global::<ReaderWindows>().invoke_open(row.id);
        let key = (1..10).find(|id| reader_window::host(*id).is_some());
        key.unwrap()
    };
    let own = |window| {
        reader_window::load_now(window, &inbox.runtime);
        let row = reader_window::row(window).unwrap();
        (MailTarget::of(&row).unwrap(), row.rights.archive)
    };
    let window = open();
    assert_eq!(own(window), (MailTarget::Scheduled(1), false));
    let cancelled = inbox.core.cancel_scheduled_send(3);
    inbox.runtime.block_on(cancelled).unwrap();
    assert_eq!(own(window), (MailTarget::Drafts(1), false));
    reader_window::close_all();

    schedule(&inbox, 3, 2);
    let window = open();
    assert_eq!(own(window), (MailTarget::Scheduled(1), false));
    write(
        &inbox,
        "UPDATE pending_actions SET state='done', finished_at=9e15 WHERE message_id=3
           AND state='pending';
         UPDATE messages SET is_draft=0 WHERE id=3;",
    );
    assert_eq!(own(window), (MailTarget::Thread(1), true));
}

/// A read that began for the Inbox isn't the one Drafts waits for, as it opens
/// the conversation on its last message.
#[test]
fn a_conversation_that_still_loads_is_read_again_for_drafts() {
    use crate::mail::ListedFor;
    let (inbox, _events) = inbox_with_events();
    add_two_drafts(&inbox);
    write(&inbox, "DELETE FROM messages WHERE id=4");
    add_answer(&inbox);
    // No body is on the device, so nothing is read along with a list.
    write(
        &inbox,
        "UPDATE messages SET body_state='none' WHERE thread_id=1",
    );
    inbox
        .state
        .borrow_mut()
        .mail_work
        .as_mut()
        .unwrap()
        .one_step = Duration::from_secs(20);
    let (requests, asked) = tokio::sync::watch::channel(None);
    let pending = mail_view_model::PendingBody::default();
    let (state, generation) = (Rc::clone(&inbox.state), Cell::new(0));
    inbox.app.global::<EmailReader>().on_ensure_body(move |id| {
        let state = state.borrow();
        mail_view_model::ensure_body(&state, id, &pending, &generation, &requests);
    });
    let choose = |mailbox| {
        let (handle, scope) = (inbox.runtime.handle(), Scope::Unified(mailbox));
        mail_view_model::choose_mailbox(&inbox.app, &inbox.state, handle, scope).unwrap();
        let state = inbox.state.borrow();
        assert_eq!(state.messages[0].thread_id, Some(1));
        assert_eq!(state.rendered_id, Some(state.messages[0].id));
        let (generation, (_, row, message)) = asked.borrow().clone().unwrap();
        (generation, row.listed_for(), message)
    };
    assert_eq!(choose(StandardMailbox::Inbox), (1, ListedFor::Mail, None));
    assert_eq!(choose(StandardMailbox::Inbox), (1, ListedFor::Mail, None));
    assert_eq!(choose(StandardMailbox::Drafts), (2, ListedFor::Draft, None));
}

#[test]
fn a_conversation_from_scheduled_opens_on_its_soonest_send() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    add_answer(&inbox);
    let time = |at| mail_view_model::upcoming_time(at, &Local::now());
    let first = schedule(&inbox, 3, 3);
    let shown = (3, true, time(first));
    assert_eq!(
        opened_from(&inbox, Scope::Scheduled),
        [shown.clone(), shown.clone(), shown]
    );
    let second = schedule(&inbox, 4, 2);
    let shown = (4, true, time(second));
    assert_eq!(
        opened_from(&inbox, Scope::Scheduled),
        [shown.clone(), shown.clone(), shown]
    );
}

/// While a conversation loads, its row stands for its soonest send. Cancel
/// send opens the draft of the send it cancels, not the newest one.
#[test]
fn cancel_send_opens_the_draft_it_cancels_while_the_conversation_loads() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    schedule(&inbox, 3, 2);
    schedule(&inbox, 4, 5);
    let accounts = inbox
        .runtime
        .block_on(inbox.core.file_core().list_accounts());
    inbox.state.borrow_mut().connected_accounts = accounts.unwrap();
    let composers = crate::composer::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        documents::default_provider(),
        inbox._dir.path().into(),
        false,
    );
    let row = list(&inbox, Scope::Scheduled);
    {
        let mut state = inbox.state.borrow_mut();
        state.selected_id = Some(row.id);
        state.preview_closed = false;
        state.conversation_owner_id = None;
    }
    inbox.app.invoke_compose_message_action("edit_draft".into());
    until(&inbox, &events, || !inbox.state.borrow().changing_send);
    let sends = inbox
        .runtime
        .block_on(inbox.core.file_core().scheduled_sends())
        .unwrap();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].draft_id, 4);
    assert!(composers.edits_draft(3) && !composers.edits_draft(4));
}

/// A send that was tried changes no mail, yet a window that shows its draft
/// tells how it went, and so does the main window, whichever list it shows.
#[test]
fn every_reader_tells_how_a_send_went() {
    let (inbox, events) = inbox_with_events();
    add_two_drafts(&inbox);
    schedule(&inbox, 3, 3);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    assert_eq!(row.send_at, None);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    show_in_window(&inbox, 3);
    show_in_main(&inbox, &row, 3);
    let nothing = HashSet::new();
    let changed = |send_tried| {
        let changed = ChangedMail {
            threads: &nothing,
            all: false,
            send_tried,
        };
        reader_host::mail_changed(&inbox.state, &changed)
    };
    assert_eq!(changed(false), (Some(1), false));

    write(
        &inbox,
        "UPDATE pending_actions SET last_error='no answer', attempts=1 WHERE message_id=3",
    );
    assert_eq!(changed(true), (Some(1), true));
    let window = window(1);
    until(&inbox, &events, || {
        window.global::<SendLaterUi>().get_open_send_error() == "no answer"
    });

    // A conversation in which nothing waits to go out isn't read again.
    let other = inbox.state.borrow().messages.clone();
    let other = other.iter().find(|row| row.thread_id == Some(2)).unwrap();
    show_in_main(&inbox, other, 2);
    assert_eq!(changed(true), (Some(2), false));

    // A reply sent at once has no mark while it goes out. When a try fails, the
    // app takes it back, and it is a draft to go on with again.
    write(&inbox, "DELETE FROM pending_actions");
    let send = flectar_mail_core::models::QueueSendArgs {
        draft_id: 4,
        send_at: None,
        remind_at: None,
    };
    let core = inbox.core.file_core();
    let queued = inbox.runtime.block_on(core.queue_send(send));
    let send = queued.unwrap().action_id;
    let marked = || {
        let drafts = |messages: &mut Vec<MailMessage>| {
            let drafts = messages.iter().filter(|message| message.is_unsent_draft());
            drafts.map(|message| message.id).collect::<Vec<_>>()
        };
        reader_window::with_messages(1, drafts).unwrap()
    };
    show_in_window(&inbox, 1);
    show_in_main(&inbox, &row, 1);
    assert_eq!(marked(), [3]);
    write(
        &inbox,
        "UPDATE pending_actions SET last_error='refused', attempts=1 WHERE message_id=4",
    );
    assert_eq!(changed(true), (Some(1), true));
    until(&inbox, &events, || marked() == [3, 4]);
    assert_eq!(reader_window::draft_beside(1), Some(3));
    // It is read again when the next try has ended.
    show_in_main(&inbox, &row, 1);
    assert_eq!(changed(true), (Some(1), true));

    let mut told = inbox.core.subscribe_events();
    let taken_back = inbox.core.cancel_send(send);
    assert!(inbox.runtime.block_on(taken_back).unwrap());
    let mut threads = HashSet::new();
    while let Ok(event) = told.try_recv() {
        if let flectar_mail_core::events::CoreEvent::MailUpdated { thread_ids } = event {
            threads.extend(thread_ids);
        }
    }
    assert_eq!(threads, HashSet::from([1]));
    let changed = ChangedMail {
        threads: &threads,
        all: false,
        send_tried: false,
    };
    let reached = reader_host::mail_changed(&inbox.state, &changed);
    assert_eq!(reached, (Some(1), true));
    until(&inbox, &events, || {
        reader_window::draft_beside(1) == Some(4)
    });
    reader_window::close_all();
}

/// A draft sent at once that may have gone out says so where it is read, and
/// is read again when a send was tried (#1621).
#[test]
fn a_draft_that_may_be_out_says_so() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    write(
        &inbox,
        "INSERT INTO pending_actions (id,account_id,kind,message_id,payload,state,created_at)
         VALUES (21,1,'send',3,'{\"uncertain\":true}','failed',1)",
    );
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let window = window(1);
    let says = |id| {
        show_in_window(&inbox, id);
        let send = window.global::<SendLaterUi>();
        assert_eq!(send.get_open_send_time(), "");
        send.get_open_send_uncertain()
    };
    assert_eq!([3, 4, 1].map(says), [true, false, false]);
    let nothing = HashSet::new();
    let changed = ChangedMail {
        threads: &nothing,
        all: false,
        send_tried: true,
    };
    show_in_main(&inbox, &row, 3);
    assert_eq!(
        reader_host::mail_changed(&inbox.state, &changed),
        (Some(1), true)
    );
    reader_window::close_all();
}

/// Showing a message takes the window's own row, which its load may have
/// read after the list. Only a change of the list brings the list's.
#[test]
fn a_window_keeps_its_row_until_the_list_changes() {
    let inbox = inbox();
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    reader_window::load_now(1, &inbox.runtime);
    let labels = || reader_window::row(1).unwrap().labels;
    for listed in &mut inbox.state.borrow_mut().messages {
        listed.labels = vec![7];
    }
    reader_window::show_again(1);
    assert!(labels().is_empty());
    reader_window::list_changed();
    assert_eq!(labels(), [7]);
    reader_window::close_all();
}

/// Windows that load at once read the scheduled sends once.
#[test]
fn windows_that_load_at_once_share_what_they_read() {
    let inbox = inbox();
    add_two_drafts(&inbox);
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let first = schedule(&inbox, 3, 1);
    let send_at = |reads: &WindowReads| {
        let (_, loaded) = inbox
            .runtime
            .block_on(inbox.core.load_window(&row, Some(3), reads))
            .unwrap();
        loaded.messages.iter().find_map(|message| message.send_at)
    };
    let reads = WindowReads::default();
    assert_eq!(send_at(&reads), Some(first));
    let second = schedule(&inbox, 3, 2);
    assert_eq!(send_at(&reads), Some(first));
    assert_eq!(send_at(&WindowReads::default()), Some(second));
}

/// The rows of a mail database that starts over (#948) are other rows' in
/// the new one, so no window names a conversation by a number from before:
/// none opens from the rows that show before the launch has the mail open,
/// and the ones that are open close.
#[test]
fn no_window_names_a_conversation_by_a_number_from_before_a_start_over() {
    let inbox = inbox();
    let app = &inbox.app;
    let state = &inbox.state;
    let rows = state.borrow().messages.clone();
    let windows = app.global::<ReaderWindows>();

    // The launch has not opened the mail: the rows are the ones the last run
    // left.
    let core = state.borrow_mut().core.take();
    assert!(core.is_some());
    windows.invoke_open(rows[0].id);
    assert_eq!(reader_window::open_windows(), 0);
    state.borrow_mut().core = core;

    windows.invoke_open(rows[0].id);
    windows.invoke_open(rows[1].id);
    assert_eq!(reader_window::open_windows(), 2);
    reader_window::close_all();
    assert_eq!(reader_window::open_windows(), 0);
    assert!(reader_window::host(1).is_none() && reader_window::host(2).is_none());
}

/// A conversation window's Try again asks the core for the body again and
/// shows it loading meanwhile, as the main window's does (#1116).
#[test]
fn a_windows_try_again_asks_for_the_body_again() {
    let inbox = inbox();
    let rows = inbox.state.borrow().messages.clone();
    inbox.app.global::<ReaderWindows>().invoke_open(rows[0].id);
    let reader = window(1);
    let email = reader.global::<EmailReader>();
    email.set_body_failure("failed".into());
    email.invoke_retry_body(email.get_message_id());
    assert_eq!(email.get_body_failure(), "");
    inbox
        .runtime
        .block_on(async { tokio::time::sleep(Duration::from_millis(20)).await });
    reader_window::close_all();
}

/// A picker that always gives the same folder.
struct InFolder(std::path::PathBuf);
impl documents::DocumentProvider for InFolder {
    fn import(&self) -> documents::DocumentFuture<Option<documents::ImportedDocument>> {
        Box::pin(async { Ok(None) })
    }
    fn export(&self, path: std::path::PathBuf, name: String) -> documents::DocumentFuture<bool> {
        let to = self.0.join(name);
        Box::pin(async move {
            std::fs::copy(path, to)
                .map(|_| true)
                .map_err(|error| error.to_string())
        })
    }
    fn picks_folders(&self) -> bool {
        true
    }
    fn pick_folder(
        &self,
        _dialog: documents::DocumentDialog,
    ) -> documents::DocumentFuture<Option<std::path::PathBuf>> {
        let folder = self.0.clone();
        Box::pin(async move { Ok(Some(folder)) })
    }
}

/// "Save as .eml…" (#1672) saves the message open in the conversation, also
/// when that isn't the newest one, in both readers. From the list it saves
/// every message of the chosen conversations, and names those it can't get.
#[test]
fn messages_save_as_files_from_the_readers_and_the_list() {
    let (inbox, events) = inbox_with_events();
    let original = |id: i64| format!("Subject: Quarterly plan\r\n\r\nMessage {id}\r\n");
    let kept = [1, 3].map(|id| {
        let path = inbox._dir.path().join(format!("{id}.eml"));
        std::fs::write(&path, original(id)).unwrap();
        path.to_string_lossy().into_owned()
    });
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute("UPDATE messages SET raw_path=?1 WHERE id=1", [&kept[0]])?;
            conn.execute(
                "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,raw_path,date,is_read,body_state)
                 VALUES (3,1,1,1,3,'Re: Quarterly plan','sender@example.test',?1,3,1,'cached')",
                [&kept[1]],
            )?;
            conn.execute(
                "UPDATE threads SET message_count=2, last_message_at=3 WHERE id=1",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let read = |name: &str| std::fs::read_to_string(folder.path().join(name)).unwrap_or_default();
    undo::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        ExternalUrlOpener::new(|_| Ok(())),
    );
    message_files::install(
        &inbox.app,
        &inbox.state,
        inbox.runtime.handle(),
        Arc::new(InFolder(folder.path().to_owned())),
    );
    assert!(inbox.app.global::<MessageFiles>().get_to_folder());
    let row = list(&inbox, Scope::UNIFIED_INBOX);
    let messages = [(3, "Re Quarterly plan.eml"), (1, "Quarterly plan.eml")];
    let saves = |reader: &ReaderRef, id: i64, name: &str| {
        reader.global::<MessageFiles>().invoke_save();
        until(&inbox, &events, || !read(name).is_empty());
        assert_eq!(read(name), original(id));
        std::fs::remove_file(folder.path().join(name)).unwrap();
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    };

    let main = ReaderRef::main(&inbox.app);
    for (id, name) in messages {
        show_in_main(&inbox, &row, id);
        saves(&main, id, name);
    }
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    for (id, name) in messages {
        show_in_window(&inbox, id);
        saves(&window, id, name);
    }
    reader_window::close_all();

    // Conversation 2 is only on its server, which the account can't sign in
    // to.
    {
        let mut state = inbox.state.borrow_mut();
        state.checked_ids = state.messages.iter().map(|row| row.id).collect();
    }
    let targets = message_files::targets(&inbox.state.borrow(), row.id);
    message_files::save_chosen(targets);
    let notice = inbox.app.global::<Notice>();
    until(&inbox, &events, || {
        notice.get_message().key == "{} messages saved."
    });
    assert_eq!(notice.get_message().argument, "2");
    let missing = notice.get_note_message();
    assert_eq!(missing.key, "{} messages could not be fetched: {}");
    assert_eq!(missing.argument, "1");
    assert_eq!(missing.second_argument, "Lunch on Friday");
    for (id, name) in messages {
        assert_eq!(read(name), original(id));
    }

    // Drafts lists a conversation for its draft, and the messages it answers
    // aren't saved in place of that.
    for message in &mut inbox.state.borrow_mut().messages {
        message.label = "DRAFT".into();
    }
    assert!(message_files::targets(&inbox.state.borrow(), row.id).is_empty());
}

/// Opens message `id` of conversation `id` in the account's inbox: from
/// `from`, to `to`, with the Reply-To `reply_to` stored, and, when given,
/// the original kept at `raw_path`.
fn open_message(
    inbox: &Inbox,
    id: i64,
    from: &str,
    to: &str,
    reply_to: Option<&str>,
    raw_path: Option<String>,
) -> MailMessage {
    // SQL text: the values here hold no quotes.
    let text =
        |value: Option<String>| value.map_or("NULL".to_owned(), |value| format!("'{value}'"));
    let address = |email: &str| format!("[{{\"name\":null,\"email\":\"{email}\"}}]");
    let sql = format!(
        "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count,unread_count)
         VALUES ({id},1,'Invoice',{id},1,0);
         INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,to_json,reply_to,raw_path,date,is_read,body_state)
         VALUES ({id},1,{id},1,{id},'Invoice','{from}',{to},{reply_to},{raw_path},{id},1,'cached');",
        to = text(Some(address(to))),
        reply_to = text(reply_to.map(address)),
        raw_path = text(raw_path),
    );
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute_batch(&sql)?;
            Ok(())
        }))
        .unwrap();
    load_message(inbox, id)
}

/// Loads message `id` of conversation `id` as the reader opens it.
fn load_message(inbox: &Inbox, id: i64) -> MailMessage {
    let mut row = inbox.state.borrow().messages[0].clone();
    row.id = i32::try_from(id).unwrap();
    row.thread_id = Some(id);
    row.message_id = Some(id);
    let mut loaded = inbox
        .runtime
        .block_on(inbox.core.load_conversation(&row, Some(id)))
        .unwrap();
    assert_eq!(loaded.messages.len(), 1);
    loaded.messages.remove(0)
}

/// The reader's Reply-To line tells the account's own addresses as Reply
/// does (#1111): a From of one's own is anyone's to write, so it gets no
/// pass, while one's own message to someone else is followed up with them
/// and shows no line, and one's own address in Reply-To is left out.
#[test]
fn the_reply_to_line_knows_the_accounts_own_addresses() {
    let inbox = inbox();
    let own = "fixture@example.test";

    // A message from and to one's own address, whose replies go elsewhere.
    let forged = open_message(&inbox, 3, own, own, Some("collect@elsewhere.test"), None);
    let line = forged.reply_to_line.expect("a Reply-To line");
    assert!(line.warning);
    assert_eq!(line.addresses[0].email, "collect@elsewhere.test");

    // One's own message to someone else: Reply follows it up with them.
    let sent = open_message(
        &inbox,
        4,
        own,
        "ana@example.org",
        Some("desk@elsewhere.test"),
        None,
    );
    assert_eq!(sent.reply_to_line, None);
    // The details still list it.
    assert_eq!(sent.reply_to_people[0].email, "desk@elsewhere.test");

    // One's own address in Reply-To is left out, as Reply leaves it out, and
    // replies then go to the sender alone.
    let mine = open_message(
        &inbox,
        5,
        "ana@example.org",
        "team@example.org",
        Some(own),
        None,
    );
    assert_eq!(mine.reply_to_line, None);
}

/// Mail stored before Reply-To was kept has it only in the original kept on
/// this device, which Reply reads, so the reader reads it too (#1111).
#[test]
fn the_reply_to_line_reads_the_kept_original_of_older_mail() {
    let inbox = inbox();
    let original = inbox._dir.path().join("kept.eml");
    std::fs::write(
        &original,
        "From: Billing <billing@bank.example>\r\n\
         Reply-To: Desk <collect@elsewhere.test>\r\n\
         To: fixture@example.test\r\n\
         Subject: Invoice\r\n\
         \r\n\
         Please reply.\r\n",
    )
    .unwrap();
    let message = open_message(
        &inbox,
        3,
        "billing@bank.example",
        "fixture@example.test",
        None,
        Some(original.to_string_lossy().into_owned()),
    );
    let line = message.reply_to_line.expect("a Reply-To line");
    assert!(line.warning);
    assert_eq!(line.addresses[0].email, "collect@elsewhere.test");
    assert_eq!(message.reply_to_people[0].name.as_deref(), Some("Desk"));

    // The Reply-To read is the row's now: the next load shows the same line,
    // though the original is gone.
    std::fs::remove_file(&original).unwrap();
    let again = load_message(&inbox, 3);
    assert_eq!(again.reply_to_line, Some(line));
    assert_eq!(again.reply_to_people, message.reply_to_people);

    // Without a kept original there is nothing to read.
    let plain = open_message(
        &inbox,
        4,
        "billing@bank.example",
        "fixture@example.test",
        None,
        None,
    );
    assert_eq!(plain.reply_to_line, None);
    assert!(plain.reply_to_people.is_empty());
}

/// An original that is gone, or one that names no Reply-To, leaves the
/// reader without a line, and the message opens as before (#1111).
#[test]
fn the_reply_to_line_stays_out_without_a_reply_to_to_read() {
    let inbox = inbox();
    let gone = inbox._dir.path().join("gone.eml");
    let missing = open_message(
        &inbox,
        3,
        "billing@bank.example",
        "fixture@example.test",
        None,
        Some(gone.to_string_lossy().into_owned()),
    );
    assert_eq!(missing.reply_to_line, None);
    assert!(missing.reply_to_people.is_empty());

    let original = inbox._dir.path().join("kept.eml");
    std::fs::write(
        &original,
        "From: Billing <billing@bank.example>\r\n\
         To: fixture@example.test\r\n\
         Subject: Invoice\r\n\
         \r\n\
         Please pay.\r\n",
    )
    .unwrap();
    let without = open_message(
        &inbox,
        4,
        "billing@bank.example",
        "fixture@example.test",
        None,
        Some(original.to_string_lossy().into_owned()),
    );
    assert_eq!(without.reply_to_line, None);
    assert!(without.reply_to_people.is_empty());
}

/// Stores a message from Ben and what Ana sent back about it, and gives the
/// row that opens Ana's. Each is its HTML and its text.
fn reply_row(
    inbox: &Inbox,
    number: i64,
    subject: &str,
    [ben, ana]: [(Option<String>, Option<String>); 2],
) -> MailMessage {
    let (first, second) = (100 + 2 * number, 101 + 2 * number);
    let sql = format!(
        "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count,unread_count)
         VALUES ({first},1,'Plan',{second},2,0);
         INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,to_json,date,is_read,body_state)
         VALUES ({first},1,{first},1,{first},'Plan','ben@example.org','[]',{first},1,'cached'),
                ({second},1,{first},1,{second},'{subject}','ana@example.org','[{{\"name\":null,\"email\":\"ben@example.org\"}}]',{second},1,'cached');"
    );
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute_batch(&sql)?;
            for (id, (html, text)) in [(first, ben), (second, ana)] {
                conn.execute(
                    "INSERT INTO message_bodies (message_id,html_body,text_body) VALUES (?1,?2,?3)",
                    (id, html, text),
                )?;
            }
            Ok(())
        }))
        .unwrap();
    let mut row = inbox.state.borrow().messages[0].clone();
    row.id = i32::try_from(second).unwrap();
    row.thread_id = Some(first);
    row.message_id = Some(second);
    row
}

/// Whether the reader folds the end of Ana's message.
fn folds(
    inbox: &Inbox,
    number: i64,
    subject: &str,
    bodies: [(Option<String>, Option<String>); 2],
) -> bool {
    let row = reply_row(inbox, number, subject, bodies);
    show(inbox, &row);
    // A busy machine takes longer than an opened message waits.
    let message = inbox
        .runtime
        .block_on(
            inbox
                .core
                .load_stored_conversation(&row, std::time::Duration::from_secs(20)),
        )
        .unwrap()
        .unwrap()
        .messages
        .remove(0);
    let html = crate::plain_text_view::shown_html(&message)
        .or_else(|| message.html.clone())
        .unwrap();
    let repeated = renderer::Repeated {
        end: kept_messages::shown_end(&message, &message.repeated_end, Default::default()),
        open: false,
    };
    let mut renderer = GpuEmailRenderer::default();
    let email = renderer
        .prepare_scanned_html(&ScannedHtml::new(&html), false, &repeated)
        .unwrap();
    renderer.set_email(email);
    // What the core finds, the reader finds as well.
    assert_eq!(repeated.end.is_some(), renderer.quote_button().is_some());
    renderer.quote_button().is_some()
}

/// The reader folds the message that a reply repeats, while a forward of the
/// same message shows all of it.
#[test]
fn a_reply_folds_the_message_it_repeats_and_a_forward_does_not() {
    let inbox = inbox();
    let ben = "<p>Would Tuesday or Wednesday suit you? We meet at the station.</p>";
    let ana = format!("<p>Tuesday!</p><blockquote>{ben}</blockquote>");
    let html = |html: &str| (Some(html.to_owned()), None);
    assert!(folds(&inbox, 0, "Re: Plan", [html(ben), html(&ana)]));
    assert!(!folds(&inbox, 1, "Fwd: Plan", [html(ben), html(&ana)]));
    assert!(!folds(
        &inbox,
        2,
        "Re: Plan",
        [html("<p>No.</p>"), html(&ana)]
    ));
}

/// A hidden window lets go of the message it shows. A reply that showed whole
/// comes back so, although what it repeats was found meanwhile, and folds when
/// it is opened another time.
#[test]
fn a_hidden_window_brings_a_reply_back_as_it_showed() {
    let inbox = inbox();
    let (app, state) = (&inbox.app, &inbox.state);
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    let colors = crate::message_appearance::EmailAppearance::from_app(app);
    let ends = &inbox.core.repeated_ends;
    ends.show(row.thread_id.unwrap(), None, &[], colors);
    let found = inbox
        .runtime
        .block_on(
            inbox
                .core
                .load_stored_conversation(&row, std::time::Duration::from_secs(20)),
        )
        .unwrap()
        .unwrap()
        .messages
        .remove(0);
    assert!(found.repeated_end.html.is_some());
    let whole = MailMessage {
        repeated_end: RepeatedEnd::default(),
        ..found.clone()
    };
    let reader = ReaderRef::main(app);
    let renderer = Rc::clone(&state.borrow().email_renderer);
    let folds = |message: &MailMessage| {
        reader.email().set_message_id(-1);
        apply_email(&reader, message.clone(), &renderer, false, false).unwrap();
        renderer.borrow().quote_button().is_some()
    };
    let hide_and_show = |shown: &MailMessage| {
        {
            let mut state = state.borrow_mut();
            state.messages = vec![row.clone()];
            state.conversation_owner_id = Some(row.id);
            state.conversation_messages = vec![shown.clone()];
            state.conversation_selected_index = 0;
        }
        app.set_active_view("mail".into());
        app.invoke_release_view();
        render_current(app, state, inbox.runtime.handle()).unwrap();
        // As when more mail comes while the window is hidden.
        render_current(app, state, inbox.runtime.handle()).unwrap();
        app.invoke_restore_view();
        state.borrow_mut().restore_thread_message.take()
    };

    assert!(!folds(&whole));
    assert_eq!(hide_and_show(&whole), Some((row.id, found.id)));
    assert!(!folds(&found));
    assert!(folds(&found));
    // One that was folded comes back folded, whatever is found by then.
    assert_eq!(hide_and_show(&found), Some((row.id, found.id)));
    assert!(folds(&whole));
    assert!(!folds(&whole));
}

/// A message loaded while its window is hidden shows as one loaded in sight, in
/// the main reader and in a window of its own.
#[test]
fn a_message_loaded_while_hidden_shows_whole_when_the_window_returns() {
    let inbox = inbox();
    let app = &inbox.app;
    let ben = "<p>Would Tuesday or Wednesday suit you? We meet at the station.</p>";
    let ana = format!(
        "<p>Tuesday!</p><img src='https://images.invalid/a.png' width='300' height='100'>\
         <div style='width:1400px'>Timetable</div>\
         <blockquote>{ben}</blockquote>"
    );
    let html = |html: &str| (Some(html.to_owned()), None);
    let row = reply_row(&inbox, 0, "Re: Plan", [html(ben), html(&ana)]);
    show(&inbox, &row);
    let mut reply = inbox
        .runtime
        .block_on(
            inbox
                .core
                .load_stored_conversation(&row, Duration::from_secs(20)),
        )
        .unwrap()
        .unwrap()
        .messages
        .remove(0);
    assert!(reply.repeated_end.html.is_some());
    let mut other = mail::fixture_messages().remove(0);
    other.id = reply.id + 1;
    other.html_part = true;
    other.body_pending = false;
    other.html = Some("<p>See you there.</p>".into());

    let main = ReaderRef::main(app);
    let detached = ReaderRef::Window {
        window: ReaderWindow::new().unwrap(),
        app: app.clone_strong(),
        id: 1,
    };
    for host in [&main, &detached] {
        // The end is folded in the colors it was compared in.
        reply.repeated_end.look =
            crate::message_appearance::EmailAppearance::of(&host.colors()).number();
        let renderer = Rc::new(RefCell::new(GpuEmailRenderer::default()));
        renderer.borrow_mut().set_overlay_selection(true);
        let open = |message: &MailMessage| {
            apply_email(host, message.clone(), &renderer, false, false).unwrap();
        };
        let suspend = |suspended| {
            renderer.borrow_mut().set_suspended(suspended);
            reader_suspended(host, &renderer, suspended, false);
        };
        let reader = host.email();
        let shows = || {
            (
                reader.get_quote(),
                reader.get_images().iter().collect::<Vec<_>>(),
                reader.get_zoom(),
                reader.get_width_ratio(),
            )
        };
        open(&reply);
        let in_sight = shows();
        assert!(in_sight.0.shown);
        assert_eq!(in_sight.1.len(), 1);
        assert!(in_sight.2 < 1.0, "{}", in_sight.2);

        open(&other);
        assert_eq!(shows(), (ReaderQuote::default(), Vec::new(), 1.0, 1.0));
        suspend(true);
        assert_eq!(host.ui().get_email_tiles().row_count(), 0);
        open(&reply);
        suspend(false);
        assert_eq!(shows(), in_sight);
        assert!(host.ui().get_email_tiles().row_count() > 0);
    }
}

/// The draft that Drafts opened by itself can be sent before the window shows
/// again, which then opens the draft there is by then.
#[test]
fn a_hidden_window_comes_back_to_the_draft_there_is_then() {
    let inbox = inbox();
    let (app, state) = (&inbox.app, &inbox.state);
    let message = |id: i32, label: &str| MailMessage {
        id,
        label: label.into(),
        ..MailMessage::default()
    };
    app.set_active_view("mail".into());
    app.invoke_release_view();
    let reopens = |shown| {
        {
            let mut state = state.borrow_mut();
            state.messages = vec![message(7, "DRAFT")];
            state.conversation_owner_id = Some(7);
            state.conversation_messages = vec![
                message(69, "MAIL"),
                message(70, "DRAFT"),
                message(71, "DRAFT"),
            ];
            state.conversation_selected_index = shown;
        }
        render_current(app, state, inbox.runtime.handle()).unwrap();
        state.borrow_mut().restore_thread_message.take()
    };
    assert_eq!([0, 1, 2].map(reopens), [Some((7, 69)), Some((7, 70)), None]);
}

/// The core and the reader read the same message the same way, whatever its
/// quote holds, so that what the one finds the other folds.
#[test]
fn the_reader_finds_every_end_that_the_core_finds() {
    let inbox = inbox();
    let html = [
        "<p>10-12 people, 1 000 euros, \"fine\" &amp; done…</p>",
        "<p>See <a href=\"https://example.com/?a=1&amp;b=2\">the list</a> or https://example.com/</p>",
        "<table><tr><td>1</td><td>23</td></tr><tr><td></td><td>x</td></tr></table><p>Ben</p>",
        "<p>Not <s>Monday</s> but <span style=\"background-color: yellow\">Tuesday</span></p>",
        "<p>One</p><blockquote><p>Two</p><blockquote>Three</blockquote></blockquote>",
        "<ul><li>One</li><li>Two</li></ul><pre>a  b\n&gt; c</pre>",
        "<div dir=\"rtl\">هل يناسبك يوم الثلاثاء؟</div>",
        "<ol start=\"3\"><li>One</li><li value=\"7\">Two</li></ol><p>a<br>b  c</p>",
        "<p>我们星期二\n在车站见面。</p><p dir=\"auto\">x <span style=\"letter-spacing:3px\">y</span></p>",
        "<p>a <s style=\"text-decoration:none\">b</s> <i>c</i>d</p>",
    ]
    .map(|ben| {
        let ana = format!("<p>Yes!</p><blockquote>{ben}</blockquote>");
        [(Some(ben.to_owned()), None), (Some(ana), None)]
    });
    let text = [
        "Would Tuesday suit you?\n\n> 10 to 12 people & more\n\nBen\n",
        "See www.example.com, https://example.com/?a=1&b=2 or ben@example.org\n",
        "שלום Ana,\n\n12 - 3?\nHello שלום\n",
    ]
    .map(|ben| {
        let quote: String = ben.lines().map(|line| format!("> {line}\n")).collect();
        let ana = format!("Yes!\n\nBen wrote:\n{quote}");
        [(None, Some(ben.to_owned())), (None, Some(ana))]
    });
    // An answer in HTML to a message of plain text.
    let mixed = [
        (None, Some("Would Tuesday\nsuit you?\n".to_owned())),
        (
            Some("<p>Yes!</p><blockquote>Would Tuesday<br>suit you?</blockquote>".to_owned()),
            None,
        ),
    ];
    let all = html.into_iter().chain(text).chain([mixed]);
    for (number, bodies) in all.enumerate() {
        let quoted = format!("{:?}", bodies[0]);
        assert!(folds(&inbox, number as i64, "Re: Plan", bodies), "{quoted}");
    }
}

fn meeting() -> [(Option<String>, Option<String>); 2] {
    let ben = "<p>Would Tuesday or Wednesday suit you?</p>".to_owned();
    let ana = format!("<p>Tuesday!</p><blockquote>{ben}</blockquote>");
    [(Some(ben), None), (Some(ana), None)]
}

fn opened_message(inbox: &Inbox, row: &MailMessage) -> MailMessage {
    inbox
        .runtime
        .block_on(inbox.core.load_conversation(row, None))
        .unwrap()
        .messages
        .remove(0)
}

fn wait_until_found(inbox: &Inbox, row: &MailMessage) {
    for _ in 0..2_000 {
        if inbox.core.repeated_ends.found(i64::from(row.id)).is_some() {
            assert!(crate::repeated_ends::compared());
            return;
        }
        inbox
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
    }
    panic!("the search never found it");
}

/// What the list and the reader do when a row opens: the search for the
/// message before ends, and what was unread there is forgotten.
fn show(inbox: &Inbox, row: &MailMessage) {
    inbox
        .core
        .repeated_ends
        .show(row.thread_id.unwrap(), None, &[], Default::default());
}

fn set_unread(inbox: &Inbox, id: i64) {
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute("UPDATE messages SET is_read=0 WHERE id=?1", [id])?;
            Ok(())
        }))
        .unwrap();
}

fn mark_opened(inbox: &Inbox, row: &MailMessage) {
    let target = MailTarget::Thread(row.thread_id.unwrap());
    inbox
        .runtime
        .block_on(inbox.core.mark_opened(target))
        .unwrap();
}

/// The reader shows the row's message, and all of its text.
fn on_screen(inbox: &Inbox, row: &MailMessage) {
    let ends = &inbox.core.repeated_ends;
    ends.shown(i64::from(row.id), Some(&Default::default()));
}

/// Whether the newest message of a conversation repeats an earlier one, once
/// the search for that is over.
fn repeats(inbox: &Inbox, row: &MailMessage) -> bool {
    let wait = Duration::from_secs(20);
    let loaded = inbox
        .runtime
        .block_on(inbox.core.load_stored_conversation(row, wait))
        .unwrap()
        .unwrap();
    loaded.messages.last().unwrap().repeated_end.html.is_some()
}

/// Opening a conversation marks all of it as read, often before the search
/// begins. A message in it that nobody has read yet isn't folded away for
/// that, until the conversation opens again.
#[test]
fn a_quote_of_a_message_that_was_unread_shows_whole_at_first() {
    let inbox = inbox();
    let other = reply_row(&inbox, 1, "Re: Plan", meeting());
    // Marked before the search, and after it.
    for (number, first) in [(2, true), (3, false)] {
        let row = reply_row(&inbox, number, "Re: Plan", meeting());
        set_unread(&inbox, row.thread_id.unwrap());
        set_unread(&inbox, i64::from(row.id));
        show(&inbox, &row);
        if first {
            mark_opened(&inbox, &row);
        }
        assert!(!repeats(&inbox, &row), "marked first: {first}");
        if !first {
            mark_opened(&inbox, &row);
        }
        // Loaded again, as after a sync, and chosen again in the list.
        show(&inbox, &row);
        assert!(!repeats(&inbox, &row), "marked first: {first}");

        on_screen(&inbox, &row);
        show(&inbox, &other);
        show(&inbox, &row);
        assert!(repeats(&inbox, &row), "marked first: {first}");
    }
}

/// A conversation can open at another message than the unread one, or than the
/// one that quotes it. Until the text of the first was on the screen, the quote
/// of it stays open.
#[test]
fn a_quote_of_a_message_that_never_showed_stays_whole() {
    let inbox = inbox();
    let other = reply_row(&inbox, 1, "Re: Plan", meeting());
    let visit = |row: &MailMessage| {
        show(&inbox, &other);
        show(&inbox, row);
    };
    // Then the message shows, or the answer with all of the quote.
    for (number, shows_quote) in [(2, false), (3, true)] {
        let row = reply_row(&inbox, number, "Re: Plan", meeting());
        let ben = row.thread_id.unwrap();
        set_unread(&inbox, ben);
        show(&inbox, &row);
        mark_opened(&inbox, &row);
        let ends = &inbox.core.repeated_ends;
        // Another one shows, and one whose text isn't there yet.
        ends.shown(9_999, Some(&Default::default()));
        ends.shown(ben, None);
        for _ in 0..2 {
            visit(&row);
            assert!(!repeats(&inbox, &row), "with its quote: {shows_quote}");
        }
        if shows_quote {
            on_screen(&inbox, &row);
        } else {
            ends.shown(ben, Some(&Default::default()));
        }
        assert!(!repeats(&inbox, &row), "with its quote: {shows_quote}");
        visit(&row);
        assert!(repeats(&inbox, &row), "with its quote: {shows_quote}");
    }
}

/// Of the message that never showed, the answer quotes only the beginning.
#[test]
fn a_message_that_showed_in_part_is_not_known() {
    let inbox = inbox();
    let other = reply_row(&inbox, 1, "Re: Plan", meeting());
    let [(ben, _), ana] = meeting();
    let longer = ben.map(|ben| format!("{ben}<p>Bring the keys.</p>"));
    let row = reply_row(&inbox, 2, "Re: Plan", [(longer, None), ana]);
    let ben = row.thread_id.unwrap();
    set_unread(&inbox, ben);
    show(&inbox, &row);
    mark_opened(&inbox, &row);
    assert!(!repeats(&inbox, &row));
    on_screen(&inbox, &row);
    show(&inbox, &other);
    show(&inbox, &row);
    assert!(!repeats(&inbox, &row));
    // Then all of it shows.
    let ends = &inbox.core.repeated_ends;
    ends.shown(ben, Some(&Default::default()));
    show(&inbox, &other);
    show(&inbox, &row);
    assert!(repeats(&inbox, &row));
}

/// A body can be stored anew, as when a message downloads again.
#[test]
fn what_was_found_holds_for_the_bodies_that_were_compared() {
    let inbox = inbox();
    let changed = |html: String| html.replace("Wednesday", "Thursday");
    for (number, of_reply) in [(1, false), (2, true)] {
        let row = reply_row(&inbox, number, "Re: Plan", meeting());
        show(&inbox, &row);
        assert!(repeats(&inbox, &row));
        let [(ben, _), (ana, _)] = meeting();
        let (id, html) = if of_reply {
            (i64::from(row.id), ana)
        } else {
            (row.thread_id.unwrap(), ben)
        };
        let before = opened_message(&inbox, &row);
        let html = changed(html.unwrap());
        inbox
            .runtime
            .block_on(inbox.core.file_core().db.write(move |conn| {
                conn.execute(
                    "UPDATE message_bodies SET html_body=?2 WHERE message_id=?1",
                    (id, html),
                )?;
                Ok(())
            }))
            .unwrap();
        // What is known of the reply's old body doesn't fold a new one, neither
        // kept from before nor found for it since.
        if of_reply {
            let mut loaded = [opened_message(&inbox, &row)];
            let folds = |message: &MailMessage, end: &RepeatedEnd| {
                kept_messages::shown_end(message, end, Default::default()).is_some()
            };
            let end = inbox.core.repeated_ends.found(id).unwrap();
            assert!(folds(&before, &end) && folds(&before, &before.repeated_end));
            assert!(!folds(&loaded[0], &end));
            let mut kept = kept_messages::KeptMessages::default();
            kept.open.open(row.id, true);
            kept_messages::keep_bodies(&kept, &[before], &mut loaded);
            assert_eq!(loaded[0].repeated_end, end);
            assert!(!folds(&loaded[0], &loaded[0].repeated_end));
        }
        assert!(!repeats(&inbox, &row), "of the reply: {of_reply}");
    }
}

/// Plain text in the other font is another body.
#[test]
fn what_was_found_is_looked_for_again_in_the_other_font() {
    let inbox = inbox();
    let ben = "Would Tuesday or Wednesday suit you?\n";
    let ana = format!("Tuesday!\n\n> {ben}");
    let text = |text: &str| (None, Some(text.to_owned()));
    let row = reply_row(&inbox, 0, "Re: Plan", [text(ben), text(&ana)]);
    show(&inbox, &row);
    let wait = Duration::from_secs(20);
    let folds = || {
        let loaded = inbox
            .runtime
            .block_on(inbox.core.load_stored_conversation(&row, wait))
            .unwrap()
            .unwrap();
        let message = loaded.messages.last().unwrap();
        kept_messages::shown_end(message, &message.repeated_end, Default::default()).is_some()
    };
    for fixed_width in [false, true, false] {
        crate::plain_text_view::apply_settings(Default::default(), fixed_width);
        assert!(folds(), "fixed width: {fixed_width}");
    }
}

/// It would take as long the next time.
#[test]
fn a_comparison_that_took_too_long_is_not_made_again() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    show(&inbox, &row);
    assert!(repeats(&inbox, &row));
    let (id, ends) = (i64::from(row.id), &inbox.core.repeated_ends);
    ends.took_too_long(id);
    assert!(ends.found(id).is_none());
    assert!(!repeats(&inbox, &row));
    // In other colors it is another one.
    let mut colors = crate::message_appearance::EmailAppearance::default();
    colors.dark = !colors.dark;
    ends.show(row.thread_id.unwrap(), None, &[], colors);
    assert!(repeats(&inbox, &row));
}

/// What was found in other colors doesn't fold.
#[test]
fn what_was_found_holds_for_the_colors_that_were_compared() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    show(&inbox, &row);
    assert!(repeats(&inbox, &row));
    let message = opened_message(&inbox, &row);
    let end = &message.repeated_end;
    let mut colors = crate::message_appearance::EmailAppearance::default();
    assert!(kept_messages::shown_end(&message, end, colors).is_some());
    colors.dark = !colors.dark;
    assert!(kept_messages::shown_end(&message, end, colors).is_none());
    let (thread, ends) = (row.thread_id.unwrap(), &inbox.core.repeated_ends);
    ends.show(thread, None, &[], colors);
    assert!(ends.found(i64::from(row.id)).is_none());
}

/// One's own message is known, however the server has it.
#[test]
fn a_quote_of_what_one_sent_folds_unread_too() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    let first = row.thread_id.unwrap();
    set_unread(&inbox, first);
    inbox
        .runtime
        .block_on(inbox.core.file_core().db.write(move |conn| {
            conn.execute("UPDATE messages SET is_outgoing=1 WHERE id=?1", [first])?;
            Ok(())
        }))
        .unwrap();
    show(&inbox, &row);
    assert!(repeats(&inbox, &row));
}

/// A conversation that opens notes by itself what is unread in it, whoever
/// marks it as read afterwards.
#[test]
fn a_conversation_that_opens_notes_what_is_unread() {
    let inbox = inbox();
    let mut row = reply_row(&inbox, 0, "Re: Plan", meeting());
    row.message_id = None;
    set_unread(&inbox, row.thread_id.unwrap());
    show(&inbox, &row);
    inbox
        .runtime
        .block_on(inbox.core.load_conversation(&row, None))
        .unwrap();
    let target = MailTarget::Thread(row.thread_id.unwrap());
    let read = flectar_mail_core::models::ActionKind::MarkRead;
    let marked = inbox.core.perform_on_each(read, vec![target], None);
    inbox.runtime.block_on(marked).remove(0).unwrap();
    assert!(!repeats(&inbox, &row));
}

/// One in a window of its own is noted there, until that opens again.
#[cfg(desktop)]
#[test]
fn what_was_unread_in_a_window_stays_noted_while_it_is_open() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    let other = reply_row(&inbox, 1, "Re: Plan", meeting());
    let (thread, ends) = (row.thread_id.unwrap(), &inbox.core.repeated_ends);
    set_unread(&inbox, thread);
    show(&inbox, &other);
    ends.show_in_window(thread, Default::default());
    mark_opened(&inbox, &row);
    let main = other.thread_id.unwrap() + 100;
    ends.show(main, None, &[thread], Default::default());
    assert!(!repeats(&inbox, &row));
    on_screen(&inbox, &row);
    ends.show_in_window(thread, Default::default());
    assert!(repeats(&inbox, &row));
}

#[test]
fn a_quote_of_a_message_that_was_read_folds_in_an_unread_one() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    set_unread(&inbox, i64::from(row.id));
    show(&inbox, &row);
    mark_opened(&inbox, &row);
    assert!(repeats(&inbox, &row));
}

/// What was found is no longer true once the user marks the message that is
/// repeated as unread.
#[test]
fn a_quote_shows_whole_again_once_its_message_is_marked_unread() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    show(&inbox, &row);
    assert!(repeats(&inbox, &row));
    set_unread(&inbox, row.thread_id.unwrap());
    assert!(!repeats(&inbox, &row));
}

/// On a slow device the search can take longer than a message waits for it.
#[test]
fn a_message_whose_search_was_late_folds_the_next_time_and_not_on_screen() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    let turn = inbox.runtime.block_on(inbox.core.repeated_ends.turn.lock());
    let first = opened_message(&inbox, &row);
    assert!(first.repeated_end.html.is_none());
    // The same message loads again meanwhile, and its search goes on.
    assert!(opened_message(&inbox, &row).repeated_end.html.is_none());
    drop(turn);
    wait_until_found(&inbox, &row);
    let second = opened_message(&inbox, &row);
    assert!(second.repeated_end.html.is_some());

    // Loaded again while it shows, it stays as it is.
    let mut kept = kept_messages::KeptMessages::default();
    kept.open.open(row.id, true);
    let mut loaded = [second];
    kept_messages::keep_bodies(&kept, std::slice::from_ref(&first), &mut loaded);
    assert!(loaded[0].repeated_end.html.is_none());
}

/// The first page of the list brings the message it opens along.
#[test]
fn a_message_that_opens_with_the_list_is_not_searched() {
    let inbox = inbox();
    let row = reply_row(&inbox, 0, "Re: Plan", meeting());
    let with_the_list = || {
        inbox
            .runtime
            .block_on(inbox.core.load_stored_conversation(&row, Duration::ZERO))
            .unwrap()
            .unwrap()
            .messages
            .remove(0)
    };
    assert!(with_the_list().repeated_end.html.is_none());
    inbox
        .runtime
        .block_on(async { tokio::time::sleep(Duration::from_millis(200)).await });
    assert!(inbox.core.repeated_ends.found(i64::from(row.id)).is_none());
    // What is known by then folds.
    opened_message(&inbox, &row);
    wait_until_found(&inbox, &row);
    assert!(with_the_list().repeated_end.html.is_some());
}

#[test]
fn the_search_for_a_message_ends_when_another_one_opens() {
    let inbox = inbox();
    let left = reply_row(&inbox, 0, "Re: Plan", meeting());
    let next = reply_row(&inbox, 1, "Re: Plan", meeting());
    let turn = inbox.runtime.block_on(inbox.core.repeated_ends.turn.lock());
    opened_message(&inbox, &left);
    opened_message(&inbox, &next);
    drop(turn);
    wait_until_found(&inbox, &next);
    assert!(inbox.core.repeated_ends.found(i64::from(left.id)).is_none());
}

/// Archive takes a conversation's mail out of the folder whose list shows it,
/// also from a window of its own, and has no use where that mail is archived.
#[test]
fn archive_takes_the_mail_of_the_folder_a_list_shows() {
    use crate::mail_limits::of as limits;
    let (inbox, events) = inbox_with_events();
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (3,1,'Projects',NULL),(4,1,'Archive','archive');
         INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (3,1,1,3,3,'Re: Quarterly plan','sender@example.test',3,1,'cached');
         UPDATE threads SET message_count=2, last_message_at=3 WHERE id=1;",
    );
    let homes = || {
        let core = inbox.core.file_core();
        let homes = core.db.read(|conn| {
            let mut statement =
                conn.prepare("SELECT folder_id FROM messages WHERE thread_id = 1 ORDER BY id")?;
            let homes = statement.query_map([], |row| row.get(0))?;
            Ok(homes.collect::<Result<Vec<i64>, _>>()?)
        });
        inbox.runtime.block_on(homes).unwrap()
    };
    let row = list(&inbox, Scope::Folder(3));
    assert!(!limits(&row).no_archive);
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    reader_window::load_now(1, &inbox.runtime);
    // The window stays with its list while the main one shows another.
    list(&inbox, Scope::UNIFIED_INBOX);
    reader_window::list_changed();
    window(1).invoke_message_action("archive".into());
    until(&inbox, &events, || homes() == [1, 4]);

    // Sent also lists conversations with mail in the Inbox, which goes.
    write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (5,1,'Sent','sent');
         UPDATE messages SET folder_id = 5 WHERE id = 3;",
    );
    let row = list(&inbox, Scope::Unified(StandardMailbox::Sent));
    assert!(!limits(&row).no_archive);
    // Archive lists none of those.
    write(
        &inbox,
        "UPDATE messages SET folder_id = 4 WHERE thread_id = 1",
    );
    let row = list(&inbox, Scope::Unified(StandardMailbox::Archive));
    assert!(limits(&row).no_archive && limits(&row).archives_nothing);
    reader_window::close_all();
}

/// The reader offers Reply to list for the address in To that the original
/// kept on this device names, and the reply goes there alone.
#[test]
fn reply_to_list_answers_older_mail_from_its_kept_original() {
    let inbox = inbox();
    let original = inbox._dir.path().join("kept.eml");
    std::fs::write(
        &original,
        "From: Ana <ana@example.org>\r\n\
         To: Users@lists.example\r\n\
         List-Post: <mailto:users@lists.example>\r\n\
         Subject: Invoice\r\n\
         \r\n\
         Hello list.\r\n",
    )
    .unwrap();
    let original = original.to_string_lossy().into_owned();
    let list = "Users@lists.example";
    let open = |id, from, to| open_message(&inbox, id, from, to, None, Some(original.clone()));
    let listed = open(3, "ana@example.org", list);
    assert_eq!(listed.reply_list.as_deref(), Some(list));
    let source = inbox
        .runtime
        .block_on(inbox.core.load_compose_source(&listed, Some(3)))
        .unwrap()
        .source;
    assert_eq!(source.reply_list.as_deref(), Some(list));

    // A message that isn't to the list, and one's own to it, which Reply
    // follows up with the list.
    let own = "fixture@example.test";
    assert_eq!(open(4, "ana@example.org", own).reply_list, None);
    assert_eq!(open(5, own, list).reply_list, None);
}

/// "Save as template…" (#1668) opens the main window's template editor on the
/// message a conversation's window shows. Nothing is kept before it's saved
/// there, and a template with changes isn't replaced by another message's.
#[test]
fn a_windows_message_opens_in_the_template_editor() {
    let (inbox, events) = inbox_with_events();
    let app = &inbox.app;
    let runtime = inbox.runtime.handle();
    undo::install(app, &inbox.state, runtime, ExternalUrlOpener::default());
    composer::install(
        app,
        &inbox.state,
        runtime,
        documents::default_provider(),
        inbox._dir.path().into(),
        true,
    );
    write(
        &inbox,
        "INSERT INTO message_bodies (message_id,text_body,html_body)
         VALUES (1,'Here is the plan.'||char(10)||'Hi','<p>Here is the plan.</p><img src=\"cid:plan\"><blockquote>Hi</blockquote>'),
                (2,'-----BEGIN PGP MESSAGE-----',NULL);
         INSERT INTO attachments (message_id,filename,mime_type,size)
         VALUES (1,'plan.pdf','application/pdf',3);
         UPDATE messages SET subject='Re: Quarterly plan' WHERE id=1;",
    );
    let mut rows = inbox.state.borrow().messages.clone();
    rows.sort_by_key(|row| row.thread_id);
    for row in &rows {
        app.global::<ReaderWindows>().invoke_open(row.id);
    }
    let make = |id| window(id).global::<MessageTemplate>().invoke_create();
    let made = app.global::<MessageTemplate>();
    let form = app.global::<TemplateForm>();
    let told = |key: &str| app.global::<Notice>().get_message().key == key;
    let kept = || {
        let templates = inbox.runtime.block_on(inbox.core.list_email_templates());
        templates.unwrap().len()
    };

    make(1);
    until(&inbox, &events, || form.get_from_message());
    assert_eq!(form.get_name(), "Quarterly plan");
    assert_eq!(form.get_subject(), "Quarterly plan");
    assert_eq!(form.get_body(), "Here is the plan.");
    assert!(made.get_leaves_out());
    assert_eq!(kept(), 0);

    form.set_name("Plan".into());
    make(1);
    until(&inbox, &events, || {
        told("Save or close the template you're editing first.")
    });
    assert_eq!(form.get_name(), "Plan");

    let save = |name: &str| {
        made.invoke_save(
            name.into(),
            "/plan".into(),
            form.get_subject(),
            form.get_body(),
        )
    };
    assert!(!save(" "));
    assert_eq!(made.get_error().key, "Enter a template name.");
    assert!(save("Plan") && told("Email template saved."));
    assert_eq!(kept(), 1);
    form.set_editing(false);
    form.set_from_message(false);

    make(2);
    until(&inbox, &events, || {
        told(
            "An encrypted message can't be saved as a template, as templates are stored unencrypted.",
        )
    });
    assert!(!form.get_from_message());
    reader_window::close_all();
}
