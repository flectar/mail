//! Send and archive: the conversation goes with the answer to it.

use super::reader_reply_tests::{Keys, Reading, reading};
use super::tests::{labelled, pick_time, settle};
use super::*;
use crate::reader_window_tests as windows;
use crate::{QuickReply, ReaderWindows, SendAndArchive, reader_window};
use slint::platform::Key;
use std::collections::BTreeMap;

const INBOX: &str = "1";
const ARCHIVE: &str = "6";

/// Conversation 1 is open, and Settings show the button.
fn offered() -> Reading {
    let reading = reading();
    windows::write(
        &reading.inbox,
        "INSERT INTO folders (id,account_id,path,role)
         VALUES (6,1,'Archive','archive'), (7,1,'Sent','sent');",
    );
    // The list says what Archive does here.
    reading.show(1);
    offer_archive(&reading.inbox.app, true);
    reading.turn();
    reading
}

impl Reading {
    /// The folder of the message that is answered.
    fn folder(&self) -> String {
        self.rows("SELECT CAST(folder_id AS TEXT) FROM messages WHERE id = 1")
            .remove(0)
    }

    fn sends(&self) -> usize {
        self.rows("SELECT state FROM pending_actions WHERE kind = 'send'")
            .len()
    }

    fn listed(&self) -> bool {
        let state = self.inbox.state.borrow();
        state.messages.iter().any(|row| row.thread_id == Some(1))
    }

    fn notice(&self) -> Notice<'_> {
        self.inbox.app.global()
    }

    fn main(&self) -> ComposerUi<'_> {
        self.inbox.app.global()
    }

    fn no_time_to_undo(&self) {
        let saved = self.inbox.core.set_undo_send_seconds(0);
        self.inbox.runtime.block_on(saved).unwrap();
    }

    /// The composer in the main window, with an answer to conversation 1.
    fn answer(&self, action: &str, text: &str) -> Rc<ComposeSession> {
        self.inbox.app.invoke_compose_message_action(action.into());
        let session = self.composers.in_app().unwrap();
        let host = session.host().unwrap();
        self.until(|| host.preferences().get_composer_preferences_ready());
        session.edit_outside_field(|document| {
            document.update_selection(0, 0);
            document.insert_text(text)
        });
        session
    }

    /// The server's answer to the only send, over and over, as the queue may
    /// still be at it.
    fn ends(&self, sql: &'static str, done: impl Fn() -> bool) {
        self.until(|| {
            windows::write(&self.inbox, sql);
            self.composers
                .app
                .upgrade()
                .unwrap()
                .invoke_drain_compose_send_updates();
            done()
        });
    }
}

const IS_OUT: &str = "UPDATE pending_actions SET state = 'done' WHERE kind = 'send'";
const FAILED: &str =
    "UPDATE pending_actions SET state = 'failed', last_error = 'no' WHERE kind = 'send'";

#[test]
fn the_reply_field_archives_and_one_undo_brings_both_back() {
    let reading = offered();
    assert!(reading.field().get_offers_archive());
    reading.type_in("Yes, please.");
    reading.session();
    reading.field().invoke_send_and_archive();
    reading.until(|| reading.sessions().is_empty());
    assert_eq!(reading.sends(), 1);
    assert_eq!(reading.folder(), ARCHIVE);
    let notice = reading.notice();
    assert_eq!(notice.get_message().key, "Sending message…");
    assert_eq!(notice.get_note_message().key, "{} conversations archived.");
    assert_eq!(notice.get_action(), "undo");
    reading.until(|| !reading.listed());

    notice.invoke_act();
    assert!(reading.main().get_open());
    assert!(reading.main().get_body().starts_with("Yes, please."));
    assert_eq!(reading.folder(), INBOX);
    // It can be sent the same way again.
    assert!(reading.main().get_offers_archive());
    let session = reading.composers.in_app().unwrap();
    let host = session.host().unwrap();
    reading.until(|| host.preferences().get_composer_preferences_ready());
    reading.main().invoke_send_and_archive();
    reading.until(|| reading.sessions().is_empty());
    assert_eq!(reading.folder(), ARCHIVE);
}

#[test]
fn a_plain_send_archives_nothing() {
    let reading = offered();
    reading.type_in("Yes, please.");
    reading.session();
    reading.field().invoke_send();
    reading.until(|| reading.sessions().is_empty());
    assert_eq!(reading.sends(), 1);
    assert_eq!(reading.folder(), INBOX);
    assert_eq!(reading.notice().get_note_message().key, "");
}

