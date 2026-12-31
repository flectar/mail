//! The reply written in the field under the open message (src/quick_reply.rs).

use super::tests::{
    click_button, find_item, labelled, on_screen, press, press_key, settle, signature,
};
use super::*;
use crate::mail_window_tests::Event;
use crate::reader_window_tests::{
    self as windows, Inbox, inbox_with_events, list_conversation, show_in_main,
};
use crate::{QuickReply, ReaderWindows, reader_window};
use flectar_mail_core::models::MessageFormat;
use i_slint_core::{
    accessibility::AccessibleStringProperty,
    input::{FocusReason, InternalKeyEvent, KeyEventType},
    items::TextInput,
    window::WindowInner,
};
use slint::platform::{Key, WindowEvent};
use std::sync::mpsc::Receiver;

/// Conversation 1's message is open in the main window, with the field.
pub(super) struct Reading {
    pub(super) inbox: Inbox,
    events: Receiver<Event>,
    pub(super) composers: Rc<Composers>,
}

pub(super) fn reading() -> Reading {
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
    // The window shows mail once it has an account.
    inbox
        .app
        .set_connected_accounts(ModelRc::new(VecModel::from(vec![crate::AccountRow {
            id: 1,
            email: "fixture@example.test".into(),
            ..Default::default()
        }])));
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
    pub(super) fn show(&self, id: i64) {
        let row = list_conversation(&self.inbox, Scope::UNIFIED_INBOX, id);
        show_in_main(&self.inbox, &row, id);
        self.turn();
    }

    pub(super) fn until(&self, done: impl Fn() -> bool) {
        windows::until(&self.inbox, &self.events, || {
            slint::platform::update_timers_and_animations();
            done()
        });
    }

    /// Lets what waits for the next turn of the event loop happen.
    pub(super) fn turn(&self) {
        let turns = Cell::new(0);
        self.until(|| turns.replace(turns.get() + 1) > 3);
    }

    pub(super) fn field(&self) -> QuickReply<'_> {
        self.inbox.app.global()
    }

    pub(super) fn type_in(&self, text: &str) {
        type_in(&self.field(), text);
    }

    pub(super) fn sessions(&self) -> Vec<Rc<ComposeSession>> {
        let sessions = self.composers.sessions.borrow();
        let open = sessions.iter().filter(|session| !session.disposed.get());
        open.cloned().collect()
    }

    /// The composer behind the field, once its account's settings are here.
    pub(super) fn session(&self) -> Rc<ComposeSession> {
        let sessions = self.sessions();
        assert_eq!(sessions.len(), 1);
        let host = sessions[0].host().unwrap();
        self.until(|| host.preferences().get_composer_preferences_ready());
        sessions[0].clone()
    }

    pub(super) fn rows(&self, sql: &'static str) -> Vec<String> {
        let core = self.inbox.core.file_core();
        let read = core.db.read(move |conn| {
            let mut rows = conn.prepare(sql)?;
            Ok(rows
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?)
        });
        self.inbox.runtime.block_on(read).unwrap()
    }

    /// Adds account 2, whose inbox has message 5, with the settings, the
    /// protocol unless it is that of account 1, and the server it sends with.
    fn add_account(&self, settings: &'static str, protocol: &'static str, smtp: &'static str) {
        let core = self.inbox.core.file_core();
        let add = core.db.write(move |conn| {
            conn.execute(
                "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                 SELECT 2,'team@example.test',provider,auth_kind,'team',incoming_host,incoming_port,?3,smtp_port,created_at,
                        COALESCE(NULLIF(?2,''),mail_protocol),CASE ?1 WHEN '{}' THEN settings_json ELSE ?1 END
                   FROM accounts WHERE id=1",
                (settings, protocol, smtp),
            )?;
            conn.execute_batch(
                "INSERT INTO folders (id,account_id,path,role) VALUES (5,2,'INBOX','inbox');
                 INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count) VALUES (5,2,'tickets',5,1);
                 INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                 VALUES (5,2,5,5,5,'Tickets','dana@example.test',5,1,'cached');",
            )?;
            Ok(())
        });
        self.inbox.runtime.block_on(add).unwrap();
        let accounts = self
            .inbox
            .runtime
            .block_on(self.inbox.core.file_core().list_accounts())
            .unwrap();
        self.inbox.state.borrow_mut().connected_accounts = accounts;
    }

    /// The app started again on the same files, after it ended without a word.
    fn next_start(&self) -> CoreMailSource {
        let dir = self.inbox._dir.path();
        self.inbox
            .runtime
            .block_on(CoreMailSource::start(
                flectar_mail_core::config::Paths::for_tests(dir),
                std::sync::Arc::new(
                    flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore::new(
                        dir.join("credentials.json"),
                    ),
                ),
                std::sync::Arc::new(
                    flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default(),
                ),
            ))
            .unwrap()
    }

    /// Message 1 as it's quoted, with `html`.
    fn whole(&self, html: &str) -> ComposeSource {
        let core = &self.inbox.core;
        let stored = self.inbox.runtime.block_on(core.stored_compose_source(1));
        ComposeSource {
            html_body: Some(html.to_owned()),
            ..stored.unwrap().source
        }
    }

    /// The HTML of each message on its way.
    fn sent_html(&self) -> Vec<String> {
        self.rows(
            "SELECT COALESCE(b.html_body, '') FROM pending_actions a JOIN message_bodies b ON b.message_id = a.message_id
              WHERE a.kind = 'send'",
        )
    }

    /// The text of each message on its way.
    fn sent(&self) -> Vec<String> {
        self.rows(
            "SELECT b.text_body FROM pending_actions a JOIN message_bodies b ON b.message_id = a.message_id
              WHERE a.kind = 'send'",
        )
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
    // Only some accounts' servers get a message while it is written.
    windows::write(
        &reading.inbox,
        "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1",
    );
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
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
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
    // They may still come.
    session.preferences_loading.set(true);
    reading.field().invoke_send();
    assert!(session.is_under_message() && reading.field().get_sending());
    // They don't.
    session.preferences_loading.set(false);
    session.take_reply_step();
    assert!(session.is_in_app() && !main.get_sending());
    session.dispose();

    // Nor do they when Send comes later.
    reading.turn();
    reading.until(|| !reading.field().get_continues());
    reading.type_in("Where?");
    let session = reading.session();
    let host = session.host().unwrap();
    host.preferences().set_composer_preferences_ready(false);
    reading.field().invoke_send();
    assert!(!session.is_under_message());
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
    reading.add_account("{}", "", "smtp.example.test");
    reading.show(5);
    reading.type_in("Two, please.");
    let host = reading.session().host().unwrap();
    assert_eq!(host.ui().get_account_id(), 2);
    assert_eq!(host.ui().get_to(), "dana@example.test");
}

