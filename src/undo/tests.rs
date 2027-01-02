//! Undo's key while the notice offers Undo.
use super::*;
use crate::reader_window_tests::{Inbox, inbox};
use crate::shortcuts::Press;
use slint::platform::{Key, WindowEvent};

/// The app with its inbox open, and its keys as Settings has them at first.
fn open_app() -> Inbox {
    let inbox = inbox();
    let app = &inbox.app;
    crate::shortcuts::apply(app, &std::collections::BTreeMap::new());
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        ..Default::default()
    }])));
    app.set_startup_hydrated(true);
    app.window().set_size(slint::PhysicalSize::new(1200, 800));
    install(
        app,
        &inbox.state,
        inbox.runtime.handle(),
        ExternalUrlOpener::default(),
    );
    app.show().unwrap();
    slint::platform::update_timers_and_animations();
    inbox
}

fn control_z(app: &AppWindow) {
    let window = app.window();
    let (control, z) = (Key::Control, 'z');
    window.dispatch_event(WindowEvent::KeyPressed {
        text: control.into(),
    });
    window.dispatch_event(WindowEvent::KeyPressed { text: z.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: z.into() });
    window.dispatch_event(WindowEvent::KeyReleased {
        text: control.into(),
    });
}

fn offers(app: &AppWindow) -> bool {
    app.global::<Notice>().get_can_undo()
}

/// A question that was answered had the focus, which nothing has once it is
/// gone. The notice of what it did can be taken back by the keyboard.
#[test]
fn the_key_undoes_what_a_question_was_answered_for() {
    let inbox = open_app();
    let app = &inbox.app;
    let question = app.global::<BlockSender>();
    let window = WindowInner::from_pub(app.window());
    let nothing_focused = || window.focus_item.borrow().upgrade().is_none();
    for stage in ["confirm", ""] {
        question.set_stage(stage.into());
        window.ensure_tree_instantiated();
        slint::platform::update_timers_and_animations();
        assert_eq!(nothing_focused(), stage.is_empty(), "{stage:?}");
    }
    blocked(app, "ana@example.org".into(), Vec::new());
    assert!(offers(app));
    slint::platform::update_timers_and_animations();
    control_z(app);
    assert!(!offers(app));

    // Typing keeps the key, also where the search took the focus meanwhile.
    blocked(app, "ana@example.org".into(), Vec::new());
    let commands = app.global::<MenuCommands>();
    commands.set_command("search".into());
    commands.set_asked(commands.get_asked().wrapping_add(1));
    slint::platform::update_timers_and_animations();
    assert!(window.text_input_focused());
    control_z(app);
    assert!(offers(app));
}

/// The desktop's windows look at the key first, so it works in every view.
#[test]
fn the_key_undoes_wherever_the_focus_is() {
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let press = |text: &str, control| {
        let press = Press {
            text: text.into(),
            control,
            ..Press::default()
        };
        key_pressed(app, app.window(), &press)
    };
    app.set_active_view("calendar".into());
    slint::platform::update_timers_and_animations();
    assert!(!press("z", true), "nothing to take back");
    blocked(app, "ana@example.org".into(), Vec::new());
    assert!(!press("z", false));
    assert!(!press("y", true));

    // A question over the window is answered first.
    app.global::<BlockSender>().set_stage("confirm".into());
    slint::platform::update_timers_and_animations();
    assert!(!press("z", true));
    app.global::<BlockSender>().set_stage("".into());
    slint::platform::update_timers_and_animations();
    assert!(press("z", true));
    assert!(!notice.get_can_undo());

    // Behind a narrow window's composer nothing offers it, minimized too.
    blocked(app, "ana@example.org".into(), Vec::new());
    let composer = app.global::<ComposerUi>();
    composer.set_open(true);
    composer.set_minimized(true);
    slint::platform::update_timers_and_animations();
    assert!(notice.get_can_undo());
    app.window().set_size(slint::PhysicalSize::new(700, 800));
    slint::platform::update_timers_and_animations();
    assert!(!notice.get_can_undo());
    composer.set_open(false);
    composer.set_minimized(false);
    app.window().set_size(slint::PhysicalSize::new(1200, 800));
    slint::platform::update_timers_and_animations();
    assert!(notice.get_can_undo());

    // A key without Control waits for the Single-key switch.
    let changed = std::collections::BTreeMap::from([(
        crate::shortcuts::system().to_owned(),
        std::collections::BTreeMap::from([("undo".to_owned(), vec![vec!["u".to_owned()]])]),
    )]);
    crate::shortcuts::apply(app, &changed);
    blocked(app, "ana@example.org".into(), Vec::new());
    app.global::<Shortcuts>().set_single_keys(false);
    assert!(!press("u", false));
    app.global::<Shortcuts>().set_single_keys(true);
    assert!(press("u", false));
}

