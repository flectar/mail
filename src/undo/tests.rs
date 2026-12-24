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
