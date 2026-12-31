//! Settings is a screen of its own, like Mail or Calendar: it replaces the
//! screen it is opened from, which takes no input while Settings shows, and
//! closing Settings shows that screen again.

use flectar_mail::{
    AccountRow, AgentAccess, Ai, AppWindow, CalendarDescription, CalendarEditorCalendars,
    CalendarEditorForm, CalendarEditorTarget, CalendarSubscriptionRow, CalendarSubscriptions,
    ComposerUi, EmailRow, InstalledFonts, LocalizedMessage, MailDragApi, MailListEntry,
    MailListNavigation, MailNavigationTarget, MotionSettings, ScreenSharing, SearchChoice,
    SidebarRow, SidebarRowKind, SidebarViewsUi, SwipeSettings, SystemNotifications, TabRow, TabsUi,
    UiDirection,
};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

// The production resolver the list's keys find their row with.
#[path = "../src/mail_navigation.rs"]
mod mail_navigation;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Shows the window as a frame, which also creates the list rows in view.
fn show(window: &Rc<MinimalSoftwareWindow>, app: &AppWindow) -> impl Fn() {
    app.show().unwrap();
    let (window, size) = (window.clone(), app.window().size());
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
    draw
}

/// The first element whose accessible label starts with `label`.
fn find(app: &AppWindow, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            // From right to left marks keep a value apart from the words
            // around it.
            .map(|text| text.replace(['\u{200f}', '\u{2068}', '\u{2069}'], ""))
            .is_some_and(|text| text.starts_with(label))
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

fn labelled(app: &AppWindow, label: &str) -> ItemRc {
    find(app, label).unwrap_or_else(|| panic!("no element labelled {label:?}"))
}

/// The shown product rail button named `label`.
fn rail(app: &AppWindow, label: &str) -> ItemRc {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.is_visible()
                && item.accessible_role() == AccessibleRole::Button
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
        .unwrap_or_else(|| panic!("no rail button {label:?}"))
}

/// The select showing `value`, if one does.
fn select_showing(app: &AppWindow, value: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::Combobox
            && item
                .accessible_string_property(AccessibleStringProperty::Value)
                .as_deref()
                == Some(value)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The shown switch labelled `label`.
fn switch(app: &AppWindow, label: &str) -> ItemRc {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::Switch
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
        .unwrap_or_else(|| panic!("no switch {label:?}"))
}

fn checked(item: &ItemRc) -> bool {
    item.accessible_string_property(AccessibleStringProperty::Checked)
        .as_deref()
        == Some("true")
}

fn centre(item: &ItemRc) -> LogicalPosition {
    let geometry = item.geometry();
    let origin = item.map_to_window(geometry.origin);
    LogicalPosition::new(
        origin.x + geometry.width() / 2.0,
        origin.y + geometry.height() / 2.0,
    )
}

fn click(app: &AppWindow, position: LogicalPosition) {
    let window = app.window();
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

fn drag(app: &AppWindow, from: LogicalPosition, by: f32) {
    drag_to(app, from, LogicalPosition::new(from.x + by, from.y));
}

fn drag_to(app: &AppWindow, from: LogicalPosition, to: LogicalPosition) {
    let window = app.window();
    window.dispatch_event(WindowEvent::PointerMoved { position: from });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button: PointerEventButton::Left,
    });
    // Mail that is dragged comes along once the pointer has moved a little.
    for position in [LogicalPosition::new((from.x + to.x) / 2.0, from.y), to] {
        window.dispatch_event(WindowEvent::PointerMoved { position });
        slint::platform::update_timers_and_animations();
    }
    window.dispatch_event(WindowEvent::PointerReleased {
        position: to,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerExited);
}

fn key(app: &AppWindow, key: impl Into<slint::SharedString>) {
    let text = key.into();
    app.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    app.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

/// Turns the interface around, as the app does (src/direction.rs).
fn turn(app: &AppWindow, right_to_left: bool) {
    i_slint_core::mirroring::set_right_to_left(right_to_left);
    app.global::<UiDirection>().set_right_to_left(right_to_left);
}

fn account() -> ModelRc<AccountRow> {
    ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        ..Default::default()
    }]))
}

fn email(id: i32, sender: &str, subject: &str) -> EmailRow {
    EmailRow {
        id,
        account_id: 1,
        sender: sender.into(),
        subject: subject.into(),
        ..Default::default()
    }
}