#[test]
fn a_question_comes_before_the_send_and_the_archive() {
    let reading = offered();
    let main = reading.main();
    let session = reading.answer("reply", "The poster is attached.");
    assert!(main.get_offers_archive());
    main.invoke_send_and_archive();
    assert!(main.get_send_check_open());
    assert_eq!((reading.sends(), reading.folder().as_str()), (0, INBOX));
    // Left without an answer, a Send after it is only that.
    main.set_send_check_open(false);
    main.invoke_answer_send_check("cancel".into());
    let save = |send| {
        main.invoke_save(
            main.get_account_id(),
            main.get_to(),
            main.get_cc(),
            main.get_bcc(),
            main.get_subject(),
            main.get_body(),
            send,
        )
    };
    save(true);
    assert!(main.get_send_check_open());
    assert!(session.to_archive().is_none());
    main.set_send_check_open(false);
    main.invoke_answer_send_check("cancel".into());

    main.invoke_send_and_archive();
    main.set_send_check_open(false);
    main.invoke_answer_send_check("send".into());
    assert!(!main.get_open());
    assert_eq!((reading.sends(), reading.folder().as_str()), (1, ARCHIVE));
}

#[test]
fn without_time_to_undo_the_conversation_goes_once_the_message_is_out() {
    let reading = offered();
    reading.no_time_to_undo();
    let main = reading.main();
    reading.answer("reply_all", "Fine with me.");
    main.invoke_send_and_archive();
    assert!(main.get_open() && main.get_sending());
    assert_eq!(reading.folder(), INBOX);
    reading.ends(IS_OUT, || !main.get_open());
    assert_eq!(reading.folder(), ARCHIVE);
    let notice = reading.notice();
    assert_eq!(notice.get_message().key, "{} conversations archived.");
    assert_eq!(notice.get_action(), "undo");
    reading.until(|| !reading.listed());
    // The message is out, so only the conversation comes back.
    notice.invoke_act();
    reading.until(|| reading.folder() == INBOX);
    assert!(!main.get_open());
}

#[test]
fn an_answer_that_fails_leaves_the_conversation() {
    let reading = offered();
    reading.no_time_to_undo();
    let main = reading.main();
    reading.answer("forward", "See below.");
    main.set_to("ben@example.test".into());
    main.invoke_send_and_archive();
    assert!(main.get_sending());
    reading.ends(FAILED, || !main.get_sending());
    assert!(main.get_open() && main.get_notice_is_error());
    assert_eq!(reading.folder(), INBOX);
    assert!(main.get_offers_archive());
}

/// With time to undo, the conversation went already and comes back.
#[test]
fn an_answer_that_fails_later_brings_the_conversation_back() {
    let reading = offered();
    let main = reading.main();
    reading.answer("reply", "Fine with me.");
    main.invoke_send_and_archive();
    assert_eq!(reading.folder(), ARCHIVE);
    let notice = reading.notice();
    reading.ends(FAILED, || {
        reading.turn_once();
        reading.folder() == INBOX && notice.get_action() == "open-draft"
    });
    notice.invoke_act();
    assert!(main.get_open() && main.get_offers_archive());
}

impl Reading {
    /// What is due in this turn of the event loop, inside of a wait.
    fn turn_once(&self) {
        slint::platform::update_timers_and_animations();
    }
}

/// Archive ends a reminder for good, so a conversation that is back because
/// nobody replied stays until the message is out.
#[test]
fn a_conversation_back_for_want_of_a_reply_goes_once_the_message_is_out() {
    let reading = offered();
    windows::write(
        &reading.inbox,
        // The scheduler ends the reminder of a message that isn't there.
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,message_id,subject,from_addr,date,is_read,is_outgoing,body_state)
         VALUES (50,1,1,7,50,'sent-before','Quarterly plan','fixture@example.test',2,1,1,'cached');
         INSERT INTO reply_reminders (sync_id,account_id,message_id,remind_at,due_at,thread_id)
         VALUES (lower(hex(randomblob(16))),1,'sent-before',1,1,1);",
    );
    reading.type_in("Did you see this?");
    reading.session();
    reading.field().invoke_send_and_archive();
    reading.until(|| reading.sessions().is_empty());
    let notice = reading.notice();
    assert_eq!((reading.sends(), reading.folder().as_str()), (1, INBOX));
    assert_eq!(notice.get_note_message().key, "");
    // The conversation can go a moment before the notice says so.
    reading.ends(IS_OUT, || {
        reading.turn_once();
        notice.get_message().key != "Sending message…"
    });
    assert_eq!(notice.get_message().key, "{} conversations archived.");
    assert_eq!(reading.folder(), ARCHIVE);
    assert_eq!(notice.get_action(), "undo");
    reading.until(|| !reading.listed());
}

