//! Back closes what is open over Settings, a form, a picker, a question or a
//! Sync dialog, one at a time as Escape closes it, and leaves Settings only
//! once nothing is (#965). Until then the wheel scrolls nothing behind it, as a
//! click does nothing there (#1525).

use flectar_mail::{
    AccountMailPreferences, AccountRow, AddressBooksUi, AppWindow, CalendarConnectionRow,
    CalendarsUi, MailRules, MotionSettings, RemoteImageEntry, RemoteImages, SharedMailboxes,
    Shortcuts, SyncUi,
};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The app's window at `width` by `height` on Settings, opened over the mail
/// of one account, and a function that draws a frame of it: a frame shows
/// what has just opened and runs what a press of Back set off.
fn settings(width: u32, height: u32) -> (AppWindow, impl Fn()) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window()
        .set_size(slint::PhysicalSize::new(width, height));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        ..Default::default()
    }])));
    app.set_active_view("mail".into());
    // The rule editor closes through its controller in Rust.
    let weak = app.as_weak();
    app.global::<MailRules>().on_close(move || {
        weak.unwrap().global::<MailRules>().set_editing(false);
    });
    app.invoke_open_settings();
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
    assert_eq!(app.get_active_view(), "settings");
    (app, draw)
}

/// What opens over Settings: its name, what opens it and whether it is open.
type Overlay = (&'static str, fn(&AppWindow), fn(&AppWindow) -> bool);

const OVERLAYS: [Overlay; 11] = [
    (
        "account form",
        |app| app.set_account_form_open(true),
        |app| app.get_account_form_open(),
    ),
    (
        "calendar form",
        |app| app.set_caldav_account_id(1),
        |app| app.get_caldav_account_id() > 0,
    ),
    (
        "contacts form",
        |app| app.set_carddav_account_id(1),
        |app| app.get_carddav_account_id() > 0,
    ),
    (
        "Sign-in settings",
        |app| app.set_oauth_setup_open(true),
        |app| app.get_oauth_setup_open(),
    ),
    (
        "rule editor",
        |app| app.global::<MailRules>().set_editing(true),
        |app| app.global::<MailRules>().get_editing(),
    ),
    (
        "sender picker",
        |app| {
            app.global::<AccountMailPreferences>()
                .set_default_sender_picker_open(true)
        },
        |app| {
            app.global::<AccountMailPreferences>()
                .get_default_sender_picker_open()
        },
    ),
    (
        "shared mailbox form",
        |app| app.global::<SharedMailboxes>().set_account_id(1),
        |app| app.global::<SharedMailboxes>().get_account_id() >= 0,
    ),
    (
        "join dialog",
        |app| app.global::<SyncUi>().set_dialog("join".into()),
        |app| !app.global::<SyncUi>().get_dialog().is_empty(),
    ),
    (
        "invite dialog",
        |app| app.global::<SyncUi>().set_dialog("invite".into()),
        |app| !app.global::<SyncUi>().get_dialog().is_empty(),
    ),
    (
        "redeem dialog",
        |app| app.global::<SyncUi>().set_dialog("redeem".into()),
        |app| !app.global::<SyncUi>().get_dialog().is_empty(),
    ),
    (
        "recovery code",
        |app| {
            let words = vec![SharedString::from("acorn"); 24];
            app.global::<SyncUi>()
                .set_recovery_words(ModelRc::new(VecModel::from(words)));
        },
        |app| app.global::<SyncUi>().get_recovery_words().row_count() > 0,
    ),
];

/// The shown element whose accessible label is exactly `label`.
fn shown(app: &AppWindow, label: &str) -> Option<ItemRc> {
    find(app, label, true)
}

/// The element whose accessible label is exactly `label`, shown or scrolled
/// out of view.
fn labelled(app: &AppWindow, label: &str) -> Option<ItemRc> {
    find(app, label, false)
}

fn find(app: &AppWindow, label: &str, shown_only: bool) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if (!shown_only || item.is_visible())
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

/// The shown element whose accessible label starts with `start`, for a row
/// that ends with the keys it has.
fn shown_starting(app: &AppWindow, start: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .is_some_and(|label| label.starts_with(start))
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// On a phone each of them closes on Back, one after another, and Settings
/// stays open behind it. With none left, Back leaves Settings.
#[test]
fn phone_back_closes_each_form_and_dialog_over_settings() {
    let (app, draw) = settings(390, 844);
    for (name, open, is_open) in OVERLAYS {
        open(&app);
        draw();
        assert!(is_open(&app), "the {name} stays open until Back");
        assert!(app.invoke_navigate_back(), "Back is taken by the {name}");
        draw();
        assert!(!is_open(&app), "Back closes the {name}");
        assert_eq!(
            app.get_active_view(),
            "settings",
            "Settings stays open behind the {name}"
        );
    }
    assert!(app.invoke_navigate_back(), "Back leaves Settings");
    draw();
    assert_eq!(app.get_active_view(), "mail");
    app.hide().unwrap();
}

/// Whether the wheel scrolls Settings' page there, down and back up.
fn page_scrolls(app: &AppWindow, x: f32) -> bool {
    let turn = |delta_y| {
        app.window().dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(x, 400.0),
            delta_x: 0.0,
            delta_y,
        });
        let tab = labelled(app, "Composing").expect("General has a tab for writing mail");
        tab.map_to_window(tab.geometry().origin).y
    };
    turn(-60.0) < turn(60.0)
}

