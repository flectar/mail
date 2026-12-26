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
