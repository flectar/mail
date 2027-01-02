//! Replies and forwards whose original comes after the composer opened (#1841).

use super::kept_drafts_tests::{
    a_sent_message, drafts, setup_that_downloads, setup_that_loads_drafts, setup_with_core,
};
use super::tests::{
    Event, Setup, config, identities, on_screen, pick_time, press, press_key, settle, signature,
};
use super::*;
use flectar_mail_core::missing_files::{FetchedFile, WhyMissing};
use flectar_mail_core::models::{Address, AttachmentMeta};
use std::sync::mpsc::Receiver;

const WHOLE: &str = "Bring the plan and the key";

/// A composer that opened before the text of its original was here.
struct Late {
    session: Rc<ComposeSession>,
    fetched: Option<tokio::sync::oneshot::Sender<original_text::Fetched>>,
    core: CoreMailSource,
    setup: Setup,
}

fn write(setup: &Setup, core: &CoreMailSource, sql: &'static str) {
    let store = core.file_core();
    let ran = store.db.write(move |conn| Ok(conn.execute_batch(sql)?));
    setup._runtime.block_on(ran).unwrap();
}

/// Message 50 from Ana, of which only the list's preview is here.
fn a_message_without_its_text() -> (Setup, CoreMailSource) {
    let (setup, core) = setup_that_loads_drafts();
    when_picker::register(&setup.app, &setup.composers.state, setup._runtime.handle());
    on_screen(&setup.app);
    a_message_from_ana(&setup, &core);
    (setup, core)
}

pub(super) fn a_message_from_ana(setup: &Setup, core: &CoreMailSource) {
    a_sent_message(setup, core);
    write(
        setup,
        core,
        "UPDATE messages SET body_state = 'none', is_outgoing = 0, snippet = 'Bring the pl',
                from_addr = 'ana@example.test', to_json = '[{\"email\":\"me@example.test\"}]';
         DELETE FROM message_bodies;
         DELETE FROM attachments;",
    );
}

/// Its text is on this device now.
pub(super) fn store_the_text(setup: &Setup, core: &CoreMailSource) {
    write(
        setup,
        core,
        "INSERT OR REPLACE INTO message_bodies (message_id, text_body, html_body)
           VALUES (50, 'Bring the plan and the key', '<p>Bring the <b>plan</b> and the key</p>');
         UPDATE messages SET body_state = 'cached' WHERE id = 50;",
    );
}

/// Runs `per_case` with each of `cases`, on a thread of its own, as each opens an app.
fn with_each<T: Send + 'static>(cases: impl IntoIterator<Item = T>, per_case: fn(T)) {
    for case in cases {
        std::thread::spawn(move || per_case(case)).join().unwrap();
    }
}

/// Runs what is asked for, as the app's event loop does, until `done` or for ten seconds.
fn run_until(setup: &Setup, events: &Receiver<Event>, done: impl Fn() -> bool) {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !done() && std::time::Instant::now() < until {
        run_a_little(setup, events);
    }
}

fn run_a_little(setup: &Setup, events: &Receiver<Event>) {
    let wait = async { tokio::time::sleep(Duration::from_millis(5)).await };
    setup._runtime.block_on(wait);
    events.try_iter().for_each(|event| event());
}

impl Late {
    fn open(action: &str) -> Self {
        let (setup, core) = a_message_without_its_text();
        let session = setup
            .composers
            .open_from_message(&setup.app, ReaderKey::Main, action, None)
            .unwrap();
        Self::of(setup, core, session)
    }

    fn of(setup: Setup, core: CoreMailSource, session: Rc<ComposeSession>) -> Self {
        // The test answers in place of the server, which nothing here asks.
        if let Some(late) = session.late_text.borrow_mut().as_mut() {
            late.why = None;
        }
        let (fetched, original) = tokio::sync::oneshot::channel();
        *session.original_coming.borrow_mut() = Some(original);
        session.refresh_links();
        {
            let host = session.host().unwrap();
            let preferences = host.preferences();
            preferences.set_composer_preferences_ready(true);
            preferences.set_composer_sender_email("me@example.test".into());
            let ui = host.ui();
            ui.set_account_id(1);
            if ui.get_to().is_empty() {
                ui.set_to("ben@example.test".into());
            }
        }
        settle(setup.app.window());
        Self {
            session,
            fetched: Some(fetched),
            core,
            setup,
        }
    }