/// The window that shows the field, for the keyboard and a screen reader.
pub(super) struct Keys<'a> {
    window: &'a slint::Window,
}

impl<'a> Keys<'a> {
    fn on(window: &'a slint::Window) -> Self {
        window.set_size(slint::PhysicalSize::new(1400, 1000));
        settle(window);
        Self { window }
    }

    pub(super) fn main(app: &'a AppWindow) -> Self {
        app.global::<crate::MotionSettings>().set_enabled(false);
        app.set_startup_hydrated(true);
        app.show().unwrap();
        Self::on(app.window())
    }

    fn field(&self) -> i_slint_core::item_tree::ItemRc {
        find_item(self.window, |item| {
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
    }

    pub(super) fn focus(&self) {
        WindowInner::from_pub(self.window).set_focus_item(
            &self.field(),
            true,
            FocusReason::PointerClick,
        );
        slint::platform::update_timers_and_animations();
    }

    fn has_focus(&self) -> bool {
        let focused = WindowInner::from_pub(self.window)
            .focus_item
            .borrow()
            .upgrade();
        focused.is_some_and(|item| item == self.field())
    }

    fn press(&self, key: impl Into<SharedString>) {
        press_key(self.window, key);
    }

    pub(super) fn control(&self, key: Key) {
        let text: SharedString = Key::Control.into();
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        press_key(self.window, key);
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn compose(&self, word: &str) {
        self.window
            .dispatch_event(WindowEvent::internal(InternalKeyEvent {
                event_type: KeyEventType::UpdateComposition,
                preedit_text: word.into(),
                ..InternalKeyEvent::default()
            }));
    }
}

/// The field itself, as the keyboard and a screen reader reach it.
#[test]
fn keys_send_the_reply_and_leave_the_field() {
    let reading = reading();
    let keys = Keys::main(&reading.inbox.app);
    keys.focus();
    // A letter goes into the field, not to a command of that letter.
    keys.press('r');
    keys.press('e');
    assert_eq!(reading.field().get_written(), "re");
    assert_eq!(reading.sessions().len(), 1);
    keys.press(Key::Escape);
    assert!(!keys.has_focus());
    assert_eq!(reading.field().get_written(), "re");
    // The field is left, so the empty shortcut does nothing more there.
    keys.control(Key::Return);
    assert_eq!(reading.sessions().len(), 1);

    // A word an input method is still at counts, and goes along.
    reading.type_in("");
    keys.focus();
    keys.compose("안녕");
    assert_eq!(reading.field().get_written(), "");
    keys.control(Key::Return);
    reading.until(|| reading.sessions().is_empty());
    let sent = reading.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("안녕"), "{sent:?}");

    // As the app quits, too.
    reading.turn();
    keys.focus();
    keys.compose("네");
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    assert!(
        reading.drafts().iter().any(|text| text.starts_with("네")),
        "{:?}",
        reading.drafts()
    );
    assert!(labelled(keys.window, "Send").is_some());
}

/// The message goes away by itself while someone writes under it, as when
/// another device moves it.
#[test]
fn what_is_typed_after_the_message_went_away_answers_no_other() {
    let reading = reading();
    let keys = Keys::main(&reading.inbox.app);
    keys.focus();
    keys.press('y');
    keys.compose("안녕");
    reading.show(2);
    assert_eq!(reading.field().get_written(), "");
    keys.press('e');
    keys.press('a');
    keys.control(Key::Return);
    reading.turn();
    assert!(!keys.has_focus());
    assert_eq!(reading.field().get_written(), "");
    // What was written before is the first message's, with the unfinished word.
    reading.until(|| reading.sessions().is_empty());
    let drafts = reading.drafts();
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].starts_with("y안녕"), "{drafts:?}");
    // None of the letters was a command, and nothing was sent.
    let actions = "SELECT kind FROM pending_actions WHERE kind IN ('archive', 'send')";
    assert!(reading.rows(actions).is_empty());

    // Another key goes back to the message, and the field takes text again.
    keys.press(Key::Escape);
    keys.focus();
    keys.press('o');
    assert_eq!(reading.field().get_written(), "o");
    let host = reading.session().host().unwrap();
    assert_eq!(host.ui().get_subject(), "Re: Lunch on Friday");
}