/// A window with one account and two messages, at `width` by `height`.
fn window(width: u32, height: u32) -> (AppWindow, Rc<MinimalSoftwareWindow>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    flectar_mail::form_focus::connect(&app);
    app.global::<MotionSettings>().set_enabled(false);
    app.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    app.window()
        .set_size(slint::PhysicalSize::new(width, height));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    app.set_connected_accounts(account());
    let emails = vec![
        email(1, "First sender", "First message"),
        email(2, "Second sender", "Second message"),
    ];
    let entries = emails
        .iter()
        .enumerate()
        .map(|(index, email)| MailListEntry {
            email_index: index as i32,
            email: email.clone(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    app.set_emails(ModelRc::new(VecModel::from(emails)));
    app.set_mail_list_entries(ModelRc::new(VecModel::from(entries)));
    app.set_active_view("mail".into());
    (app, window)
}

#[test]
fn settings_replaces_the_screen_it_opens_from() {
    let (app, window) = window(1320, 800);
    let draw = show(&window, &app);
    let acted = Rc::new(RefCell::new(Vec::<(i32, String)>::new()));
    let log = acted.clone();
    app.on_message_action_for_email(move |id, action| {
        log.borrow_mut().push((id, action.to_string()));
    });
    let take = || std::mem::take(&mut *acted.borrow_mut());

    // Opening a row gives the list the keyboard, and Delete trashes the row.
    labelled(&app, "First sender, First message").accessible_action(&AccessibilityAction::Default);
    key(&app, Key::Delete);
    assert_eq!(take(), [(1, "trash".to_owned())]);
    let divider = labelled(&app, "Message list width");
    let divider_at = centre(&divider);
    let geometry = divider.geometry();
    let top = divider.map_to_window(geometry.origin).y;
    let width = app.get_workspace_list_pane_width();

    // The rail's Settings opens it with the list focused. Mail is gone, not
    // drawn over: none of it is left to take keys, clicks or a screen
    // reader's attention.
    click(&app, centre(&rail(&app, "Settings")));
    draw();
    assert_eq!(app.get_active_view(), "settings");
    assert_eq!(app.get_settings_return_view(), "mail");
    assert!(checked(&rail(&app, "Settings")));
    assert!(!checked(&rail(&app, "Mail")));
    assert!(find(&app, "Message list width").is_none());
    assert!(find(&app, "First sender, First message").is_none());
    for shortcut in [
        Key::Delete.into(),
        slint::SharedString::from("a"),
        "j".into(),
    ] {
        key(&app, shortcut);
    }
    assert!(take().is_empty(), "Settings passed keys to mail");
    let mut y = top + 4.0;
    while y < top + geometry.height() {
        drag(&app, LogicalPosition::new(divider_at.x, y), 60.0);
        assert_eq!(
            app.get_workspace_list_pane_width(),
            width,
            "a divider under Settings moved at y = {y}"
        );
        y += 8.0;
    }
    assert!(take().is_empty(), "Settings passed clicks to mail");

    // The rail's Settings again goes back to mail, which takes input again.
    click(&app, centre(&rail(&app, "Settings")));
    draw();
    assert_eq!(app.get_active_view(), "mail");
    assert!(checked(&rail(&app, "Mail")));
    drag(&app, centre(&labelled(&app, "Message list width")), 60.0);
    assert!(app.get_workspace_list_pane_width() > width);

    // Settings opened from the calendar goes back to the calendar, and
    // another rail button leaves Settings for its own screen.
    app.set_active_view("calendar".into());
    app.invoke_open_settings();
    app.invoke_close_settings();
    assert_eq!(app.get_active_view(), "calendar");
    app.invoke_open_settings();
    draw();
    click(&app, centre(&rail(&app, "Contacts")));
    assert_eq!(app.get_active_view(), "contacts");
    app.hide().unwrap();
}

/// The divider follows the pointer and the arrow keys from either side.
#[test]
fn the_message_list_is_resized_from_either_side() {
    let (app, window) = window(1320, 800);
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = saved.clone();
    app.on_save_workspace_list_pane_width(move |width| log.borrow_mut().push(width));
    let draw = show(&window, &app);
    let divider = labelled(&app, "Message list width");
    let start = centre(&divider).x;
    let resize = |away: f32, wider: Key, narrower: Key| {
        drag(&app, centre(&divider), away);
        for arrow in [wider, wider, narrower, Key::Home] {
            key(&app, arrow);
        }
        draw();
        saved.take()
    };
    let widths = resize(80.0, Key::RightArrow, Key::LeftArrow);
    let [dragged, once, twice, back, least] = widths[..] else {
        panic!("not every change was saved: {widths:?}");
    };
    assert!(least < dragged && dragged < once && once < twice && back == once);
    assert_eq!(centre(&divider).x, start);

    turn(&app, true);
    draw();
    assert_eq!(centre(&divider).x, 1320.0 - start);
    assert_eq!(resize(-80.0, Key::LeftArrow, Key::RightArrow), widths);
    app.hide().unwrap();
}

/// Mail can be dropped on a folder on either side, which a phone shows in a
/// drawer. A press beside the drawer closes it.
#[test]
fn folders_are_reached_on_either_side() {
    let (app, window) = window(1320, 800);
    app.set_selected_scope("Unified Starred".into());
    app.set_sidebar_rows(ModelRc::new(VecModel::from(vec![SidebarRow {
        kind: SidebarRowKind::UnifiedInbox,
        show_row: true,
        ..Default::default()
    }])));
    let api = app.global::<MailDragApi>();
    api.on_make_transfer(|id, _| {
        let mut data = slint::DataTransfer::default();
        data.set_user_data(Rc::new(id));
        data
    });
    api.on_can_drop_on_mailbox(|_, scope, _, _| scope == "Unified Inbox");
    let dropped = Rc::new(Cell::new(0));
    let received = dropped.clone();
    api.on_drop_on_mailbox(move |data, _, _, _| {
        received.set(*data.user_data().unwrap().downcast::<i32>().unwrap());
        true
    });
    let selected = Rc::new(Cell::new(0));
    let count = selected.clone();
    app.on_select_scope(move |_| count.set(count.get() + 1));
    let draw = show(&window, &app);
    let mail = || labelled(&app, "First sender, First message");
    for right_to_left in [false, true] {
        turn(&app, right_to_left);
        draw();
        let folder = centre(&rail(&app, "Inbox"));
        let mail = centre(&mail());
        assert_eq!(folder.x > mail.x, right_to_left);
        drag_to(&app, mail, folder);
        assert_eq!(dropped.take(), 1);
    }

    app.window().set_size(slint::PhysicalSize::new(390, 800));
    for right_to_left in [false, true] {
        turn(&app, right_to_left);
        draw();
        let open = centre(&rail(&app, "Hide folders"));
        assert_eq!(open.x > 195.0, right_to_left);
        click(&app, open);
        draw();
        let folder = centre(&rail(&app, "Inbox"));
        assert_eq!(folder.x > 195.0, right_to_left);
        let beside = if right_to_left { 24.0 } else { 366.0 };
        click(&app, LogicalPosition::new(beside, folder.y));
        draw();
        assert_eq!(selected.get(), 0);
        assert!(!app.invoke_system_back_requested(), "the drawer is closed");

        click(&app, open);
        draw();
        click(&app, folder);
        assert_eq!(selected.take(), 1);
        draw();
    }
    app.hide().unwrap();
}

/// A language chosen in Settings can turn the interface around at once.
#[test]
fn a_language_turns_the_open_settings_around() {
    let (app, window) = window(1320, 900);
    let list = |rows: [&str; 2]| ModelRc::from(rows.map(slint::SharedString::from));
    app.set_language_choices(list(["English", "العربية"]));
    app.set_language_codes(list(["en", "ar"]));
    app.set_language_mode("en".into());
    let weak = app.as_weak();
    app.on_save_language(move |code| {
        let app = weak.unwrap();
        app.set_language_index(i32::from(code == "ar"));
        turn(&app, code == "ar");
    });
    let draw = show(&window, &app);
    click(&app, centre(&rail(&app, "Settings")));
    app.set_settings_general_tab(3);
    draw();
    let before = centre(&select_showing(&app, "English").unwrap());
    let choose = |from: &str, end: Key| {
        click(&app, centre(&select_showing(&app, from).unwrap()));
        draw();
        key(&app, end);
        key(&app, Key::Return);
        draw();
    };
    choose("English", Key::End);
    let after = centre(&select_showing(&app, "العربية").unwrap());
    assert_eq!((after.x, after.y), (1320.0 - before.x, before.y));
    assert!(centre(&rail(&app, "Accounts")).x > after.x);

    choose("العربية", Key::Home);
    assert_eq!(centre(&select_showing(&app, "English").unwrap()), before);
    app.hide().unwrap();
}

/// The calendar's event editor shows over the calendar only. A tab showing
/// Settings meanwhile keeps the editor for when the calendar shows again.
#[test]
fn the_event_editor_stays_with_the_calendar() {
    let (app, window) = window(1320, 800);
    app.set_active_view("calendar".into());
    app.set_calendar_editor_open(true);
    let draw = show(&window, &app);
    assert!(app.get_calendar_editor_shown());
    assert!(find(&app, "New calendar event").is_some());

    app.invoke_open_settings();
    draw();
    assert!(!app.get_calendar_editor_shown());
    assert!(find(&app, "New calendar event").is_none());
    assert!(app.get_calendar_editor_open(), "the editor keeps its event");

    app.invoke_close_settings();
    draw();
    assert!(app.get_calendar_editor_shown());
    assert!(find(&app, "New calendar event").is_some());
    app.hide().unwrap();
}

/// What has the keyboard, and the labels of what it is in.
fn focused(app: &AppWindow) -> Option<(ItemRc, Vec<String>)> {
    let item = WindowInner::from_pub(app.window())
        .focus_item
        .borrow()
        .upgrade()?;
    let mut labels = Vec::new();
    let mut within = Some(item.clone());
    while let Some(at) = within {
        labels.extend(
            at.accessible_string_property(AccessibleStringProperty::Label)
                .map(String::from),
        );
        within = at.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    Some((item, labels))
}

/// Presses Tab `count` times, or Shift+Tab, which must come to the control
/// labelled `label` more than once. Every control on the way is in the dialog
/// labelled `dialog`, or has no size, as the dialog's own markers.
fn tab_within(
    app: &AppWindow,
    draw: &impl Fn(),
    (count, back): (usize, bool),
    (dialog, label): (&str, &str),
) {
    let path = (0..count)
        .map(|_| {
            key(app, if back { Key::Backtab } else { Key::Tab });
            draw();
            let (item, labels) = focused(app).expect("Tab lost the keyboard");
            let marker = item.geometry().width() == 0.0;
            assert!(
                marker || labels.iter().any(|within| within == dialog),
                "Tab left {dialog} for {labels:?}"
            );
            labels.into_iter().next().unwrap_or_default()
        })
        .collect::<Vec<_>>();
    let visits = path.iter().filter(|name| *name == label).count();
    assert!(visits > 1, "{visits} visits to {label} in {path:?}");
}

/// The event editor takes the keyboard as it opens, keeps it while it is
/// open, closes with Escape and gives the keyboard back to the calendar.
fn use_the_event_editor_from_the_keyboard(width: u32, height: u32) {
    let (app, window) = window(width, height);
    let form = app.global::<CalendarEditorForm>();
    let weak = app.as_weak();
    form.on_unchanged(move || weak.unwrap().get_calendar_event_title().is_empty());
    let calendars = app.global::<CalendarEditorCalendars>();
    calendars.set_labels(ModelRc::new(VecModel::from(vec![
        "Home".into(),
        "Work".into(),
    ])));
    calendars.set_targets(ModelRc::new(VecModel::from(vec![
        CalendarEditorTarget::default(),
        CalendarEditorTarget::default(),
    ])));
    let weak = app.as_weak();
    app.on_calendar_open_editor(move || {
        let app = weak.unwrap();
        app.set_calendar_event_title("".into());
        app.set_calendar_editor_open(true);
    });
    app.set_active_view("calendar".into());
    let draw = show(&window, &app);
    let press = |text: slint::SharedString| {
        key(&app, text);
        draw();
        draw();
    };
    let open = || {
        click(&app, centre(&rail(&app, "New event")));
        draw();
        draw();
        assert!(app.get_calendar_editor_shown());
    };
    let popup_open = || {
        !WindowInner::from_pub(app.window())
            .active_popups()
            .is_empty()
    };
    let question = "Discard event changes?";
    let editor = "New calendar event";

    // Escape closes an editor nothing was typed in, and the calendar has the
    // keyboard again.
    for mode in ["week", "agenda"] {
        app.set_calendar_view_mode(mode.into());
        draw();
        open();
        press(Key::Escape.into());
        assert!(!app.get_calendar_editor_open(), "{mode}");
        let (item, _) = focused(&app).expect("the calendar has no keyboard");
        assert!(item.is_visible(), "{mode}");
    }

    // The title takes what is typed, without a click. Escape asks before it
    // drops that, and closes the question first.
    open();
    press("Lunch".into());
    assert_eq!(app.get_calendar_event_title(), "Lunch");
    press(Key::Escape.into());
    assert!(shown(&app, question));
    press(Key::Escape.into());
    assert!(!shown(&app, question));
    assert!(app.get_calendar_editor_open());
    assert_eq!(app.get_calendar_event_title(), "Lunch");

    // Tab and Shift+Tab go around the editor.
    tab_within(&app, &draw, (90, false), (editor, "Event title"));
    tab_within(&app, &draw, (90, true), (editor, "Event title"));

    // Escape closes an open list, and not the editor.
    while !focused(&app)
        .unwrap()
        .1
        .iter()
        .any(|label| label == "Calendar")
    {
        press(Key::Tab.into());
    }
    press(Key::Return.into());
    assert!(popup_open());
    press(Key::Escape.into());
    assert!(!popup_open());
    assert!(app.get_calendar_editor_open() && !shown(&app, question));

    // The link editor keeps the keyboard too, and closes alone.
    let description = app.global::<CalendarDescription>();
    description.set_link_editor_open(true);
    draw();
    draw();
    for back in [false, true] {
        let mut visits = 0;
        for _ in 0..12 {
            press(if back { Key::Backtab } else { Key::Tab }.into());
            let (_, labels) = focused(&app).expect("Tab lost the keyboard");
            assert!(
                !labels.iter().any(|label| label == editor),
                "Tab left the link editor for {labels:?}"
            );
            visits += usize::from(labels.iter().any(|label| label == "Link address"));
        }
        assert!(visits > 1, "Tab came to the link address {visits} times");
    }
    press(Key::Escape.into());
    assert!(!description.get_link_editor_open());
    assert!(app.get_calendar_editor_open() && !shown(&app, question));

    // The question's own buttons work from the keyboard.
    press(Key::Escape.into());
    assert!(shown(&app, question));
    press(Key::Tab.into());
    press(Key::Return.into());
    assert!(!app.get_calendar_editor_open());
    assert!(focused(&app).is_some_and(|(item, _)| item.is_visible()));

    // An event being edited starts in its title too.
    app.set_calendar_event_editing(true);
    app.set_calendar_event_title("Dinner".into());
    app.set_calendar_editor_open(true);
    draw();
    draw();
    press("!".into());
    assert!(app.get_calendar_event_title().contains('!'));
    app.hide().unwrap();
}

/// A reminder that goes away leaves the keyboard where it is, unless its own
/// button removed it. Then the keyboard stays in the editor.
#[test]
fn the_event_editor_keeps_the_keyboard_as_reminders_go_away() {
    let (app, window) = window(1320, 800);
    let form = app.global::<CalendarEditorForm>();
    form.on_unchanged(|| true);
    let one_reminder = || ModelRc::new(VecModel::from(vec![0]));
    form.set_reminder_choices(ModelRc::new(VecModel::from(vec!["15 minutes".into()])));
    form.set_reminders(one_reminder());
    let weak = app.as_weak();
    form.on_remove_reminder(move |_| {
        weak.unwrap()
            .global::<CalendarEditorForm>()
            .set_reminders(ModelRc::default());
    });
    app.set_active_view("calendar".into());
    app.set_calendar_editor_open(true);
    let draw = show(&window, &app);
    let has_keyboard =
        |name: &str| focused(&app).is_some_and(|(_, labels)| labels.iter().any(|at| at == name));
    let tab_to = |name: &str| {
        for _ in 0..60 {
            if has_keyboard(name) {
                return;
            }
            key(&app, Key::Tab);
            draw();
        }
        panic!("Tab never came to {name}");
    };

    tab_to("All day");
    form.set_reminders(ModelRc::default());
    draw();
    draw();
    assert!(has_keyboard("All day"));

    form.set_reminders(one_reminder());
    draw();
    draw();
    tab_to("Remove reminder");
    key(&app, Key::Return);
    draw();
    draw();
    assert_eq!(form.get_reminders().row_count(), 0);
    key(&app, Key::Tab);
    draw();
    assert!(has_keyboard("Event title"));
    key(&app, Key::Escape);
    draw();
    assert!(!app.get_calendar_editor_open());
    app.hide().unwrap();
}

#[test]
fn the_event_editor_works_from_the_keyboard() {
    use_the_event_editor_from_the_keyboard(1320, 800);
}

#[test]
fn a_phones_event_editor_works_from_the_keyboard() {
    use_the_event_editor_from_the_keyboard(390, 844);
}

/// The names of the text fields shown.
fn text_fields(app: &AppWindow) -> Vec<String> {
    let inner = WindowInner::from_pub(app.window());
    let mut names = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible() && item.accessible_role() == AccessibleRole::TextInput {
            names.push(label(item));
        }
        ControlFlow::<()>::Continue(())
    });
    names
}

/// Screen readers name the search fields and the composer's fields as the
/// window shows them.
#[test]
fn the_search_and_the_composer_name_their_text_fields() {
    let (app, window) = window(1320, 800);
    let draw = show(&window, &app);
    for (view, name) in [
        ("contacts", "Search contacts"),
        ("files", "Search files"),
        ("mail", "Search mail"),
    ] {
        app.set_active_view(view.into());
        draw();
        let fields = text_fields(&app);
        assert!(fields.iter().any(|field| field == name), "{fields:?}");
        assert!(!fields.contains(&String::new()), "{view}: {fields:?}");
    }

    let composer = app.global::<ComposerUi>();
    composer.set_cc("sam@example.com".into());
    composer.set_bcc("alex@example.com".into());
    composer.set_open(true);
    draw();
    draw();
    let fields = text_fields(&app);
    for name in ["To", "Cc", "Bcc", "Subject", "Write your message…"] {
        assert!(
            fields.iter().any(|field| field == name),
            "{name}: {fields:?}"
        );
    }
    assert!(!fields.contains(&String::new()), "{fields:?}");

    // The subject field holds a signature's name.
    composer.set_mode("signature".into());
    draw();
    draw();
    let fields = text_fields(&app);
    assert!(fields.iter().any(|field| field == "Name"), "{fields:?}");
    assert!(!fields.iter().any(|field| field == "Subject"), "{fields:?}");
    app.hide().unwrap();
}

/// On phones Settings has the tab switcher, and the overview it opens shows
/// over Settings. Back closes Settings.
#[test]
fn phones_show_the_tab_overview_over_settings() {
    let (app, window) = window(390, 844);
    let tabs = app.global::<TabsUi>();
    tabs.set_rows(ModelRc::new(VecModel::from(vec![
        TabRow {
            id: 1,
            workspace: "mail".into(),
            title: "Mail tab".into(),
            active: false,
            ..Default::default()
        },
        TabRow {
            id: 2,
            workspace: "settings".into(),
            active: true,
            ..Default::default()
        },
    ])));
    let selected = Rc::new(Cell::new(-1));
    let chosen = selected.clone();
    tabs.on_select(move |id| chosen.set(id));
    app.invoke_open_settings();
    let draw = show(&window, &app);
    assert!(tabs.get_enabled() && tabs.get_compact());

    tabs.set_overview_open(true);
    draw();
    click(&app, centre(&labelled(&app, "Mail tab")));
    assert_eq!(selected.get(), 1, "the overview's card took the click");
    tabs.set_overview_open(false);
    draw();

    assert!(app.invoke_system_back_requested());
    assert_eq!(app.get_active_view(), "mail");
    app.hide().unwrap();
}

/// A mouse's back button leaves Settings and closes the open message, which
/// forward opens again. The window's own close button does neither.
#[test]
fn back_and_forward_step_through_settings_and_the_open_message() {
    let (app, window) = window(1320, 800);
    let draw = show(&window, &app);
    app.invoke_open_settings();
    draw();
    assert!(
        !app.invoke_system_back_requested(),
        "the close button doesn't leave Settings"
    );
    assert!(app.invoke_navigate_back(), "back leaves Settings");
    assert_eq!(app.get_active_view(), "mail");

    let closed = Rc::new(Cell::new(false));
    let close = closed.clone();
    app.on_close_preview_for_back(move || close.set(true));
    app.on_reopen_closed_email(|| true);
    app.set_has_selected(true);
    assert!(app.invoke_navigate_back(), "back closes the open message");
    assert!(closed.get());
    assert!(app.invoke_navigate_forward(), "forward opens it again");

    app.set_has_selected(false);
    assert!(!app.invoke_navigate_back(), "nothing is left to go back to");
    app.hide().unwrap();
}

/// On a phone the system's back steps out of Settings, and with nothing left
/// it lets the app go.
#[test]
fn phone_back_steps_out_of_settings_then_lets_the_app_go() {
    let (app, window) = window(390, 844);
    let _draw = show(&window, &app);
    app.invoke_open_settings();
    assert!(app.invoke_navigate_back());
    assert_eq!(app.get_active_view(), "mail");
    assert!(!app.invoke_navigate_back());
    app.hide().unwrap();
}

/// On a desktop, Composing's Font offers the fonts installed there: its Installed
/// font shows a row that lists them ahead of the picker it opens, which finds
/// one by its name.
#[test]
fn composing_offers_the_installed_fonts() {
    let (app, window) = window(1320, 800);
    let fonts = app.global::<InstalledFonts>();
    fonts.set_offered(true);
    let asked = Rc::new(Cell::new(0));
    let count = asked.clone();
    let weak = app.as_weak();
    fonts.on_wanted(move || {
        count.set(count.get() + 1);
        weak.unwrap()
            .global::<InstalledFonts>()
            .set_families(ModelRc::new(VecModel::from(vec![
                "Arial".into(),
                "Comic Sans MS".into(),
            ])));
    });
    let searches = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = searches.clone();
    let weak = app.as_weak();
    fonts.on_search(move |query| {
        log.borrow_mut().push(query.to_string());
        let app = weak.unwrap();
        let fonts = app.global::<InstalledFonts>();
        let names = ["Arial", "Comic Sans MS"];
        // Before a search, the picker starts on the font in use.
        let in_use = fonts.get_current();
        let current = names
            .iter()
            .position(|name| query.is_empty() && in_use == *name);
        fonts.set_current_row(current.map_or(-1, |row| row as i32));
        let rows = names.iter().zip(0..).map(|(name, index)| SearchChoice {
            index,
            label: (*name).into(),
        });
        fonts.set_matches(ModelRc::new(VecModel::from_iter(rows)));
    });
    let saved = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = saved.clone();
    app.on_save_compose_text_style(move |font, _| log.borrow_mut().push(font.to_string()));
    let draw = show(&window, &app);
    app.invoke_open_settings();
    app.set_settings_general_tab(2);
    draw();

    // The built-in fonts need no picker.
    assert!(select_showing(&app, "Choose a font").is_none());
    assert_eq!(asked.get(), 0);

    // A font installed here shows by name in the row that opens the picker.
    app.set_compose_font("Comic Sans MS".into());
    draw();
    assert!(select_showing(&app, "Installed font").is_some());
    let row = select_showing(&app, "Comic Sans MS").expect("the installed font's row");
    assert_eq!(asked.get(), 1);

    // The picker lists every font and opens on the one in use, which Return
    // chooses.
    let picker_open = || with_role(&app, AccessibleRole::Groupbox, "Installed fonts");
    click(&app, centre(&row));
    draw();
    assert_eq!(searches.borrow().as_slice(), [""]);
    assert_eq!(fonts.get_current(), "Comic Sans MS");
    assert!(picker_open());
    key(&app, Key::Return);
    draw();
    assert_eq!(saved.borrow().as_slice(), ["Comic Sans MS"]);
    assert!(!picker_open());

    // Choosing another font saves it.
    click(&app, centre(&row));
    draw();
    assert!(picker_open());
    click(&app, centre(&labelled(&app, "Arial")));
    draw();
    assert_eq!(saved.borrow().as_slice(), ["Comic Sans MS", "Arial"]);
    assert!(!picker_open());
    assert!(select_showing(&app, "Arial").is_some());

    // Choosing a built-in font again takes the row away.
    app.set_compose_font("serif".into());
    draw();
    assert!(select_showing(&app, "Serif").is_some());
    assert!(select_showing(&app, "Arial").is_none());
    assert_eq!(saved.borrow().len(), 2);
    app.hide().unwrap();
}

/// Phones list no fonts, so there a font chosen on another device is one of
/// Font's choices, by its name, with no row to find another.
#[test]
fn without_a_font_list_a_font_chosen_elsewhere_is_a_choice() {
    let (app, window) = window(1320, 800);
    let draw = show(&window, &app);
    app.set_compose_font("Comic Sans MS".into());
    app.invoke_open_settings();
    app.set_settings_general_tab(2);
    draw();
    assert!(select_showing(&app, "Comic Sans MS").is_some());
    assert!(!shown(&app, "Installed font"));
    assert!(select_showing(&app, "Choose a font").is_none());
    app.hide().unwrap();
}

/// Swipes work in the phone layout's list, so Settings has them there, and
/// a search finds them there too.
#[test]
fn phones_choose_what_each_swipe_does() {
    let (app, window) = window(390, 844);
    app.on_settings_search_matches(|haystack, query| {
        haystack
            .to_lowercase()
            .contains(&query.trim().to_lowercase())
    });
    let swipes = app.global::<SwipeSettings>();
    swipes.set_left("snooze".into());
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let log = chosen.clone();
    swipes.on_choose(move |left, right| {
        log.borrow_mut().push((left.to_string(), right.to_string()));
    });
    let draw = show(&window, &app);
    app.set_settings_tab("General".into());
    app.invoke_open_settings();
    app.set_settings_general_tab(1);
    draw();

    // One further down the list than each side's own.
    for value in ["Snooze", "Mark as read or unread"] {
        let select = select_showing(&app, value).unwrap_or_else(|| panic!("no {value:?}"));
        select.accessible_action(&AccessibilityAction::Default);
        draw();
        key(&app, Key::DownArrow);
        key(&app, Key::Return);
        draw();
    }
    let chosen = chosen.borrow();
    let expected = [("spam", "toggle_read"), ("snooze", "toggle_star")];
    assert_eq!(
        *chosen,
        expected.map(|(left, right)| (left.to_owned(), right.to_owned()))
    );

    // The list is the other way around from right to left, so each row names
    // the side its swipe goes to there.
    for right_to_left in [false, true] {
        turn(&app, right_to_left);
        draw();
        let top = |label| centre(&labelled(&app, label)).y;
        assert_eq!(top("Swipe right") < top("Swipe left"), right_to_left);
    }
    turn(&app, false);

    search_settings(&app, "gesture");
    draw();
    assert!(shown(&app, "Swipe left"));
    app.window().set_size(slint::PhysicalSize::new(1320, 800));
    let draw = show(&window, &app);
    draw();
    assert!(!shown(&app, "Swipe left"));
    app.hide().unwrap();
}

/// The search in Settings finds the switch for the sidebar's Categories
/// section, which asks for the change and shows how it is.
#[test]
fn a_search_finds_the_switch_for_the_categories_section() {
    let (app, window) = window(1320, 800);
    app.on_settings_search_matches(|haystack, query| {
        haystack
            .to_lowercase()
            .contains(&query.trim().to_lowercase())
    });
    let asked = Rc::new(RefCell::new(Vec::new()));
    let log = asked.clone();
    app.global::<SidebarViewsUi>()
        .on_choose_categories(move |shows| log.borrow_mut().push(shows));
    let draw = show(&window, &app);
    app.set_settings_tab("General".into());
    app.invoke_open_settings();
    draw();
    search_settings(&app, "categories section");
    draw();
    // A search that finds no card shows them all.
    assert!(!shown(&app, "Message appearance"));
    let switch = switch(&app, "Show the Categories section");
    for (index, shows) in [false, true].into_iter().enumerate() {
        switch.accessible_action(&AccessibilityAction::Default);
        draw();
        assert_eq!(asked.borrow().get(index), Some(&shows));
        assert_eq!(app.global::<SidebarViewsUi>().get_show_categories(), shows);
    }
    app.hide().unwrap();
}

/// The text fields labelled exactly `label`, the hidden ones too: a form that
/// is closed may only be hidden. The hint in a field may have the same label,
/// but no value.
fn fields(app: &AppWindow, label: &str) -> Vec<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    let mut fields = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let labelled = item.accessible_string_property(AccessibleStringProperty::Label);
        let is_field = item
            .accessible_string_property(AccessibleStringProperty::Value)
            .is_some();
        if is_field && labelled.as_deref() == Some(label) {
            fields.push(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    fields
}

/// What the text field labelled `label` holds, if one shows.
fn typed(app: &AppWindow, label: &str) -> Option<slint::SharedString> {
    let field = fields(app, label).into_iter().find(ItemRc::is_visible)?;
    field.accessible_string_property(AccessibleStringProperty::Value)
}

/// Types `text` into the first field labelled `label`, in place of what it
/// held.
fn type_into(app: &AppWindow, label: &str, text: &str) {
    fields(app, label)
        .first()
        .unwrap_or_else(|| panic!("no field labelled {label:?}"))
        .accessible_action(&AccessibilityAction::SetValue(text.into()));
}

/// Types `query` into Settings' search, in place of what it held.
fn search_settings(app: &AppWindow, query: &str) {
    type_into(app, "Search settings", query);
}

/// Whether the tab named `label` is the one showing, or `None` without
/// such a tab.
fn tab_chosen(app: &AppWindow, label: &str) -> Option<bool> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::Tab
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(label)
        {
            ControlFlow::Break(
                item.accessible_string_property(AccessibleStringProperty::ItemSelected)
                    .as_deref()
                    == Some("true"),
            )
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Whether an element labelled exactly `label` is in the window.
fn shown(app: &AppWindow, label: &str) -> bool {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(label)
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
}

/// Whether an element with `role`, labelled exactly `label`, is in the
/// window.
fn with_role(app: &AppWindow, role: AccessibleRole, label: &str) -> bool {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.accessible_role() == role
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
}

/// Settings opens the dialog that subscribes to an address or to the holidays
/// of a country, and lists what this device follows.
#[test]
fn settings_subscribe_to_calendars() {
    let (app, window) = window(1320, 1400);
    app.on_settings_search_matches(|haystack, query| {
        haystack
            .to_lowercase()
            .contains(&query.trim().to_lowercase())
    });
    let ui = app.global::<CalendarSubscriptions>();
    let weak = app.as_weak();
    ui.on_ask(move || {
        let app = weak.unwrap();
        app.global::<CalendarSubscriptions>().set_open(true);
    });
    let subscribed = Rc::new(Cell::new(0));
    let count = subscribed.clone();
    ui.on_subscribe(move || count.set(count.get() + 1));
    let weak = app.as_weak();
    ui.on_choose_region(move |index| {
        let address = slint::format!("https://calendar.example.com/{index}.ics");
        let app = weak.unwrap();
        app.global::<CalendarSubscriptions>().set_address(address);
    });
    let reminders = Rc::new(RefCell::new(Vec::new()));
    let log = reminders.clone();
    ui.on_set_reminders(move |id, on| log.borrow_mut().push((id, on)));
    let draw = show(&window, &app);
    app.set_settings_tab("General".into());
    app.invoke_open_settings();
    draw();
    search_settings(&app, "webcal");
    draw();
    assert!(!shown(&app, "Check now"));

    let press =
        |label: &str| labelled(&app, label).accessible_action(&AccessibilityAction::Default);
    press("Subscribe to a calendar…");
    draw();
    // Without the holidays there is nothing to choose, and nothing to
    // subscribe to yet.
    assert!(!shown(&app, "Public holidays in…"));
    rail(&app, "Subscribe").accessible_action(&AccessibilityAction::Default);
    assert_eq!(subscribed.get(), 0);

    // A country fills in the address of its holidays.
    let regions = ["Austria", "Germany"].map(slint::SharedString::from);
    ui.set_regions(ModelRc::new(VecModel::from(regions.to_vec())));
    draw();
    press("Public holidays in…");
    draw();
    key(&app, Key::Return);
    draw();
    assert_eq!(ui.get_holidays_in(), 0);
    assert_eq!(ui.get_address(), "https://calendar.example.com/0.ics");
    rail(&app, "Subscribe").accessible_action(&AccessibilityAction::Default);
    assert_eq!(subscribed.get(), 1);

    // Another address is not that country's any more.
    let address = "Address, such as webcal://… or https://…";
    type_into(&app, address, "webcal://calendar.example.com/games.ics");
    draw();
    assert_eq!(ui.get_address(), "webcal://calendar.example.com/games.ics");
    assert_eq!(ui.get_holidays_in(), -1);

    // While the file comes, the form waits.
    ui.set_busy(true);
    draw();
    rail(&app, "Subscribe").accessible_action(&AccessibilityAction::Default);
    assert_eq!(subscribed.get(), 1);
    ui.set_busy(false);

    // The server asks who reads it, and what is typed goes to the first of
    // the two fields.
    assert_eq!(typed(&app, "Username"), None);
    ui.set_asks_login(true);
    ui.set_form_error("asks_login".into());
    draw();
    assert!(typed(&app, "Username").is_some() && typed(&app, "Password").is_some());
    assert!(shown(&app, "Sign-in required"));
    key(&app, "a");
    draw();
    assert_eq!(ui.get_username(), "a");
    ui.set_open(false);
    draw();

    ui.set_subscriptions(ModelRc::new(VecModel::from(vec![
        CalendarSubscriptionRow {
            id: 7,
            name: "Home games".into(),
            ..Default::default()
        },
    ])));
    draw();
    assert!(shown(&app, "Check now"));
    let switch = switch(&app, "Show the reminders in this calendar");
    assert!(!checked(&switch));
    switch.accessible_action(&AccessibilityAction::Default);
    assert_eq!(*reminders.borrow(), [(7, true)]);

    // One whose server refuses the password asks for another, and for
    // nothing else.
    assert!(!shown(&app, "Sign in again"));
    let weak = app.as_weak();
    ui.on_sign_in(move |id, name| {
        assert_eq!(id, 7);
        let app = weak.unwrap();
        let ui = app.global::<CalendarSubscriptions>();
        ui.set_address(name);
        ui.set_username("".into());
        ui.set_form_error("".into());
        ui.set_signs_in(true);
        ui.set_open(true);
    });
    ui.set_subscriptions(ModelRc::new(VecModel::from(vec![
        CalendarSubscriptionRow {
            id: 7,
            name: "Home games".into(),
            error: "needs_reauth".into(),
            ..Default::default()
        },
    ])));
    draw();
    press("Sign in again");
    draw();
    assert!(typed(&app, "Username").is_some() && typed(&app, "Password").is_some());
    assert!(!shown(&app, "Name (optional)") && !shown(&app, "Public holidays in…"));
    assert_eq!(typed(&app, address), None);
    let name = typed(&app, "Calendar");
    assert_eq!(name.as_deref(), Some("Home games"));
    key(&app, "b");
    draw();
    assert_eq!(ui.get_username(), "b");
    rail(&app, "Sign in").accessible_action(&AccessibilityAction::Default);
    assert_eq!(subscribed.get(), 2);
    ui.set_open(false);
    ui.set_signs_in(false);
    draw();

    // Removing one asks first.
    let removed = Rc::new(Cell::new(0));
    let id = removed.clone();
    app.on_remove_calendar_connection(move |connection| id.set(connection));
    labelled(&app, "Remove Home games").accessible_action(&AccessibilityAction::Default);
    draw();
    assert_eq!(removed.get(), 0);
    rail(&app, "Remove calendar").accessible_action(&AccessibilityAction::Default);
    assert_eq!(removed.get(), 7);
    app.hide().unwrap();
}

/// Settings opens on the tab of the General page last seen.
#[test]
fn settings_reopens_on_the_general_tab_last_seen() {
    let (app, window) = window(1320, 800);
    let draw = show(&window, &app);
    app.set_settings_tab("General".into());
    app.invoke_open_settings();
    draw();
    assert_eq!(tab_chosen(&app, "Appearance"), Some(true));
    // Assistive technology finds the tabs by the page's name, and the
    // settings shown as the chosen tab's panel.
    assert!(with_role(&app, AccessibleRole::TabList, "General"));
    assert!(with_role(&app, AccessibleRole::TabPanel, "Appearance"));
    assert!(!with_role(&app, AccessibleRole::TabPanel, "Composing"));
    assert!(shown(&app, "Message appearance"));
    assert!(!shown(&app, "Undo send"));

    labelled(&app, "Composing").accessible_action(&AccessibilityAction::Default);
    draw();
    assert_eq!(tab_chosen(&app, "Composing"), Some(true));
    assert!(shown(&app, "Undo send"));
    assert!(!shown(&app, "Message appearance"));

    app.invoke_close_settings();
    draw();
    app.invoke_open_settings();
    draw();
    assert_eq!(tab_chosen(&app, "Composing"), Some(true));
    assert!(shown(&app, "Undo send"));
    app.hide().unwrap();
}

/// Slint tells a screen reader whether something is on only where it is also
/// said to be checkable.
#[test]
fn switches_and_choices_tell_their_state() {
    let (app, window) = window(1320, 800);
    let draw = show(&window, &app);
    app.set_settings_tab("General".into());
    app.invoke_open_settings();
    draw();
    let inner = WindowInner::from_pub(app.window());
    let mut roles = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let role = item.accessible_role();
        if matches!(
            role,
            AccessibleRole::Switch | AccessibleRole::Checkbox | AccessibleRole::RadioButton
        ) {
            let checkable = item.accessible_string_property(AccessibleStringProperty::Checkable);
            assert_eq!(checkable.as_deref(), Some("true"), "{}", label(item));
            roles.push(role);
        }
        ControlFlow::<()>::Continue(())
    });
    assert!(roles.contains(&AccessibleRole::Switch));
    assert!(roles.contains(&AccessibleRole::RadioButton));
    app.hide().unwrap();
}

/// A search on the General page lists the cards it found on all the tabs,
/// without the tabs. One that found only the page lists all of it.
#[test]
fn a_search_lists_what_it_found_on_every_general_tab() {
    let (app, window) = window(1320, 800);
    // The app's matcher.
    app.on_settings_search_matches(|haystack, query| {
        let query = query.to_string().trim().to_lowercase();
        query.is_empty() || haystack.to_string().to_lowercase().contains(&query)
    });
    let draw = show(&window, &app);
    app.set_settings_tab("General".into());
    app.invoke_open_settings();
    draw();
    assert_eq!(tab_chosen(&app, "Appearance"), Some(true));

    // Reading and Composing both have a font.
    search_settings(&app, "font");
    draw();
    assert_eq!(app.get_settings_tab(), "General");
    assert_eq!(tab_chosen(&app, "Appearance"), None);
    assert!(shown(&app, "Plain text in a fixed-width font"));
    assert!(shown(&app, "Font"));
    // The Composing tab's first card is headed with the tab's name.
    assert!(shown(&app, "Composing"));
    assert!(!shown(&app, "Message appearance"));
    assert!(!shown(&app, "Undo send"));

    search_settings(&app, "undo send");
    draw();
    assert!(shown(&app, "Undo send"));
    assert!(!shown(&app, "Font"));
    assert!(!shown(&app, "Plain text in a fixed-width font"));

    // A tab's name finds all its cards.
    search_settings(&app, "reading");
    draw();
    assert!(shown(&app, "Inbox behavior"));
    assert!(shown(&app, "Remote images"));
    assert!(!shown(&app, "Undo send"));

    // Only the page's own words have "privacy".
    search_settings(&app, "privacy");
    draw();
    assert_eq!(app.get_settings_tab(), "General");
    assert_eq!(tab_chosen(&app, "Appearance"), None);
    assert!(shown(&app, "Message appearance"));
    assert!(shown(&app, "Remote images"));
    assert!(shown(&app, "Undo send"));

    // Without a search, the tab chosen before shows again.
    search_settings(&app, "");
    draw();
    assert_eq!(tab_chosen(&app, "Appearance"), Some(true));
    assert!(!shown(&app, "Undo send"));
    app.hide().unwrap();
}

/// The switch is there, and in the search, only where the system can hide a
/// window. It goes back when the app says that the system refused.
#[test]
fn a_system_that_can_hide_windows_has_a_switch_for_it() {
    const SWITCH: &str = "Hide from screen sharing";
    let (app, window) = window(1320, 1600);
    app.on_settings_search_matches(|haystack, query| {
        let query = query.to_string().trim().to_lowercase();
        query.is_empty() || haystack.to_string().to_lowercase().contains(&query)
    });
    let draw = show(&window, &app);
    app.set_settings_tab("General".into());
    app.set_settings_general_tab(3);
    app.invoke_open_settings();
    draw();
    assert!(shown(&app, "Language and time"));
    assert!(!shown(&app, SWITCH));
    search_settings(&app, "screen sharing");
    draw();
    assert!(!shown(&app, SWITCH));

    let sharing = app.global::<ScreenSharing>();
    sharing.set_offered(true);
    draw();
    assert!(shown(&app, SWITCH));
    assert!(!shown(&app, "Language and time"));
    // Remote images are found by this word as before.
    search_settings(&app, "privacy");
    draw();
    assert!(shown(&app, SWITCH));
    assert!(shown(&app, "Remote images"));

    search_settings(&app, "");
    draw();
    assert!(!checked(&switch(&app, SWITCH)), "off at first");
    let refuses = Rc::new(Cell::new(false));
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let (weak, refused, log) = (app.as_weak(), refuses.clone(), chosen.clone());
    sharing.on_choose(move |hidden| {
        log.borrow_mut().push(hidden);
        if refused.get() {
            let app = weak.unwrap();
            app.global::<ScreenSharing>().set_hidden(false);
        }
    });
    let press = || {
        switch(&app, SWITCH).accessible_action(&AccessibilityAction::Default);
        draw();
    };
    press();
    assert!(checked(&switch(&app, SWITCH)));
    press();
    assert!(!checked(&switch(&app, SWITCH)));
    refuses.set(true);
    press();
    assert!(!checked(&switch(&app, SWITCH)));
    assert_eq!(*chosen.borrow(), [true, false, true]);
    app.hide().unwrap();
}

/// The search leads to the sign-in settings by their name, which the app's
/// messages use, and by "oauth", a word of their earlier name.
#[test]
fn a_search_finds_the_sign_in_settings() {
    let (app, window) = window(1320, 800);
    app.on_settings_search_matches(|haystack, query| {
        haystack
            .to_lowercase()
            .contains(&query.trim().to_lowercase())
    });
    let draw = show(&window, &app);
    app.invoke_open_settings();
    for query in ["Sign-in settings", "oauth"] {
        search_settings(&app, "");
        app.set_settings_tab("General".into());
        draw();
        search_settings(&app, query);
        draw();
        assert_eq!(app.get_settings_tab(), "Accounts", "{query}");
        assert!(shown(&app, "Sign-in settings"), "{query}");
    }
    app.hide().unwrap();
}

/// The labels of the shown elements with `role`, in tree order. Assistive
/// technology is told that the others are hidden.
fn shown_with_role(app: &AppWindow, role: AccessibleRole) -> Vec<String> {
    let inner = WindowInner::from_pub(app.window());
    let mut labels = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == role && item.is_visible() {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            labels.push(label.unwrap_or_default().to_string());
        }
        ControlFlow::<()>::Continue(())
    });
    labels
}