/// The wheel stops at each of them, on the card and beside it (#1525).
#[test]
fn the_wheel_scrolls_nothing_behind_a_form_or_a_dialog() {
    let (app, draw) = settings(1320, 800);
    // Both lie over the page, the first under a card.
    let scrolls = || [688.0, 1200.0].map(|x| page_scrolls(&app, x));
    for (name, open, _) in OVERLAYS {
        assert_eq!(scrolls(), [true, true], "with nothing over the page");
        open(&app);
        draw();
        assert_eq!(scrolls(), [false, false], "behind the {name}");
        assert!(app.invoke_navigate_back());
        draw();
        assert_eq!(app.get_active_view(), "settings", "the {name} was open");
    }
    app.hide().unwrap();
}

/// Beside the menu of a phone's sections it stops too.
#[test]
fn the_wheel_scrolls_nothing_beside_the_sections_menu() {
    let (app, draw) = settings(390, 844);
    assert!(page_scrolls(&app, 380.0));
    shown(&app, "Settings sections")
        .expect("a phone opens the sections from a menu")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(!page_scrolls(&app, 380.0));
    app.hide().unwrap();
}

/// A question over Settings closes on Back without its answer, and Back
/// leaves Settings next.
#[test]
fn back_closes_a_question_over_settings() {
    // Tall enough for the whole of Storage, so its last button is in view.
    let (app, draw) = settings(390, 3200);
    let deleted = Rc::new(Cell::new(false));
    let flag = deleted.clone();
    app.on_delete_all_data(move || flag.set(true));
    app.set_settings_tab("Data".into());
    draw();
    shown(&app, "Delete everything")
        .expect("Storage offers to delete everything")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(
        shown(&app, "Delete all local data?").is_some(),
        "the question opens"
    );
    assert!(app.invoke_navigate_back());
    draw();
    assert!(
        shown(&app, "Delete all local data?").is_none(),
        "Back closes the question"
    );
    assert!(!deleted.get(), "without deleting anything");
    assert_eq!(app.get_active_view(), "settings");
    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(app.get_active_view(), "mail");
    app.hide().unwrap();
}