/// A rule tells of the mail it changed, not of all it matched.
#[test]
fn a_rule_tells_what_it_changed() {
    use flectar_mail_core::rules::RuleRun;
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let ran = |action_ids, changed, refused, failure| {
        let run = RuleRun {
            action_ids,
            changed,
            refused,
            failure,
        };
        ruled(app, run);
        let message = notice.get_message();
        (
            message.key.to_string(),
            message.argument.to_string(),
            notice.get_note_message().key.to_string(),
            offers(app),
        )
    };
    let told = |action_ids, changed, refused| ran(action_ids, changed, refused, None);
    let says = |key: &str, count: &str, note: &str, undo| {
        (key.to_owned(), count.to_owned(), note.to_owned(), undo)
    };
    let applied = "Rule applied to {} messages.";
    assert_eq!(told(vec![7, 8], 2, 0), says(applied, "2", "", true));
    assert_eq!(
        told(vec![7], 1, 1),
        says(
            applied,
            "1",
            "You don't have permission to change some of this mail.",
            true
        )
    );
    assert_eq!(
        told(Vec::new(), 0, 2),
        says(
            "You don't have permission to change this mail.",
            "",
            "",
            false
        )
    );
    assert_eq!(told(Vec::new(), 1, 0), says(applied, "1", "", false));
    let gone = flectar_mail_core::error::CoreError::NotFound("the folder".into());
    assert_eq!(
        ran(vec![7], 1, 0, Some(gone)),
        says(applied, "1", "Message action failed: {}", true)
    );
}

/// An event saved where the calendar's filter hides it is told of, and the
/// notice's button shows that calendar again.
#[test]
fn an_event_saved_out_of_view_can_be_shown() {
    let inbox = open_app();
    let app = &inbox.app;
    let asked = Rc::new(RefCell::new(Vec::new()));
    let filter = Rc::clone(&asked);
    app.on_calendar_toggle_agenda_filter(move |id, shown| filter.borrow_mut().push((id, shown)));
    let notice = app.global::<Notice>();
    for id in [12, crate::calendar::ON_THIS_DEVICE] {
        saved_out_of_view(app, id);
        assert!(notice.get_shown());
        let said = notice.get_message().key;
        assert_eq!(said, "Event saved in a calendar you've hidden.");
        assert!(!offers(app), "there is nothing to take back");
        notice.invoke_act();
        assert!(!notice.get_shown());
        assert_eq!(asked.take(), [(id as i32, true)]);
    }
    // Shown again in the filter's list, the calendar needs no notice.
    for (shown, gone) in [(Some(7), false), (Some(12), true), (None, true)] {
        saved_out_of_view(app, 12);
        back_in_view(shown);
        assert_eq!(!notice.get_shown(), gone, "{shown:?}");
    }
}

