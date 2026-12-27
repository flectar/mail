//! Back closes the question or the picker that is open over the content, as
//! Escape closes it: Android's back, a mouse's back button and, on a desktop,
//! the window's own close button before it closes the window (#963). Until
//! then the wheel scrolls nothing behind it, as a click does nothing there
//! (#1525).

use flectar_mail::{
    AccountImport, AccountMailPreferences, AccountRow, AppWindow, AutoReplies, BlockSender,
    CalendarEditorForm, CalendarEventRow, CalendarFiles, CalendarSubscriptions, CommandPaletteUi,
    ComposerUi, ContactImport, EmailReader, EmailRow, ExchangeSetup, FilesUi, LinkWarning,
    MailListEntry, MailRules, MotionSettings, MovePickerUi, MoveTargetRow, ReaderUi, RemoteImages,
    SavedSearchUi, SyncUi, TabsUi, TemplateForm, Unsubscribe, WhenUi, WindowChrome,
};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent, WindowEventDispatchResult,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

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
    flectar_mail::form_focus::connect(&app);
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
    let draw = move || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let size = window.size();
        window.draw_if_needed(|renderer| {
            let width = size.width as usize;
            let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
            renderer.render(&mut pixels, width);
        });
    };
    draw();
    (app, draw)
}

/// Mail and the calendar tell the window about a dialog of their own a frame
/// after it opens or closes.
fn settled(draw: impl Fn()) -> impl Fn() {
    move || (0..3).for_each(|_| draw())
}

/// Five of the dialogs close through their controllers in Rust, which empty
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
    app.global::<CalendarFiles>().on_close(move || {
        let app = weak.unwrap();
        app.global::<CalendarFiles>().set_stage("".into());
    });
    let weak = app.as_weak();
    app.global::<CalendarSubscriptions>().on_close(move || {
        let app = weak.unwrap();
        app.global::<CalendarSubscriptions>().set_open(false);
    });
    let weak = app.as_weak();
    app.global::<SavedSearchUi>().on_close(move || {
        let app = weak.unwrap();
        app.global::<SavedSearchUi>().set_stage("".into());
    });
}

/// A question or a picker: its name, what opens it and whether it is open.
type Dialog = (&'static str, fn(&AppWindow), fn(&AppWindow) -> bool);

const DIALOGS: [Dialog; 15] = [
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
        "calendar export",
        |app| app.global::<CalendarFiles>().set_stage("export".into()),
        |app| !app.global::<CalendarFiles>().get_stage().is_empty(),
    ),
    (
        "calendar subscription",
        |app| app.global::<CalendarSubscriptions>().set_open(true),
        |app| app.global::<CalendarSubscriptions>().get_open(),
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
        "command palette",
        |app| app.global::<CommandPaletteUi>().set_open(true),
        |app| app.global::<CommandPaletteUi>().get_open(),
    ),
    (
        "date picker",
        |app| app.global::<WhenUi>().set_open(true),
        |app| app.global::<WhenUi>().get_open(),
    ),
    (
        "template made from a message",
        |app| app.global::<TemplateForm>().set_from_message(true),
        |app| app.global::<TemplateForm>().get_from_message(),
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

/// The move picker lies over the editor of a template made from a message, so
/// it closes first.
#[test]
fn back_closes_what_lies_over_a_template() {
    let (app, draw) = window(1320, 800, true);
    let template = app.global::<TemplateForm>();
    let picker = app.global::<MovePickerUi>();
    template.set_from_message(true);
    picker.set_open(true);
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert!(!picker.get_open() && template.get_from_message());
    assert!(app.invoke_navigate_back());
    draw();
    assert!(!template.get_from_message());
    app.hide().unwrap();
}

/// Whether the wheel scrolls the message list there, down and back up.
fn list_scrolls(app: &AppWindow, x: f32) -> bool {
    let turn = |delta_y| {
        app.window().dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(x, 400.0),
            delta_x: 0.0,
            delta_y,
        });
        // A change handler tells the list's place, which takes no frame.
        slint::platform::update_timers_and_animations();
        app.global::<TabsUi>().get_list_offset()
    };
    turn(-60.0) > turn(60.0)
}

