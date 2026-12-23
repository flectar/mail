//! Window-level input and layout for Mail and Settings. Opening Settings
//! replaces the current screen until the user returns to it.

use flectar_mail::{
    AccountRow, AppWindow, CalendarDescription, CalendarEditorCalendars, CalendarEditorForm,
    CalendarEditorTarget, ComposerUi, EmailRow, InstalledFonts, LayoutMetrics, MailDragApi,
    MailListEntry, MailListNavigation, MailNavigationTarget, MotionSettings, SearchChoice,
    SidebarRow, SidebarRowKind, SwipeSettings, TabRow, TabsUi, UiDirection,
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

// The accessible label can include directional isolates around each value.
fn mail_row(app: &AppWindow, id: i32) -> Option<ItemRc> {
    let name = format!("mail-row-{id}");
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Id)
                .as_deref()
                == Some(name.as_str())
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The visible button named `label`.
fn button(app: &AppWindow, label: &str) -> ItemRc {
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
        .unwrap_or_else(|| panic!("no visible button {label:?}"))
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
    // Cross the drag threshold before entering the destination.
    for position in [LogicalPosition::new((from.x + to.x) / 2., from.y), to] {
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
fn changing_the_display_language_moves_settings_and_returns_to_the_same_mail() {
    let (app, window) = window(1320, 900);
    app.set_language_choices(ModelRc::new(VecModel::from(vec![
        "English".into(),
        "العربية".into(),
    ])));
    app.set_language_codes(ModelRc::new(VecModel::from(vec!["en".into(), "ar".into()])));
    app.set_language_mode("en".into());
    // Simulate the host applying a catalog without requiring its translation.
    let weak = app.as_weak();
    app.on_save_language(move |code| {
        let app = weak.unwrap();
        let rtl = code == "ar";
        app.set_language_index(i32::from(rtl));
        app.global::<UiDirection>().set_rtl(rtl);
    });
    let draw = show(&window, &app);
    for (from, to, end, rtl) in [
        ("English", "العربية", Key::End, true),
        ("العربية", "English", Key::Home, false),
    ] {
        click(&app, centre(&button(&app, "Settings")));
        app.set_settings_general_tab(3);
        draw();
        let language = select_showing(&app, from).unwrap();
        assert_eq!(
            language
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref(),
            Some("Display language")
        );
        click(&app, centre(&language));
        draw();
        key(&app, end);
        key(&app, Key::Return);
        draw();

        assert_eq!(app.global::<UiDirection>().get_rtl(), rtl);
        let language = select_showing(&app, to).unwrap();
        assert_eq!(
            centre(&button(&app, "Accounts")).x > centre(&language).x,
            rtl
        );
        assert_eq!(app.get_settings_general_tab(), 3);
        click(&app, centre(&button(&app, "Settings")));
        draw();
        assert_eq!(app.get_active_view(), "mail");
        assert!(mail_row(&app, 1).is_some());
    }
    app.hide().unwrap();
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
    click(&app, centre(&button(&app, "Settings")));
    draw();
    assert_eq!(app.get_active_view(), "settings");
    assert_eq!(app.get_settings_return_view(), "mail");
    assert!(checked(&button(&app, "Settings")));
    assert!(!checked(&button(&app, "Mail")));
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
    click(&app, centre(&button(&app, "Settings")));
    draw();
    assert_eq!(app.get_active_view(), "mail");
    assert!(checked(&button(&app, "Mail")));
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
    click(&app, centre(&button(&app, "Contacts")));
    assert_eq!(app.get_active_view(), "contacts");
    app.hide().unwrap();
}

/// A live direction change preserves the list preference. The divider takes
/// physical input at its new position and reports the same widths to Settings.
#[test]
fn the_mail_divider_resizes_the_list_from_either_side() {
    let (app, window) = window(1320, 800);
    let saved = Rc::new(RefCell::new(Vec::new()));
    let log = saved.clone();
    app.on_save_workspace_list_pane_width(move |width| log.borrow_mut().push(width));
    let draw = show(&window, &app);
    let metrics = app.global::<LayoutMetrics>();
    let minimum = metrics.get_list_pane_width();
    let step = metrics.get_pane_resize_keyboard_step();
    let divider = labelled(&app, "Message list width");
    let start = centre(&divider);
    drag(&app, start, 80.);
    key(&app, Key::RightArrow);
    assert_eq!(*saved.borrow(), [minimum + 80., minimum + 80. + step]);
    draw();
    let before = centre(&divider);

    app.global::<UiDirection>().set_rtl(true);
    draw();
    assert_eq!(centre(&divider).x, 1320. - before.x);
    assert_eq!(app.get_workspace_list_pane_width(), minimum + 80. + step);
    assert_eq!(saved.borrow().len(), 2);

    key(&app, Key::Home);
    draw();
    assert_eq!(centre(&divider).x, 1320. - start.x);
    saved.borrow_mut().clear();
    drag(&app, centre(&divider), -80.);
    key(&app, Key::LeftArrow);
    assert_eq!(*saved.borrow(), [minimum + 80., minimum + 80. + step]);
    key(&app, Key::RightArrow);
    assert_eq!(app.get_workspace_list_pane_width(), minimum + 80.);
    divider.accessible_action(&AccessibilityAction::Increment);
    assert_eq!(app.get_workspace_list_pane_width(), minimum + 80. + step);
    divider.accessible_action(&AccessibilityAction::Decrement);
    assert_eq!(app.get_workspace_list_pane_width(), minimum + 80.);
    key(&app, Key::End);
    draw();
    assert_eq!(
        centre(&divider).x,
        metrics.get_detail_pane_min_width() + metrics.get_divider_width() / 2.
    );
    divider.accessible_action(&AccessibilityAction::SetValue("0".into()));
    assert_eq!(app.get_workspace_list_pane_width(), minimum);
    draw();

    let settings = centre(&button(&app, "Settings"));
    assert!(settings.x > 1320. / 2.);
    click(&app, settings);
    draw();
    assert_eq!(app.get_active_view(), "settings");
    app.hide().unwrap();
}

fn show_inbox_folder(app: &AppWindow) {
    app.set_sidebar_rows(ModelRc::new(VecModel::from(vec![SidebarRow {
        kind: SidebarRowKind::UnifiedInbox,
        show_row: true,
        ..Default::default()
    }])));
}

#[test]
fn mail_can_be_dragged_to_the_folder_on_either_side() {
    let (app, window) = window(1320, 800);
    app.set_selected_scope("Unified Starred".into());
    show_inbox_folder(&app);
    let api = app.global::<MailDragApi>();
    api.on_make_transfer(|id, _| {
        let mut data = slint::DataTransfer::default();
        data.set_user_data(Rc::new(id));
        data
    });
    api.on_can_drop_on_mailbox(|_, scope, _, _| scope == "Unified Inbox");
    let dropped = Rc::new(Cell::new(0));
    let received = dropped.clone();
    api.on_drop_on_mailbox(move |data, scope, _, _| {
        assert_eq!(scope, "Unified Inbox");
        received.set(*data.user_data().unwrap().downcast::<i32>().unwrap());
        true
    });
    let draw = show(&window, &app);
    for rtl in [false, true] {
        app.global::<UiDirection>().set_rtl(rtl);
        draw();
        let folder = centre(&button(&app, "Inbox"));
        let row = centre(&mail_row(&app, 1).unwrap());
        let divider = centre(&labelled(&app, "Message list width"));
        assert_eq!(folder.x > row.x, rtl);
        assert_eq!(row.x > divider.x, rtl);
        drag_to(&app, row, folder);
        assert_eq!(dropped.take(), 1);
    }
    app.hide().unwrap();
}

/// Opening the folder drawer leaves a strip of the list behind a dismissible
/// scrim on the opposite edge. Both targets move with the direction.
#[test]
fn the_folder_drawer_and_its_backdrop_swap_edges() {
    let (app, window) = window(390, 844);
    show_inbox_folder(&app);
    let selected = Rc::new(RefCell::new(String::new()));
    let clicked = selected.clone();
    app.on_select_scope(move |scope| *clicked.borrow_mut() = scope.to_string());
    let draw = show(&window, &app);
    for rtl in [false, true] {
        app.global::<UiDirection>().set_rtl(rtl);
        draw();
        let open = centre(&button(&app, "Show folders"));
        click(&app, open);
        draw();
        let inbox = centre(&button(&app, "Inbox"));
        assert_eq!(inbox.x > 195., rtl);
        click(
            &app,
            LogicalPosition::new(if rtl { 24. } else { 366. }, inbox.y),
        );
        draw();
        assert!(selected.borrow().is_empty());
        assert!(!app.invoke_system_back_requested(), "drawer stayed open");

        click(&app, open);
        draw();
        click(&app, inbox);
        assert_eq!(*selected.borrow(), "Unified Inbox");
        selected.borrow_mut().clear();
    }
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
        click(&app, centre(&button(&app, "New event")));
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

    search_settings(&app, "gesture");
    draw();
    assert!(shown(&app, "Swipe left"));
    app.window().set_size(slint::PhysicalSize::new(1320, 800));
    let draw = show(&window, &app);
    draw();
    assert!(!shown(&app, "Swipe left"));
    app.hide().unwrap();
}

/// Types `query` into Settings' search, in place of what it held.
fn search_settings(app: &AppWindow, query: &str) {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            let is_input = item
                .accessible_string_property(AccessibleStringProperty::Value)
                .is_some();
            if is_input && label.as_deref() == Some("Search settings") {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .expect("no settings search field")
        .accessible_action(&AccessibilityAction::SetValue(query.into()));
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