/// The notice about a change that wasn't made says why in plain words, and
/// after them only what the server said (#1602).
#[test]
fn a_change_that_was_not_made_is_told_in_plain_words() {
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let told = |why| {
        let changes = startup::FailedChanges {
            action_ids: [7].into(),
            why,
        };
        changes_failed(app, changes);
        let message = notice.get_message();
        notice.invoke_dismiss();
        let i18n = app.global::<I18n>();
        i18n.invoke_ui_message(message.key, message.argument, "".into(), "".into())
            .to_string()
    };
    for (why, words) in [
        (
            ChangeFailure::Said("This folder is read-only\u{202e}\n".into()),
            "The mail server didn't make the change. It said: This folder is read-only ",
        ),
        (
            ChangeFailure::Unsaid,
            "The mail server didn't make the change.",
        ),
        (
            ChangeFailure::Unanswered,
            "The mail server didn't answer, so the change may not have been made. Try again later.",
        ),
        (
            ChangeFailure::MovedOn,
            "Could not undo. The mail was moved or deleted in the meantime.",
        ),
        (
            ChangeFailure::FolderGone,
            "The mail wasn't moved, because the folder was deleted.",
        ),
        (
            ChangeFailure::TrashGrew,
            "Trash wasn't emptied, because mail was moved there in the meantime. Empty Trash again to delete everything in it.",
        ),
        (
            ChangeFailure::NotSingly,
            "The mail wasn't deleted, because the mail server can't delete single messages. Empty Trash to delete everything in it.",
        ),
    ] {
        assert_eq!(told(why), words);
    }
    // A server can say a lot.
    let long = told(ChangeFailure::Said("é".repeat(MAX_WORDS + 1)));
    assert!(long.ends_with(&format!(": {}…", "é".repeat(MAX_WORDS))));
    let most = told(ChangeFailure::Said("é".repeat(MAX_WORDS)));
    assert!(most.ends_with(&format!(": {}", "é".repeat(MAX_WORDS))));
}

/// Undo that can't take back a change says that the mail has moved on, or that
/// the folders don't let it (#1602).
#[test]
fn undo_tells_in_plain_words_why_it_could_not() {
    let told = |error| not_undone(&error).english();
    assert_eq!(
        told(CoreError::NotFound(repo::actions::MOVED_ON.into())),
        "Could not undo. The mail was moved or deleted in the meantime."
    );
    assert_eq!(
        told(CoreError::NotAllowed(
            flectar_mail_core::models::ActionKind::Move
        )),
        "You don't have permission to change some of this mail."
    );
    assert_eq!(
        told(CoreError::Other("disk".into())),
        "Could not undo: disk"
    );
}

/// The notice of labels names them, and Undo tells when one is gone.
#[test]
fn labels_are_named_and_can_be_taken_back() {
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let label = |(id, name): (i64, &str)| flectar_mail_core::models::Label {
        id,
        name: name.into(),
        color: "#6b7280".into(),
        keyword: name.into(),
        position: 0,
        owner_account_id: Some(id % 2 + 1),
        is_auto: false,
        list_visibility: Default::default(),
    };
    let long = "x".repeat(70);
    inbox.state.borrow_mut().labels = [
        (1, "Work"),
        (2, "Work"),
        (3, "Trip"),
        (4, "Home"),
        (5, "Taxes"),
        (6, "Later"),
        (7, long.as_str()),
    ]
    .map(label)
    .to_vec();
    let told = |kind, labels: &[i64]| {
        let batch = UndoableBatch {
            kind,
            conversations: true,
            count: 2,
            partly: false,
            labels: labels.to_vec(),
        };
        gesture(app, vec![1], batch);
        assert!(offers(app));
        let message = notice.get_message();
        (message.key.to_string(), message.argument.to_string())
    };
    let says = |key: &str, names: &str| (key.to_owned(), names.to_owned());
    assert_eq!(told("label", &[1]), says("Label added: {}", "Work"));
    assert_eq!(told("unlabel", &[3]), says("Label removed: {}", "Trip"));
    // Both accounts have a label of that name.
    assert_eq!(told("label", &[1, 2]), says("Label added: {}", "Work"));
    assert_eq!(
        told("label", &[1, 3]),
        says("Labels added: {}", "Work, Trip")
    );
    assert_eq!(
        told("unlabel", &[1, 3, 4, 5, 6]),
        says("Labels removed: {}", "Work, Trip, Home, Taxes…")
    );
    let cut = format!("{}…", "x".repeat(60));
    assert_eq!(told("label", &[7]), says("Label added: {}", &cut));

    let gone = CoreError::NotFound(repo::labels::GONE.into());
    assert_eq!(
        not_undone(&gone).key(),
        "A label was deleted in the meantime and can't be put back."
    );
    let busy = CoreError::Other("database busy".into());
    assert_eq!(not_undone(&busy).key(), "Could not undo: {}");
}

