//! What sending asks before the message goes keeps to what it was asked for: to send
//! now, or at the time picked for the message.

use super::kept_drafts_tests::{drafts, setup_with_core};
use super::tests::{Setup, on_screen, press, press_key, settle};
use super::*;
use slint::platform::Key;

type Time = chrono::DateTime<chrono::Local>;

struct Asked {
    session: Rc<ComposeSession>,
    core: CoreMailSource,
    setup: Setup,
}

impl Asked {
    /// A message without a subject that mentions a file it lacks, open in the main window.
    fn message() -> Self {
        let (setup, core) = setup_with_core();
        when_picker::register(&setup.app, &setup.composers.state, setup._runtime.handle());
        on_screen(&setup.app);
        setup.app.invoke_open_compose("ben@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let preferences = host.preferences();
        preferences.set_composer_preferences_ready(true);
        preferences.set_composer_sender_email("me@example.test".into());
        host.ui().set_account_id(1);
        session.edit(|document| document.insert_text("I've attached the plan."));
        settle(setup.app.window());
        Self {
            session,
            core,
            setup,
        }
    }

    fn ui(&self) -> ComposerUi<'_> {
        self.setup.app.global()
    }

    fn schedule(&self, at: Time) {
        self.session.time_picked(TimeFor::Send, Some(at));
        settle(self.setup.app.window());
    }

    fn send(&self) {
        let ui = self.ui();
        self.session.send_shown(&ui, None);
        settle(self.setup.app.window());
    }

    fn asks(&self) -> Option<String> {
        let ui = self.ui();
        ui.get_send_check_open()
            .then(|| ui.get_send_check().to_string())
    }

    fn answer(&self, label: &str) {
        press(self.setup.app.window(), label);
    }

    /// The times of the messages that wait for one.
    fn scheduled(&self) -> Vec<i64> {
        let sends = self.core.file_core();
        let sends = self.setup._runtime.block_on(sends.scheduled_sends());
        sends.unwrap().iter().map(|send| send.send_at).collect()
    }

    /// How many messages are to go out, at whatever time.
    fn sends(&self) -> i64 {
        self.count("SELECT COUNT(*) FROM pending_actions WHERE kind = 'send'")
    }

    fn count(&self, sql: &'static str) -> i64 {
        let core = self.core.file_core();
        let count = core
            .db
            .read(move |conn| Ok(conn.query_row(sql, [], |row| row.get(0))?));
        self.setup._runtime.block_on(count).unwrap()
    }
}

fn in_two_days() -> Time {
    chrono::Local::now() + chrono::Duration::days(2)
}

#[test]
fn a_picked_time_outlives_one_question() {
    let asked = Asked::message();
    asked.ui().set_subject("Plan".into());
    let at = in_two_days();
    asked.schedule(at);
    assert_eq!(asked.asks().as_deref(), Some("attachment"));
    assert_eq!(asked.sends(), 0);
    asked.answer("Send anyway");
    assert_eq!(asked.scheduled(), [at.timestamp_millis()]);
    assert_eq!(asked.sends(), 1);
}

#[test]
fn a_picked_time_outlives_both_questions() {
    let asked = Asked::message();
    let at = in_two_days();
    asked.schedule(at);
    assert_eq!(asked.asks().as_deref(), Some("subject"));
    asked.answer("Send without subject");
    assert_eq!(asked.asks().as_deref(), Some("attachment"));
    assert_eq!(asked.sends(), 0);
    asked.answer("Send anyway");
    assert_eq!(asked.scheduled(), [at.timestamp_millis()]);
    assert_eq!(asked.sends(), 1);
}

/// The time goes with the question it was picked for: a Send after that sends now.
fn forgets_the_time(subject: &str, question: &str, leave: impl Fn(&Asked)) {
    let asked = Asked::message();
    asked.ui().set_subject(subject.into());
    asked.schedule(in_two_days());
    assert_eq!(asked.asks().as_deref(), Some(question));
    leave(&asked);
    assert_eq!(asked.asks(), None);
    assert_eq!(asked.sends(), 0);

    asked.ui().set_subject("Plan".into());
    asked.send();
    assert_eq!(asked.asks().as_deref(), Some("attachment"));
    asked.answer("Send anyway");
    assert_eq!(asked.sends(), 1);
    assert!(asked.scheduled().is_empty(), "it goes now");
}

