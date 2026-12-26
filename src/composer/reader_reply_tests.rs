//! The reply written in the field under the open message (src/quick_reply.rs).

use super::tests::{find_item, labelled, press, press_key, settle};
use super::*;
use crate::mail_window_tests::Event;
use crate::reader_window_tests::{self as windows, Inbox, inbox_with_events, list, show_in_main};
use crate::{QuickReply, ReaderWindows, reader_window};
use std::sync::mpsc::Receiver;

/// Conversation 1's message is open in the main window, with the field.
struct Reading {
    inbox: Inbox,
    events: Receiver<Event>,
    composers: Rc<Composers>,
}

fn reading() -> Reading {
    let (inbox, events) = inbox_with_events();
    windows::write(
        &inbox,
        "INSERT INTO folders (id,account_id,path,role) VALUES (3,1,'Drafts','drafts'), (4,1,'Trash','trash');
         INSERT OR REPLACE INTO sender_identities (account_id,email,is_primary,is_provider_default,verification_status)
         VALUES (1,'fixture@example.test',1,1,'accepted');
         UPDATE messages SET message_id='plan@example.test',
                to_json='[{\"name\":null,\"email\":\"fixture@example.test\"},{\"name\":null,\"email\":\"ben@example.test\"}]',
                cc_json='[{\"name\":null,\"email\":\"cleo@example.test\"}]'
          WHERE id=1;",
    );
    let accounts = inbox
        .runtime
        .block_on(inbox.core.file_core().list_accounts())
        .unwrap();
    inbox.state.borrow_mut().connected_accounts = accounts;
    inbox.app.set_compose_account_id(1);
    let handle = inbox.runtime.handle();
    crate::undo::install(
        &inbox.app,
        &inbox.state,
        handle,
        crate::ExternalUrlOpener::default(),
    );
    let composers = install(
        &inbox.app,
        &inbox.state,
        handle,
        documents::default_provider(),
        inbox._dir.path().into(),
        true,
    );
    crate::quick_reply::install(&inbox.app, &inbox.state, handle);
    crate::quick_reply::offer(&inbox.app, true);
    let reading = Reading {
        inbox,
        events,
        composers,
    };
    reading.show(1);
    reading
}

impl Reading {
    /// Opens message `id`, which is alone in its conversation, in the main window.
    fn show(&self, id: i64) {
        list(&self.inbox, Scope::UNIFIED_INBOX);
        let row = {
            let state = self.inbox.state.borrow();
            let mut rows = state.messages.iter();
            rows.find(|row| row.thread_id == Some(id)).cloned().unwrap()
        };
        show_in_main(&self.inbox, &row, id);
        self.turn();
    }

    fn until(&self, done: impl Fn() -> bool) {
        windows::until(&self.inbox, &self.events, || {
            slint::platform::update_timers_and_animations();
            done()
        });
    }

    /// Lets what waits for the next turn of the event loop happen.
    fn turn(&self) {
        let turns = Cell::new(0);
        self.until(|| turns.replace(turns.get() + 1) > 3);
    }

    fn field(&self) -> QuickReply<'_> {
        self.inbox.app.global()
    }

    fn type_in(&self, text: &str) {
        type_in(&self.field(), text);
    }

    fn sessions(&self) -> Vec<Rc<ComposeSession>> {
        let sessions = self.composers.sessions.borrow();
        let open = sessions.iter().filter(|session| !session.disposed.get());
        open.cloned().collect()
    }

    /// The composer behind the field, once its account's settings are here.
    fn session(&self) -> Rc<ComposeSession> {
        let sessions = self.sessions();
        assert_eq!(sessions.len(), 1);
        let host = sessions[0].host().unwrap();
        self.until(|| host.preferences().get_composer_preferences_ready());
        sessions[0].clone()
    }

    fn rows(&self, sql: &'static str) -> Vec<String> {
        let read = self.inbox.core.file_core().db.read(move |conn| {
            let mut rows = conn.prepare(sql)?;
            Ok(rows
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?)
        });
        self.inbox.runtime.block_on(read).unwrap()
    }

    /// The text of each saved draft that isn't in Trash.
    fn drafts(&self) -> Vec<String> {
        self.rows(
            "SELECT b.text_body FROM messages m JOIN message_bodies b ON b.message_id = m.id
              WHERE m.is_draft = 1 AND m.folder_id <> 4 ORDER BY m.id",
        )
    }
}