/// All that was written is one unfinished word, as a sentence in Japanese is.
#[test]
fn an_unfinished_word_begins_the_reply_to_the_message_that_goes_away() {
    let reading = reading();
    let keys = Keys::main(&reading.inbox.app);
    keys.focus();
    keys.compose("안녕");
    assert!(reading.sessions().is_empty());
    reading.show(2);
    assert_eq!(reading.field().get_written(), "");
    reading.until(|| !reading.drafts().is_empty() && reading.sessions().is_empty());
    let drafts = reading.drafts();
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].starts_with("안녕"), "{drafts:?}");
    let answered = "SELECT CAST(in_reply_to_message_id AS TEXT) FROM drafts_meta";
    assert_eq!(reading.rows(answered), ["1"]);
}

/// Another message was chosen, and the reader still shows the one before it.
#[test]
fn a_letter_answers_the_message_it_was_written_under() {
    let reading = reading();
    let state = &reading.inbox.state;
    let row = {
        let state = state.borrow();
        let mut rows = state.messages.iter();
        rows.find(|row| row.thread_id == Some(2)).unwrap().id
    };
    state.borrow_mut().selected_id = Some(row);
    reading.type_in("Yes");
    assert_eq!(reading.field().get_written(), "Yes");
    let sessions = reading.sessions();
    assert_eq!(sessions.len(), 1);
    let host = sessions[0].host().unwrap();
    assert_eq!(host.ui().get_subject(), "Re: Quarterly plan");
    assert_eq!(host.ui().get_to(), "sender@example.test");
    reading.type_in("Yes, please.");
    assert!(host.ui().get_body().starts_with("Yes, please."));
    assert_eq!(reading.sessions().len(), 1);
}

#[test]
fn a_key_right_after_send_begins_no_second_reply() {
    let reading = reading();
    reading.type_in("Yes, please.");
    reading.session();
    reading.field().invoke_send();
    // Before the next turn of the event loop.
    assert_eq!(reading.field().get_written(), "");
    reading.type_in("\n");
    assert!(reading.sessions().is_empty());
    reading.turn();
    assert_eq!(reading.sent().len(), 1);
    assert_eq!(reading.field().get_written(), "");

    // The composer has the reply now, and a field that doesn't know yet
    // begins no second one.
    reading.type_in("See you on Friday.");
    let session = reading.session();
    session.show_whole(None);
    reading.type_in("See you on Friday.\n");
    assert_eq!(reading.sessions().len(), 1);
    assert!(reading.field().get_continues());
}

#[test]
fn a_reader_window_that_closes_keeps_the_unfinished_word() {
    let reading = reading();
    let app = &reading.inbox.app;
    let row = reader_host::row(&reading.inbox.state, ReaderKey::Main).unwrap();
    app.global::<ReaderWindows>().invoke_open(row.id);
    reader_window::load_now(1, &reading.inbox.runtime);
    // Only that window shows the message.
    reading.show(2);
    let other = reader_window::host(1).unwrap().upgrade().unwrap();
    let keys = Keys::on(other.window());
    keys.focus();
    keys.press('y');
    keys.compose("안녕");
    reader_window::close_all();
    reading.until(|| reading.sessions().is_empty());
    let drafts = reading.drafts();
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].starts_with("y안녕"), "{drafts:?}");
}

/// It says so before the first letter, and without a composer.
#[test]
fn the_field_says_who_the_reply_goes_to() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "UPDATE messages SET reply_to = '[{\"name\":\"Dana, Sales\",\"email\":\"sales@example.test\"}]' WHERE id = 1;",
    );
    let field = reading.field();
    assert_eq!(field.get_to(), "");
    field.set_focused(true);
    field.invoke_entered();
    reading.until(|| !field.get_to().is_empty());
    assert!(reading.sessions().is_empty());
    assert_eq!(field.get_to(), "\"Dana, Sales\" <sales@example.test>");
    assert_eq!(field.get_from(), "");

    field.set_recipients(1);
    field.invoke_choose_recipients();
    reading.turn();
    assert_eq!(
        field.get_to(),
        "Dana, Sales, ben@example.test, cleo@example.test"
    );
    assert!(field.get_everyone().contains("<sales@example.test>"));
    reading.type_in("Fine.");
    let host = reading.session().host().unwrap();
    assert!(host.ui().get_cc().contains("cleo@example.test"));
    assert_eq!(
        field.get_to(),
        "Dana, Sales, ben@example.test, cleo@example.test"
    );

    // The copies the account adds get it too.
    host.ui().set_bcc("Archive <archive@example.test>".into());
    crate::quick_reply::show_replies();
    assert!(field.get_everyone().contains("archive@example.test"));

    // Another message has other people.
    reading.show(2);
    assert_eq!(field.get_to(), "");
}

/// The address a message reached answers it, and no line names it. Another
/// one is named.
#[test]
fn a_reply_comes_from_the_address_its_message_reached() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT INTO sender_identities (account_id,email,is_primary,is_provider_default,verification_status)
         VALUES (1,'tickets@example.test',0,0,'accepted');
         UPDATE messages SET to_json = '[{\"name\":null,\"email\":\"tickets@example.test\"}]' WHERE id = 1;
         UPDATE messages SET to_json = '[{\"name\":null,\"email\":\"everyone@example.test\"}]' WHERE id = 2;",
    );
    reading.show(2);
    reading.show(1);
    reading.type_in("Two, please.");
    let host = reading.session().host().unwrap();
    reading.turn();
    let sender = host.preferences().get_composer_sender_email();
    assert_eq!(sender, "tickets@example.test");
    assert_eq!(reading.field().get_from(), "");

    reading.show(2);
    reading.until(|| reading.sessions().is_empty());
    reading.type_in("Fine.");
    reading.session();
    reading.turn();
    assert_eq!(reading.field().get_from(), "fixture@example.test");
}