    fn ui(&self) -> ComposerUi<'_> {
        self.setup.app.global()
    }

    /// The text field has its cursor behind it, as when it was typed there.
    fn type_in(&self, text: &str) {
        self.session
            .edit_outside_field(|document| document.insert_text(text));
        settle(self.setup.app.window());
    }

    fn move_cursor(&self, to: i32) {
        self.session
            .edit_outside_field(|document| document.update_selection(to, to));
        settle(self.setup.app.window());
    }

    /// The original as the app reads it once it's here.
    fn whole(&self) -> ComposeSource {
        store_the_text(&self.setup, &self.core);
        let missing = flectar_mail_core::models::MissingFile::text_of(50, Vec::new());
        let whole = self.core.whole_compose_source(&missing, false);
        self.setup._runtime.block_on(whole).unwrap()
    }

    fn answer(&mut self, fetched: original_text::Fetched) {
        let _ = self.fetched.take().unwrap().send(fetched);
        self.session.take_original();
        self.session.go_on_sending();
        settle(self.setup.app.window());
    }

    fn arrives(&mut self) {
        let whole = self.whole();
        self.answer(Ok(whole));
    }

    fn send(&self) {
        self.session.send_shown(&self.ui(), None);
        settle(self.setup.app.window());
    }

    fn takes_too_long(&self) {
        self.session.original_waited.set(true);
        self.session.go_on_sending();
        settle(self.setup.app.window());
    }

    fn asks(&self) -> Option<String> {
        let ui = self.ui();
        ui.get_send_check_open()
            .then(|| ui.get_send_check().to_string())
    }

    fn quote(&self) -> String {
        let quote = self.session.quote.borrow();
        quote
            .as_ref()
            .map(|quote| format!("{}\n{}", quote.plain, quote.html))
            .unwrap_or_default()
    }

    /// The text of each message on its way.
    fn sent(&self) -> Vec<String> {
        let store = self.core.file_core();
        let read = store.db.read(|conn| {
            let mut rows = conn.prepare(
                "SELECT b.text_body FROM pending_actions a
                 JOIN message_bodies b ON b.message_id = a.message_id WHERE a.kind = 'send'",
            )?;
            Ok(rows
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?)
        });
        self.setup._runtime.block_on(read).unwrap()
    }

    fn scheduled(&self) -> Vec<i64> {
        let sends = self.core.file_core();
        let sends = self.setup._runtime.block_on(sends.scheduled_sends());
        sends.unwrap().iter().map(|send| send.send_at).collect()
    }
}

#[test]
fn a_forward_takes_the_text_that_comes_later() {
    let mut late = Late::open("forward");
    assert!(
        late.quote().contains("ana@example.test"),
        "{}",
        late.quote()
    );
    assert!(!late.quote().contains("Bring the pl"), "{}", late.quote());
    let missing = late.ui().get_missing();
    assert!(missing.original && missing.trying && !missing.retry);

    late.type_in("See ");
    late.type_in("below");
    late.move_cursor(2);
    late.ui().set_quote_expanded(false);
    // Once in the text it couldn't be filled in.
    late.session.edit_quote();
    assert!(!late.quote().is_empty());

    late.arrives();
    assert!(late.quote().contains(WHOLE), "{}", late.quote());
    assert!(late.quote().contains("<b>plan</b>"), "{}", late.quote());
    assert!(!late.ui().get_quote_expanded());
    assert!(!late.ui().get_missing().original);
    assert_eq!(late.ui().get_body(), "See below");
    assert_eq!(late.session.document.borrow().selection().start, 2);
    late.session
        .edit(|document| document.history("undo").unwrap());
    assert_ne!(late.ui().get_body(), "See below");
    assert!(late.quote().contains(WHOLE));
}

/// It is as if it had been there from the start.
#[test]
fn an_original_that_comes_later_is_quoted_as_one_that_is_here() {
    with_each(["reply", "reply_all", "forward"], |action| {
        let mut late = Late::open(action);
        late.arrives();
        let came_later = late.session.quote.borrow().clone().unwrap();
        late.session.dispose();
        let session = late
            .setup
            .composers
            .open_from_message(&late.setup.app, ReaderKey::Main, action, None)
            .unwrap();
        let was_here = session.quote.borrow().clone().unwrap();
        assert_eq!(came_later, was_here, "{action}");
    });
}

