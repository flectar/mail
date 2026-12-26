//! Conversations in windows of their own (#254): one window for each
//! conversation, which shows it, acts on it alone, and closes once the
//! conversation leaves.
use super::*;
use crate::mail::{Acted, WindowReads};
use crate::mail_window_tests::{Event, Events};
use crate::reader_host::ChangedMail;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use flectar_mail_core::models::{ActionKind, ActionParams};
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
    core: CoreMailSource,
    pub(crate) runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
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
fn inbox_with_events() -> (Inbox, mpsc::Receiver<Event>) {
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

fn write(inbox: &Inbox, sql: &'static str) {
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
fn list(inbox: &Inbox, scope: Scope) -> MailMessage {
    inbox.state.borrow_mut().scope = scope;
    mail_work::refresh(&inbox.app, &inbox.state, inbox.runtime.handle(), false, &[]).unwrap();
    settle(&inbox.app, &inbox.runtime, &inbox.state);
    let state = inbox.state.borrow();
    let row = state.messages.iter().find(|row| row.thread_id == Some(1));
    row.cloned().expect("the conversation is listed")
}

/// Lets the runtime work and runs what it hands back, until `done`.
fn until(inbox: &Inbox, events: &mpsc::Receiver<Event>, done: impl Fn() -> bool) {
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
fn show_in_main(inbox: &Inbox, row: &MailMessage, id: i64) {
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
        .block_on(inbox.core.load_stored_conversation(&row))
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
/// has answered since: on its draft from Drafts, elsewhere on its last.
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
        .block_on(inbox.core.load_stored_conversation(&row))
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

    write(
        &inbox,
        "UPDATE messages SET is_draft=0, folder_id=4 WHERE id=3",
    );
    reader_window::load_now(1, &inbox.runtime);
    assert_eq!(opened(&inbox, &window), (3, false, String::new()));
    let own = reader_window::row(1).unwrap();
    assert_eq!(MailTarget::of(&own), Some(MailTarget::Thread(1)));
    assert!(own.rights.archive);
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
    }
}

/// Drafts offers neither Archive nor Spam, and in Gmail no other folder. The
/// keys for them do nothing there.
#[test]
fn drafts_offers_only_where_a_draft_can_go() {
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
    assert!(limits.no_archive && limits.no_spam);
    assert!(!limits.no_moving && !limits.no_trash && !limits.no_starring);
    let handle = inbox.runtime.handle();
    inbox.app.global::<ReaderWindows>().invoke_open(row.id);
    for action in ["archive", "spam"] {
        perform_mail_list_action(&inbox.app, &inbox.state, handle, row.id, action, false).unwrap();
        window(1).invoke_message_action(action.into());
        assert!(reader_window::row(1).is_some());
    }
    assert!(!inbox.app.global::<Notice>().get_shown());
    assert_eq!(list(&inbox, drafts).id, row.id);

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
        assert_eq!(list(&inbox, starred).rights, RowRights::ALL);
    }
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