/// The wheel stops at each of them, on the card and beside it, and so it does
/// at the composer and at a phone's folders (#1525).
#[test]
fn the_wheel_scrolls_nothing_behind_them() {
    let (app, draw) = window(1320, 800, true);
    let resize = |width, height| {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        settled(&draw)();
    };
    let entries: Vec<_> = (0..60)
        .map(|index| MailListEntry {
            email_index: index,
            email: EmailRow {
                id: index + 1,
                ..Default::default()
            },
            ..Default::default()
        })
        .collect();
    let emails: Vec<_> = entries.iter().map(|entry| entry.email.clone()).collect();
    app.set_emails(ModelRc::new(VecModel::from(emails)));
    app.set_mail_list_entries(ModelRc::new(VecModel::from(entries)));
    draw();

    // Both lie over the list, the second under a card.
    let scrolls = || [310.0, 650.0].map(|x| list_scrolls(&app, x));
    for (name, open, _) in DIALOGS {
        assert_eq!(scrolls(), [true, true], "with nothing over the list");
        open(&app);
        draw();
        assert_eq!(scrolls(), [false, false], "behind the {name}");
        assert!(app.invoke_navigate_back(), "the {name} was open");
        draw();
    }

    // The composer is wider, so the list shows beside it in a wide window.
    resize(1920, 800);
    assert_eq!(scrolls(), [true, true], "with nothing over the wide list");
    let composer = app.global::<ComposerUi>();
    composer.set_open(true);
    draw();
    assert_eq!(scrolls(), [false, false], "behind the composer");
    composer.set_open(false);

    resize(390, 844);
    assert!(list_scrolls(&app, 380.0), "a phone's list");
    app.invoke_swiped_from_edge();
    draw();
    assert!(!list_scrolls(&app, 380.0), "beside the folders");
    assert!(app.invoke_navigate_back(), "the folders were in front");
    app.hide().unwrap();
}

/// What hides a view: its name, the view and what opens and closes it. The
/// last leaves the band alone that moves a narrow window.
type Cover = (&'static str, &'static str, fn(&AppWindow, bool));

const COVERS: [Cover; 3] = [
    ("list of transfers", "files", |app, open| {
        app.global::<FilesUi>().set_transfers_open(open)
    }),
    ("OpenPGP message", "mail", |app, open| {
        app.global::<AccountMailPreferences>().set_reader_open(open)
    }),
    ("menu of a phone's files", "files", |app, open| {
        app.global::<FilesUi>().set_navigation_open(open)
    }),
];

/// The wheel stops at each of them too. Nothing takes it over an empty list.
#[test]
fn the_wheel_stops_at_what_hides_a_view() {
    let (app, draw) = window(390, 844, true);
    let draw = settled(draw);
    let taken = || {
        let turn = WindowEvent::PointerScrolled {
            position: LogicalPosition::new(380.0, 400.0),
            delta_x: 0.0,
            delta_y: -60.0,
        };
        app.window().dispatch_event_with_result(turn).unwrap()
            == WindowEventDispatchResult::Accepted
    };
    for (name, view, set_open) in COVERS {
        app.set_active_view(view.into());
        draw();
        assert!(!taken(), "without the {name}");
        set_open(&app, true);
        draw();
        assert!(taken(), "over the {name}");
        set_open(&app, false);
    }
    app.hide().unwrap();
}

/// A page over the band that moves a narrow window has that band at its top.
#[test]
fn a_page_over_a_view_still_moves_the_window() {
    let (app, draw) = window(390, 844, true);
    let draw = settled(draw);
    let chrome = app.global::<WindowChrome>();
    chrome.set_platform("linux".into());
    chrome.set_integrated(true);
    let gestures = Rc::new(Cell::new(0));
    let count = gestures.clone();
    chrome.on_title_bar_gesture(move |_, _, _| count.set(count.get() + 1));
    for (name, view, set_open) in &COVERS[..2] {
        app.set_active_view((*view).into());
        set_open(&app, true);
        draw();
        let position = LogicalPosition::new(130.0, 10.0);
        let button = PointerEventButton::Middle;
        let window = app.window();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!(gestures.take(), 1, "by the {name}");
        set_open(&app, false);
    }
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

    // Blocking has no dialog any more, so there is nothing to wait for.
    let block = app.global::<BlockSender>();
    block.set_stage("working".into());
    draw();
    assert!(!app.invoke_navigate_back());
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

    // One of accounts and mail goes on behind the mail, as Escape has it.
    let import = app.global::<AccountImport>();
    import.set_stage("importing".into());
    import.set_open(true);
    draw();
    assert!(app.invoke_navigate_back());
    assert!(!import.get_open() && import.get_in_background());
    import.set_in_background(false);
    import.set_stage("choose".into());
    draw();
    assert!(!app.invoke_navigate_back());
    app.hide().unwrap();
}

