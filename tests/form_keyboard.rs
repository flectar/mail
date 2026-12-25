//! Every form has the keyboard while it is open (#1516): it takes the focus as
//! it opens, Tab and Shift+Tab stay inside, Escape closes it, and screen
//! readers hear its name. On a phone only the forms that are there to type in
//! bring up its keyboard. Escape first ends what is open inside a form, and a
//! question over one that is called off gives the focus back to the field it
//! came from. A word that an input method hasn't finished counts as typed for
//! the button that needs its field filled (#1522).

use flectar_mail::{
    AccountImport, AccountMailPreferences, AccountRow, AppWindow, CalendarConnectionRow,
    CalendarEditorCalendars, CalendarEditorForm, CalendarEditorTarget, CalendarEditorTimes,
    CompanyDirectory, ComposerUi, ContactImport, EmailTemplateRow, FilesUi, FormFocus,
    InstalledFonts, MailAttachments, MailRules, MailboxRow, MenuCommands, MotionSettings,
    MovePickerUi, ProfileEditor, SavedSearchUi, SidebarRow, SidebarRowKind, SyncUi, TemplateForm,
    UnsavedChanges, UnsavedForm, Unsubscribe, WhenUi,
};
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::input::{InternalKeyEvent, KeyEventType};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip, TextInput};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, SharedString, VecModel};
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

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

struct App {
    app: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
}