/// The shortcut editor closes on Back as on Escape, a key it waits for
/// first, and the question before every shortcut goes back closes without
/// its answer. Settings stays open behind them.
#[test]
fn back_closes_the_shortcut_editor_and_the_reset_question() {
    // Tall enough for the whole of Shortcuts, so its last button is in view.
    let (app, draw) = settings(390, 4000);
    let reset = Rc::new(Cell::new(false));
    let flag = reset.clone();
    let shortcuts = app.global::<Shortcuts>();
    shortcuts.on_reset_all(move || flag.set(true));
    shortcuts.set_any_changed(true);
    app.set_settings_tab("Shortcuts".into());
    draw();

    shown_starting(&app, "Reply, ")
        .expect("Shortcuts lists Reply")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(
        shown(&app, "Shortcut for Reply").is_some(),
        "the editor opens"
    );
    shown(&app, "Add a shortcut")
        .expect("the editor adds a key")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(
        shown(&app, "Press the keys for Reply").is_some(),
        "it waits for a key"
    );
    assert!(app.invoke_navigate_back());
    draw();
    assert!(
        shown(&app, "Press the keys for Reply").is_none(),
        "Back stops the wait"
    );
    assert!(
        shown(&app, "Shortcut for Reply").is_some(),
        "and keeps the editor"
    );
    assert!(app.invoke_navigate_back());
    draw();
    assert!(
        shown(&app, "Shortcut for Reply").is_none(),
        "Back closes the editor"
    );
    assert_eq!(app.get_active_view(), "settings");

    shown(&app, "Reset all shortcuts…")
        .expect("Shortcuts offers to reset every key")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(
        shown(&app, "Reset all shortcuts?").is_some(),
        "the question opens"
    );
    assert!(app.invoke_navigate_back());
    draw();
    assert!(
        shown(&app, "Reset all shortcuts?").is_none(),
        "Back closes the question"
    );
    assert!(!reset.get(), "without resetting anything");
    assert_eq!(app.get_active_view(), "settings");
    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(app.get_active_view(), "mail");
    app.hide().unwrap();
}

/// On a phone the menu of Settings' sections closes on Back before Settings.
#[test]
fn back_closes_the_sections_menu_first() {
    let (app, draw) = settings(390, 844);
    assert!(shown(&app, "Network").is_none(), "the menu starts closed");
    shown(&app, "Settings sections")
        .expect("a phone opens the sections from a menu")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(shown(&app, "Network").is_some(), "the menu opens");
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, "Network").is_none(), "Back closes the menu");
    assert_eq!(app.get_active_view(), "settings");
    app.hide().unwrap();
}

/// Allowed senders read from a file wait for their review in the page itself,
/// so a form or the sections menu over it closes on Back first, and the
/// review next, without adding anyone.
#[test]
fn back_closes_what_covers_an_import_review_before_the_review() {
    let (app, draw) = settings(390, 844);
    let added = Rc::new(Cell::new(None));
    let answer = added.clone();
    let weak = app.as_weak();
    let images = app.global::<RemoteImages>();
    images.on_finish_import(move |confirmed| {
        answer.set(Some(confirmed));
        let app = weak.unwrap();
        app.global::<RemoteImages>().set_preview(ModelRc::default());
    });
    images.set_preview(ModelRc::new(VecModel::from(vec![RemoteImageEntry {
        key: "shop.example".into(),
        domain: true,
        ..Default::default()
    }])));
    draw();

    let shared = app.global::<SharedMailboxes>();
    shared.set_account_id(1);
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shared.get_account_id() < 0, "Back closes the form");
    assert_eq!(added.get(), None, "and keeps the review");

    shown(&app, "Settings sections")
        .expect("a phone opens the sections from a menu")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, "Network").is_none(), "Back closes the menu");
    assert_eq!(added.get(), None, "and keeps the review");

    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(added.get(), Some(false), "Back closes the review next");
    assert_eq!(app.get_active_view(), "settings");
    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(app.get_active_view(), "mail");
    app.hide().unwrap();
}