#[test]
fn send_waits_for_the_original() {
    let mut late = Late::open("forward");
    late.type_in("See below");
    late.send();
    assert!(late.ui().get_sending());
    assert!(late.sent().is_empty());
    late.arrives();
    assert_eq!(late.asks(), None);
    let sent = late.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains(WHOLE), "{sent:?}");
}

#[test]
fn sending_asks_about_an_original_that_does_not_come() {
    let cases = [("forward", "ana@example.test"), ("reply", "wrote:")];
    with_each(cases, |(action, header)| {
        let mut late = Late::open(action);
        late.type_in("See below");
        late.send();
        late.takes_too_long();
        assert_eq!(late.asks().as_deref(), Some("original"));
        assert!(!late.ui().get_sending());
        press(late.setup.app.window(), "Cancel");
        assert_eq!(late.asks(), None);

        late.answer(Err(WhyMissing::Unreachable));
        let missing = late.ui().get_missing();
        assert!(missing.original && missing.retry && !missing.trying);
        assert_eq!(missing.why, "unreachable");
        late.send();
        assert_eq!(late.asks().as_deref(), Some("original"));
        assert!(late.sent().is_empty());
        press(late.setup.app.window(), "Send without it");
        let sent = late.sent();
        assert_eq!(sent.len(), 1, "{action}");
        assert!(sent[0].starts_with("See below"), "{sent:?}");
        assert!(!sent[0].contains("Bring"), "{sent:?}");
        assert_eq!(sent[0].contains(header), action == "forward", "{sent:?}");
    });
}

#[test]
fn an_original_that_is_gone_is_not_asked_for_again() {
    let mut late = Late::open("forward");
    late.answer(Err(WhyMissing::Gone));
    assert!(!late.ui().get_missing().retry);
    late.send();
    assert!(!late.ui().get_send_check_files().retry);
}

#[test]
fn trying_again_brings_the_original() {
    let mut late = Late::open("forward");
    late.answer(Err(WhyMissing::Failed));
    late.session.retry_originals();
    let missing = late.ui().get_missing();
    assert!(missing.original && missing.retry, "nothing asks for it");
    store_the_text(&late.setup, &late.core);
    late.session.retry_originals();
    assert!(!late.ui().get_missing().original);
    assert!(late.quote().contains(WHOLE));
}

#[test]
fn a_picked_time_outlives_the_wait_for_the_original() {
    with_each([true, false], |comes| {
        let at = chrono::Local::now() + chrono::Duration::days(2);
        let mut late = Late::open("forward");
        late.type_in("See below");
        pick_time(&late.session, TimeFor::Send, Some(at));
        assert!(late.scheduled().is_empty());
        if comes {
            late.arrives();
        } else {
            late.answer(Err(WhyMissing::Failed));
            press(late.setup.app.window(), "Send without it");
        }
        assert_eq!(late.scheduled(), [at.timestamp_millis()], "{comes}");
    });
}

/// Nobody has seen where the reply goes now, so it waits for the next Send.
#[test]
fn a_reply_that_goes_to_others_now_is_not_sent_yet() {
    let at = chrono::Local::now() + chrono::Duration::days(2);
    with_each([None, Some(at)], |picked| {
        let mut late = Late::open("reply");
        late.type_in("Yes");
        assert_eq!(late.ui().get_to(), "ana@example.test");
        match picked {
            Some(at) => pick_time(&late.session, TimeFor::Send, Some(at)),
            None => late.send(),
        }
        let whole = ComposeSource {
            reply_to: vec![Address {
                name: None,
                email: "sales@example.test".into(),
            }],
            ..late.whole()
        };
        late.answer(Ok(whole));
        assert!(late.sent().is_empty());
        assert_eq!(late.asks(), None);
        assert_eq!(late.ui().get_to(), "sales@example.test");
        let says = UiMessage::detail("Replies go to {}", "sales@example.test");
        assert!(late.ui().notice_is(&says));

        late.send();
        assert_eq!(late.sent().len(), 1);
        let times: Vec<_> = picked.iter().map(|at| at.timestamp_millis()).collect();
        assert_eq!(late.scheduled(), times);
    });
}