impl App {
    /// The app's window with two accounts, on a computer.
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        flectar_mail::form_focus::connect(&app);
        app.global::<MotionSettings>().set_enabled(false);
        app.window().set_size(slint::PhysicalSize::new(1320, 900));
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(model(vec![
            AccountRow {
                id: 1,
                name: "Alex Morgan".into(),
                email: "alex@example.com".into(),
                provider: "generic".into(),
                mail_protocol: "imap".into(),
                opens_shared_mailboxes: true,
                ..Default::default()
            },
            AccountRow {
                id: 2,
                name: "Sam Rivera".into(),
                email: "sam@example.net".into(),
                provider: "jmap".into(),
                mail_protocol: "jmap".into(),
                jmap_contacts: true,
                jmap_contacts_enabled: true,
                calendar_connections: model(vec![CalendarConnectionRow {
                    id: 1,
                    kind: "jmap".into(),
                    calendar_count: 2,
                    enabled: true,
                    ..Default::default()
                }]),
                ..Default::default()
            },
        ]));
        app.set_sidebar_rows(model(vec![SidebarRow {
            key: "new-folder-1".into(),
            kind: SidebarRowKind::NewFolder,
            mailbox: MailboxRow {
                account_id: 1,
                is_selectable: true,
                ..Default::default()
            },
            open: true,
            show_row: true,
            ..Default::default()
        }]));
        app.set_active_view("mail".into());
        close_from_rust(&app);
        app.show().unwrap();
        app.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        let app = Self { app, window };
        app.settle();
        app
    }

    /// Runs the change handlers and draws a few frames: one creates what has
    /// just opened, and the next takes in what that changed.
    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            // Only what changed is drawn.
            self.window.request_redraw();
            let size = self.window.size();
            self.window.draw_if_needed(|renderer| {
                let width = size.width as usize;
                let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
                renderer.render(&mut pixels, width);
            });
        }
    }

    fn key(&self, key: impl Into<SharedString>) {
        self.send(key);
        self.settle();
    }

    /// Tab or Shift+Tab, which only move the focus, so nothing is drawn.
    fn step(&self, key: Key) {
        self.send(key);
        slint::platform::update_timers_and_animations();
    }

    fn send(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.app
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.app
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }

    /// A word that an input method is still at, in the field with the focus.
    fn compose_word(&self, word: &str) {
        let compose = InternalKeyEvent {
            event_type: KeyEventType::UpdateComposition,
            preedit_text: word.into(),
            ..Default::default()
        };
        self.app
            .window()
            .dispatch_event(WindowEvent::internal(compose));
        self.settle();
    }

    fn focused(&self) -> Option<ItemRc> {
        WindowInner::from_pub(self.app.window())
            .focus_item
            .borrow()
            .upgrade()
    }

    /// The name of the closest form or question that holds the focus.
    fn focused_form(&self) -> Option<String> {
        let mut item = self.focused();
        while let Some(current) = item {
            if current.accessible_role() == AccessibleRole::Groupbox
                && let Some(name) = label(&current)
            {
                return Some(name);
            }
            item = current.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        None
    }

    /// What screen readers call the control with the focus.
    fn focused_label(&self) -> String {
        self.focused()
            .and_then(|item| label(&item))
            .unwrap_or_default()
    }

    /// Whether the focus would bring up a phone's keyboard.
    fn keyboard_up(&self) -> bool {
        self.focused()
            .is_some_and(|item| item.downcast::<TextInput>().is_some())
    }

    /// The first control that fits and is not hidden, though a page may have to
    /// scroll to show it.
    fn find(&self, matches: impl Fn(&ItemRc) -> bool) -> Option<ItemRc> {
        let inner = WindowInner::from_pub(self.app.window());
        let mut roots: Vec<_> = inner
            .active_popups()
            .iter()
            .map(|popup| popup.component.clone())
            .collect();
        roots.push(inner.component());
        roots.into_iter().find_map(|root| {
            ItemRc::new_root(root).visit_descendants(|item| {
                if !hidden(item) && matches(item) {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
        })
    }

    fn shows_form(&self, name: &str) -> bool {
        self.find(|item| {
            item.accessible_role() == AccessibleRole::Groupbox
                && label(item).as_deref() == Some(name)
        })
        .is_some()
    }

    /// The last of the shown buttons with this label, which is the open
    /// form's.
    fn button(&self, name: &str) -> Result<ItemRc, String> {
        let last = RefCell::new(None);
        let _ = self.find(|item| {
            if item.accessible_role() == AccessibleRole::Button
                && label(item).as_deref() == Some(name)
            {
                last.replace(Some(item.clone()));
            }
            false
        });
        last.into_inner()
            .ok_or_else(|| format!("no button is called {name:?}"))
    }

    /// Clicks in the middle of a control.
    fn click(&self, item: &ItemRc) {
        let area = item.geometry();
        let place = item.map_to_window(area.center());
        let position = slint::LogicalPosition::new(place.x, place.y);
        let button = slint::platform::PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.app.window().dispatch_event(event);
        }
        self.settle();
    }

    /// Presses the shown control with this label, as a screen reader does.
    fn press(&self, name: &str) -> Opened {
        self.press_where(name, |label| label == name)
    }

    /// Presses the last of the shown controls with this label.
    fn press_last(&self, name: &str) -> Opened {
        let count = Cell::new(0);
        let _ = self.find(|item| {
            count.set(count.get() + usize::from(can_press(item, |label| label == name)));
            false
        });
        let left = Cell::new(count.get());
        self.press_item(name, |item| {
            let fits = can_press(item, |label| label == name);
            left.set(left.get() - usize::from(fits));
            fits && left.get() == 0
        })
    }

    /// Presses the row of a list whose label starts with its name.
    fn press_row(&self, name: &str) -> Opened {
        self.press_where(name, |label| label.starts_with(name))
    }

    fn press_where(&self, name: &str, matches: impl Fn(&str) -> bool) -> Opened {
        self.press_item(name, |item| can_press(item, &matches))
    }

    fn press_item(&self, name: &str, matches: impl Fn(&ItemRc) -> bool) -> Opened {
        self.find(matches)
            .ok_or_else(|| format!("nothing to press is called {name:?}"))?
            .accessible_action(&AccessibilityAction::Default);
        self.settle();
        Ok(())
    }

    fn settings(&self, tab: &str) {
        self.app.set_settings_tab(tab.into());
        self.app.invoke_open_settings();
        self.settle();
    }

    fn account(&self, id: i32) {
        self.app.set_settings_open_account(id);
        self.settings("Accounts");
    }

    fn compose(&self) {
        let composer = self.app.global::<ComposerUi>();
        composer.set_body("Hello there".into());
        composer.set_open(true);
        self.settle();
    }

    /// The picture or block the message has is selected.
    fn select_object(&self) {
        let composer = self.app.global::<ComposerUi>();
        composer.set_editor_object_width(200.0);
        composer.set_editor_object_height(120.0);
        composer.set_editor_object_shown(true);
        self.settle();
    }

    /// Back to the mail, with nothing open.
    fn reset(&self) {
        let composer = self.app.global::<ComposerUi>();
        composer.set_editor_object_shown(false);
        composer.set_active_image_size("".into());
        composer.set_active_layout(false);
        composer.set_open(false);
        self.app.set_calendar_editor_open(false);
        self.app.set_settings_open_account(-1);
        self.app.invoke_close_settings();
        self.app.set_active_view("mail".into());
        self.settle();
    }
}

fn hidden(item: &ItemRc) -> bool {
    let mut current = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(ancestor) = current {
        if ancestor.downcast::<Clip>().is_some_and(|clip| {
            let clip = clip.as_pin_ref();
            clip.is_visibility_clip() && clip.clip()
        }) {
            return true;
        }
        current = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    false
}

fn can_press(item: &ItemRc, matches: impl Fn(&str) -> bool) -> bool {
    label(item).is_some_and(|label| matches(&label))
        && item
            .supported_accessibility_actions()
            .contains(SupportedAccessibilityAction::Default)
}

fn label(item: &ItemRc) -> Option<String> {
    item.accessible_string_property(AccessibleStringProperty::Label)
        .map(|label| label.to_string())
        .filter(|label| !label.is_empty())
}

/// Some dialogs close through their controllers in Rust. These stand in for
/// them.
fn close_from_rust(app: &AppWindow) {
    let weak = app.as_weak();
    app.global::<Unsubscribe>().on_close(move || {
        let app = weak.unwrap();
        app.global::<Unsubscribe>().set_stage("".into());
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
    let weak = app.as_weak();
    app.global::<AccountImport>().on_close(move || {
        let app = weak.unwrap();
        app.global::<AccountImport>().set_open(false);
    });
    let weak = app.as_weak();
    app.global::<CompanyDirectory>().on_close(move || {
        let app = weak.unwrap();
        app.global::<CompanyDirectory>().set_account_id(-1);
    });
    let weak = app.as_weak();
    app.global::<MailRules>().on_close(move || {
        let app = weak.unwrap();
        app.global::<MailRules>().set_editing(false);
    });
    let weak = app.as_weak();
    app.global::<MailAttachments>()
        .on_command(move |command, _| {
            let app = weak.unwrap();
            if command == "close" {
                app.global::<MailAttachments>().set_open(false);
            }
        });
    // Closing asks about nothing in these.
    app.global::<CalendarEditorForm>().on_unchanged(|| true);
}

type Opened = Result<(), String>;

/// A form: its name, what opens it and whether typing is what it is for, so
/// that a phone's keyboard comes up with it.
type Form = (&'static str, fn(&App) -> Opened, bool);

const FORMS: [Form; 39] = [
    // Over mail.
    ("New folder", |app| app.press("New folder"), true),
    (
        "Save search",
        |app| {
            app.app.global::<SavedSearchUi>().set_stage("save".into());
            Ok(())
        },
        true,
    ),
    (
        "Move to",
        |app| {
            app.app.global::<MovePickerUi>().set_open(true);
            Ok(())
        },
        false,
    ),
    (
        "Snooze until",
        |app| {
            app.app.global::<WhenUi>().set_open(true);
            Ok(())
        },
        false,
    ),
    (
        "Unsubscribe from Weekly news?",
        |app| {
            let unsubscribe = app.app.global::<Unsubscribe>();
            unsubscribe.set_sender("Weekly news".into());
            unsubscribe.set_stage("confirm".into());
            Ok(())
        },
        false,
    ),
    (
        "Import contacts",
        |app| {
            app.app.global::<ContactImport>().set_stage("review".into());
            Ok(())
        },
        false,
    ),
    (
        "Import accounts and mail",
        |app| {
            let import = app.app.global::<AccountImport>();
            import.set_stage("choose".into());
            import.set_open(true);
            Ok(())
        },
        false,
    ),
    (
        "Company directory",
        |app| {
            let directory = app.app.global::<CompanyDirectory>();
            directory.set_connected(true);
            directory.set_account_id(1);
            Ok(())
        },
        true,
    ),
    (
        "Quarterly plan.pdf",
        |app| {
            let attachments = app.app.global::<MailAttachments>();
            attachments.set_name("Quarterly plan.pdf".into());
            attachments.set_open(true);
            Ok(())
        },
        false,
    ),
    (
        "OpenPGP message",
        |app| {
            app.app
                .global::<AccountMailPreferences>()
                .set_reader_open(true);
            Ok(())
        },
        false,
    ),
    // In the calendar.
    (
        "New calendar event",
        |app| {
            app.app.set_active_view("calendar".into());
            app.app.set_calendar_event_editing(false);
            app.app.set_calendar_editor_open(true);
            Ok(())
        },
        true,
    ),
    (
        "Edit calendar event",
        |app| {
            app.app.set_active_view("calendar".into());
            app.app.set_calendar_event_editing(true);
            app.app.set_calendar_editor_open(true);
            Ok(())
        },
        false,
    ),
    // In files.
    (
        "New folder",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("folder".into());
            Ok(())
        },
        true,
    ),
    (
        "Rename",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("rename".into());
            Ok(())
        },
        false,
    ),
    (
        "Manage file",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("manage".into());
            Ok(())
        },
        false,
    ),
    (
        "Connect storage",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_setup_open(true);
            Ok(())
        },
        false,
    ),
    // In the composer.
    (
        "Add link",
        |app| {
            app.compose();
            let composer = app.app.global::<ComposerUi>();
            composer.set_selection_start(0);
            composer.set_selection_end(5);
            app.settle();
            let commands = app.app.global::<MenuCommands>();
            commands.set_command("format".into());
            commands.set_argument("link".into());
            commands.set_asked(commands.get_asked() + 1);
            Ok(())
        },
        true,
    ),
    (
        "Alt text",
        |app| {
            app.compose();
            let composer = app.app.global::<ComposerUi>();
            composer.set_active_image_size("small".into());
            app.select_object();
            app.press("Alt text")
        },
        true,
    ),
    (
        "Edit HTML",
        |app| {
            app.compose();
            app.app.global::<ComposerUi>().set_active_layout(true);
            app.select_object();
            app.press("Edit HTML")
        },
        true,
    ),
    (
        "Translate the message",
        |app| {
            app.compose();
            app.app.global::<ComposerUi>().set_translate_open(true);
            Ok(())
        },
        false,
    ),
    // In Settings.
    (
        "Sign-in settings",
        |app| {
            app.settings("Accounts");
            app.app.set_oauth_setup_open(true);
            Ok(())
        },
        false,
    ),
    (
        "Connect a mail account",
        |app| {
            app.settings("Accounts");
            app.app.set_account_form_open(true);
            Ok(())
        },
        false,
    ),
    (
        "Create profile",
        |app| {
            app.settings("Accounts");
            app.press("Add profile")
        },
        false,
    ),
    (
        "Add CalDAV calendar",
        |app| {
            app.settings("Accounts");
            app.app.set_caldav_account_id(1);
            Ok(())
        },
        false,
    ),
    (
        "Connect CardDAV",
        |app| {
            app.account(1);
            app.press("Connect")
        },
        true,
    ),
    (
        "Choose a profile for Alex Morgan",
        |app| {
            app.account(1);
            app.press("No profile")
        },
        false,
    ),
    (
        "Add a shared mailbox",
        |app| {
            app.account(1);
            app.press("Add a shared mailbox")
        },
        true,
    ),
    (
        "Folders of alex@example.com",
        |app| {
            app.account(1);
            app.press_last("Choose…")
        },
        false,
    ),
    (
        "Special folders of alex@example.com",
        |app| {
            app.account(1);
            app.press("Choose…")
        },
        false,
    ),
    (
        "Address books of sam@example.net",
        |app| {
            app.account(2);
            app.press("Address books")
        },
        false,
    ),
    (
        "Calendars of sam@example.net",
        |app| {
            app.account(2);
            app.press("Calendars")
        },
        false,
    ),
    (
        "Default sender identity",
        |app| {
            app.account(1);
            app.app
                .global::<AccountMailPreferences>()
                .set_default_sender_picker_open(true);
            Ok(())
        },
        false,
    ),
    (
        "Installed fonts",
        |app| {
            app.app.global::<InstalledFonts>().set_offered(true);
            app.app.set_compose_font("Example Sans".into());
            app.settings("General");
            app.app.set_settings_general_tab(2);
            app.settle();
            app.press_last("Installed font")
        },
        false,
    ),
    (
        "New rule",
        |app| {
            app.settings("Rules");
            app.app.global::<MailRules>().set_editing(true);
            Ok(())
        },
        false,
    ),
    (
        "Shortcut for Compose a new message",
        |app| {
            app.settings("Shortcuts");
            app.press_row("Compose a new message,")
        },
        false,
    ),
    (
        "Redeem a code",
        |app| {
            app.settings("Sync");
            app.app.global::<SyncUi>().set_dialog("redeem".into());
            Ok(())
        },
        false,
    ),
    (
        "Add a device",
        |app| {
            app.settings("Sync");
            app.app.global::<SyncUi>().set_dialog("invite".into());
            Ok(())
        },
        false,
    ),
    (
        "Connect this device",
        |app| {
            app.settings("Sync");
            app.app.global::<SyncUi>().set_dialog("join".into());
            Ok(())
        },
        false,
    ),
    (
        "Email templates",
        |app| {
            app.compose();
            app.press("Insert")?;
            app.press("Email template…")
        },
        false,
    ),
];

/// The controls a round of `key` stops at, from where the focus is.
fn round(app: &App, key: Key) -> Result<Vec<ItemRc>, String> {
    let name = app.focused_form();
    let mut stops: Vec<ItemRc> = Vec::new();
    for _ in 0..120 {
        app.step(key);
        if app.focused_form() != name {
            return Err(format!(
                "{key:?} leaves it for {:?} in {:?}",
                app.focused_label(),
                app.focused_form()
            ));
        }
        let Some(item) = app.focused() else {
            return Err(format!("{key:?} loses the focus"));
        };
        if stops.first() == Some(&item) {
            return Ok(stops);
        }
        if stops.contains(&item) {
            return Err(format!("{key:?} turns back at {:?}", app.focused_label()));
        }
        stops.push(item);
    }
    Err(format!("{key:?} never comes round"))
}

fn check(app: &App, (name, open, typing): Form, phone: bool) -> Result<(), String> {
    app.app.global::<FormFocus>().set_on_screen_keyboard(phone);
    open(app)?;
    app.settle();
    if !app.shows_form(name) {
        return Err("no form with this name opens".into());
    }
    if app.focused_form().as_deref() != Some(name) {
        return Err(format!(
            "opens with the focus on {:?} in {:?}",
            app.focused_label(),
            app.focused_form()
        ));
    }
    if phone && app.keyboard_up() != typing {
        return Err(format!("a phone's keyboard comes up: {}", !typing));
    }
    if !phone {
        let forward = round(app, Key::Tab)?;
        let mut back = round(app, Key::Backtab)?;
        back.reverse();
        if forward.len() != back.len() || !forward.iter().all(|stop| back.contains(stop)) {
            return Err(format!(
                "Tab stops at {} controls and Shift+Tab at {}",
                forward.len(),
                back.len()
            ));
        }
    }
    app.key(Key::Escape);
    if app.shows_form(name) {
        return Err("Escape doesn't close it".into());
    }
    Ok(())
}

fn check_all(phone: bool) {
    let app = App::new();
    let mut problems = Vec::new();
    for form in FORMS {
        if let Err(problem) = check(&app, form, phone) {
            problems.push(format!("{}: {problem}", form.0));
            // One that stays open would be in the way of the next.
            for _ in 0..3 {
                app.key(Key::Escape);
            }
        }
        app.reset();
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    app.app.hide().unwrap();
}

#[test]
fn every_form_holds_the_keyboard_until_escape() {
    check_all(false);
}

#[test]
fn a_phones_keyboard_comes_up_only_to_type() {
    check_all(true);
}

/// The event editor over the calendar, whose times read.
fn event(app: &App) {
    app.app.set_active_view("calendar".into());
    let times = app.app.global::<CalendarEditorTimes>();
    times.set_start_date("2026-10-19".into());
    times.set_end_date("2026-10-19".into());
    let calendars = app.app.global::<CalendarEditorCalendars>();
    calendars.set_labels(model(vec!["Home".into(), "Work".into()]));
    calendars.set_targets(model(vec![CalendarEditorTarget::default(); 2]));
    app.app.set_calendar_editor_open(true);
    app.settle();
}

#[test]
fn escape_first_ends_what_is_open_in_a_form() {
    let app = App::new();
    event(&app);

    // A date picker and a select's list.
    for opener in ["Choose start date", "Calendar"] {
        // The app's own Calendar button comes first.
        app.press_last(opener).unwrap();
        let popups = || {
            WindowInner::from_pub(app.app.window())
                .active_popups()
                .len()
        };
        assert_eq!(popups(), 1, "{opener} opens");
        app.key(Key::Escape);
        assert_eq!(popups(), 0, "Escape closes {opener}");
        assert!(app.app.get_calendar_editor_open(), "and not the form");
    }

    // A word that an input method hasn't finished.
    app.press("Event title").ok();
    while app.focused_label() != "Event title" {
        app.key(Key::Tab);
    }
    app.compose_word("会議");
    app.key(Key::Escape);
    assert!(
        app.app.get_calendar_editor_open(),
        "Escape ends the word and not the form"
    );
    assert_eq!(app.app.get_calendar_event_title(), "会議");
    app.key(Key::Escape);
    assert!(
        !app.app.get_calendar_editor_open(),
        "the next one closes the form"
    );
    app.app.hide().unwrap();
}

/// Escape closes the email templates whichever of their buttons was used
/// (#1609).
#[test]
fn escape_closes_the_templates_after_their_buttons() {
    let app = App::new();
    let composer = app.app.global::<ComposerUi>();
    composer.on_save_template(|_, _, _, _, _| true);
    let weak = app.app.as_weak();
    composer.on_delete_template(move |_| {
        let app = weak.unwrap();
        app.global::<ComposerUi>().set_templates(model(Vec::new()));
        true
    });
    app.compose();
    for buttons in [
        &["Edit template"][..],
        &["Edit template", "Cancel"],
        &["Edit template", "Save template"],
        &["New template", "Cancel"],
        &["Delete template", "Cancel"],
        &["Delete template", "Delete"],
    ] {
        composer.set_templates(model(vec![EmailTemplateRow {
            id: 1,
            name: "Reply".into(),
            subject: "Hello".into(),
            ..Default::default()
        }]));
        app.press("Insert").unwrap();
        app.press("Email template…").unwrap();
        for button in buttons {
            app.click(&app.button(button).unwrap());
        }
        // From a template that is still being edited, back to the list first.
        if app.app.global::<TemplateForm>().get_editing() {
            app.key(Key::Escape);
            assert!(app.shows_form("Email templates"), "{buttons:?}");
        }
        app.key(Key::Escape);
        assert!(!app.shows_form("Email templates"), "{buttons:?}");
        assert!(composer.get_open(), "{buttons:?} leave the message open");
    }
    app.app.hide().unwrap();
}

/// Escape closes a dialog in Files before the preview behind it (#1627).
#[test]
fn escape_closes_a_files_dialog_before_the_preview() {
    let app = App::new();
    app.app.set_active_view("files".into());
    let files = app.app.global::<FilesUi>();
    for (dialog, name) in [
        ("folder", "New folder"),
        ("rename", "Rename"),
        ("manage", "Manage file"),
    ] {
        files.set_preview_open(true);
        app.settle();
        files.set_dialog(dialog.into());
        app.settle();
        assert_eq!(app.focused_form().as_deref(), Some(name));
        app.key(Key::Escape);
        assert_eq!(files.get_dialog(), "", "Escape closes {name}");
        assert!(files.get_preview_open(), "and not the preview behind it");
        app.key(Key::Escape);
        assert!(!files.get_preview_open(), "the next one closes the preview");
    }
    app.app.hide().unwrap();
}

#[test]
fn keep_editing_returns_to_the_field() {
    let app = App::new();
    app.app
        .global::<CalendarEditorForm>()
        .on_unchanged(|| false);
    event(&app);
    app.key(Key::Tab);
    assert_eq!(app.focused_label(), "Location");

    // By Escape, by its button and by Back.
    let answers: [&dyn Fn(); 3] = [
        &|| app.key(Key::Escape),
        &|| app.press("Keep editing").unwrap(),
        &|| {
            assert!(app.app.invoke_navigate_back());
            app.settle();
        },
    ];
    for answer in answers {
        app.key(Key::Escape);
        assert!(
            app.app.global::<CalendarEditorForm>().get_confirm_discard(),
            "Escape asks about the changes"
        );
        assert_ne!(app.focused_label(), "Location", "the question has the keys");
        answer();
        assert!(!app.app.global::<CalendarEditorForm>().get_confirm_discard());
        assert_eq!(app.focused_label(), "Location");
    }

    // The profile editor, whose question the app's window asks.
    app.reset();
    app.settings("Accounts");
    app.press("Add profile").unwrap();
    app.app.global::<ProfileEditor>().set_name("Home".into());
    app.key(Key::Tab);
    let field = app.focused();
    app.key(Key::Escape);
    assert!(app.focused() != field, "the question has the keys");
    app.key(Key::Escape);
    assert!(app.app.global::<ProfileEditor>().get_open());
    assert!(app.focused() == field, "and gives them back");
    app.app.global::<ProfileEditor>().set_open(false);

    // A contact, which is a page and not a dialog.
    app.reset();
    app.app.set_active_view("contacts".into());
    app.app.set_contact_has_selection(true);
    app.app.set_contact_id(3);
    app.app.invoke_show_contact_editor();
    app.settle();
    let in_a_field = || app.keyboard_up() && !app.focused_label().starts_with("Search");
    for _ in 0..80 {
        if !in_a_field() {
            app.step(Key::Tab);
        }
    }
    assert!(in_a_field(), "Tab comes to a field of the contact");
    let field = app.focused();
    app.app
        .global::<UnsavedChanges>()
        .invoke_ask(UnsavedForm::Contact);
    app.settle();
    assert!(app.focused() != field, "the question has the keys");
    app.key(Key::Escape);
    assert!(app.focused() == field, "and gives them back");
    app.app.hide().unwrap();
}

/// A form whose button is gray until fields are filled: what opens it, those
/// fields in the order Tab reaches them, and the button.
type Filled = (
    &'static str,
    fn(&App) -> Opened,
    &'static [&'static str],
    &'static str,
);

const FILLED: [Filled; 14] = [
    (
        "an event",
        |app| {
            event(app);
            Ok(())
        },
        &["Event title"],
        "Create",
    ),
    (
        "a mail folder",
        |app| app.press("New folder"),
        &["Name"],
        "Create folder",
    ),
    (
        "a saved search",
        |app| {
            app.app.global::<SavedSearchUi>().set_stage("save".into());
            Ok(())
        },
        &["Name", "Search for"],
        "Save",
    ),
    (
        "a folder in Files",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("folder".into());
            Ok(())
        },
        &["Name"],
        "Save",
    ),
    (
        "a link",
        |app| {
            app.compose();
            let composer = app.app.global::<ComposerUi>();
            composer.set_selection_start(0);
            composer.set_selection_end(5);
            app.settle();
            let commands = app.app.global::<MenuCommands>();
            commands.set_command("format".into());
            commands.set_argument("link".into());
            commands.set_asked(commands.get_asked() + 1);
            Ok(())
        },
        &["Link address"],
        "Apply",
    ),
    (
        "an email template",
        |app| {
            app.compose();
            app.press("Insert")?;
            app.press("Email template…")?;
            app.app.global::<TemplateForm>().set_editing(true);
            Ok(())
        },
        &["Template name", "Subject (optional)"],
        "Save template",
    ),
    (
        "a template's message",
        |app| {
            app.compose();
            app.press("Insert")?;
            app.press("Email template…")?;
            let form = app.app.global::<TemplateForm>();
            form.set_name("Reply".into());
            form.set_subject("".into());
            form.set_editing(true);
            Ok(())
        },
        &["Template message"],
        "Save template",
    ),
    (
        "a mail account",
        |app| {
            app.settings("Accounts");
            app.app.set_account_form_open(true);
            for clear in [
                AppWindow::set_account_email,
                AppWindow::set_account_password,
                AppWindow::set_incoming_host,
                AppWindow::set_smtp_host,
            ] {
                clear(&app.app, "".into());
            }
            Ok(())
        },
        &[
            "Email address",
            "Password or app password",
            "IMAP server",
            "SMTP server",
        ],
        "Connect account",
    ),
    (
        "a profile",
        |app| {
            app.settings("Accounts");
            app.press("Add profile")
        },
        &["Profile name"],
        "Create profile",
    ),
    (
        "a CalDAV calendar",
        |app| {
            app.settings("Accounts");
            app.app.set_caldav_account_id(1);
            Ok(())
        },
        &["Server address", "App password"],
        "Connect",
    ),
    (
        "CardDAV contacts",
        |app| {
            app.account(1);
            app.press("Connect")
        },
        &["Server address", "App password"],
        "Connect",
    ),
    (
        "a shared mailbox",
        |app| {
            app.account(1);
            app.press("Add a shared mailbox")
        },
        &["Email address or name"],
        "Add",
    ),
    (
        "a rule",
        |app| {
            app.settings("Rules");
            app.app.global::<MailRules>().set_editing(true);
            Ok(())
        },
        &["Name"],
        "Save rule",
    ),
    (
        "a code",
        |app| {
            app.settings("Sync");
            app.app.global::<SyncUi>().set_dialog("redeem".into());
            Ok(())
        },
        &["Code"],
        "Redeem",
    ),
];

fn check_filled(app: &App, (_, open, fields, button): Filled) -> Result<(), String> {
    open(app)?;
    app.settle();
    let gray = || {
        Ok::<_, String>(
            app.button(button)?
                .accessible_string_property(AccessibleStringProperty::Enabled)
                .is_some_and(|enabled| enabled == "false"),
        )
    };
    for field in fields {
        if !gray()? {
            return Err(format!("the button isn't gray before {field:?}"));
        }
        for _ in 0..60 {
            if app.focused_label() == *field && app.keyboard_up() {
                break;
            }
            app.step(Key::Tab);
        }
        if app.focused_label() != *field || !app.keyboard_up() {
            return Err(format!("no field is called {field:?}"));
        }
        app.compose_word("한");
    }
    if gray()? {
        return Err("the button is gray with every field filled".into());
    }
    // The input method takes the word back.
    app.compose_word("");
    if !gray()? {
        return Err("the button isn't gray once the word is gone".into());
    }
    Ok(())
}

#[test]
fn an_unfinished_word_fills_its_field() {
    let app = App::new();
    let mut problems = Vec::new();
    for form in FILLED {
        if let Err(problem) = check_filled(&app, form) {
            problems.push(format!("{}: {problem}", form.0));
        }
        for _ in 0..3 {
            app.key(Key::Escape);
        }
        app.reset();
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    app.app.hide().unwrap();
}

/// The word is in the event, whether the button is clicked or a screen reader
/// presses it.
#[test]
fn an_unfinished_word_is_saved() {
    let app = App::new();
    let saved = Rc::new(RefCell::new(Vec::new()));
    let (weak, titles) = (app.app.as_weak(), saved.clone());
    app.app.on_calendar_save_event(move |_| {
        let app = weak.unwrap();
        titles.borrow_mut().push(app.get_calendar_event_title());
        app.set_calendar_editor_open(false);
    });
    let presses: [&dyn Fn(); 2] = [&|| app.click(&app.button("Create").unwrap()), &|| {
        app.press("Create").unwrap()
    }];
    for press in presses {
        app.app.set_calendar_event_title("".into());
        event(&app);
        assert_eq!(app.focused_label(), "Event title");
        app.compose_word("한");
        press();
        app.reset();
    }
    assert_eq!(*saved.borrow(), ["한", "한"]);
    app.app.hide().unwrap();
}