/// Moved back by hand while the message waits, the conversation is left alone
/// once that is out.
#[test]
fn a_conversation_moved_back_by_hand_is_left_alone() {
    let reading = offered();
    reading.type_in("Yes, please.");
    reading.session();
    reading.field().invoke_send_and_archive();
    reading.until(|| reading.sessions().is_empty() && !reading.listed());
    windows::write(
        &reading.inbox,
        "UPDATE messages SET folder_id = 1 WHERE id = 1;
         DELETE FROM message_folders WHERE message_id = 1;
         INSERT INTO message_folders (message_id, folder_id) VALUES (1, 1);",
    );
    reading.show(1);
    let row = reader_host::row(&reading.inbox.state, ReaderKey::Main).unwrap();
    reading.inbox.state.borrow_mut().check(row.id);
    let notice = reading.notice();
    reading.ends(IS_OUT, || {
        reading.turn_once();
        notice.get_message().key == "Message sent."
    });
    reading.turn();
    let state = reading.inbox.state.borrow();
    assert!(state.checked_ids.contains(&row.id));
    assert_eq!(state.selected_id, Some(row.id));
}

/// Another device archived the conversation first, so the notice tells of the
/// message alone.
#[test]
fn nothing_is_said_of_a_conversation_that_was_archived_already() {
    let reading = offered();
    reading.type_in("Yes, please.");
    reading.session();
    windows::write(
        &reading.inbox,
        "UPDATE messages SET folder_id = 6 WHERE id = 1;
         DELETE FROM message_folders WHERE message_id = 1;
         INSERT INTO message_folders (message_id, folder_id) VALUES (1, 6);",
    );
    reading.field().invoke_send_and_archive();
    reading.until(|| reading.sessions().is_empty());
    assert_eq!((reading.sends(), reading.folder().as_str()), (1, ARCHIVE));
    assert_eq!(reading.notice().get_message().key, "Sending message…");
    assert_eq!(reading.notice().get_note_message().key, "");
}

#[test]
fn mail_that_came_in_meanwhile_keeps_the_conversation() {
    let reading = offered();
    reading.type_in("Yes, please.");
    reading.session();
    windows::write(
        &reading.inbox,
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (50,1,1,1,50,'Quarterly plan','ben@example.test',50,0,'cached');",
    );
    reading.field().invoke_send_and_archive();
    reading.until(|| reading.sessions().is_empty());
    assert_eq!((reading.sends(), reading.folder().as_str()), (1, INBOX));
    assert_eq!(reading.notice().get_note_message().key, "");
}

const NO_ARCHIVE: &str =
    "{} has no archive folder. To archive mail, create a folder named “{}” there.";

impl Reading {
    /// The server has no archive folder any more.
    fn no_archive(&self) {
        windows::write(&self.inbox, "DELETE FROM folders WHERE id = 6;");
    }

    /// What the notice says, or nothing when none shows.
    fn told(&self) -> Option<String> {
        let notice = self.notice();
        (notice.get_shown()).then(|| notice.get_message().key.to_string())
    }

    /// That the message is out, and under it why the conversation stays.
    fn is_out_but(&self, why: &str) -> bool {
        self.told().as_deref() == Some("Message sent.")
            && self.notice().get_note_message().key == why
    }

    fn sends_from_the_field(&self) {
        self.type_in("Yes, please.");
        self.session();
        self.field().invoke_send_and_archive();
        self.until(|| self.sessions().is_empty());
    }
}

/// As long as the message can be taken back, the notice offers that.
#[test]
fn a_missing_archive_folder_is_told_of_once_the_message_is_out() {
    let reading = offered();
    reading.no_archive();
    reading.sends_from_the_field();
    let notice = reading.notice();
    assert_eq!(reading.told().as_deref(), Some("Sending message…"));
    assert_eq!(notice.get_note_message().key, "");
    assert_eq!(notice.get_action(), "undo");
    reading.ends(IS_OUT, || {
        reading.turn_once();
        reading.told().as_deref() != Some("Sending message…")
    });
    assert!(reading.is_out_but(NO_ARCHIVE));
    let said = notice.get_note_message();
    assert_eq!(said.argument, "fixture@example.test");
    assert_eq!(said.second_argument, "Archive");
    assert_eq!(notice.get_action(), "");
    assert_eq!(reading.folder(), INBOX);
    notice.invoke_dismiss();
    assert_eq!(reading.told(), None);
}