fn type_in(field: &QuickReply<'_>, text: &str) {
    field.set_written(text.into());
    field.invoke_edited();
}

/// It is a draft of its own once the message is left, as when a composer
/// closes, and stays the only one while the user goes on with it.
#[test]
fn a_reply_under_a_message_is_a_draft_once_the_message_is_left() {
    let reading = reading();
    reading.type_in("Y");
    reading.type_in("Yes, please.");
    let session = reading.session();
    let host = session.host().unwrap();
    assert_eq!(host.ui().get_to(), "sender@example.test");
    assert_eq!(host.ui().get_subject(), "Re: Quarterly plan");
    // No window opened for it, so none keeps the app from ending.
    assert_eq!(open_windows(), 0);
    assert!(!host.window().is_visible());
    // The app may end at any time, so it is noted while it is written.
    let noted = || reading.rows("SELECT CAST(COUNT(*) AS TEXT) FROM open_messages");
    reading.until(|| noted() == ["1"]);
    assert!(reading.drafts().is_empty());
    // The same message comes again, as after a sync.
    reading.show(1);
    assert_eq!(reading.field().get_written(), "Yes, please.");

    reading.show(2);
    assert_eq!(reading.field().get_written(), "");
    reading.until(|| reading.sessions().is_empty());
    let saved = reading.drafts();
    assert_eq!(saved.len(), 1);
    assert!(saved[0].starts_with("Yes, please."), "{saved:?}");
    assert_eq!(noted(), ["0"]);
    assert!(!reading.field().get_continues());

    // Back at the message, the draft goes on in the composer.
    reading.show(1);
    reading.until(|| reading.field().get_continues());
    assert!(reading.field().get_draft().starts_with("Yes, please."));
    reading.field().invoke_go_on(0, 0);
    reading.until(|| reading.composers.in_app().is_some());
    let session = reading.composers.in_app().unwrap();
    session.save_to_drafts();
    assert_eq!(reading.drafts().len(), 1);
}

#[test]
fn a_reply_whose_text_is_deleted_leaves_no_draft() {
    let reading = reading();
    reading.type_in("Yes");
    let session = reading.session();
    // It went to the account's server meanwhile, as it does now and then.
    session.keep_now(kept::Upload::Now);
    session.settle_kept();
    assert_eq!(reading.drafts().len(), 1);
    reading.type_in("Yes, please.");
    session.keep_now(kept::Upload::Now);
    session.settle_kept();
    assert_eq!(reading.drafts().len(), 1);

    reading.type_in("");
    reading.show(2);
    reading.until(|| reading.sessions().is_empty());
    assert!(reading.drafts().is_empty());

    // Nothing was ever written under this one.
    reading.type_in("");
    assert!(reading.sessions().is_empty());
}

#[test]
fn a_reply_outlives_the_app_its_message_and_the_setting() {
    let reading = reading();
    reading.type_in("Before quitting");
    save_open_messages();
    assert!(reading.drafts()[0].starts_with("Before quitting"));
    windows::write(&reading.inbox, "DELETE FROM messages WHERE is_draft = 1");
    reading.turn();

    reading.show(1);
    reading.type_in("Before the setting went off");
    reading.session();
    crate::quick_reply::offer(&reading.inbox.app, false);
    reading.until(|| reading.sessions().is_empty());
    assert!(reading.drafts()[0].starts_with("Before the setting"));
    windows::write(&reading.inbox, "DELETE FROM messages WHERE is_draft = 1");
    crate::quick_reply::offer(&reading.inbox.app, true);

    // Moved to Trash elsewhere, and then gone for good, while someone writes.
    reading.show(1);
    reading.type_in("Before it was deleted");
    reading.session();
    windows::write(
        &reading.inbox,
        "UPDATE messages SET folder_id = 4 WHERE id = 1;
         DELETE FROM message_folders WHERE message_id = 1;
         DELETE FROM messages WHERE id = 1;",
    );
    reading.show(2);
    reading.until(|| reading.sessions().is_empty());
    assert!(reading.drafts()[0].starts_with("Before it was deleted"));
}