/// The shown tab list labelled `list`.
fn tab_list(app: &AppWindow, list: &str) -> ItemRc {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::TabList
                && item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(list)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .expect("the tab list")
}

/// The shown tabs in the shown tab list labelled `list`.
fn tabs_in(app: &AppWindow, list: &str) -> Vec<ItemRc> {
    let mut tabs = Vec::new();
    tab_list(app, list).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::Tab && item.is_visible() {
            tabs.push(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    tabs
}

fn label(item: &ItemRc) -> String {
    item.accessible_string_property(AccessibleStringProperty::Label)
        .unwrap_or_default()
        .to_string()
}

/// An account's tabs are named by its card's heading, and the settings
/// they show are the chosen tab's panel, named as that tab.
#[test]
fn account_tabs_name_their_list_and_the_panel_they_show() {
    let (app, window) = window(1320, 800);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        name: "Person".into(),
        email: "person@example.com".into(),
        ..Default::default()
    }])));
    let draw = show(&window, &app);
    app.set_settings_tab("Accounts".into());
    app.invoke_open_settings();
    draw();

    // The window's own tab strip is a tab list too.
    assert_eq!(
        shown_with_role(&app, AccessibleRole::TabList),
        ["Person", "Tabs"]
    );
    assert_eq!(
        tabs_in(&app, "Person")
            .iter()
            .map(label)
            .collect::<Vec<_>>(),
        [
            "General",
            "Signatures",
            "Composing",
            "OpenPGP",
            "Automatic replies"
        ]
    );
    assert_eq!(shown_with_role(&app, AccessibleRole::TabPanel), ["General"]);
    assert_eq!(
        tab_list(&app, "Person")
            .accessible_string_property(AccessibleStringProperty::Orientation)
            .as_deref(),
        Some("horizontal")
    );

    for name in ["Signatures", "Automatic replies", "General"] {
        let tab = tabs_in(&app, "Person")
            .into_iter()
            .find(|tab| label(tab) == name)
            .expect("the account's tab");
        tab.accessible_action(&AccessibilityAction::Default);
        draw();
        let chosen = tabs_in(&app, "Person")
            .into_iter()
            .filter(|tab| {
                tab.accessible_string_property(AccessibleStringProperty::ItemSelected)
                    .as_deref()
                    == Some("true")
            })
            .map(|tab| label(&tab))
            .collect::<Vec<_>>();
        assert_eq!(chosen, [name]);
        assert_eq!(shown_with_role(&app, AccessibleRole::TabPanel), [name]);
    }

    // A phone stacks the tabs, which then change with Up and Down.
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    let draw = show(&window, &app);
    draw();
    assert_eq!(
        tab_list(&app, "Person")
            .accessible_string_property(AccessibleStringProperty::Orientation)
            .as_deref(),
        Some("vertical")
    );
    assert_eq!(shown_with_role(&app, AccessibleRole::TabPanel), ["General"]);
    app.hide().unwrap();
}