/// On a phone Back ends a selection before it leaves the list, as Android's
/// own apps do. A mouse's back button leaves a desktop's selection as it is.
#[test]
fn phone_back_ends_a_selection() {
    let (app, draw) = window(390, 844, true);
    let weak = app.as_weak();
    app.on_set_all_emails_checked(move |checked| {
        assert!(!checked);
        weak.unwrap().set_mail_selection_count(0);
    });
    app.set_mail_selection_count(2);
    draw();
    assert!(app.invoke_navigate_back());
    assert_eq!(app.get_mail_selection_count(), 0);
    draw();
    assert!(!app.invoke_navigate_back(), "and then lets the app go");

    // With a message open, a desktop's Back closes that first.
    app.set_has_selected(false);
    app.set_mail_selection_count(2);
    app.window().set_size(slint::PhysicalSize::new(1320, 800));
    draw();
    assert!(!app.invoke_navigate_back());
    assert_eq!(app.get_mail_selection_count(), 2);
    app.hide().unwrap();
}

/// An iPhone's swipe from the edge goes a page back, and brings in the folders
/// where there is none to go back from. What lies over a page stays.
#[test]
fn a_swipe_from_the_edge_goes_a_page_back() {
    let (app, draw) = window(390, 844, true);
    let swipe = || {
        app.invoke_swiped_from_edge();
        draw();
    };
    let back = || {
        let back = app.invoke_navigate_back();
        draw();
        back
    };

    app.set_active_view("contacts".into());
    app.invoke_show_contact_editor();
    draw();
    swipe();
    assert!(!back(), "the contact's page is gone");

    app.set_active_view("mail".into());
    draw();
    swipe();
    swipe();
    assert!(back(), "the folders are in front, and stay there");
    assert!(!back());

    let replies = app.global::<AutoReplies>();
    replies.set_question_open(true);
    draw();
    swipe();
    assert!(
        replies.get_question_open(),
        "a question waits for its answer"
    );
    assert!(back() && !back());

    // Beside the list, as on an iPad, there is nothing to bring in. Back would
    // close an open message there.
    app.set_has_selected(false);
    app.window().set_size(slint::PhysicalSize::new(1320, 800));
    draw();
    swipe();
    assert!(!back());
    app.hide().unwrap();
}

/// An event's details, and the question they ask, close too, the one in front
/// first. On a phone the details are a page, which a swipe from the edge
/// leaves as well.
#[test]
fn back_closes_an_events_question_before_its_details() {
    let (app, draw) = window(390, 844, true);
    let draw = settled(draw);
    let show_details = || {
        app.set_calendar_reveal_request(app.get_calendar_reveal_request() + 1);
        draw();
        assert!(app.get_dialog_open(), "the details show");
    };
    let back = || {
        let back = app.invoke_navigate_back();
        draw();
        back
    };
    app.set_active_view("calendar".into());
    app.set_calendar_reveal_event(CalendarEventRow {
        id: 7,
        title: "Planning".into(),
        source: "local".into(),
        deletable: true,
        ..Default::default()
    });
    draw();

    show_details();
    app.invoke_swiped_from_edge();
    draw();
    assert!(!app.get_dialog_open(), "a swipe leaves the details' page");

    show_details();
    press(&app, &draw, "Delete");
    app.invoke_swiped_from_edge();
    draw();
    assert!(
        shown(&app, "Delete event").is_some(),
        "the question waits for its answer"
    );
    assert!(back());
    assert!(shown(&app, "Delete event").is_none());
    assert!(app.get_dialog_open(), "the details are still there");
    assert!(back());
    assert!(!app.get_dialog_open());
    assert!(!back(), "nothing is left to go back to");

    app.window().set_size(slint::PhysicalSize::new(1320, 800));
    draw();
    show_details();
    assert!(app.invoke_system_back_requested());
    draw();
    assert!(
        !app.get_dialog_open(),
        "a window's close button closes them first"
    );
    app.hide().unwrap();
}