/// A JMAP account's address books close on Back as on Escape. A name asked
/// over them goes first, once it is no longer being saved.
#[test]
fn back_closes_the_address_books_and_a_name_asked_over_them() {
    let (app, draw) = settings(390, 844);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        jmap_contacts: true,
        jmap_contacts_enabled: true,
        ..Default::default()
    }])));
    app.set_settings_tab("Accounts".into());
    draw();
    labelled(&app, "Address books")
        .expect("a JMAP account offers its address books")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    let list = "Address books of person@example.com";
    assert!(shown(&app, list).is_some(), "the address books open");

    let books = app.global::<AddressBooksUi>();
    books.set_step("create".into());
    books.set_busy(true);
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert_eq!(books.get_step(), "create", "a name being saved stays");
    books.set_busy(false);
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert!(books.get_step().is_empty(), "Back leaves the name first");
    assert!(shown(&app, list).is_some(), "and keeps the address books");
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, list).is_none(), "Back closes them next");
    assert_eq!(app.get_active_view(), "settings");
    app.hide().unwrap();
}

/// Deleting an address book asks first. A server that refuses has it ask
/// again with the reason, also for the same reason twice and for one that
/// comes at once. Back leaves the question first.
#[test]
fn a_refused_deletion_asks_again_and_back_leaves_the_question_first() {
    let (app, draw) = settings(390, 844);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        jmap_contacts: true,
        jmap_contacts_enabled: true,
        ..Default::default()
    }])));
    app.set_settings_tab("Accounts".into());
    draw();
    labelled(&app, "Address books")
        .expect("a JMAP account offers its address books")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    let list = "Address books of person@example.com";
    let question = "Delete address book?";
    let refused = "The server is busy.";

    let books = app.global::<AddressBooksUi>();
    let at_once = Rc::new(Cell::new(false));
    let sent = Rc::new(Cell::new(0));
    let (weak, answers, count) = (app.as_weak(), Rc::clone(&at_once), Rc::clone(&sent));
    books.on_submit_step(move |_, _| {
        count.set(count.get() + 1);
        // As the app does it (src/address_books.rs).
        let app = weak.unwrap();
        let books = app.global::<AddressBooksUi>();
        books.set_step_error(SharedString::default());
        if answers.get() {
            books.set_step_error(refused.into());
        }
    });
    books.set_step_name("Customers".into());
    books.set_step("delete".into());
    draw();
    assert!(shown(&app, question).is_some(), "it asks first");
    assert!(shown(&app, refused).is_none());

    let delete = |app: &AppWindow| {
        shown(app, "Delete")
            .expect("the question offers Delete")
            .accessible_action(&AccessibilityAction::Default);
    };
    for times in 1..=2 {
        delete(&app);
        draw();
        assert_eq!(sent.get(), times);
        assert!(shown(&app, question).is_none(), "it goes with the answer");
        books.set_step_error(refused.into());
        draw();
        assert!(shown(&app, question).is_some(), "a refusal asks again");
        assert!(shown(&app, refused).is_some(), "and says why");
    }
    at_once.set(true);
    delete(&app);
    draw();
    assert_eq!(sent.get(), 3);
    assert!(
        shown(&app, question).is_some(),
        "so does one that comes at once"
    );

    assert!(app.invoke_navigate_back());
    draw();
    assert!(
        books.get_step().is_empty(),
        "Back leaves the question first"
    );
    assert!(shown(&app, question).is_none());
    assert!(shown(&app, list).is_some(), "and keeps the address books");
    assert_eq!(sent.get(), 3, "without deleting anything");
    app.hide().unwrap();
}