#[test]
fn every_window_shows_the_one_reply_to_a_message() {
    let reading = reading();
    let app = &reading.inbox.app;
    let row = reader_host::row(&reading.inbox.state, ReaderKey::Main).unwrap();
    app.global::<ReaderWindows>().invoke_open(row.id);
    reader_window::load_now(1, &reading.inbox.runtime);
    let other = reader_window::host(1).unwrap().upgrade().unwrap();
    let field = other.global::<QuickReply>();

    reading.type_in("Friday");
    assert_eq!(field.get_written(), "Friday");
    type_in(&field, "Friday works.");
    assert_eq!(reading.field().get_written(), "Friday works.");
    reading.session();

    // One window leaves the message, and the other still shows it.
    reading.show(2);
    assert_eq!(reading.sessions().len(), 1);
    assert_eq!(field.get_written(), "Friday works.");
    assert!(reading.drafts().is_empty());
    reader_window::close_all();
    reading.until(|| reading.sessions().is_empty());
    let saved = reading.drafts();
    assert_eq!(saved.len(), 1);
    assert!(saved[0].starts_with("Friday works."), "{saved:?}");
}

#[test]
fn a_reply_under_a_message_goes_to_everyone_when_asked() {
    let reading = reading();
    reading.type_in("Fine with me.");
    let host = reading.session().host().unwrap();
    let ui = host.ui();
    let choose = |to_all| {
        reading.field().set_recipients(to_all);
        reading.field().invoke_choose_recipients();
        reading.turn();
        assert_eq!(reading.field().get_recipients(), to_all);
        format!("{}|{}", ui.get_to(), ui.get_cc())
    };
    let all = choose(1);
    for address in ["sender", "ben", "cleo"] {
        assert!(all.contains(&format!("{address}@example.test")), "{all}");
    }
    assert!(!all.contains("fixture@example.test"), "{all}");
    assert_eq!(choose(0), "sender@example.test|");
    choose(1);

    // Another choice alone is nothing written.
    reading.type_in("");
    reading.show(2);
    reading.until(|| reading.sessions().is_empty());
    assert!(reading.drafts().is_empty());

    // Chosen before the first letter, it counts as well.
    reading.show(1);
    reading.field().set_recipients(1);
    reading.field().invoke_choose_recipients();
    reading.type_in("Me too.");
    let host = reading.session().host().unwrap();
    assert!(host.ui().get_cc().contains("cleo@example.test"));
}

#[test]
fn a_reply_goes_on_in_the_composer_where_its_caret_was() {
    let reading = reading();
    let app = &reading.inbox.app;
    reading.type_in("See you on Friday.");
    let session = reading.session();
    reading.field().invoke_go_on(11, 17);
    assert!(session.is_in_app());
    let main = app.global::<ComposerUi>();
    assert!(main.get_open());
    assert!(main.get_body().starts_with("See you on Friday."));
    assert_eq!(main.get_to(), "sender@example.test");
    let selected = session.document.borrow().selection();
    assert_eq!((selected.start, selected.end), (11, 17));
    reading.turn();
    assert!(reading.field().get_continues());
    // The field's button brings that composer back up.
    main.set_minimized(true);
    reading.field().invoke_go_on(0, 0);
    assert!(!main.get_minimized());
    assert_eq!(reading.sessions().len(), 1);
    session.save_to_drafts();

    // Beside another message, and where Settings says so, in its own window.
    windows::write(&reading.inbox, "DELETE FROM messages WHERE is_draft = 1");
    reading.turn();
    reading.show(1);
    reading.until(|| !reading.field().get_continues());
    app.set_compose_in_window(true);
    reading.type_in("Yes.");
    let session = reading.session();
    // The toolbar's Reply all goes on with it too, and not with a second reply.
    app.invoke_compose_message_action("reply_all".into());
    assert_eq!(reading.sessions().len(), 1);
    assert!(!session.is_in_app() && !session.is_under_message());
    assert_eq!(open_windows(), 1);
    let host = session.host().unwrap();
    assert!(host.ui().get_body().starts_with("Yes."));
    assert!(host.ui().get_cc().contains("cleo@example.test"));
}

