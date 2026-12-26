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
            ChangeFailure::TrashGrew,
            "Trash wasn't emptied, because mail was moved there in the meantime. Empty Trash again to delete everything in it.",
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