#[test]
fn a_recipient_the_user_chose_stays() {
    let mut late = Late::open("reply");
    late.ui().set_to("cleo@example.test".into());
    let whole = ComposeSource {
        reply_to: vec![Address {
            name: None,
            email: "sales@example.test".into(),
        }],
        ..late.whole()
    };
    late.answer(Ok(whole));
    assert_eq!(late.ui().get_to(), "cleo@example.test");
}

#[test]
fn an_original_that_was_removed_is_not_waited_for() {
    let mut late = Late::open("forward");
    late.type_in("Never mind");
    late.session.remove_quote();
    assert!(!late.ui().get_missing().original);
    assert!(late.session.missing_files().is_empty());
    late.arrives();
    assert!(late.quote().is_empty());
    late.session.restore_quote();
    assert!(late.quote().contains(WHOLE));
}

#[test]
fn a_forward_without_its_original_goes_at_once() {
    let late = Late::open("forward");
    late.type_in("Never mind");
    late.session.remove_quote();
    late.send();
    assert_eq!(late.sent(), ["Never mind"]);
}

/// For an account that answers below the original.
#[test]
fn an_original_that_comes_later_goes_above_the_reply() {
    let mut late = Late::open("reply");
    late.session.answers_below.set(Some(true));
    late.type_in("Yes, please");
    late.move_cursor(3);
    late.arrives();
    let body = late.ui().get_body().to_string();
    assert!(body.contains(WHOLE), "{body}");
    assert!(body.ends_with("\n\nYes, please"), "{body}");
    assert!(late.quote().is_empty());
    // What is typed next goes on where the person was.
    press_key(late.setup.app.window(), "!");
    settle(late.setup.app.window());
    let body = late.ui().get_body().to_string();
    assert!(body.ends_with("\n\nYes!, please"), "{body}");
}

fn file(id: i64, name: &str) -> AttachmentMeta {
    AttachmentMeta {
        id,
        filename: Some(name.into()),
        mime_type: None,
        size: Some(9),
        is_inline: false,
        in_body: false,
        holds_files: false,
        inside_message: false,
    }
}

/// Which files a message has may only be known with its text.
#[test]
fn a_forward_carries_the_files_known_only_with_the_text() {
    let (setup, core) = a_message_without_its_text();
    write(
        &setup,
        &core,
        "INSERT INTO attachments (id, message_id, filename, mime_type, size, is_inline)
           VALUES (71, 50, 'plan.pdf', 'application/pdf', 9, 0),
                  (72, 50, 'logo.png', 'image/png', 9, 0),
                  (73, 50, 'notes.txt', 'text/plain', 9, 0);",
    );
    let session = setup
        .composers
        .open_from_message(&setup.app, ReaderKey::Main, "forward", None)
        .unwrap();
    let mut late = Late::of(setup, core, session);
    let names = |late: &Late| {
        let missing = late.session.missing_files();
        let files = missing.iter().filter(|file| !file.is_text());
        files.map(|file| file.name()).collect::<Vec<_>>()
    };
    assert_eq!(names(&late), ["plan.pdf", "logo.png", "notes.txt"]);
    // The user takes one out.
    assert!(late.session.drop_original("notes.txt"));
    let whole = ComposeSource {
        attachments: vec![
            file(71, "plan.pdf"),
            file(73, "notes.txt"),
            file(74, "key.txt"),
        ],
        pictures: vec![file(72, "logo.png")],
        ..late.whole()
    };
    late.answer(Ok(whole));
    assert_eq!(names(&late), ["plan.pdf", "key.txt"]);
}