/// An event being written closes as it does on Escape, on a phone and beside
/// the calendar on a tablet. With changes it asks first, and Back then takes
/// the question away and leaves the event.
#[test]
fn back_closes_an_event_being_written() {
    let (app, draw) = window(390, 844, true);
    let draw = settled(draw);
    let weak = app.as_weak();
    app.global::<CalendarEditorForm>()
        .on_unchanged(move || weak.unwrap().get_calendar_event_title().is_empty());
    let back = || {
        let back = app.invoke_navigate_back();
        draw();
        back
    };
    let question = || shown(&app, "Discard event changes?").is_some();
    app.set_active_view("calendar".into());
    for (width, height) in [(390, 844), (1320, 800)] {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.set_calendar_event_title("".into());
        app.set_calendar_editor_open(true);
        draw();
        assert!(back());
        assert!(!app.get_calendar_editor_open(), "{width} px wide");

        app.set_calendar_event_title("Lunch".into());
        app.set_calendar_editor_open(true);
        draw();
        assert!(back());
        assert!(question());
        assert!(back());
        assert!(!question());
        assert!(app.get_calendar_editor_open());
        app.set_calendar_editor_open(false);
        draw();
        assert!(!back(), "nothing is left to go back to");
    }
    app.hide().unwrap();
}

/// So do the two dialogs that an open message has of its own.
#[test]
fn back_closes_a_messages_own_dialogs() {
    let (app, draw) = window(1320, 800, true);
    let draw = settled(draw);
    let reader = app.global::<ReaderUi>();
    let close_first = [
        AppWindow::invoke_navigate_back,
        AppWindow::invoke_system_back_requested,
    ];
    for close in close_first {
        reader.set_rendering_info_open(true);
        draw();
        assert!(app.get_dialog_open());
        assert!(close(&app));
        draw();
        assert!(!reader.get_rendering_info_open());

        press(&app, &draw, "Manage labels");
        press(&app, &draw, "Create label…");
        assert!(app.get_dialog_open(), "the label's name and color show");
        assert!(close(&app));
        draw();
        assert!(!app.get_dialog_open());
    }

    // The list of labels goes with its message too.
    press(&app, &draw, "Manage labels");
    assert!(shown(&app, "Create label…").is_some());
    app.global::<EmailReader>().set_message_id(7);
    draw();
    assert!(shown(&app, "Create label…").is_none());
    app.hide().unwrap();
}

/// On a phone the labels are a page over the message too. Back and Escape leave
/// what is over the message, and the message only after that.
#[test]
fn back_and_escape_leave_a_phones_labels_before_the_message() {
    let (app, draw) = window(390, 844, true);
    let draw = settled(draw);
    let email = EmailRow {
        sender: "Ann".into(),
        subject: "Lunch".into(),
        ..Default::default()
    };
    // Mail of one account, whose name no row tells.
    app.set_mail_spans_accounts(false);
    app.set_mail_list_entries(ModelRc::new(VecModel::from(vec![MailListEntry {
        email: email.clone(),
        ..Default::default()
    }])));
    app.set_emails(ModelRc::new(VecModel::from(vec![email])));
    draw();
    let open = |labels: &[&str]| {
        for label in labels {
            press(&app, &draw, label);
        }
        assert!(app.get_dialog_open(), "{labels:?} opens it");
    };
    let message_shows = || app.get_mail_compact_page() == "message";
    press(&app, &draw, "Ann, Lunch");
    assert!(message_shows());
    for steps in [&["Manage labels"][..], &["Manage labels", "Create label…"]] {
        for leave in [
            |app: &AppWindow| assert!(app.invoke_navigate_back()),
            |app: &AppWindow| key(app, Key::Escape),
        ] {
            open(steps);
            leave(&app);
            draw();
            assert!(!app.get_dialog_open(), "{steps:?}");
            assert!(message_shows(), "{steps:?}");
        }
        // Another message, as one that a notification opens, has labels of its own.
        open(steps);
        let reader = app.global::<EmailReader>();
        reader.set_message_id(reader.get_message_id() + 1);
        draw();
        assert!(!app.get_dialog_open(), "{steps:?}");
        assert!(message_shows(), "{steps:?}");
    }
    // The message has the focus again, and hears its keys.
    key(&app, Key::Escape);
    draw();
    assert!(!message_shows());
    app.hide().unwrap();
}

