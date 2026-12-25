//! Conversations in windows of their own (#254): one window for each
//! conversation, which shows it, acts on it alone, and closes once the
//! conversation leaves.
use super::*;
use crate::email_document::ScannedHtml;
use crate::mail::Acted;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use flectar_mail_core::repeated_text::RepeatedEnd;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};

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

pub(crate) fn inbox() -> Inbox {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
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

fn opened(inbox: &Inbox, row: &MailMessage) -> MailMessage {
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
        let before = opened(&inbox, &row);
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
            let mut loaded = [opened(&inbox, &row)];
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
    let message = opened(&inbox, &row);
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
    let first = opened(&inbox, &row);
    assert!(first.repeated_end.html.is_none());
    // The same message loads again meanwhile, and its search goes on.
    assert!(opened(&inbox, &row).repeated_end.html.is_none());
    drop(turn);
    wait_until_found(&inbox, &row);
    let second = opened(&inbox, &row);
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
    opened(&inbox, &row);
    wait_until_found(&inbox, &row);
    assert!(with_the_list().repeated_end.html.is_some());
}

#[test]
fn the_search_for_a_message_ends_when_another_one_opens() {
    let inbox = inbox();
    let left = reply_row(&inbox, 0, "Re: Plan", meeting());
    let next = reply_row(&inbox, 1, "Re: Plan", meeting());
    let turn = inbox.runtime.block_on(inbox.core.repeated_ends.turn.lock());
    opened(&inbox, &left);
    opened(&inbox, &next);
    drop(turn);
    wait_until_found(&inbox, &next);
    assert!(inbox.core.repeated_ends.found(i64::from(left.id)).is_none());
}