/// The Translation page is built as it opens, and asks for what it lists: the
/// languages and whether a key is saved.
#[test]
fn the_translation_page_asks_for_its_lists_each_time_it_opens() {
    let (app, window) = window(1320, 800);
    let translation = app.global::<flectar_mail::Translation>();
    let weak = app.as_weak();
    translation.on_refresh(move || {
        let app = weak.unwrap();
        let translation = app.global::<flectar_mail::Translation>();
        let choices: Vec<slint::SharedString> = vec!["Automatic (English)".into(), "German".into()];
        translation.set_target_choices(ModelRc::new(VecModel::from(choices)));
        translation.set_target_index(1);
        translation.set_key_saved(true);
    });
    translation.set_service_index(1);
    app.set_settings_tab("Translation".into());
    app.invoke_open_settings();
    let draw = show(&window, &app);
    draw();
    assert!(select_showing(&app, "German").is_some());
    assert!(shown(&app, "Remove key"));

    app.set_settings_tab("General".into());
    draw();
    translation.set_target_choices(ModelRc::default());
    app.set_settings_tab("Translation".into());
    draw();
    assert!(select_showing(&app, "German").is_some());
    app.hide().unwrap();
}

/// With sync off, the Sync page offers Flectar Mail Sync alone: no other
/// server runs it yet, so there is no address to enter, on a computer or a
/// phone (#1049).
#[test]
fn the_sync_page_has_no_server_field() {
    let (app, window) = window(1320, 800);
    app.set_settings_tab("Sync".into());
    app.invoke_open_settings();
    for (width, height) in [(1320, 800), (390, 844)] {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        let draw = show(&window, &app);
        draw();
        assert!(shown(&app, "Turn on sync"), "at {width}x{height}");
        assert!(!shown(&app, "Sync server"), "at {width}x{height}");
    }
    app.hide().unwrap();
}