#[test]
fn a_reply_moves_to_another_account_in_plain_sight() {
    let reading = reading();
    reading.add_account("{}", "", "smtp.example.test");
    reading.type_in("Two, please.");
    reading.session();
    assert_eq!(reading.field().get_from(), "");
    // The message's account stops sending.
    let app = &reading.inbox.app;
    app.set_compose_account_id(2);
    app.set_compose_from_label("team@example.test".into());
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![
        AccountRow {
            id: 1,
            receive_only: true,
            ..Default::default()
        },
        AccountRow {
            id: 2,
            ..Default::default()
        },
    ])));
    accounts_changed(app);
    assert_eq!(reading.field().get_from(), "team@example.test");
    let host = reading.session().host().unwrap();
    reading.turn();
    assert_eq!(host.ui().get_account_id(), 2);
    assert_eq!(reading.field().get_from(), "team@example.test");
    assert_eq!(reading.field().get_written(), "Two, please.");
}

/// Mail in a shared mailbox the user can't send from is answered from the
/// account that opens it, and the field says so.
#[test]
fn a_reply_to_a_shared_mailboxs_mail_says_where_it_comes_from() {
    let reading = reading();
    reading.add_account(
        r#"{"receivesOnly":true,"connection":{"incomingSecurity":"tls","smtpSecurity":"tls","oauthLoginEmail":"fixture@example.test"}}"#,
        "jmap",
        "",
    );
    windows::write(
        &reading.inbox,
        "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1",
    );
    reading.show(5);
    reading.field().invoke_entered();
    reading.until(|| !reading.field().get_to().is_empty());
    assert_eq!(reading.field().get_from(), "fixture@example.test");
    reading.type_in("Two, please.");
    let host = reading.session().host().unwrap();
    assert_eq!(host.ui().get_account_id(), 1);
    assert_eq!(host.ui().get_to(), "dana@example.test");
    assert_eq!(reading.field().get_from(), "fixture@example.test");
}

/// The pictures the reply quotes are fetched behind it.
#[test]
fn a_reply_waits_for_its_originals_pictures_only_when_it_leaves() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT OR REPLACE INTO message_bodies (message_id,text_body,html_body)
         VALUES (1,'Look','<p>Look</p>')",
    );
    reading.type_in("Nice.");
    let session = reading.session();
    let (fetched, original) = tokio::sync::oneshot::channel();
    *session.original_coming.borrow_mut() = Some(original);
    reading.type_in("Nice picture.");
    reading.field().invoke_send();
    reading.turn();
    assert!(reading.sent().is_empty());
    assert!(reading.field().get_sending());
    // A key meanwhile changes nothing.
    reading.type_in("Nice picture.\n");
    assert_eq!(reading.field().get_written(), "Nice picture.");

    fetched
        .send(Ok(reading.whole("<p>Quarterly plan, whole</p>")))
        .unwrap();
    session.take_original();
    session.take_reply_step();
    reading.until(|| reading.sessions().is_empty());
    let sent = reading.sent_html();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Quarterly plan, whole"), "{sent:?}");
    assert!(sent[0].contains("Nice picture."), "{sent:?}");
}

/// Someone pressed Send, and quits while it still waits.
#[test]
fn a_reply_that_waits_in_send_goes_out_when_the_app_ends() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT OR REPLACE INTO message_bodies (message_id,text_body,html_body)
         VALUES (1,'Look','<p>Look</p>')",
    );
    reading.type_in("Nice picture.");
    let session = reading.session();
    let (fetched, original) = tokio::sync::oneshot::channel();
    *session.original_coming.borrow_mut() = Some(original);
    reading.field().invoke_send();
    assert!(reading.sent().is_empty());
    fetched
        .send(Ok(reading.whole("<p>Quarterly plan, whole</p>")))
        .unwrap();
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    assert!(reading.sessions().is_empty());
    let sent = reading.sent_html();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Quarterly plan, whole"), "{sent:?}");
    let left = "SELECT subject FROM messages WHERE is_draft = 1
                 AND id NOT IN (SELECT message_id FROM pending_actions WHERE kind = 'send')";
    assert!(reading.rows(left).is_empty());
}

/// The pictures can't be fetched, as the account isn't reachable.
#[test]
fn a_reply_goes_out_without_pictures_that_do_not_come() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT OR REPLACE INTO message_bodies (message_id,text_body,html_body)
         VALUES (1,'Look','<p>Look here</p><img src=\"cid:photo\">');
         INSERT INTO attachments (message_id,part_id,content_id,filename,mime_type,size,is_inline)
         VALUES (1,'2','photo','photo.png','image/png',9,1);",
    );
    reading.type_in("Nice picture.");
    assert!(reading.sessions()[0].original_coming.borrow().is_some());
    reading.session();
    reading.field().invoke_send();
    reading.until(|| reading.sessions().is_empty());
    let sent = reading.sent_html();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Look here"), "{sent:?}");
    assert!(sent[0].contains("Nice picture."), "{sent:?}");
}