/// A JMAP account's calendars close on Back as on Escape. A step over them,
/// such as a name or a color, goes first, once it is no longer being saved.
#[test]
fn back_closes_the_calendars_and_a_step_over_them() {
    let (app, draw) = settings(390, 844);
    let jmap = CalendarConnectionRow {
        id: 1,
        kind: "jmap".into(),
        calendar_count: 2,
        enabled: true,
        ..Default::default()
    };
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        calendar_connections: ModelRc::new(VecModel::from(vec![jmap])),
        ..Default::default()
    }])));
    app.set_settings_tab("Accounts".into());
    draw();
    // The button, not the heading of the account's calendars.
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.accessible_role() == AccessibleRole::Button
                && label.as_deref() == Some("Calendars")
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .expect("a JMAP account offers its calendars")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    let list = "Calendars of person@example.com";
    assert!(shown(&app, list).is_some(), "the calendars open");

    let calendars = app.global::<CalendarsUi>();
    for step in ["create", "color"] {
        calendars.set_step(step.into());
        calendars.set_busy(true);
        draw();
        assert!(app.invoke_navigate_back());
        draw();
        assert_eq!(calendars.get_step(), step, "a {step} being saved stays");
        calendars.set_busy(false);
        draw();
        assert!(app.invoke_navigate_back());
        draw();
        assert!(
            calendars.get_step().is_empty(),
            "Back leaves the {step} first"
        );
        assert!(shown(&app, list).is_some(), "and keeps the calendars");
    }
    assert!(app.invoke_navigate_back());
    draw();
    assert!(shown(&app, list).is_none(), "Back closes them next");
    assert_eq!(app.get_active_view(), "settings");
    app.hide().unwrap();
}

/// On a desktop the window's close button closes a form over Settings before
/// it closes the window, and a mouse's back button closes the form before it
/// leaves Settings.
#[test]
fn desktop_close_button_and_mouse_back_close_a_form_first() {
    let (app, draw) = settings(1320, 800);
    app.set_account_form_open(true);
    draw();
    assert!(
        app.invoke_system_back_requested(),
        "the close button is taken by the form"
    );
    draw();
    assert!(!app.get_account_form_open(), "the close button closes it");
    assert_eq!(app.get_active_view(), "settings");
    assert!(
        !app.invoke_system_back_requested(),
        "with nothing over Settings the close button closes the window"
    );

    app.set_account_form_open(true);
    draw();
    assert!(
        app.invoke_navigate_back(),
        "a mouse's back button is taken by the form"
    );
    draw();
    assert!(
        !app.get_account_form_open(),
        "a mouse's back button closes it"
    );
    assert_eq!(app.get_active_view(), "settings");
    assert!(app.invoke_navigate_back(), "and then leaves Settings");
    draw();
    assert_eq!(app.get_active_view(), "mail");
    app.hide().unwrap();
}

/// Sign-in settings saving keys stays open, as it does for Escape, and Back
/// goes no further than it.
#[test]
fn back_waits_for_sign_in_settings_to_save() {
    let (app, draw) = settings(390, 844);
    app.set_oauth_setup_open(true);
    app.set_oauth_settings_saving(true);
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert!(app.get_oauth_setup_open(), "keys being saved keep it open");
    assert_eq!(app.get_active_view(), "settings");
    app.set_oauth_settings_saving(false);
    draw();
    assert!(app.invoke_navigate_back());
    draw();
    assert!(!app.get_oauth_setup_open(), "saved, it closes on Back");
    assert_eq!(app.get_active_view(), "settings");
    app.hide().unwrap();
}

/// Leaving Settings closes Sign-in settings with the other forms, so it
/// doesn't show again the next time Settings opens.
#[test]
fn leaving_settings_closes_sign_in_settings() {
    let (app, draw) = settings(1320, 800);
    app.set_oauth_setup_open(true);
    draw();
    app.invoke_close_settings();
    draw();
    assert!(!app.get_oauth_setup_open());
    app.invoke_open_settings();
    draw();
    assert!(!app.get_oauth_setup_open(), "Settings opens without it");
    app.hide().unwrap();
}

/// What stays open over Settings once it is left doesn't hold Back on the
/// screen it returns to, as the page it was open over is gone.
#[test]
fn back_on_another_screen_ignores_what_settings_left_open() {
    let (app, draw) = settings(390, 844);
    app.global::<MailRules>().set_editing(true);
    draw();
    app.invoke_close_settings();
    draw();
    assert_eq!(app.get_active_view(), "mail");
    assert!(!app.invoke_navigate_back(), "the mail list lets the app go");
    app.hide().unwrap();
}