/// The app ended while a message waited for its confirmation. The next start
/// tells of it, though nothing happens to it then (#1621).
#[test]
fn a_start_tells_of_a_message_that_may_be_out() {
    let inbox = open_app();
    let app = &inbox.app;
    let core = inbox.state.borrow().core.clone().unwrap();
    let listens = |core: &mail::CoreMailSource| {
        let pending = Arc::new(Mutex::new(startup::PendingCoreUpdates::default()));
        startup::spawn_core_event_listener(
            inbox.runtime.handle(),
            core.clone(),
            Arc::clone(&pending),
            UiWake::new(app.as_weak(), |_| {}),
        );
        inbox.runtime.block_on(async {
            for _ in 0..200 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                if pending.lock().unwrap().send_uncertain {
                    return true;
                }
            }
            false
        })
    };
    inbox
        .runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute_batch(
                "INSERT INTO messages (id,account_id,subject,from_addr,date,is_draft)
                 VALUES (11,1,'Plans','me@example.test',1,1);
                 INSERT INTO pending_actions (id,account_id,kind,message_id,payload,state,created_at)
                 VALUES (21,1,'send',11,'{\"uncertain\":true}','failed',1);",
            )?;
            Ok(())
        }))
        .unwrap();
    assert!(listens(&core));
    sends_uncertain(app);
    let notice = app.global::<Notice>();
    assert!(notice.get_shown());
    notice.invoke_dismiss();
    // Closed, it is no news at the start after that.
    assert!(!listens(&core));
}

/// A message that may have been sent is told of until the user closes the
/// notice, one after another, and after a notice that took its place (#1621).
#[test]
fn a_message_that_may_be_out_is_told_of_until_closed() {
    let inbox = open_app();
    let app = &inbox.app;
    let core = inbox.state.borrow().core.clone().unwrap().file_core();
    let notice = app.global::<Notice>();
    let said = || {
        let message = notice.get_message();
        notice
            .get_shown()
            .then(|| (message.key.to_string(), message.argument.to_string()))
    };
    // None waits.
    sends_uncertain(app);
    assert_eq!(said(), None);

    inbox
        .runtime
        .block_on(core.db.write(|conn| {
            conn.execute_batch(
                "INSERT INTO messages (id,account_id,subject,from_addr,date,is_draft)
                 VALUES (11,1,'Pl\u{202e}ans','me@example.test',1,1),
                        (12,1,'','me@example.test',1,1);
                 INSERT INTO pending_actions (id,account_id,kind,message_id,payload,state,created_at)
                 VALUES (21,1,'send',11,'{\"uncertain\":true}','failed',1),
                        (22,1,'send',12,'{\"uncertain\":true}','failed',1);",
            )?;
            Ok(())
        }))
        .unwrap();
    let rest =
        "may already have been sent. If you send it again, it may arrive twice. Your draft is kept.";
    let plans = Some((format!("“{{}}” {rest}"), "Plans".to_owned()));
    let unnamed = Some((format!("This message {rest}"), String::new()));
    sends_uncertain(app);
    assert_eq!(said(), plans);
    assert_eq!(notice.get_action(), "open-draft");
    // Events the calendar server overruled come after them.
    let lunch = Overruled {
        event_id: 1,
        title: "Lunch".into(),
        outcome: Overruling::Kept,
    };
    overruled(app, vec![lunch]);
    assert_eq!(said(), plans);
    warn(app, UiMessage::plain("Add an event title."));
    notice.invoke_dismiss();
    assert_eq!(said(), plans);
    notice.invoke_dismiss();
    assert_eq!(said(), unnamed);

    // It stays while other mail changes, and goes once the message is sent
    // again.
    sends_changed();
    assert_eq!(said(), unnamed);
    inbox
        .runtime
        .block_on(core.db.write(|conn| {
            Ok(conn.execute(
                "UPDATE pending_actions SET state='pending', payload='{}' WHERE id=22",
                [],
            )?)
        }))
        .unwrap();
    sends_changed();
    assert_eq!(said().unwrap().1, "Lunch");
    notice.invoke_dismiss();
    assert_eq!(said(), None);
    sends_uncertain(app);
    assert_eq!(said(), None);
}