#[test]
fn a_missing_archive_folder_is_told_of_without_time_to_undo() {
    let reading = offered();
    reading.no_archive();
    reading.no_time_to_undo();
    let main = reading.main();
    reading.answer("reply", "Fine with me.");
    main.invoke_send_and_archive();
    assert!(main.get_sending());
    assert_eq!(reading.told(), None);
    reading.ends(IS_OUT, || !main.get_open());
    assert!(reading.is_out_but(NO_ARCHIVE));
    assert_eq!(reading.folder(), INBOX);
}

/// Another notice, which may offer Undo, is left alone, and the reason comes
/// after it, once for every account.
#[test]
fn a_missing_archive_folder_waits_for_another_notice() {
    let reading = offered();
    let app = &reading.inbox.app;
    reading.no_archive();
    reading.sends_from_the_field();
    crate::undo::blocked(app, "ana@example.org".into(), Vec::new());
    let blocked = reading.told();
    reading.ends(IS_OUT, || {
        reading.turn_once();
        reading.rows("SELECT state FROM pending_actions WHERE kind = 'send'") == ["done"]
            && !crate::undo::sending_any()
    });
    assert_eq!(reading.told(), blocked);
    let notice = reading.notice();
    notice.invoke_dismiss();
    assert!(reading.is_out_but(NO_ARCHIVE));

    crate::undo::blocked(app, "ana@example.org".into(), Vec::new());
    let same = crate::mail::Acted::NoArchive("fixture@example.test".into());
    crate::undo::stayed(app, same);
    crate::undo::stayed(app, crate::mail::Acted::NotAllowed);
    assert_eq!(reading.told(), blocked);
    notice.invoke_dismiss();
    assert!(reading.is_out_but(NO_ARCHIVE));
    notice.invoke_dismiss();
    assert!(reading.is_out_but("You don't have permission to change this mail."));
    notice.invoke_dismiss();
    assert_eq!(reading.told(), None);
}

/// First whom the message didn't reach, then why the conversation stays.
#[test]
fn a_missing_archive_folder_comes_after_those_the_server_refused() {
    let reading = offered();
    reading.no_archive();
    reading.sends_from_the_field();
    windows::write(
        &reading.inbox,
        "INSERT INTO refused_recipients (message_id, recipient, reason)
         SELECT message_id, 'ana@example.test', '550 a' FROM pending_actions
         WHERE kind = 'send';",
    );
    let notice = reading.notice();
    reading.ends(IS_OUT, || {
        reading.turn_once();
        reading.told().as_deref() != Some("Sending message…")
    });
    assert_eq!(notice.get_action(), "edit-as-new");
    notice.invoke_dismiss();
    assert!(reading.is_out_but(NO_ARCHIVE));
}

/// The server hears of the archive when the message is due, and what it says
/// against that is told after the message, as for Archive itself.
#[test]
fn an_archive_the_server_refuses_is_told_of_after_the_message() {
    let reading = offered();
    reading.sends_from_the_field();
    let archives = "SELECT CAST(id AS TEXT) FROM pending_actions WHERE kind = 'archive'";
    let archives = reading.rows(archives);
    assert_eq!(archives.len(), 1);
    let refused = crate::startup::FailedChanges {
        action_ids: archives.iter().map(|id| id.parse().unwrap()).collect(),
        why: flectar_mail_core::events::ChangeFailure::Unsaid,
    };
    crate::undo::changes_failed(&reading.inbox.app, refused);
    assert_eq!(reading.told().as_deref(), Some("Sending message…"));
    reading.ends(IS_OUT, || {
        reading.turn_once();
        reading.told().as_deref() == Some("Message sent.")
    });
    reading.notice().invoke_dismiss();
    let refused = "The mail server didn't make the change.";
    assert_eq!(reading.told().as_deref(), Some(refused));
}

/// A message that didn't go out has its own notice.
#[test]
fn a_missing_archive_folder_is_no_news_when_the_message_stays() {
    let reading = offered();
    reading.no_archive();
    reading.sends_from_the_field();
    reading.ends(FAILED, || {
        reading.turn_once();
        reading.notice().get_action() == "open-draft"
    });
    reading.notice().invoke_dismiss();
    assert_eq!(reading.told(), None);
}