/// About names an address to write to, and choosing it starts a message.
#[test]
fn about_writes_to_the_contact_address() {
    let (app, window) = window(1320, 800);
    let opened = Rc::new(RefCell::new(Vec::new()));
    let links = opened.clone();
    app.on_open_email_link(move |url| links.borrow_mut().push(url.to_string()));
    app.set_settings_tab("About".into());
    app.invoke_open_settings();
    show(&window, &app)();
    let contact = labelled(&app, "Contact us");
    assert_eq!(
        contact
            .accessible_string_property(AccessibleStringProperty::Description)
            .as_deref(),
        Some("hello@flectar.com")
    );
    contact.accessible_action(&AccessibilityAction::Default);
    assert_eq!(*opened.borrow(), ["mailto:hello@flectar.com"]);
    app.hide().unwrap();
}

/// Every account's card has a switch for its notifications (#1926). It saves
/// the choice, and is closed while it would change nothing.
#[test]
fn an_accounts_card_turns_its_notifications_off() {
    const TITLE: &str = "New mail notifications";
    const ALL_OFF: &str = "Notifications are off for all accounts.";
    let has_switch = |app: &AppWindow| switch(app, TITLE).is_visible();
    let open = |app: &AppWindow| {
        switch(app, TITLE)
            .accessible_string_property(AccessibleStringProperty::Enabled)
            .as_deref()
            == Some("true")
    };

    let (app, window) = window(1320, 2400);
    app.on_settings_search_matches(|haystack, query| {
        haystack
            .to_lowercase()
            .contains(&query.trim().to_lowercase())
    });
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = saved.clone();
    app.on_save_account_notifications(move |account, on| log.borrow_mut().push((account, on)));
    let system = app.global::<SystemNotifications>();
    system.set_availability("allowed".into());
    system.set_badge_supported(true);
    app.set_notifications_enabled(true);
    app.set_unread_badge_enabled(true);
    app.set_settings_tab("Accounts".into());
    app.invoke_open_settings();
    let draw = show(&window, &app);
    let account = |protocol: &str, notifications: bool| {
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "person@example.com".into(),
            mail_protocol: protocol.into(),
            notifications,
            ..Default::default()
        }])));
        draw();
    };

    // POP3 has no instant updates, whose place the switch follows.
    for protocol in ["imap", "pop3", "graph"] {
        account(protocol, true);
        assert!(checked(&switch(&app, TITLE)), "{protocol}");
    }
    assert!(!shown(&app, ALL_OFF));
    switch(&app, TITLE).accessible_action(&AccessibilityAction::Default);
    assert_eq!(*saved.borrow(), [(1, false)]);
    account("imap", false);
    assert!(!checked(&switch(&app, TITLE)));

    // The app icon still counts, which the switch decides too.
    app.set_notifications_enabled(false);
    account("imap", true);
    assert!(open(&app) && checked(&switch(&app, TITLE)));
    app.set_unread_badge_enabled(false);
    account("imap", true);
    assert!(!open(&app) && !checked(&switch(&app, TITLE)));
    assert!(shown(&app, ALL_OFF));

    // The search finds it from another page.
    app.set_settings_tab("General".into());
    draw();
    search_settings(&app, TITLE);
    draw();
    assert_eq!(app.get_settings_tab(), "Accounts");
    assert!(has_switch(&app));

    // Nothing to choose where the app shows no notifications.
    system.set_availability("".into());
    draw();
    assert!(!has_switch(&app));
    app.hide().unwrap();
}

