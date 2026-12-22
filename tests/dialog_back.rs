//! Back closes the question or the picker that is open over the content, as
//! Escape closes it: Android's back, a mouse's back button and, on a desktop,
//! the window's own close button before it closes the window (#963).

use flectar_mail::{
    AccountRow, AppWindow, AutoReplies, BlockSender, ContactImport, ExchangeSetup, LinkWarning,
    MailRules, MotionSettings, MovePickerUi, MoveTargetRow, RemoteImages, SavedSearchUi, SyncUi,
    Unsubscribe, WhenUi,
};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The app's window at `width` by `height`, on the mail of one account or,
/// without `mail`, on the welcome screen, and a function that draws a frame
/// of it: a frame creates the dialog that has just opened and runs what a
/// press of Back set off.
fn window(width: u32, height: u32, mail: bool) -> (AppWindow, impl Fn()) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window()
        .set_size(slint::PhysicalSize::new(width, height));
    app.set_startup_ready(true);
    if mail {
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "person@example.com".into(),
            ..Default::default()
        }])));
        app.set_active_view("mail".into());
    }
    close_from_rust(&app);
    app.show().unwrap();
    let size = app.window().size();
    let draw = move || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            let width = size.width as usize;
            let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
            renderer.render(&mut pixels, width);
        });
    };
    draw();
    (app, draw)
}

/// Four of the dialogs close through their controllers in Rust, which empty
/// the stage. These stand in for them.
fn close_from_rust(app: &AppWindow) {
    let weak = app.as_weak();
    app.global::<Unsubscribe>().on_close(move || {
        let app = weak.unwrap();
        app.global::<Unsubscribe>().set_stage("".into());
    });
    let weak = app.as_weak();
    app.global::<BlockSender>().on_close(move || {
        let app = weak.unwrap();
        app.global::<BlockSender>().set_stage("".into());
    });
    let weak = app.as_weak();
    app.global::<ContactImport>().on_close(move || {
        let app = weak.unwrap();
        app.global::<ContactImport>().set_stage("".into());
    });
    let weak = app.as_weak();
    app.global::<SavedSearchUi>().on_close(move || {
        let app = weak.unwrap();
        app.global::<SavedSearchUi>().set_stage("".into());
    });
}