#[test]
fn a_reply_under_a_message_is_checked_sent_and_can_be_taken_back() {
    let reading = reading();
    let main = reading.inbox.app.global::<ComposerUi>();
    // Sent before the account's settings are here, it waits for them.
    reading.type_in("The poster is attached.");
    reading.field().invoke_send();
    reading.until(|| main.get_send_check_open());
    assert_eq!(main.get_send_check(), "attachment");
    assert!(main.get_open() && !main.get_sending());
    assert!(main.get_body().starts_with("The poster is attached."));
    main.set_send_check_open(false);
    reading.composers.in_app().unwrap().close();
    reading.until(|| reading.sessions().is_empty() && !reading.field().get_continues());

    reading.type_in("Yes, please.");
    reading.session();
    reading.field().invoke_send();
    reading.until(|| reading.sessions().is_empty());
    assert!(!main.get_open());
    reading.turn();
    assert_eq!(reading.field().get_written(), "");
    assert!(!reading.field().get_continues());

    // Taken back, the composer has it, and discarding it leaves nothing.
    reading.inbox.app.global::<Notice>().invoke_act();
    assert!(main.get_open());
    assert!(main.get_body().starts_with("Yes, please."));
    assert_eq!(main.get_to(), "sender@example.test");
    reading.composers.in_app().unwrap().close();
    assert!(reading.drafts().is_empty());

    // Without the settings the composer shows it, as it can't go out.
    reading.turn();
    reading.until(|| !reading.field().get_continues());
    reading.type_in("When?");
    let session = reading.session();
    let preferences = session.host().unwrap();
    preferences
        .preferences()
        .set_composer_preferences_ready(false);
    session.reply_step.set(Some(ReplyStep::Send));
    session.take_reply_step();
    assert!(session.is_in_app() && !main.get_sending());
}

/// The server never said whether it took the reply (#1621).
#[test]
fn a_reply_that_may_be_out_says_so_in_the_composer() {
    let reading = reading();
    reading.type_in("Yes, please.");
    let session = reading.session();
    session.send_action.set(Some(7));
    reading.composers.send_finished(ComposeSendUpdate {
        action_id: 7,
        result: Err(crate::mail::NotSent::MayBeOut),
    });
    let main = reading.inbox.app.global::<ComposerUi>();
    assert!(session.is_in_app() && main.get_open());
    assert!(main.get_body().starts_with("Yes, please."));
    let asks = "This message may already have been sent. If you send it again, it may arrive twice. Your draft is kept.";
    assert_eq!(main.get_message().key, asks);
    assert!(main.get_notice_is_error());
}

#[test]
fn a_reply_comes_from_the_account_of_its_message() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
         SELECT 2,'team@example.test',provider,auth_kind,'team',incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json FROM accounts WHERE id=1;
         INSERT INTO folders (id,account_id,path,role) VALUES (5,2,'INBOX','inbox');
         INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count) VALUES (5,2,'tickets',5,1);
         INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (5,2,5,5,5,'Tickets','dana@example.test',5,1,'cached');",
    );
    let accounts = reading
        .inbox
        .runtime
        .block_on(reading.inbox.core.file_core().list_accounts())
        .unwrap();
    reading.inbox.state.borrow_mut().connected_accounts = accounts;
    reading.show(5);
    reading.type_in("Two, please.");
    let host = reading.session().host().unwrap();
    assert_eq!(host.ui().get_account_id(), 2);
    assert_eq!(host.ui().get_to(), "dana@example.test");
}