/// An account's card opens and closes by its header, on a phone too. A click
/// elsewhere in it, or on a switch that is closed, leaves it open.
#[test]
fn only_its_header_folds_an_accounts_card() {
    let (app, window) = window(1320, 3000);
    app.global::<SystemNotifications>()
        .set_availability("allowed".into());
    app.set_notifications_enabled(false);
    app.set_unread_badge_enabled(false);
    let accounts = ["one@example.com", "two@example.com"];
    app.set_connected_accounts(ModelRc::new(VecModel::from_iter((1..).zip(accounts).map(
        |(id, email)| AccountRow {
            id,
            email: email.into(),
            mail_protocol: "imap".into(),
            ..Default::default()
        },
    ))));
    app.set_settings_tab("Accounts".into());
    app.invoke_open_settings();
    let is_open = |app: &AppWindow| shown(app, "Hide account settings");

    for width in [1320, 390] {
        app.window().set_size(slint::PhysicalSize::new(width, 3000));
        let draw = show(&window, &app);
        draw();
        assert!(!is_open(&app), "{width}");
        // In the middle of the header, clear of its buttons.
        let mut header = centre(&labelled(&app, "Show account settings"));
        header.x = width as f32 / 2.0;
        click(&app, header);
        draw();
        assert!(is_open(&app), "a click on the header opens at {width}");

        // Down the card's edge, where it has no controls.
        let inner = WindowInner::from_pub(app.window());
        let card = ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                if item.accessible_role() == AccessibleRole::TabPanel && item.is_visible() {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .expect("the open card");
        let size = card.geometry();
        let top = card.map_to_window(size.origin);
        let below = (header.y - top.y) * 2.0 + 8.0;
        assert!(size.height() > 600.0, "{width}: {size:?}");
        for y in (below as i32..size.height() as i32).step_by(10) {
            click(&app, LogicalPosition::new(top.x + 6.0, top.y + y as f32));
            assert!(is_open(&app), "{width}: a click {y} px down folds the card");
        }

        let closed = switch(&app, "New mail notifications");
        assert_eq!(
            closed
                .accessible_string_property(AccessibleStringProperty::Enabled)
                .as_deref(),
            Some("false")
        );
        click(&app, centre(&closed));
        assert!(is_open(&app), "{width}: the closed switch folds the card");

        click(&app, header);
        draw();
        assert!(!is_open(&app), "a click on the header folds at {width}");
    }
    app.hide().unwrap();
}

/// A build without AI features has no pages for them.
#[test]
fn a_build_without_ai_has_no_pages_for_it() {
    let (app, window) = window(1320, 800);
    app.set_settings_tab("General".into());
    app.invoke_open_settings();
    let draw = show(&window, &app);
    for offered in [true, false] {
        app.global::<Ai>().set_offered(offered);
        app.global::<AgentAccess>().set_available(offered);
        draw();
        assert_eq!(shown(&app, "AI"), offered);
        assert_eq!(shown(&app, "AI agents"), offered);
        assert!(shown(&app, "Translation"));
    }
    app.hide().unwrap();
}

/// A build without Google Translate lists the other services, and each still
/// shows its own fields.
#[test]
fn a_build_without_google_translate_shows_the_other_services() {
    let (app, window) = window(1320, 1600);
    let translation = app.global::<flectar_mail::Translation>();
    app.set_settings_tab("Translation".into());
    app.invoke_open_settings();
    let draw = show(&window, &app);
    for google in [true, false] {
        translation.set_google_offered(google);
        let mut services = vec!["DeepL", "Microsoft Translator"];
        if google {
            services.push("Google Translate");
        }
        services.extend(["LibreTranslate", "AI model"]);
        for (index, service) in (1..).zip(services) {
            translation.set_service_index(index);
            draw();
            assert!(select_showing(&app, service).is_some(), "{service}");
            let region = typed(&app, "Region, if your resource is regional").is_some();
            assert_eq!(region, service == "Microsoft Translator", "{service}");
            let address = typed(&app, "Server address").is_some();
            assert_eq!(address, service == "LibreTranslate", "{service}");
            assert_eq!(shown(&app, "AI settings"), service == "AI model");
            let key = typed(&app, "API key").is_some();
            let takes_key = ["DeepL", "Microsoft Translator", "Google Translate"];
            assert_eq!(key, takes_key.contains(&service), "{service}");
        }
    }
    app.hide().unwrap();
}

/// Why a sign-in failed stays where the person looks for the account: below
/// the buttons that add one, or in the card of the one that signs in again.
#[test]
fn a_failed_sign_in_shows_by_the_buttons_or_in_its_account() {
    let (app, window) = window(1320, 1600);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![
        AccountRow {
            id: 1,
            name: "First".into(),
            email: "first@example.com".into(),
            sync_error: "server said no".into(),
            ..Default::default()
        },
        AccountRow {
            id: 2,
            name: "Second".into(),
            email: "second@example.com".into(),
            ..Default::default()
        },
    ])));
    let draw = show(&window, &app);
    app.set_settings_tab("Accounts".into());
    app.invoke_open_settings();
    let fail = |account_id: i32, key: &str| {
        app.set_sign_in_failure_account(account_id);
        app.set_sign_in_failure(LocalizedMessage {
            key: key.into(),
            argument: "no answer".into(),
            ..Default::default()
        });
        draw();
    };
    let top = |label: &str| {
        let item = labelled(&app, label);
        item.map_to_window(item.geometry().origin).y
    };
    let own = "Mail synchronization error: server said no";
    draw();
    assert!(shown(&app, own));

    fail(-1, "OAuth failed: {}");
    assert!(top("Add mail account") < top("OAuth failed: no answer"));
    assert!(top("OAuth failed: no answer") < top(own));

    fail(1, "Reconnection failed: {}");
    assert!(shown(&app, "Reconnection failed: no answer"));
    assert!(top("Reconnection failed: no answer") < top("second@example.com"));
    assert!(!shown(&app, own));

    fail(2, "Reconnection failed: {}");
    assert!(top("Reconnection failed: no answer") > top(own));

    fail(-1, "");
    assert!(shown(&app, own));
    assert!(find(&app, "Reconnection failed").is_none());
    app.hide().unwrap();
}