#[test]
fn a_message_window_closes_with_the_conversation() {
    let reading = offered();
    let app = &reading.inbox.app;
    let row = reader_host::row(&reading.inbox.state, ReaderKey::Main).unwrap();
    app.global::<ReaderWindows>().invoke_open(row.id);
    reader_window::load_now(1, &reading.inbox.runtime);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    let field = window.global::<QuickReply>();
    assert!(field.get_offers_archive());
    field.set_written("Friday works.".into());
    field.invoke_edited();
    reading.session();
    field.invoke_send_and_archive();
    reading.until(|| reading.sessions().is_empty());
    assert_eq!(reading.folder(), ARCHIVE);
    assert_eq!(reader_window::open_windows(), 0);
}

#[test]
fn nothing_is_offered_where_archive_is_not() {
    let reading = offered();
    let main = reading.main();
    // A new message answers nothing, and the key for it only sends.
    reading
        .inbox
        .app
        .invoke_open_compose("ben@example.test".into());
    let session = reading.composers.in_app().unwrap();
    assert!(!main.get_offers_archive());
    session.dispose();

    // In the Archive the conversation is where Archive would put it.
    windows::write(
        &reading.inbox,
        "UPDATE messages SET folder_id = 6 WHERE id = 1;
         DELETE FROM message_folders WHERE message_id = 1;
         INSERT INTO message_folders (message_id, folder_id) VALUES (1, 6);",
    );
    let scope = Scope::Folder(6);
    let row = windows::list_conversation(&reading.inbox, scope, 1);
    assert!(row.archives().is_none());
    windows::show_in_main(&reading.inbox, &row, 1);
    reading.turn();
    assert!(!reading.field().get_offers_archive());
    reading.answer("reply", "Fine with me.");
    assert!(!main.get_offers_archive());
    main.invoke_send_and_archive();
    assert!(!main.get_open());
    assert_eq!((reading.sends(), reading.folder().as_str()), (1, ARCHIVE));
    assert_eq!(reading.notice().get_note_message().key, "");
}

#[test]
fn a_scheduled_answer_archives_nothing() {
    let reading = offered();
    let session = reading.answer("reply", "Fine with me.");
    let at = chrono::Local::now() + chrono::Duration::days(2);
    pick_time(&session, TimeFor::Send, Some(at));
    assert!(!reading.main().get_open());
    assert_eq!((reading.sends(), reading.folder().as_str()), (1, INBOX));
}

#[test]
fn a_draft_goes_on_as_an_answer() {
    let reading = offered();
    reading.type_in("Yes, please.");
    reading.session();
    reading.show(2);
    reading.until(|| reading.sessions().is_empty());
    reading.show(1);
    reading.until(|| reading.field().get_continues());
    reading.field().invoke_go_on(0, 0);
    reading.until(|| reading.composers.in_app().is_some());
    assert!(reading.main().get_offers_archive());

    // The switch counts for what is open too.
    let switch = reading.inbox.app.global::<SendAndArchive>();
    switch.invoke_set_offered(false);
    assert!(!reading.main().get_offers_archive());
    let settings = reading.inbox.core.file_core();
    let settings = reading.inbox.runtime.block_on(settings.get_settings());
    assert!(!settings.unwrap().send_and_archive);
    switch.invoke_set_offered(true);
    assert!(reading.main().get_offers_archive());
}

fn give_key(app: &AppWindow, keys: &[&str]) {
    let keys = keys.iter().map(|&part| part.to_owned()).collect();
    crate::shortcuts::apply(
        app,
        &BTreeMap::from([(
            crate::shortcuts::system().to_owned(),
            BTreeMap::from([("send-and-archive".to_owned(), vec![keys])]),
        )]),
    );
}

/// Without the button too, and before Send where it got the key of that.
#[test]
fn the_key_sends_and_archives_from_the_field_and_the_composer() {
    let reading = offered();
    let app = &reading.inbox.app;
    offer_archive(app, false);
    let keys = Keys::main(app);
    keys.focus();
    reading.type_in("Yes, please.");
    reading.session();
    assert!(labelled(app.window(), "Send and archive").is_none());
    give_key(app, &["Control", "\n"]);
    keys.control(Key::Return);
    reading.until(|| reading.sessions().is_empty());
    assert_eq!(reading.folder(), ARCHIVE);

    // Taken back, it is in the composer.
    reading.notice().invoke_act();
    settle(app.window());
    let session = reading.composers.in_app().unwrap();
    let host = session.host().unwrap();
    reading.until(|| host.preferences().get_composer_preferences_ready());
    assert_eq!(reading.folder(), INBOX);
    session.edit_outside_field(|document| document.insert_text("Soon. "));
    settle(app.window());
    keys.control(Key::Return);
    reading.until(|| reading.sessions().is_empty());
    assert_eq!(reading.folder(), ARCHIVE);
}