/// Someone answers while the message still loads: only its preview is here,
/// and not where its replies go.
fn answer_a_message_whose_text_comes_later(below: bool, format: MessageFormat) {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "UPDATE messages SET body_state = 'none', snippet = 'The start' WHERE id = 1",
    );
    let core = reading.inbox.core.file_core();
    reading
        .inbox
        .runtime
        .block_on(async {
            core.set_account_reply_below_quote(1, below).await?;
            core.set_account_message_format(1, format, true).await
        })
        .unwrap();
    reading.type_in("Yes, please.");
    let session = reading.session();
    let host = session.host().unwrap();
    let quoted = || format!("{}\n{}", host.ui().get_body(), host.ui().get_quote_text());
    assert_eq!(session.own_text_at.get(), 0);
    assert!(session.lacks_text());
    assert!(session.plain_text.get());
    *session.signatures.borrow_mut() = vec![signature("<div><strong>Alex</strong></div>")];
    host.preferences().invoke_composer_signature(1);
    // Its preview isn't its text.
    assert!(!quoted().contains("The start"), "{}", quoted());
    assert_eq!(host.ui().get_to(), "sender@example.test");

    let whole = ComposeSource {
        text_body: "All of the plan".into(),
        reply_to: vec![flectar_mail_core::models::Address {
            name: None,
            email: "sales@example.test".into(),
        }],
        ..reading.whole("<p>All of the plan</p>")
    };
    let (fetched, original) = tokio::sync::oneshot::channel();
    fetched.send(Ok(whole)).unwrap();
    *session.original_coming.borrow_mut() = Some(original);
    session.take_original();
    assert!(quoted().contains("All of the plan"), "{}", quoted());
    assert!(!session.lacks_text());
    assert_eq!(session.own_text_at.get() > 0, below);
    assert!(!quoted().contains("The start"), "{}", quoted());
    assert_eq!(host.ui().get_to(), "sales@example.test");
    crate::quick_reply::show_replies();
    assert_eq!(reading.field().get_to(), "sales@example.test");
    // What is written goes on in its place.
    assert_eq!(reading.field().get_written(), "Yes, please.");
    reading.type_in("Yes, please do.");
    assert_eq!(host.ui().get_body().matches("Yes, please").count(), 1);
    assert!(host.ui().get_body().contains("Yes, please do."));
    assert_eq!(host.ui().get_body().matches("Alex").count(), 1);

    // It goes out as the message came, unless the account writes plain text.
    let formatted = format == MessageFormat::Formatted;
    assert_eq!(session.plain_text.get(), !formatted);
    reading.field().invoke_send();
    let sent = reading.sent_html();
    assert_eq!(sent.len(), 1);
    if formatted {
        assert!(sent[0].contains("All of the plan"), "{sent:?}");
        assert!(sent[0].contains("<strong>Alex</strong>"), "{sent:?}");
    } else {
        assert_eq!(sent[0], "");
        assert!(reading.sent()[0].contains("All of the plan"));
    }
}

#[test]
fn a_reply_quotes_the_text_that_comes_after_its_first_letter() {
    answer_a_message_whose_text_comes_later(false, MessageFormat::Formatted);
}

#[test]
fn a_reply_below_the_original_quotes_the_text_that_comes_later() {
    answer_a_message_whose_text_comes_later(true, MessageFormat::Formatted);
}

#[test]
fn a_reply_from_an_account_that_writes_plain_text_stays_plain_text() {
    answer_a_message_whose_text_comes_later(false, MessageFormat::PlainText);
}

/// A reply to message 1's preview waits in Send, and the whole message says
/// that its replies go to someone else.
fn wait_for_another_address(reading: &Reading) -> Rc<ComposeSession> {
    windows::write(
        &reading.inbox,
        "UPDATE messages SET body_state = 'none', snippet = 'The start' WHERE id = 1",
    );
    reading.type_in("Yes, please.");
    let session = reading.session();
    let whole = ComposeSource {
        reply_to: vec![flectar_mail_core::models::Address {
            name: None,
            email: "sales@example.test".into(),
        }],
        ..reading.whole("<p>All of the plan</p>")
    };
    let (fetched, original) = tokio::sync::oneshot::channel();
    *session.original_coming.borrow_mut() = Some(original);
    reading.field().invoke_send();
    assert!(reading.field().get_sending());
    fetched.send(Ok(whole)).unwrap();
    session
}

/// The field said another address when Send was pressed.
#[test]
fn a_reply_that_goes_to_others_now_is_shown_before_it_is_sent() {
    let reading = reading();
    let session = wait_for_another_address(&reading);
    session.take_original();
    session.take_reply_step();
    assert!(reading.sent().is_empty());
    assert!(session.is_in_app());
    let main = reading.inbox.app.global::<ComposerUi>();
    assert_eq!(main.get_to(), "sales@example.test");
    assert!(main.get_body().starts_with("Yes, please."));
}

#[test]
fn a_reply_that_goes_to_others_now_is_a_draft_when_the_app_ends() {
    let reading = reading();
    wait_for_another_address(&reading);
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    assert!(reading.sent().is_empty());
    assert_eq!(reading.drafts().len(), 1);
}