#[test]
fn cancel_forgets_the_picked_time() {
    forgets_the_time("Plan", "attachment", |asked| asked.answer("Cancel"));
}

#[test]
fn adding_a_subject_forgets_the_picked_time() {
    forgets_the_time("", "subject", |asked| asked.answer("Add a subject"));
}

#[test]
fn escape_forgets_the_picked_time() {
    forgets_the_time("Plan", "attachment", |asked| {
        press_key(asked.setup.app.window(), Key::Escape);
        settle(asked.setup.app.window());
    });
}

#[test]
fn attach_files_forgets_the_picked_time() {
    forgets_the_time("Plan", "attachment", |asked| {
        // No dialog of the system opens for a test.
        asked.session.picking.set(true);
        asked.answer("Attach files…");
    });
}

#[test]
fn a_reminder_stays_as_it_was_set() {
    let asked = Asked::message();
    let remind = in_two_days() + chrono::Duration::days(3);
    asked.session.time_picked(TimeFor::Remind, Some(remind));
    let shown = asked.ui().get_remind_time();
    asked.schedule(in_two_days());
    asked.answer("Send without subject");
    assert_eq!(asked.ui().get_remind_time(), shown);
    asked.answer("Send anyway");
    assert_eq!(asked.scheduled().len(), 1);
    let kept = asked.count("SELECT MAX(remind_at) FROM reply_reminders");
    assert_eq!(kept, remind.timestamp_millis());
}

/// However the picker closes without a time, the composer hears of it.
#[test]
fn a_picker_left_without_a_time_tells_the_composer() {
    let asked = Asked::message();
    let window = asked.setup.app.window();
    let picker = asked.setup.app.global::<WhenUi>();
    let escape = || press_key(window, Key::Escape);
    let beside = || {
        let position = slint::LogicalPosition::new(20.0, 450.0);
        let button = slint::platform::PointerEventButton::Left;
        window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
        window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
        window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    };
    let back = || assert!(asked.setup.app.invoke_navigate_back());
    for leave in [&escape as &dyn Fn(), &beside, &back] {
        asked.ui().invoke_schedule_send();
        settle(window);
        assert!(picker.get_open());
        asked.setup.composers.network_back();
        assert!(asked.session.network_came_back.get());
        leave();
        settle(window);
        assert!(!picker.get_open());
        assert!(!asked.session.network_came_back.get());
    }
    assert_eq!(asked.sends(), 0);
}

/// A time the clock passed while the question was open is asked for again, as the picker
/// does with one it passed. Nothing goes out for it.
#[test]
fn a_time_that_passed_is_asked_for_again() {
    let asked = Asked::message();
    asked.schedule(in_two_days());
    let question = asked.session.send_question.get().unwrap();
    let passed = chrono::Local::now() - chrono::Duration::minutes(1);
    asked.session.send_question.set(Some(SendQuestion {
        send_at: Some(passed.timestamp_millis()),
        ..question
    }));
    asked.setup.composers.network_back();
    asked.answer("Send without subject");
    assert!(
        asked.session.network_came_back.get(),
        "the files of the message wait until it has its time"
    );
    let picker = asked.setup.app.global::<WhenUi>();
    assert!(picker.get_open());
    assert_eq!(picker.get_purpose(), "send");
    assert_eq!(picker.get_error(), "past");
    assert_eq!(asked.sends(), 0);
    assert!(drafts(&asked.setup, &asked.core).is_empty());

    // The next time counts, and the question that was answered isn't asked again.
    picker.set_open(false);
    let at = in_two_days();
    asked.schedule(at);
    assert_eq!(asked.asks().as_deref(), Some("attachment"));
    asked.answer("Send anyway");
    assert_eq!(asked.scheduled(), [at.timestamp_millis()]);
}