/// A draft saved before the text came gets it when it opens again, as plain text too.
#[test]
fn a_draft_remembers_that_its_original_is_missing() {
    with_each([false, true], |plain| {
        let late = Late::open("forward");
        late.type_in("See below");
        late.session.start_format(plain);
        late.session.save_to_drafts();
        let Late { setup, core, .. } = late;
        let id = drafts(&setup, &core)[0];
        let missing = setup._runtime.block_on(core.missing_files(id)).unwrap();
        assert_eq!(missing.len(), 1);
        assert!(missing[0].is_text());

        let open = || {
            let draft = setup._runtime.block_on(core.file_core().get_draft(id));
            setup.composers.show_draft(&setup.app, draft.unwrap());
            setup.composers.holding_draft(id).unwrap()
        };
        let session = open();
        assert!(session.lacks_text(), "{plain}");
        session.dispose();

        store_the_text(&setup, &core);
        let session = open();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        session.take_original_until(until);
        assert!(!session.lacks_text(), "{plain}");
        let body = session.host().unwrap().ui().get_body();
        assert_eq!(body.trim_end(), "See below", "{plain}");
        let quote = session.quote.borrow().clone().unwrap();
        assert!(
            quote.forward && quote.plain.contains(WHOLE),
            "{}",
            quote.plain
        );
        assert_eq!(quote.plain.matches("ana@example.test").count(), 1);
        session.save_to_drafts();
        let missing = setup._runtime.block_on(core.missing_files(id)).unwrap();
        assert!(missing.is_empty(), "{plain}");
    });
}

#[test]
fn a_forward_that_waits_is_a_draft_when_the_app_ends() {
    let late = Late::open("forward");
    late.type_in("See below");
    late.send();
    save_open_messages(Duration::from_millis(50));
    assert!(late.sent().is_empty());
    assert_eq!(drafts(&late.setup, &late.core).len(), 1);
}

#[test]
fn a_forward_that_waits_goes_out_when_the_app_ends_with_its_original() {
    let mut late = Late::open("forward");
    late.type_in("See below");
    late.send();
    let whole = late.whole();
    let _ = late.fetched.take().unwrap().send(Ok(whole));
    save_open_messages(Duration::from_millis(50));
    let sent = late.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains(WHOLE), "{sent:?}");
}

/// What nobody has seen counts for a send that something was asked for as well.
#[test]
fn a_question_or_a_time_keeps_whom_the_message_said_it_goes_to() {
    let at = chrono::Local::now() + chrono::Duration::days(2);
    let sales = |late: &Late| ComposeSource {
        reply_to: vec![Address {
            name: None,
            email: "sales@example.test".into(),
        }],
        ..late.whole()
    };
    let held = |late: &Late| {
        assert!(late.sent().is_empty());
        assert_eq!(late.asks(), None);
        assert_eq!(late.ui().get_to(), "sales@example.test");
        let says = UiMessage::detail("Replies go to {}", "sales@example.test");
        assert!(late.ui().notice_is(&says));
    };
    let mut late = Late::open("reply");
    late.type_in("Yes");
    pick_time(&late.session, TimeFor::Send, Some(at));
    late.takes_too_long();
    assert_eq!(late.asks().as_deref(), Some("original"));
    let whole = sales(&late);
    // The question about the text has no reason any more.
    late.answer(Ok(whole));
    held(&late);
    late.send();
    assert_eq!(late.scheduled(), [at.timestamp_millis()]);
}

#[test]
fn a_question_that_covers_the_message_keeps_whom_it_goes_to() {
    let mut late = Late::open("reply");
    late.ui().set_subject("".into());
    late.type_in("Yes");
    late.send();
    late.takes_too_long();
    press(late.setup.app.window(), "Send without it");
    assert_eq!(late.asks().as_deref(), Some("subject"));
    let whole = ComposeSource {
        reply_to: vec![Address {
            name: None,
            email: "sales@example.test".into(),
        }],
        ..late.whole()
    };
    late.answer(Ok(whole));
    assert_eq!(late.asks().as_deref(), Some("subject"));
    press(late.setup.app.window(), "Send without subject");
    assert!(late.sent().is_empty());
    assert_eq!(late.ui().get_to(), "sales@example.test");
}

#[test]
fn a_picked_time_keeps_whom_the_message_said_it_goes_to() {
    let at = chrono::Local::now() + chrono::Duration::days(2);
    let mut late = Late::open("reply");
    late.type_in("Yes");
    let asking = late.session.asking(&late.ui(), TimeFor::Send);
    let whole = ComposeSource {
        reply_to: vec![Address {
            name: None,
            email: "sales@example.test".into(),
        }],
        ..late.whole()
    };
    late.answer(Ok(whole));
    late.session.time_picked(asking, Some(at));
    assert!(late.scheduled().is_empty());
    let says = UiMessage::detail("Replies go to {}", "sales@example.test");
    assert!(late.ui().notice_is(&says));
    late.send();
    assert_eq!(late.scheduled(), [at.timestamp_millis()]);
}