/// Quitting waits for the originals of all replies together.
#[test]
fn the_app_ends_after_one_wait_for_all_originals() {
    let reading = reading();
    let app = &reading.inbox.app;
    let row = reader_host::row(&reading.inbox.state, ReaderKey::Main).unwrap();
    app.global::<ReaderWindows>().invoke_open(row.id);
    reader_window::load_now(1, &reading.inbox.runtime);
    let other = reader_window::host(1).unwrap().upgrade().unwrap();
    reading.show(2);
    reading.type_in("To the second.");
    let field = other.global::<QuickReply>();
    type_in(&field, "To the first.");
    let sessions = reading.sessions();
    assert_eq!(sessions.len(), 2);
    let ready = |session: &Rc<ComposeSession>| {
        let host = session.host().unwrap();
        host.preferences().get_composer_preferences_ready()
    };
    reading.until(|| sessions.iter().all(ready));
    // Neither original ever comes.
    let mut coming = Vec::new();
    for session in &sessions {
        let (fetched, original) = tokio::sync::oneshot::channel();
        *session.original_coming.borrow_mut() = Some(original);
        coming.push(fetched);
    }
    reading.field().invoke_send();
    field.invoke_send();
    assert!(reading.sent().is_empty());

    let limit = crate::mail::COMPOSE_IMAGES_WAIT;
    let began = std::time::Instant::now();
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    let took = began.elapsed();
    assert!(took >= limit && took < limit * 2, "{took:?}");
    assert_eq!(reading.sent().len(), 2);
}

/// Windows gives the app less time as its session ends.
#[test]
fn the_app_waits_for_originals_no_longer_than_it_may() {
    let reading = reading();
    reading.type_in("Nice picture.");
    let session = reading.session();
    let (_fetched, original) = tokio::sync::oneshot::channel();
    *session.original_coming.borrow_mut() = Some(original);
    reading.field().invoke_send();
    assert!(reading.sent().is_empty());
    let began = std::time::Instant::now();
    save_open_messages(std::time::Duration::from_millis(100));
    assert!(began.elapsed() < crate::mail::COMPOSE_IMAGES_WAIT);
    assert_eq!(reading.sent().len(), 1);
}

/// Someone leaves the message, and is back before the wait is over.
#[test]
fn a_reply_whose_message_is_back_can_wait_again() {
    let reading = reading();
    reading.type_in("Nice picture.");
    let session = reading.session();
    let (fetched, original) = tokio::sync::oneshot::channel();
    *session.original_coming.borrow_mut() = Some(original);
    reading.show(2);
    assert!(session.original_limit.running());
    reading.show(1);
    reading.until(|| !session.original_limit.running());
    assert!(session.is_under_message() && !session.original_waited.get());

    reading.field().invoke_send();
    assert!(reading.sent().is_empty() && reading.field().get_sending());
    fetched
        .send(Ok(reading.whole("<p>Quarterly plan, whole</p>")))
        .unwrap();
    session.take_original();
    session.take_reply_step();
    assert_eq!(reading.sent().len(), 1);
}

/// The message as this device has it says what is still to be fetched.
#[test]
fn a_message_to_answer_is_read_without_its_missing_pictures() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT OR REPLACE INTO message_bodies (message_id,text_body,html_body)
         VALUES (1,'Look','<p>Look</p><img src=\"cid:photo\">');
         UPDATE messages SET body_state = 'cached' WHERE id = 1;
         INSERT INTO attachments (message_id,part_id,content_id,filename,mime_type,size,is_inline)
         VALUES (1,'2','photo','photo.png','image/png',9,1);",
    );
    let core = &reading.inbox.core;
    let stored = reading
        .inbox
        .runtime
        .block_on(core.stored_compose_source(1))
        .unwrap();
    assert!(stored.read && stored.lacks_images);
    assert!(stored.source.html_body.unwrap().contains("<p>Look</p>"));
    assert_eq!(stored.source.text_body, "Look");
    windows::write(
        &reading.inbox,
        "UPDATE message_bodies SET html_body = '<p>Look</p>' WHERE message_id = 1",
    );
    let stored = reading
        .inbox
        .runtime
        .block_on(core.stored_compose_source(1))
        .unwrap();
    assert!(stored.read && !stored.lacks_images);
}

/// The app ended without a word, as after a power cut.
#[test]
fn a_reply_comes_back_after_a_crash() {
    let reading = reading();
    reading.type_in("Before the crash");
    reading.session();
    let noted = || reading.rows("SELECT CAST(COUNT(*) AS TEXT) FROM open_messages");
    reading.until(|| noted() == ["1"]);
    let next = reading.next_start();
    let saved = reading
        .inbox
        .runtime
        .block_on(next.draft_answering(1))
        .unwrap();
    let (_, text) = saved.expect("a draft that answers the message");
    assert!(text.starts_with("Before the crash"), "{text}");
}

/// One left on another device is a draft like any other.
#[test]
fn a_draft_from_the_server_goes_on_in_the_composer() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,is_draft,body_state,snippet)
         VALUES (9,1,1,3,9,'Re: Quarterly plan','fixture@example.test',9,1,1,'cached','From the phone');
         INSERT INTO message_bodies (message_id,text_body) VALUES (9,'From the phone');
         INSERT INTO message_refs (message_id,ref_message_id,position) VALUES (9,'plan@example.test',0);",
    );
    reading.show(2);
    reading.show(1);
    reading.until(|| reading.field().get_continues());
    assert_eq!(reading.field().get_draft(), "From the phone");
    reading.field().invoke_go_on(0, 0);
    reading.until(|| reading.composers.in_app().is_some());
    let main = reading.inbox.app.global::<ComposerUi>();
    assert_eq!(main.get_body(), "From the phone");
}