/// The field itself, as the keyboard and a screen reader reach it.
#[test]
fn keys_send_the_reply_and_leave_the_field() {
    use i_slint_core::{
        input::{FocusReason, InternalKeyEvent, KeyEventType},
        items::TextInput,
        window::WindowInner,
    };
    use slint::platform::{Key, WindowEvent};
    let reading = reading();
    let app = &reading.inbox.app;
    app.global::<crate::MotionSettings>().set_enabled(false);
    app.set_startup_hydrated(true);
    app.show().unwrap();
    let window = app.window();
    window.set_size(slint::PhysicalSize::new(1400, 1000));
    settle(window);
    let field = || {
        find_item(window, |item| {
            item.is_visible()
                && item.downcast::<TextInput>().is_some()
                && item
                    .accessible_string_property(
                        i_slint_core::accessibility::AccessibleStringProperty::Label,
                    )
                    .as_deref()
                    == Some("Your reply")
        })
        .expect("the field")
    };
    let focus = || {
        WindowInner::from_pub(window).set_focus_item(&field(), true, FocusReason::PointerClick);
    };
    let has_focus = || {
        let focused = WindowInner::from_pub(window).focus_item.borrow().upgrade();
        focused.is_some_and(|item| item == field())
    };
    let control = |key: Key| {
        let text: SharedString = Key::Control.into();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        press_key(window, key);
        window.dispatch_event(WindowEvent::KeyReleased { text });
    };
    let compose = |word: &str| {
        window.dispatch_event(WindowEvent::internal(InternalKeyEvent {
            event_type: KeyEventType::UpdateComposition,
            preedit_text: word.into(),
            ..InternalKeyEvent::default()
        }));
    };

    focus();
    // A letter goes into the field, not to a command of that letter.
    press_key(window, 'r');
    press_key(window, 'e');
    assert_eq!(reading.field().get_written(), "re");
    assert_eq!(reading.sessions().len(), 1);
    press_key(window, Key::Escape);
    assert!(!has_focus());
    assert_eq!(reading.field().get_written(), "re");
    // The field is left, so the empty shortcut does nothing more there.
    control(Key::Return);
    assert_eq!(reading.sessions().len(), 1);

    // A word an input method is still at counts, and goes along.
    reading.type_in("");
    focus();
    compose("안녕");
    assert_eq!(reading.field().get_written(), "");
    control(Key::Return);
    reading.until(|| reading.sessions().is_empty());
    let sent = reading.rows(
        "SELECT b.text_body FROM pending_actions a JOIN message_bodies b ON b.message_id = a.message_id
          WHERE a.kind = 'send'",
    );
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("안녕"), "{sent:?}");

    // As the app quits, too.
    reading.turn();
    focus();
    compose("네");
    save_open_messages();
    assert!(
        reading.drafts().iter().any(|text| text.starts_with("네")),
        "{:?}",
        reading.drafts()
    );
    assert!(labelled(window, "Send").is_some());
}

#[test]
fn a_reply_that_goes_on_elsewhere_has_one_button() {
    let reading = reading();
    let app = &reading.inbox.app;
    app.global::<crate::MotionSettings>().set_enabled(false);
    app.set_startup_hydrated(true);
    app.show().unwrap();
    app.window().set_size(slint::PhysicalSize::new(1400, 1000));
    reading.type_in("Yes, please.");
    reading.session();
    reading.show(2);
    reading.until(|| reading.sessions().is_empty());
    reading.show(1);
    reading.until(|| reading.field().get_continues());
    settle(app.window());
    press(app.window(), "Continue editing");
    reading.until(|| reading.composers.in_app().is_some());
    let main = app.global::<ComposerUi>();
    assert!(main.get_body().starts_with("Yes, please."));
}