#[test]
fn the_question_about_the_original_closes_once_it_is_here() {
    let mut late = Late::open("forward");
    late.type_in("See below");
    late.send();
    late.takes_too_long();
    assert_eq!(late.asks().as_deref(), Some("original"));
    late.arrives();
    assert_eq!(late.asks(), None);
    let sent = late.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains(WHOLE), "{sent:?}");
}

/// Trying again keeps the send, also while the first download still runs.
#[test]
fn trying_again_goes_on_waiting_to_send() {
    let mut late = Late::open("forward");
    late.type_in("See below");
    late.send();
    late.takes_too_long();
    press(late.setup.app.window(), "Try again");
    assert_eq!(late.asks(), None);
    assert!(late.ui().get_sending());
    late.arrives();
    assert_eq!(late.sent().len(), 1);
}

/// The forward goes once the files that its text told of are here as well. An event loop is
/// there once in a process, so each case is a test.
fn send_with_a_file_known_later(picked: Option<chrono::DateTime<chrono::Local>>, comes: bool) {
    let (setup, core, _events) = setup_that_downloads();
    when_picker::register(&setup.app, &setup.composers.state, setup._runtime.handle());
    on_screen(&setup.app);
    a_message_from_ana(&setup, &core);
    let session = setup
        .composers
        .open_from_message(&setup.app, ReaderKey::Main, "forward", None)
        .unwrap();
    let mut late = Late::of(setup, core, session);
    late.type_in("See below");
    match picked {
        Some(at) => pick_time(&late.session, TimeFor::Send, Some(at)),
        None => late.send(),
    }
    let whole = ComposeSource {
        attachments: vec![file(74, "key.txt")],
        ..late.whole()
    };
    late.answer(Ok(whole));
    assert!(late.sent().is_empty());
    assert!(late.ui().get_sending());
    assert!(late.ui().notice_is(&UiMessage::plain("Sending message…")));

    let missing = late.session.missing_files().remove(0);
    let path = late.setup._dir.path().join("key.txt");
    std::fs::write(&path, "key").unwrap();
    let fetched = if comes {
        Ok(vec![FetchedFile {
            path,
            filename: "key.txt".into(),
            size: 3,
            temporary: None,
            held: None,
        }])
    } else {
        Err(WhyMissing::Failed)
    };
    late.session.count_attaching(false);
    late.session
        .originals_fetched(vec![(missing, fetched)], false);
    late.session.go_on_sending();
    settle(late.setup.app.window());
    if !comes {
        assert_eq!(late.asks().as_deref(), Some("files"));
        press(late.setup.app.window(), "Send without it");
    }
    assert_eq!(late.sent().len(), 1);
    let times: Vec<_> = picked.iter().map(|at| at.timestamp_millis()).collect();
    assert_eq!(late.scheduled(), times);
    let store = late.core.file_core();
    let files = store.db.read(|conn| {
        let sql = "SELECT COUNT(*) FROM draft_attachments WHERE filename = 'key.txt'";
        Ok(conn.query_row(sql, [], |row| row.get::<_, i64>(0))?)
    });
    let files = late.setup._runtime.block_on(files).unwrap();
    assert_eq!(files, i64::from(comes));
}

#[test]
fn a_send_waits_for_the_files_known_only_with_the_text() {
    send_with_a_file_known_later(None, true);
}

#[test]
fn a_picked_time_outlives_the_wait_for_the_files() {
    let at = chrono::Local::now() + chrono::Duration::days(2);
    send_with_a_file_known_later(Some(at), true);
}

#[test]
fn a_picked_time_outlives_a_file_that_does_not_come() {
    let at = chrono::Local::now() + chrono::Duration::days(2);
    send_with_a_file_known_later(Some(at), false);
}