/// A new label's name has the cursor, and Return makes the label.
#[test]
fn return_makes_the_label_being_named() {
    let (app, draw) = window(1320, 800, true);
    let draw = settled(draw);
    let made = Rc::new(RefCell::new(Vec::new()));
    let names = made.clone();
    app.on_save_mail_label(move |id, _, name, _, _, _| names.borrow_mut().push((id, name)));
    press(&app, &draw, "Manage labels");
    press(&app, &draw, "Create label…");
    key(&app, Key::Return);
    draw();
    assert!(app.get_dialog_open(), "a label needs a name");
    for letter in ["T", "r", "i", "p", "s"] {
        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: letter.into(),
        });
    }
    key(&app, Key::Return);
    draw();
    assert_eq!(*made.borrow(), [(-1, "Trips".into())]);
    assert!(!app.get_dialog_open());
    app.hide().unwrap();
}

/// The app asks before a contact is deleted, and Back answers no and leaves
/// its page open.
#[test]
fn a_contact_is_deleted_only_after_a_yes() {
    const QUESTION: &str = "Delete this contact?";
    let (app, draw) = window(390, 844, true);
    let deleted = Rc::new(Cell::new(0));
    let id = deleted.clone();
    app.on_delete_contact(move |contact| id.set(contact));
    app.set_active_view("contacts".into());
    app.set_contact_has_selection(true);
    app.set_contact_id(3);
    app.invoke_show_contact_editor();
    draw();
    press(&app, &draw, "Delete contact");
    draw();
    assert!(shown(&app, QUESTION).is_some());
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, QUESTION).is_none());
    assert!(shown(&app, "Delete contact").is_some(), "its page is open");
    assert_eq!(deleted.get(), 0);

    press(&app, &draw, "Delete contact");
    draw();
    press(&app, &draw, "Delete");
    assert_eq!(deleted.get(), 3);
    assert!(shown(&app, QUESTION).is_none());
    app.hide().unwrap();
}

/// Settings asks before a signature is deleted, and names it.
#[test]
fn a_signature_is_deleted_only_after_a_yes() {
    const QUESTION: &str = "Delete signature?";
    // Tall enough for the whole page.
    let (app, draw) = window(390, 2000, true);
    let draw = settled(draw);
    let deleted = Rc::new(Cell::new(0));
    let preferences = app.global::<AccountMailPreferences>();
    let count = deleted.clone();
    preferences.on_delete_signature(move || count.set(count.get() + 1));
    preferences.set_signature_names(ModelRc::new(VecModel::from(vec![
        "Private".into(),
        "Work".into(),
    ])));
    preferences.set_editing_index(1);
    preferences.set_editing_id("work".into());
    app.set_settings_tab("Accounts".into());
    app.invoke_open_settings();
    app.set_settings_open_account(1);
    preferences.set_account_id(1);
    draw();
    press(&app, &draw, "Signatures");

    press(&app, &draw, "Delete");
    draw();
    assert!(shown(&app, QUESTION).is_some());
    let text =
        "“Work” will be deleted from this account. Messages you have already written keep it.";
    assert!(shown(&app, text).is_some(), "it names the signature");
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, QUESTION).is_none(), "Back answers no");
    assert!(shown(&app, "Edit signature").is_some(), "its page is open");
    assert_eq!(deleted.get(), 0);

    press(&app, &draw, "Delete");
    draw();
    // Cancel has the focus first, and Delete is after it.
    key(&app, Key::Tab);
    draw();
    key(&app, Key::Return);
    draw();
    assert_eq!(deleted.get(), 1);
    assert!(shown(&app, QUESTION).is_none());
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

/// The shown element whose accessible label is exactly `label`, in an open menu
/// before the window under it.
fn shown(app: &AppWindow, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    let mut roots: Vec<_> = inner
        .active_popups()
        .iter()
        .map(|popup| popup.component.clone())
        .collect();
    roots.push(inner.component());
    roots.into_iter().find_map(|root| {
        ItemRc::new_root(root).visit_descendants(|item| {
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
    })
}

/// Presses the shown button with that label, as a screen reader does.
fn press(app: &AppWindow, draw: &impl Fn(), label: &str) {
    shown(app, label)
        .unwrap_or_else(|| panic!("nothing shown is called {label:?}"))
        .accessible_action(&AccessibilityAction::Default);
    draw();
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
    press(&app, &draw, "Sync with another device");
    press(&app, &draw, "Enter code");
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