/// A question or a picker: its name, what opens it and whether it is open.
type Dialog = (&'static str, fn(&AppWindow), fn(&AppWindow) -> bool);

const DIALOGS: [Dialog; 11] = [
    (
        "unsubscribe question",
        |app| app.global::<Unsubscribe>().set_stage("confirm".into()),
        |app| !app.global::<Unsubscribe>().get_stage().is_empty(),
    ),
    (
        "block sender question",
        |app| app.global::<BlockSender>().set_stage("confirm".into()),
        |app| !app.global::<BlockSender>().get_stage().is_empty(),
    ),
    (
        "remote image question",
        |app| app.global::<RemoteImages>().set_choosing(true),
        |app| app.global::<RemoteImages>().get_choosing(),
    ),
    (
        "contact import",
        |app| app.global::<ContactImport>().set_stage("review".into()),
        |app| !app.global::<ContactImport>().get_stage().is_empty(),
    ),
    (
        "saved search form",
        |app| app.global::<SavedSearchUi>().set_stage("save".into()),
        |app| !app.global::<SavedSearchUi>().get_stage().is_empty(),
    ),
    (
        "run of a rule",
        |app| app.global::<MailRules>().set_run_open(true),
        |app| app.global::<MailRules>().get_run_open(),
    ),
    (
        "automatic reply question",
        |app| app.global::<AutoReplies>().set_question_open(true),
        |app| app.global::<AutoReplies>().get_question_open(),
    ),
    (
        "Exchange setup question",
        |app| app.global::<ExchangeSetup>().set_question_open(true),
        |app| app.global::<ExchangeSetup>().get_question_open(),
    ),
    (
        "move picker",
        |app| app.global::<MovePickerUi>().set_open(true),
        |app| app.global::<MovePickerUi>().get_open(),
    ),
    (
        "date picker",
        |app| app.global::<WhenUi>().set_open(true),
        |app| app.global::<WhenUi>().get_open(),
    ),
    (
        "link warning",
        |app| app.global::<LinkWarning>().set_open(true),
        |app| app.global::<LinkWarning>().get_open(),
    ),
];

/// On a phone each of them closes on Back, one after another in the same
/// window, so a dialog that opens after an earlier Back stays open until its
/// own. With none open, Back lets the app go.
#[test]
fn phone_back_closes_each_question_and_picker() {
    let (app, draw) = window(390, 844, true);
    for (name, open, is_open) in DIALOGS {
        open(&app);
        draw();
        assert!(is_open(&app), "the {name} stays open until Back");
        assert!(app.invoke_navigate_back(), "Back is taken by the {name}");
        draw();
        assert!(!is_open(&app), "Back closes the {name}");
    }
    assert!(!app.invoke_navigate_back(), "nothing is left to go back to");
    app.hide().unwrap();
}

/// On a desktop a mouse's back button closes them too, and the window's own
/// close button closes one before it closes the window, as it closes the
/// trash questions.
#[test]
fn desktop_back_and_the_close_button_close_them_too() {
    let (app, draw) = window(1320, 800, true);
    for (name, open, is_open) in DIALOGS {
        open(&app);
        draw();
        assert!(app.invoke_navigate_back(), "Back is taken by the {name}");
        draw();
        assert!(!is_open(&app), "a mouse's back button closes the {name}");

        open(&app);
        draw();
        assert!(is_open(&app), "the {name} opens again");
        assert!(
            app.invoke_system_back_requested(),
            "the close button is taken by the {name}"
        );
        draw();
        assert!(!is_open(&app), "the close button closes the {name}");
    }
    assert!(
        !app.invoke_system_back_requested(),
        "with none open the close button closes the window"
    );
    app.hide().unwrap();
}

/// A dialog at work stays open, as it does for Escape, and Back goes no
/// further than the dialog.
#[test]
fn back_waits_for_a_dialog_at_work() {
    let (app, draw) = window(390, 844, true);
    let unsubscribe = app.global::<Unsubscribe>();
    unsubscribe.set_stage("working".into());
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(unsubscribe.get_stage(), "working");
    unsubscribe.set_stage("done".into());
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert!(unsubscribe.get_stage().is_empty());

    let block = app.global::<BlockSender>();
    block.set_stage("working".into());
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(block.get_stage(), "working");
    block.set_stage("".into());
    draw();

    let import = app.global::<ContactImport>();
    import.set_stage("working".into());
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(import.get_stage(), "working");
    import.set_stage("".into());
    draw();
    assert!(!app.invoke_navigate_back());
    app.hide().unwrap();
}

fn key(app: &AppWindow, key: Key) {
    let text: slint::SharedString = key.into();
    app.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    app.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

/// In the move picker Back leaves the new folder's name first, once the
/// folder is not being made, and closes the picker next.
#[test]
fn back_leaves_the_new_folders_name_before_the_move_picker() {
    let (app, draw) = window(390, 844, true);
    let picker = app.global::<MovePickerUi>();
    picker.set_rows(ModelRc::new(VecModel::from(vec![MoveTargetRow {
        key: 7,
        kind: "new-folder".into(),
        ..Default::default()
    }])));
    picker.set_open(true);
    draw();
    key(&app, Key::Return);
    draw();

    picker.set_creating(true);
    assert!(app.invoke_navigate_back());
    draw();
    assert!(
        picker.get_open(),
        "the folder being made keeps its name open"
    );
    picker.set_creating(false);
    assert!(app.invoke_navigate_back());
    draw();
    assert!(picker.get_open(), "Back leaves the name, not the picker");
    assert!(app.invoke_navigate_back());
    draw();
    assert!(!picker.get_open(), "and closes the picker next");
    app.hide().unwrap();
}

/// The shown element whose accessible label is exactly `label`.
fn shown(app: &AppWindow, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The welcome screen's dialog that joins a sync closes on Back too, which
/// stops the pairing as its Cancel button does.
#[test]
fn back_closes_the_welcome_screens_join_dialog() {
    let (app, draw) = window(390, 844, false);
    let sync = app.global::<SyncUi>();
    let cancelled = Rc::new(Cell::new(0));
    let count = cancelled.clone();
    sync.on_cancel_pairing(move || count.set(count.get() + 1));
    shown(&app, "Sync with another device")
        .expect("the welcome screen offers device sync")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    shown(&app, "Enter code")
        .expect("device sync offers Enter code")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert_eq!(sync.get_dialog(), "join");
    assert!(app.invoke_navigate_back());
    draw();
    assert!(sync.get_dialog().is_empty());
    assert_eq!(cancelled.get(), 1, "closing stops the pairing");
    assert!(
        !app.invoke_navigate_back(),
        "the welcome page lets the app go"
    );
    app.hide().unwrap();
}