/// The end of the download itself is what the send goes on with.
#[test]
fn a_send_goes_on_when_the_download_of_a_file_ends() {
    let at = chrono::Local::now() + chrono::Duration::days(2);
    let (setup, core, events) = setup_that_downloads();
    when_picker::register(&setup.app, &setup.composers.state, setup._runtime.handle());
    on_screen(&setup.app);
    a_message_from_ana(&setup, &core);
    let session = setup
        .composers
        .open_from_message(&setup.app, ReaderKey::Main, "forward", None)
        .unwrap();
    let mut late = Late::of(setup, core, session);
    late.type_in("See below");
    // What opening asked for ends first.
    (0..20).for_each(|_| run_a_little(&late.setup, &events));
    pick_time(&late.session, TimeFor::Send, Some(at));
    // The server doesn't have the file.
    let whole = ComposeSource {
        attachments: vec![file(74, "key.txt")],
        ..late.whole()
    };
    late.answer(Ok(whole));
    assert!(late.ui().get_sending());
    assert_eq!(late.asks(), None);

    run_until(&late.setup, &events, || late.asks().is_some());
    assert_eq!(late.asks().as_deref(), Some("files"));
    assert!(!late.ui().get_sending());
    let question = late.session.send_question.borrow().clone().unwrap();
    assert_eq!(question.send.send_at, Some(at.timestamp_millis()));
}

/// Whichever is known first, the account's settings or the text.
#[test]
fn a_kept_reply_gets_its_original_above_where_the_account_answers_below() {
    with_each([true, false], |settings_first| {
        let late = Late::open("reply");
        late.type_in("Yes, please");
        // The draft opens in the same text field, and has a cursor of its own.
        late.move_cursor(0);
        late.session.save_to_drafts();
        let Late { setup, core, .. } = late;
        write(
            &setup,
            &core,
            "UPDATE accounts SET settings_json = json_set(settings_json, '$.replyBelowQuote', json('true'));",
        );
        let id = drafts(&setup, &core)[0];
        if !settings_first {
            store_the_text(&setup, &core);
        }
        let draft = setup._runtime.block_on(core.file_core().get_draft(id));
        setup.composers.show_draft(&setup.app, draft.unwrap());
        let session = setup.composers.holding_draft(id).unwrap();
        let body = || session.host().unwrap().ui().get_body();
        let load_settings = || {
            let store = core.account_preferences_core();
            let loaded = account_mail_preferences::cached_preferences(&store, 1);
            let loaded = setup._runtime.block_on(loaded);
            session.apply_preferences(1, loaded);
        };
        if settings_first {
            load_settings();
            assert!(!body().contains(WHOLE));
            store_the_text(&setup, &core);
            session.retry_originals();
        } else {
            assert!(!session.lacks_text());
            assert!(!body().contains(WHOLE));
            load_settings();
        }
        assert!(body().contains(WHOLE), "{}", body());
        assert!(body().trim_end().ends_with("Yes, please"), "{}", body());
        let cursor = session.document.borrow().selection().end;
        let at = usize::try_from(cursor).unwrap();
        assert!(body()[..at].ends_with("Yes, please"), "{at} {}", body());
        assert!(session.quote.borrow().is_none());
    });
}

/// The account's settings arrive, with "Alex" as a signature without a `-- ` line.
fn settings_arrive(session: &ComposeSession, answers_below: bool) {
    let settings = Settings {
        signature_list: vec![signature("<div>Alex</div>")],
        ..Default::default()
    };
    let mut account = config(1, "me@example.test");
    account.settings.signature_separator = false;
    account.settings.reply_below_quote = answers_below;
    let senders = identities(1, ["me@example.test", "team@example.test"]);
    session.apply_preferences(1, Ok((settings, vec![account], senders)));
}

/// Writing goes on above the signature there too, as in a reply saved with its original (#1843).
#[test]
fn a_reply_kept_without_its_original_opens_above_its_signature() {
    with_each([false, true], |answers_below| {
        let late = Late::open("reply");
        settings_arrive(&late.session, answers_below);
        late.session.set_plain_text(true);
        late.type_in("Yes");
        late.session.choose_signature(1);
        // The draft opens in the same text field, and has a cursor of its own.
        late.move_cursor(0);
        late.session.save_to_drafts();
        let Late { setup, core, .. } = late;
        let id = drafts(&setup, &core)[0];
        // The text is here before the settings say that it goes above.
        if answers_below {
            store_the_text(&setup, &core);
        }
        let draft = setup._runtime.block_on(core.file_core().get_draft(id));
        setup.composers.show_draft(&setup.app, draft.unwrap());
        let session = setup.composers.holding_draft(id).unwrap();
        assert_eq!(session.lacks_text(), !answers_below);
        settings_arrive(&session, answers_below);

        let document = session.document.borrow();
        let selection = document.selection();
        assert_eq!(selection.start, selection.end);
        let (above, below) = document.text().split_at(offset_of(selection.end));
        assert!(above.ends_with("Yes"), "{above}|{below}");
        assert_eq!(below.trim_end(), "\n\nAlex", "{above}|{below}");
        assert_eq!(above.contains(WHOLE), answers_below, "{above}|{below}");
    });
}