/// Whom the server refused is told of until the user closes the notice, one
/// message after another, instead of "Message sent." and after a notice that
/// took its place. A start tells of it too.
#[test]
fn refused_recipients_are_told_of_until_closed() {
    let inbox = open_app();
    let app = &inbox.app;
    let source = inbox.state.borrow().core.clone().unwrap();
    let core = source.file_core();
    let notice = app.global::<Notice>();
    let said = || {
        let message = notice.get_message();
        notice
            .get_shown()
            .then(|| (message.key.to_string(), message.argument.to_string()))
    };
    let write = |sql: &'static str| {
        let written = core.db.write(move |conn| Ok(conn.execute_batch(sql)?));
        inbox.runtime.block_on(written).unwrap();
    };
    // None waits.
    recipients_refused(app);
    assert_eq!(said(), None);

    write(
        "INSERT INTO messages (id,account_id,subject,from_addr,date,is_outgoing)
         VALUES (11,1,'Plans','me@example.test',1,1), (12,1,'','me@example.test',1,1);
         INSERT INTO refused_recipients (message_id,recipient,reason)
         VALUES (11,'ana@example.org','550 5.1.1 No such user'),
                (12,'ben@example.org',''), (12,'cem@example.org','550 5.7.1 Not allowed');",
    );
    let pending = Arc::new(Mutex::new(startup::PendingCoreUpdates::default()));
    startup::spawn_core_event_listener(
        inbox.runtime.handle(),
        source.clone(),
        Arc::clone(&pending),
        UiWake::new(app.as_weak(), |_| {}),
    );
    inbox.runtime.block_on(async {
        for _ in 0..200 {
            if pending.lock().unwrap().recipients_refused {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("a start doesn't tell of it");
    });

    let plans = Some((
        "Not delivered to {}: {}".to_owned(),
        "ana@example.org".to_owned(),
    ));
    let other = Some((
        "Not delivered to {}".to_owned(),
        "ben@example.org, cem@example.org".to_owned(),
    ));
    with_undo(|undo| {
        undo.pending.borrow_mut().push(Pending {
            action_id: 21,
            draft_id: 11,
            own: None,
            _files: None,
            undone: false,
            needs_permission: None,
            awake: Awake::default(),
        });
        let shown = Shown::Send {
            action_id: 21,
            draft_id: 11,
        };
        undo.show(
            app,
            shown,
            UiMessage::plain("Sending message…"),
            "undo",
            None,
        );
        undo.finished(21, Ok(()));
    });
    assert_eq!(said(), plans);
    assert_eq!(notice.get_action(), "edit-as-new");
    warn(app, UiMessage::plain("Add an event title."));
    notice.invoke_dismiss();
    assert_eq!(said(), plans);
    notice.invoke_dismiss();
    assert_eq!(said(), other);

    // It stays while other mail changes, and goes with what it tells of.
    sends_changed();
    assert_eq!(said(), other);
    write("DELETE FROM refused_recipients WHERE message_id = 12;");
    sends_changed();
    assert_eq!(said(), None);
    recipients_refused(app);
    assert_eq!(said(), None);
}

/// Work that ends shows why a conversation stayed, and what the work did takes
/// its place before anybody can read it.
#[test]
fn a_reason_that_another_notice_covers_comes_back() {
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let said = || {
        let shown = notice.get_shown();
        shown.then(|| notice.get_note_message().key.to_string())
    };
    with_undo(|undo| undo.show(app, Shown::Working, UiMessage::plain("Working…"), "", None));
    stayed(app, mail::Acted::NoArchive("me@example.test".into()));
    assert_eq!(said().as_deref(), Some(""));
    worked();
    let reason = said().unwrap();
    assert!(reason.contains("has no archive folder"), "{reason}");

    tell(app, UiMessage::plain("Add an event title."));
    assert_eq!(said().as_deref(), Some(""));
    notice.invoke_dismiss();
    assert_eq!(said(), Some(reason));
    notice.invoke_dismiss();
    assert_eq!(said(), None);
}

/// Why a message wasn't sent is a sentence of its own in the notice.
#[test]
fn a_failed_send_says_why_in_a_sentence() {
    let says =
        |why: &str| UiMessage::detail("Message was not sent: {} Your draft is preserved.", why);
    for (error, why) in [
        ("the server refused it", "the server refused it."),
        ("Not allowed. ", "Not allowed."),
    ] {
        let message = mail::NotSent::Failed(error.into()).message();
        assert!(message == says(why), "{error:?}");
    }
}

/// What moved out of a mailbox that is no longer shared is told of until the
/// user closes it, one mailbox after another, and after a notice that took its
/// place.
#[test]
fn moved_drafts_are_told_of_until_closed() {
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let said = || {
        let message = notice.get_message();
        let sent = message.key.ends_with("sent already.");
        notice
            .get_shown()
            .then(|| (message.argument.to_string(), sent))
    };
    let moved = |mailbox: &str, may_be_sent| MovedDrafts {
        mailbox: mailbox.into(),
        may_be_sent,
    };
    let team = Some(("team@example.org".to_owned(), true));
    drafts_moved(app, Vec::new());
    assert_eq!(said(), None);
    drafts_moved(
        app,
        vec![
            moved("team@example.org", true),
            moved("sales@example.org", false),
        ],
    );
    assert_eq!(said(), team);
    warn(app, UiMessage::plain("Add an event title."));
    notice.invoke_dismiss();
    assert_eq!(said(), team);
    notice.invoke_dismiss();
    assert_eq!(said(), Some(("sales@example.org".to_owned(), false)));
    notice.invoke_dismiss();
    assert_eq!(said(), None);
}

/// Each event whose server's version won is told of until the user closes it
/// (#2046), and after a notice that took its place.
#[test]
fn events_the_server_overruled_are_told_of_until_closed() {
    use Overruling::{Deleted, Kept, Restored, Unanswered};
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let said = || {
        let message = notice.get_message();
        let says = |part: &str| message.key.contains(part);
        let outcome = match (says("removed from"), says("is back.")) {
            (true, false) => Deleted,
            (false, true) => Restored,
            _ if says("you answered") => Unanswered,
            _ => Kept,
        };
        let copied = matches!(outcome, Kept | Deleted);
        assert_eq!(says("on this device."), copied);
        notice
            .get_shown()
            .then(|| (message.argument.to_string(), outcome))
    };
    let lost = |event_id, title: &str, outcome| Overruled {
        event_id,
        title: title.into(),
        outcome,
    };
    let lunch = Some(("Lunch".to_owned(), Kept));
    overruled(
        app,
        vec![
            lost(1, "Lunch", Kept),
            lost(2, "", Restored),
            lost(1, "Lunch", Kept),
        ],
    );
    assert_eq!(said(), lunch);
    warn(app, UiMessage::plain("Add an event title."));
    notice.invoke_dismiss();
    assert_eq!(said(), lunch);
    // Another one of that title.
    overruled(app, vec![lost(3, "Lunch", Kept)]);
    assert_eq!(said(), lunch);
    notice.invoke_dismiss();
    assert_eq!(said(), Some(("(untitled event)".to_owned(), Restored)));
    notice.invoke_dismiss();
    assert_eq!(said(), lunch);
    notice.invoke_dismiss();
    assert_eq!(said(), None);

    // Many are told of by their number, one notice for each kind, also when
    // the last comes while the first shows.
    overruled(app, vec![lost(1, "Lunch", Kept), lost(2, "Review", Kept)]);
    assert_eq!(said(), lunch);
    overruled(
        app,
        vec![lost(4, "Choir", Restored), lost(3, "Lunch", Kept)],
    );
    assert_eq!(said(), Some(("3".to_owned(), Kept)));
    overruled(app, (5..9).map(|id| lost(id, "Yoga", Restored)).collect());
    assert_eq!(said(), Some(("3".to_owned(), Kept)));
    notice.invoke_dismiss();
    assert_eq!(said(), Some(("5".to_owned(), Restored)));
    notice.invoke_dismiss();
    assert_eq!(said(), None);

    // One the server deleted is of a kind of its own.
    let choir = Some(("Choir".to_owned(), Deleted));
    overruled(app, vec![lost(4, "Choir", Deleted), lost(4, "Choir", Kept)]);
    assert_eq!(said(), choir);
    notice.invoke_dismiss();
    assert_eq!(said(), Some(("Choir".to_owned(), Kept)));
    notice.invoke_dismiss();
    overruled(app, (5..8).map(|id| lost(id, "Yoga", Deleted)).collect());
    assert_eq!(said(), Some(("3".to_owned(), Deleted)));
    notice.invoke_dismiss();
    assert_eq!(said(), None);

    // So are answers to dates that are gone.
    overruled(app, vec![lost(4, "Choir", Unanswered)]);
    assert_eq!(said(), Some(("Choir".to_owned(), Unanswered)));
    overruled(app, (5..7).map(|id| lost(id, "Yoga", Unanswered)).collect());
    assert_eq!(said(), Some(("3".to_owned(), Unanswered)));
    notice.invoke_dismiss();
    assert_eq!(said(), None);
}

/// Messages being saved as files have a notice of their own (#1672). It comes
/// back after others, and no notice keeps the user from hearing how it ended.
#[test]
fn a_save_is_told_of_beside_everything_else() {
    use tokio::sync::oneshot::{Receiver, channel, error::TryRecvError};
    let inbox = open_app();
    let app = &inbox.app;
    let notice = app.global::<Notice>();
    let begin = || {
        let (stop, stopped) = channel();
        let number = saving(stop);
        with_undo(|undo| undo.saves_take_long());
        (number, stopped)
    };
    let runs = |stopped: &mut Receiver<()>| stopped.try_recv() == Err(TryRecvError::Empty);
    let says = || {
        assert!(notice.get_shown());
        notice.get_message().key.to_string()
    };
    let end = |number, stays| {
        let text = UiMessage::detail("{} messages saved.", 2);
        let note = UiMessage::detail("Could not save the rest: {}", "full");
        ended(number, vec![Ended { text, note, stays }]);
    };
    let block = || blocked(app, "ana@example.org".into(), Vec::new());

    let (save, mut stopped) = begin();
    assert_eq!(says(), "Saving…");
    block();
    assert!(offers(app));
    notice.invoke_dismiss();
    assert_eq!(says(), "Saving…");
    // Another action on a lot of mail starts and ends meanwhile.
    working();
    worked();
    assert_eq!(says(), "Saving…");
    with_undo(|undo| {
        let text = UiMessage::plain("Working…");
        undo.show(app, Shown::Working, text, "", None);
    });
    worked();
    assert_eq!(says(), "Saving…");
    assert!(runs(&mut stopped));

    // The end waits for an Undo, and is told again if another notice took its
    // place.
    block();
    end(save, true);
    assert!(offers(app));
    notice.invoke_dismiss();
    assert_eq!(says(), "{} messages saved.");
    assert_eq!(notice.get_note_message().key, "Could not save the rest: {}");
    block();
    assert_eq!(notice.get_note_message().key, "");
    notice.invoke_dismiss();
    assert_eq!(says(), "{} messages saved.");
    notice.invoke_dismiss();
    assert!(!notice.get_shown());

    // Close hides it, and the save goes on.
    let (save, mut stopped) = begin();
    notice.invoke_dismiss();
    assert!(!notice.get_shown());
    assert!(runs(&mut stopped));
    end(save, false);
    assert_eq!(says(), "{} messages saved.");
    notice.invoke_dismiss();

    // Two at once share it. Cancel ends both, and each is told.
    let ((one, mut first), (two, mut second)) = (begin(), begin());
    assert_eq!(notice.get_action(), "cancel-save");
    notice.invoke_act();
    assert!(!notice.get_shown());
    assert!(!runs(&mut first) && !runs(&mut second));
    end(one, false);
    end(two, false);
    for _ in 0..2 {
        assert_eq!(says(), "{} messages saved.");
        notice.invoke_dismiss();
    }
    assert!(!notice.get_shown());
}