/// The reader's Continue editing opens the draft that the field under the
/// message offers, though a newer one answers other mail. Without one that
/// answers the message it opens the conversation's newest, and one that is
/// open comes forward.
#[test]
fn the_toolbar_goes_on_with_the_draft_the_field_offers() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,is_draft,body_state,snippet)
         VALUES (9,1,1,3,9,'Re: Quarterly plan','fixture@example.test',9,1,1,'cached','To you'),
                (10,1,1,3,10,'Re: Quarterly plan','fixture@example.test',10,1,1,'cached','To others');
         INSERT INTO message_bodies (message_id,text_body) VALUES (9,'To you'), (10,'To others');
         INSERT INTO message_refs (message_id,ref_message_id,position)
         VALUES (9,'plan@example.test',0), (10,'other@example.test',0);",
    );
    let app = &reading.inbox.app;
    let main = app.global::<ComposerUi>();
    let go_on = || {
        app.invoke_compose_message_action("edit_draft".into());
        reading.until(|| reading.composers.in_app().is_some());
        let open = reading.sessions();
        assert_eq!(open.len(), 1, "it opens once");
        let draft = open[0].intent.borrow().draft_id;
        (draft, main.get_body().to_string())
    };
    reading.show(2);
    assert!(!app.global::<crate::ReaderUi>().get_draft_beside());
    reading.show(1);
    assert!(app.global::<crate::ReaderUi>().get_draft_beside());
    reading.until(|| reading.field().get_continues());
    assert_eq!(reading.field().get_draft(), "To you");
    assert_eq!(go_on(), (Some(9), "To you".into()));
    assert_eq!(go_on(), (Some(9), "To you".into()));

    reading.sessions()[0].dispose();
    windows::write(
        &reading.inbox,
        "UPDATE message_refs SET ref_message_id='other@example.test' WHERE message_id=9",
    );
    assert_eq!(go_on(), (Some(10), "To others".into()));
}

/// What is written in the field goes on in the composer from the toolbar too.
#[test]
fn the_toolbar_goes_on_with_what_is_written_in_the_field() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,is_draft,body_state,snippet)
         VALUES (9,1,1,3,9,'Re: Quarterly plan','fixture@example.test',9,1,1,'cached','To others');
         INSERT INTO message_bodies (message_id,text_body) VALUES (9,'To others');",
    );
    reading.show(2);
    reading.show(1);
    reading.type_in("Yes, please.");
    let written = reading.session();
    let app = &reading.inbox.app;
    app.invoke_compose_message_action("edit_draft".into());
    reading.until(|| reading.composers.in_app().is_some());
    assert_eq!(reading.sessions().len(), 1);
    assert!(Rc::ptr_eq(&reading.sessions()[0], &written));
    let body = app.global::<ComposerUi>().get_body();
    assert!(body.starts_with("Yes, please."), "{body}");
}

/// Where the user can't send from, a draft someone else left opens nowhere,
/// so neither the toolbar nor the field offers it.
#[test]
fn a_draft_the_user_cant_edit_is_not_offered() {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,is_draft,body_state,snippet)
         VALUES (9,1,1,3,9,'Re: Quarterly plan','fixture@example.test',9,1,1,'cached','To you');
         INSERT INTO message_bodies (message_id,text_body) VALUES (9,'To you');
         INSERT INTO message_refs (message_id,ref_message_id,position) VALUES (9,'plan@example.test',0);",
    );
    let core = &reading.inbox.core;
    let answering = || {
        let look = core.draft_answering(1);
        reading.inbox.runtime.block_on(look).unwrap()
    };
    let beside = || {
        reading.show(2);
        reading.show(1);
        let ui = reading.inbox.app.global::<crate::ReaderUi>();
        (ui.get_draft_beside(), ui.get_selected_is_draft())
    };
    assert_eq!(beside(), (true, false));
    assert!(answering().is_some());

    windows::write(
        &reading.inbox,
        "UPDATE accounts SET mail_protocol='jmap',
                settings_json=json_set(settings_json,'$.receivesOnly',json('true')) WHERE id=1;
         UPDATE folders SET jmap_id='folder-' || id WHERE account_id=1;",
    );
    assert_eq!(beside(), (false, false));
    assert_eq!(answering(), None);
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

/// A message that a key or a click opens takes the focus at once. The page has
/// it back where it was as the message closes (#1842).
#[test]
fn the_page_has_its_place_back_once_a_message_closes() {
    let reading = reading();
    let app = &reading.inbox.app;
    crate::form_focus::connect(app);
    on_screen(app);
    let window = app.window();
    let main = app.global::<ComposerUi>();
    let focused = || {
        WindowInner::from_pub(window)
            .focus_item
            .borrow()
            .upgrade()
            .expect("something has the focus")
    };
    let close = || {
        reading.composers.in_app().unwrap().close();
        assert!(!main.get_open());
        settle(window);
    };
    let new_message = || {
        let control: slint::SharedString = Key::Control.into();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: control.clone(),
        });
        press_key(window, "n");
        window.dispatch_event(WindowEvent::KeyReleased { text: control });
        assert!(main.get_open());
        settle(window);
    };
    let to_the_list = || {
        let notice = app.global::<Notice>();
        notice.set_keys_back(notice.get_keys_back() + 1);
        settle(window);
        focused()
    };
    let list = to_the_list();
    press_key(window, Key::F6);
    settle(window);
    let reader = focused();
    assert!(reader != list, "the open message has the focus");
    new_message();
    assert!(focused() != reader);
    close();
    assert!(focused() == reader, "the open message has it again");

    // Another message in place of a minimized one, which left the page free.
    new_message();
    main.set_minimized(true);
    settle(window);
    assert!(to_the_list() == list);
    let openings = main.get_openings();
    app.invoke_compose_message_action("forward".into());
    reading.until(|| main.get_openings() > openings);
    settle(window);
    assert!(focused() != list);
    close();
    assert!(focused() == list, "the list has it again");

    // A click in Contacts, which has no keys of its own.
    app.on_usable_contact_email(|_| true);
    app.set_contact_emails(ModelRc::new(VecModel::from(vec![crate::ContactValueRow {
        value: "ann@example.test".into(),
        ..Default::default()
    }])));
    app.set_contact_id(3);
    app.set_contact_has_selection(true);
    app.set_active_view("contacts".into());
    app.invoke_show_contact_editor();
    settle(window);
    click_button(window, "Send email");
    assert_eq!(main.get_to(), "ann@example.test");
    settle(window);
    close();
    let button = labelled(window, "Send email").unwrap();
    let mut around = Some(focused());
    while let Some(item) = around.take_if(|item| *item != button) {
        around = item.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::StopAtPopups);
    }
    assert!(around.is_some(), "the button has it again");
    app.hide().unwrap();
}