fn offset_of(at: i32) -> usize {
    usize::try_from(at).unwrap()
}

/// A draft whose format follows the original's takes that from the original once it's here.
#[test]
fn a_draft_saved_without_its_original_can_still_be_formatted() {
    let late = Late::open("forward");
    late.type_in("See below");
    late.session.start_format(true);
    late.session.plain_as_original.set(true);
    late.session.save_to_drafts();
    let Late { setup, core, .. } = late;
    let id = drafts(&setup, &core)[0];
    store_the_text(&setup, &core);
    let draft = setup._runtime.block_on(core.file_core().get_draft(id));
    setup.composers.show_draft(&setup.app, draft.unwrap());
    let session = setup.composers.holding_draft(id).unwrap();
    assert!(!session.plain_text.get());
    let quote = session.quote.borrow().clone().unwrap();
    assert!(quote.html.contains("<b>plan</b>"), "{}", quote.html);
}

/// The text a message is edited with is the original's, so there is nothing to edit yet.
#[test]
fn a_message_is_edited_as_new_only_with_its_text() {
    let (setup, core) = a_message_without_its_text();
    let edit = || {
        setup
            .composers
            .open_from_message(&setup.app, ReaderKey::Main, "edit_as_new", None)
    };
    assert!(edit().is_none());
    assert!(setup.composers.in_app().is_none());
    store_the_text(&setup, &core);
    let body = edit().unwrap().host().unwrap().ui().get_body();
    assert_eq!(body.trim_end(), WHOLE);
}

fn edit_as_new_once_here(busy: bool) {
    let (setup, core, events) = setup_that_downloads();
    a_sent_message(&setup, &core);
    store_the_text(&setup, &core);
    if busy {
        setup.app.invoke_open_compose("ben@example.test".into());
        let started = setup.composers.in_app().unwrap();
        started.edit(|document| document.insert_text("Hello"));
    }
    setup
        .composers
        .edit_once_here(&setup.app, &core, ReaderKey::Main, 50);
    let bodies = || {
        let sessions = setup.composers.sessions.borrow().clone();
        let body = |session: &Rc<ComposeSession>| session.host().unwrap().ui().get_body();
        let bodies = sessions.iter().map(body);
        bodies
            .map(|body| body.trim().into())
            .collect::<Vec<String>>()
    };
    let expected: &[_] = if busy { &["Hello", WHOLE] } else { &[WHOLE] };
    run_until(&setup, &events, || bodies() == expected);
    assert_eq!(bodies(), expected);
}

#[test]
fn a_message_to_edit_opens_once_its_text_came() {
    edit_as_new_once_here(false);
}

#[test]
fn a_message_to_edit_opens_beside_one_that_was_started_meanwhile() {
    edit_as_new_once_here(true);
}

/// A phone has one window, where what was open goes to Drafts.
#[test]
fn what_is_open_goes_to_drafts_for_a_message_to_edit() {
    let (setup, core) = setup_with_core();
    assert!(setup.composers.put_open_away());
    setup.app.invoke_open_compose("ben@example.test".into());
    let started = setup.composers.in_app().unwrap();
    started.edit(|document| document.insert_text("Hello"));
    *started.signature_target.borrow_mut() = Some(SignatureTarget {
        account_id: 1,
        id: String::new(),
        return_to_settings: true,
    });
    assert!(!setup.composers.put_open_away(), "a signature stays");
    assert!(!started.disposed.get());
    assert!(drafts(&setup, &core).is_empty());
    *started.signature_target.borrow_mut() = None;
    assert!(setup.composers.put_open_away());
    assert!(setup.composers.in_app().is_none());
    assert_eq!(drafts(&setup, &core).len(), 1);
}