/// Clicks what is called `label` in the message, or in a question over it. The page behind
/// can have a button of the same name, and so does the bar of a minimized message.
fn click_in_message(window: &slint::Window, label: &str) {
    let found = RefCell::new(None);
    let height = window.size().height as f32 / window.scale_factor();
    find_item(window, |item| {
        let name = item.accessible_string_property(AccessibleStringProperty::Label);
        let named = name.is_some_and(|name| name.split(" · ").next() == Some(label));
        if named && item.is_visible() {
            let middle = item.map_to_window(item.geometry().center());
            if middle.y < height {
                found.replace(Some(slint::LogicalPosition::new(middle.x, middle.y)));
            }
        }
        false
    });
    let position = found
        .into_inner()
        .unwrap_or_else(|| panic!("no {label} button"));
    let button = slint::platform::PointerEventButton::Left;
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        window.dispatch_event(event);
    }
    slint::platform::update_timers_and_animations();
}

/// Opens a message with a key for each case, closes it with clicks on these buttons, and looks
/// where the keyboard is. A message with a subject, which can be empty, has an address too.
fn a_click_gives_the_page_its_place_back(own_window: bool, cases: &[(Option<&str>, &[&str])]) {
    let reading = reading();
    let app = &reading.inbox.app;
    crate::form_focus::connect(app);
    on_screen(app);
    app.set_compose_in_window(own_window);
    let window = app.window();
    let focused = || WindowInner::from_pub(window).focus_item.borrow().upgrade();
    let notice = app.global::<Notice>();
    notice.set_keys_back(notice.get_keys_back() + 1);
    settle(window);
    let list = focused();
    press_key(window, Key::F6);
    settle(window);
    let reader = focused();
    assert!(
        reader.is_some() && reader != list,
        "the open message has it"
    );
    for (subject, clicks) in cases {
        let at = format!("{clicks:?}, subject {subject:?}");
        // The key comes to the page, so it has the keyboard.
        let control: slint::SharedString = Key::Control.into();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: control.clone(),
        });
        press_key(window, "n");
        window.dispatch_event(WindowEvent::KeyReleased { text: control });
        let session = reading.session();
        assert_eq!(session.is_in_app(), !own_window, "{at}");
        let host = session.host().unwrap();
        if own_window {
            host.window().set_size(slint::PhysicalSize::new(900, 700));
        }
        if let Some(subject) = *subject {
            host.ui().set_to("ben@example.test".into());
            host.ui().set_subject(subject.into());
        }
        settle(host.window());
        assert_eq!(focused() == reader, own_window, "{at}");
        for label in *clicks {
            if own_window && *label == "Close" {
                // Its X is the system's.
                host.window().dispatch_event(WindowEvent::CloseRequested);
            } else {
                click_in_message(host.window(), label);
            }
            if !session.disposed.get() {
                settle(host.window());
            }
        }
        assert!(session.disposed.get(), "{at}: the message is closed");
        drop((host, session));
        reading.until(|| reading.sessions().is_empty());
        settle(window);
        assert!(focused().is_some(), "{at}: nothing has the keyboard");
        assert!(focused() == reader, "{at}: the page has it elsewhere");
    }
    app.hide().unwrap();
}

#[test]
fn the_page_has_its_place_back_after_a_click_on_send() {
    a_click_gives_the_page_its_place_back(false, &[(Some("Plan"), &["Send"])]);
}

#[test]
fn the_page_has_its_place_back_after_a_click_on_discard() {
    a_click_gives_the_page_its_place_back(false, &[(None, &["Discard"])]);
}

#[test]
fn the_page_has_its_place_back_after_a_click_on_the_x() {
    a_click_gives_the_page_its_place_back(false, &[(None, &["Close"])]);
}

/// The button that was clicked lives on until the click is over, and doesn't count as
/// something on the page that has the focus.
#[test]
fn the_page_has_its_place_back_after_the_question_about_a_draft() {
    a_click_gives_the_page_its_place_back(
        false,
        &[
            (Some("Plan"), &["Discard", "Discard"]),
            (Some("Plan"), &["Close", "Discard"]),
        ],
    );
}

/// With a time for undo the message closes in the same click.
#[test]
fn the_page_has_its_place_back_after_the_question_about_the_subject() {
    a_click_gives_the_page_its_place_back(false, &[(Some(""), &["Send", "Send without subject"])]);
}

#[test]
fn the_page_keeps_its_place_beside_a_message_in_a_window_of_its_own() {
    a_click_gives_the_page_its_place_back(
        true,
        &[
            (Some("Plan"), &["Send"]),
            (None, &["Discard"]),
            (Some("Plan"), &["Discard", "Discard"]),
            (None, &["Close"]),
            (Some("Plan"), &["Close", "Discard"]),
        ],
    );
}
