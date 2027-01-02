//! Every form has the keyboard while it is open (#1516): it takes the focus as
//! it opens, Tab and Shift+Tab stay inside, Escape closes it, and screen
//! readers hear its name. On a phone only the forms that are there to type in
//! bring up its keyboard. Escape first ends what is open inside a form, and a
//! question over one that is called off gives the focus back to the field it
//! came from. A word that an input method hasn't finished counts as typed for
//! the button that needs its field filled (#1522).

use flectar_mail::{
    AccountDiscovery, AccountImport, AccountMailPreferences, AccountRow, AddressBooksUi, AppWindow,
    CalendarAgendaNavigation, CalendarAgendaRow, CalendarConnectionRow, CalendarEditorCalendars,
    CalendarEditorForm, CalendarEditorTarget, CalendarEditorTimes, CalendarEventRow,
    CalendarSourceRow, CalendarsUi, CompanyDirectory, ComposerUi, ContactEditor, ContactImport,
    EmailRow, EmailTemplateRow, FilesUi, FormFocus, InstalledFonts, MailAttachments, MailListEntry,
    MailListNavigation, MailNavigationTarget, MailProfileRow, MailRules, MailboxRow, MenuCommands,
    MotionSettings, MovePickerUi, MoveTargetRow, Network, Notice, ProfileEditor, ProfileMenu,
    ReaderUi, ReaderWindow, RuleConditionRow, SavedSearchUi, SidebarNavigation, SidebarRow,
    SidebarRowKind, SidebarTarget, StoreDamage, SyncUi, TemplateForm, UnsavedChanges, UnsavedForm,
    Unsubscribe, WhatsNew, WhenUi,
};
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::input::{FocusReason, InternalKeyEvent, KeyEventType};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip, TextInput};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

// The list asks it which message its keys act on.
#[path = "../src/mail_navigation.rs"]
#[allow(dead_code)]
mod mail_navigation;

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
    /// A window that changes is drawn before the timers run (see `width`).
    draws_first: bool,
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
                directory_available: true,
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
        let app = Self {
            app,
            window,
            draws_first: false,
        };
        app.settle();
        app
    }

    /// Runs the change handlers and draws a few frames: one creates what has
    /// just opened, and the next takes in what that changed.
    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.draw();
        }
    }

    fn draw(&self) {
        // Only what changed is drawn.
        self.window.request_redraw();
        let size = self.window.size();
        self.window.draw_if_needed(|renderer| {
            let width = size.width as usize;
            let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
            renderer.render(&mut pixels, width);
        });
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

    /// What screen readers call the control with the focus. The part of a
    /// button that has the focus says nothing itself.
    fn focused_label(&self) -> String {
        let mut item = self.focused();
        while let Some(current) = item {
            if current.accessible_role() != AccessibleRole::None {
                return label(&current).unwrap_or_default();
            }
            item = current.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        String::new()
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
        self.click_at(slint::LogicalPosition::new(place.x, place.y));
    }

    fn click_at(&self, position: slint::LogicalPosition) {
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

    /// Clicks on what a form dims, beside its card.
    fn click_beside(&self, name: &str) {
        let form = self
            .find(|item| {
                item.accessible_role() == AccessibleRole::Groupbox
                    && label(item).as_deref() == Some(name)
            })
            .unwrap();
        let card = form.map_to_window(form.geometry().origin);
        self.click_at(slint::LogicalPosition::new(card.x - 12.0, card.y + 40.0));
    }

    /// Goes on with Tab to a control.
    fn tab_to(&self, name: &str) {
        for _ in 0..200 {
            if self.focused_label() == name {
                return;
            }
            self.step(Key::Tab);
        }
        panic!("Tab doesn't come to {name:?}");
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

    /// Opens a message as src/composer.rs does.
    fn compose(&self) {
        self.app.global::<FormFocus>().invoke_composer_opens();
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

const FORMS: [Form; 56] = [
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
        "New email template",
        |app| {
            template_from_message(app);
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
    (
        "Create label",
        |app| {
            app.app.set_has_selected(true);
            app.settle();
            app.press("Manage labels")?;
            app.press("Create label…")
        },
        false,
    ),
    // In the calendar.
    (
        "Event details",
        |app| {
            app.app.set_active_view("calendar".into());
            app.app.set_calendar_reveal_event(CalendarEventRow {
                id: 7,
                title: "Planning".into(),
                source: "local".into(),
                deletable: true,
                ..Default::default()
            });
            app.settle();
            let request = app.app.get_calendar_reveal_request();
            app.app.set_calendar_reveal_request(request + 1);
            Ok(())
        },
        false,
    ),
    (
        "Calendar details",
        |app| {
            app.app.set_active_view("calendar".into());
            app.app.set_calendar_sources(model(vec![CalendarSourceRow {
                id: 1,
                account_id: 1,
                group_start: true,
                name: "Work".into(),
                enabled: true,
                ..Default::default()
            }]));
            app.settle();
            app.press("View details for Work")
        },
        false,
    ),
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
        "Move to folder",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("move".into());
            Ok(())
        },
        false,
    ),
    (
        "Copy to folder",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("copy".into());
            Ok(())
        },
        false,
    ),
    (
        "File properties",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("metadata".into());
            Ok(())
        },
        false,
    ),
    (
        "Lock file or folder",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("lock".into());
            Ok(())
        },
        false,
    ),
    (
        "Filter and sort files",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("filter".into());
            Ok(())
        },
        false,
    ),
    (
        "Share file or folder",
        |app| {
            app.app.set_active_view("files".into());
            app.app.global::<FilesUi>().set_dialog("share".into());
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
        "Connect Gmail",
        |app| {
            app.settings("Accounts");
            app.press("Add Gmail")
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
        "New address book",
        |app| {
            app.account(2);
            app.press("Address books")?;
            app.app.global::<AddressBooksUi>().set_step("create".into());
            Ok(())
        },
        true,
    ),
    (
        "Rename address book",
        |app| {
            app.account(2);
            app.press("Address books")?;
            app.app.global::<AddressBooksUi>().set_step("rename".into());
            Ok(())
        },
        false,
    ),
    (
        "New calendar",
        |app| {
            app.account(2);
            app.press("Calendars")?;
            app.app.global::<CalendarsUi>().set_step("create".into());
            Ok(())
        },
        true,
    ),
    (
        "Rename calendar",
        |app| {
            app.account(2);
            app.press("Calendars")?;
            app.app.global::<CalendarsUi>().set_step("rename".into());
            Ok(())
        },
        false,
    ),
    (
        "Calendar color",
        |app| {
            app.account(2);
            app.press("Calendars")?;
            app.app.global::<CalendarsUi>().set_step("color".into());
            Ok(())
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
        "What's new in Flectar Mail",
        |app| {
            app.app.global::<WhatsNew>().set_offered(true);
            app.settings("About");
            app.press("What's new")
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

    // What is asked over the list of address books or calendars.
    app.reset();
    for (list, step) in [
        ("Address books", "Rename address book"),
        ("Calendars", "Calendar color"),
        ("Address books", "Delete address book"),
        ("Calendars", "Delete calendar"),
    ] {
        app.account(2);
        app.press(list).unwrap();
        let named = match step {
            "Rename address book" => "rename",
            "Calendar color" => "color",
            _ => "delete",
        };
        if list == "Calendars" {
            app.app.global::<CalendarsUi>().set_step(named.into());
        } else {
            app.app.global::<AddressBooksUi>().set_step(named.into());
        }
        app.settle();
        let list = format!("{list} of sam@example.net");
        assert_ne!(app.focused_form().as_deref(), Some(&*list), "{step}");
        app.key(Key::Escape);
        assert_eq!(app.focused_form().as_deref(), Some(&*list), "after {step}");
        app.key(Key::Escape);
        assert!(!app.shows_form(&list), "the next one closes the list");
        app.reset();
    }
    app.app.hide().unwrap();
}

/// A template being edited has the keyboard as the list of them does.
#[test]
fn a_template_being_edited_holds_the_keyboard() {
    let app = App::new();
    app.compose();
    app.press("Insert").unwrap();
    app.press("Email template…").unwrap();
    app.app.global::<TemplateForm>().set_editing(true);
    app.settle();
    assert_eq!(app.focused_label(), "Template name");
    let forward = round(&app, Key::Tab).unwrap();
    let back = round(&app, Key::Backtab).unwrap();
    assert_eq!(forward.len(), back.len());
    app.app.hide().unwrap();
}

/// The editor of a template made from a message, as its menu opens it.
fn template_from_message(app: &App) {
    let template = app.app.global::<TemplateForm>();
    let text = |text: &str| text.into();
    template.invoke_start(-1, text("Prices"), text(""), text("Prices"), text("100"));
    template.set_from_message(true);
}

/// It gives the focus back to the control that opened it, also after the
/// question about its changes.
#[test]
fn a_template_from_a_message_gives_the_focus_back() {
    let app = App::new();
    let template = app.app.global::<TemplateForm>();
    for changed in [false, true] {
        app.tab_to("Calendar");
        let opener = app.focused();
        template_from_message(&app);
        app.settle();
        assert_eq!(app.focused_label(), "Template name");
        if changed {
            template.set_body("120".into());
        }
        app.key(Key::Escape);
        if changed {
            assert!(template.get_from_message(), "its changes stay for now");
            app.press("Discard changes").unwrap();
        }
        assert!(!template.get_from_message() && !template.get_editing());
        assert!(app.focused() == opener, "with changes: {changed}");
    }
    app.app.hide().unwrap();
}

/// A form that is left in the middle of a word asks about it, whichever way it
/// is left.
#[test]
fn an_unfinished_word_is_asked_about() {
    let app = App::new();
    let weak = app.app.as_weak();
    let form = app.app.global::<CalendarEditorForm>();
    form.on_unchanged(move || weak.unwrap().get_calendar_event_title().is_empty());
    let leave: [&dyn Fn(); 2] = [&|| app.click_beside("New calendar event"), &|| {
        assert!(app.app.invoke_navigate_back());
        app.settle();
    }];
    for leave in leave {
        app.app.set_calendar_event_title("".into());
        event(&app);
        assert_eq!(app.focused_label(), "Event title");
        app.compose_word("会議");
        leave();
        assert!(form.get_confirm_discard(), "the question comes");
        assert_eq!(app.app.get_calendar_event_title(), "会議");
        app.key(Key::Escape);
        assert!(app.app.get_calendar_editor_open());
        assert_eq!(app.focused_label(), "Event title");
        app.reset();
    }

    // The profile editor, whose question the app's window asks.
    let leave: [&dyn Fn(); 2] = [&|| app.click_beside("Create profile"), &|| {
        assert!(app.app.invoke_navigate_back());
        app.settle();
    }];
    let changes = app.app.global::<UnsavedChanges>();
    for leave in leave {
        app.settings("Accounts");
        app.press("Add profile").unwrap();
        app.tab_to("Profile name");
        app.compose_word("仕事");
        leave();
        assert!(changes.get_asking(), "the question comes");
        assert_eq!(app.app.global::<ProfileEditor>().get_name(), "仕事");
        changes.set_asking(false);
        app.app.global::<ProfileEditor>().set_open(false);
        app.reset();
    }
    app.app.hide().unwrap();
}

/// "Keep editing" goes back to the field also when it was scrolled out of view.
#[test]
fn keep_editing_returns_to_a_field_out_of_view() {
    let app = App::new();
    app.app
        .window()
        .set_size(slint::PhysicalSize::new(1320, 420));
    app.app
        .global::<CalendarEditorForm>()
        .on_unchanged(|| false);
    event(&app);
    let title = app.focused().unwrap();
    assert_eq!(app.focused_label(), "Event title");
    app.app
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(660.0, 210.0),
            delta_x: 0.0,
            delta_y: -1000.0,
        });
    app.settle();
    assert!(!title.is_visible(), "the title is scrolled away");
    app.key(Key::Escape);
    assert!(app.focused().as_ref() != Some(&title));
    app.key(Key::Escape);
    assert!(app.app.get_calendar_editor_open());
    assert_eq!(app.focused_label(), "Event title");
    app.app.hide().unwrap();
}

/// The agenda has the keyboard again after an event's details, and the details
/// after the question before deleting.
#[test]
fn the_agenda_takes_the_keyboard_back() {
    let app = App::new();
    let planning = CalendarEventRow {
        id: 7,
        title: "Planning".into(),
        source: "local".into(),
        editable: true,
        deletable: true,
        ..Default::default()
    };
    // As the app finds the row the keyboard is on.
    app.app
        .global::<CalendarAgendaNavigation>()
        .on_index(|rows, key| {
            rows.iter()
                .position(|row| row.kind == "event" && row.key == key)
                .map_or(-1, |index| index as i32)
        });
    app.app.set_calendar_view_mode("agenda".into());
    app.app.set_calendar_agenda_event_count(1);
    app.app.set_calendar_agenda_rows(model(vec![
        CalendarAgendaRow {
            key: "day".into(),
            kind: "day".into(),
            next_event: 1,
            ..Default::default()
        },
        CalendarAgendaRow {
            key: "planning".into(),
            kind: "event".into(),
            offset: 1.0,
            previous_event: 1,
            next_event: 1,
            event: planning,
            ..Default::default()
        },
    ]));
    let deleted = Rc::new(Cell::new(0));
    let count = deleted.clone();
    app.app
        .on_calendar_delete_event(move |_, _| count.set(count.get() + 1));
    let weak = app.app.as_weak();
    app.app
        .on_calendar_edit_event(move |_, _| weak.unwrap().set_calendar_editor_open(true));
    app.app.set_active_view("calendar".into());
    app.settle();
    // The list opens its event with the keyboard.
    let open_with_keys = || {
        app.key(Key::DownArrow);
        app.key(Key::Return);
        assert_eq!(app.focused_form().as_deref(), Some("Event details"));
    };

    app.press_row("View details for Planning").unwrap();
    app.key(Key::Escape);
    assert!(!app.shows_form("Event details"));
    open_with_keys();

    app.tab_to("Delete");
    let opener = app.focused();
    app.key(Key::Return);
    assert!(app.shows_form("Delete this event?"));
    app.key(Key::Escape);
    assert!(!app.shows_form("Delete this event?"));
    assert!(app.shows_form("Event details"));
    assert_eq!(deleted.get(), 0, "the event stays");
    assert!(app.focused() == opener, "the question gives it back");
    app.key(Key::Escape);
    assert!(!app.shows_form("Event details"));
    open_with_keys();

    // The editor that opens from the details keeps the keyboard, and the list
    // has it after that.
    app.press("Edit").unwrap();
    assert!(app.app.get_calendar_editor_open());
    assert_eq!(app.focused_label(), "Event title");
    app.key(Key::Escape);
    assert!(!app.app.get_calendar_editor_open());
    open_with_keys();

    app.press("Delete").unwrap();
    app.press("Delete event").unwrap();
    assert_eq!(deleted.get(), 1);
    open_with_keys();
    app.app.hide().unwrap();
}

/// A question or a form over a page of Settings gives the focus back to the
/// control that opened it.
#[test]
fn settings_gives_the_focus_back() {
    let app = App::new();
    let preferences = app.app.global::<AccountMailPreferences>();
    preferences.set_signature_names(model(vec!["Private".into(), "Work".into()]));
    preferences.set_editing_index(1);
    preferences.set_editing_id("work".into());
    preferences.set_account_id(1);

    // A question.
    app.account(1);
    app.press("Signatures").unwrap();
    app.tab_to("Delete");
    let opener = app.focused();
    app.key(Key::Return);
    assert!(app.shows_form("Delete signature?"));
    app.key(Key::Escape);
    assert!(!app.shows_form("Delete signature?"));
    assert!(app.focused() == opener, "the question gives it back");
    app.reset();

    // Forms that are hidden once they close, and forms that are gone.
    for (account, button, form) in [
        (-1, "Add profile", "Create profile"),
        (1, "Add a shared mailbox", "Add a shared mailbox"),
        (2, "Address books", "Address books of sam@example.net"),
    ] {
        app.account(account);
        app.tab_to(button);
        let opener = app.focused();
        app.key(Key::Return);
        assert!(app.shows_form(form), "{form}");
        app.key(Key::Escape);
        assert!(!app.shows_form(form), "{form}");
        assert!(app.focused() == opener, "{form} gives it back");
        app.reset();
    }

    // The button that opened one is gone.
    app.account(2);
    app.tab_to("Address books");
    app.key(Key::Return);
    app.app.set_settings_open_account(-1);
    app.settle();
    app.key(Key::Escape);
    app.key(Key::Escape);
    assert_ne!(app.app.get_active_view(), "settings", "Escape still works");
    app.reset();

    // It goes as the form closes.
    app.account(2);
    app.tab_to("Address books");
    app.key(Key::Return);
    app.send(Key::Escape);
    app.app.set_settings_open_account(-1);
    app.settle();
    std::thread::sleep(std::time::Duration::from_millis(150));
    app.settle();
    app.key(Key::Escape);
    assert_ne!(app.app.get_active_view(), "settings", "Escape still works");
    app.app.hide().unwrap();
}

/// Each form and question gives the focus back to what opened that one, and
/// not to what opened an earlier one that still shows.
#[test]
fn an_earlier_form_leaves_nothing_behind() {
    let app = App::new();
    let weak = app.app.as_weak();
    app.app.on_import_accounts(move || {
        let app = weak.unwrap();
        let import = app.global::<AccountImport>();
        import.set_stage("choose".into());
        import.set_open(true);
    });
    let weak = app.app.as_weak();
    app.app.global::<CompanyDirectory>().on_open_for(move |id| {
        let app = weak.unwrap();
        let directory = app.global::<CompanyDirectory>();
        directory.set_connected(true);
        directory.set_account_id(id);
    });
    let opens_and_closes = |button: &str, form: &str| {
        app.tab_to(button);
        let opener = app.focused();
        app.key(Key::Return);
        assert!(app.shows_form(form), "{form}");
        app.key(Key::Escape);
        assert!(!app.shows_form(form), "{form}");
        assert!(app.focused() == opener, "{form} gives it back to {button}");
    };

    // A control that shows in Settings too opened a form over mail.
    app.tab_to("Calendar");
    let search = app.app.global::<SavedSearchUi>();
    search.set_stage("save".into());
    app.settle();
    assert_eq!(app.focused_form().as_deref(), Some("Save search"));
    app.key(Key::Escape);

    // As after a question that the system asks, which leaves the focus alone.
    app.settings("Data");
    app.tab_to("Delete everything");
    let button = app.focused();
    assert!(app.app.global::<FormFocus>().invoke_page_returned(true));
    assert!(app.focused() == button, "the page keeps the focus");
    app.reset();

    // Nothing has the focus as a form opens.
    app.tab_to("Calendar");
    let rail = app.focused().unwrap();
    search.set_stage("save".into());
    app.settle();
    app.key(Key::Escape);
    app.account(2);
    let window = WindowInner::from_pub(app.app.window());
    window.set_focus_item(&app.focused().unwrap(), false, FocusReason::Programmatic);
    assert!(app.focused().is_none());
    app.press("Address books").unwrap();
    assert!(app.shows_form("Address books of sam@example.net"));
    app.key(Key::Escape);
    assert!(app.focused().is_some_and(|item| item != rail));
    app.key(Key::Escape);
    assert_ne!(app.app.get_active_view(), "settings", "Escape still works");
    app.reset();

    app.settings("Data");
    opens_and_closes("Delete everything", "Delete all local data?");
    opens_and_closes("Import", "Import accounts and mail");
    opens_and_closes("Delete everything", "Delete all local data?");
    // What is confirmed doesn't go back to an earlier one either.
    opens_and_closes("Import", "Import accounts and mail");
    app.tab_to("Delete everything");
    app.key(Key::Return);
    app.key(Key::Tab);
    app.key(Key::Return);
    assert!(!app.shows_form("Delete all local data?"));
    assert_ne!(app.focused_label(), "Import");

    app.account(2);
    opens_and_closes("Manage company directory", "Company directory");
    opens_and_closes("Address books", "Address books of sam@example.net");
    opens_and_closes("Manage company directory", "Company directory");

    // The button that opened it goes as it closes.
    app.tab_to("Manage company directory");
    app.key(Key::Return);
    app.send(Key::Escape);
    app.app.set_settings_open_account(-1);
    app.settle();
    std::thread::sleep(std::time::Duration::from_millis(150));
    app.settle();
    app.key(Key::Escape);
    assert_ne!(app.app.get_active_view(), "settings", "Escape still works");
    app.app.hide().unwrap();
}

/// Return on a picker's own button presses it, and leaves the marked row.
#[test]
fn return_presses_a_pickers_close_button() {
    let app = App::new();
    let picker = app.app.global::<MovePickerUi>();
    let chosen = Rc::new(Cell::new(0));
    let count = chosen.clone();
    picker.on_choose(move |_| count.set(count.get() + 1));
    picker.set_rows(model(vec![MoveTargetRow {
        key: 1,
        label: "Projects".into(),
        ..Default::default()
    }]));
    picker.set_open(true);
    app.settle();
    app.tab_to("Close");
    app.key(Key::Return);
    assert!(!picker.get_open());
    assert_eq!(chosen.get(), 0);
    app.app.hide().unwrap();
}

/// A new account starts with its address, the first field of its form.
#[test]
fn a_new_account_starts_with_its_address() {
    let app = App::new();
    app.settings("Accounts");
    app.app.set_account_form_open(true);
    app.settle();
    assert_eq!(app.focused_label(), "Email address");
    assert!(app.keyboard_up());
    app.app.hide().unwrap();
}

/// A word that goes with its field doesn't count for the next one.
#[test]
fn a_word_goes_with_its_field() {
    let app = App::new();
    app.settings("Sync");
    let sync = app.app.global::<SyncUi>();
    sync.set_join_method("code".into());
    sync.set_dialog("join".into());
    app.settle();
    app.tab_to("Code");
    app.compose_word("한");
    let gray = || {
        app.button("Connect")
            .unwrap()
            .accessible_string_property(AccessibleStringProperty::Enabled)
            .is_some_and(|enabled| enabled == "false")
    };
    assert!(!gray());
    sync.set_join_method("recovery".into());
    app.settle();
    assert!(gray());
    app.app.hide().unwrap();
}

/// Return in a field connects Gmail once the address and the app password are
/// there, in Settings and on the welcome screen (#1719).
#[test]
fn return_connects_gmail() {
    let app = App::new();
    let connected = Rc::new(Cell::new(0));
    let count = connected.clone();
    app.app
        .on_add_password_account(move |_, _, _, _, _, _, _, _, _| count.set(count.get() + 1));
    // The app fills in Gmail's servers as the form opens.
    let form = app.app.as_weak();
    app.app
        .global::<AccountDiscovery>()
        .on_use_gmail_servers(move || {
            let form = form.unwrap();
            form.set_incoming_host("imap.gmail.com".into());
            form.set_smtp_host("smtp.gmail.com".into());
        });
    for settings in [true, false] {
        connected.set(0);
        if settings {
            app.settings("Accounts");
            app.press("Add Gmail").unwrap();
            assert_eq!(app.focused_label(), "Email address");
        } else {
            app.reset();
            app.app.set_connected_accounts(model(Vec::new()));
            app.settle();
            app.press("Use a Gmail app password").unwrap();
            app.tab_to("Email address");
        }
        for key in ["j", "@", "b"] {
            app.key(key);
        }
        app.key(Key::Return);
        assert_eq!(connected.get(), 0, "without the password");
        app.tab_to("Google app password");
        app.key("p");
        app.key(Key::Return);
        assert_eq!(connected.get(), 1, "settings: {settings}");
        assert_eq!(app.app.get_account_email(), "j@b");
        app.app.set_account_setup_in_progress(true);
        app.key(Key::Return);
        assert_eq!(connected.get(), 1, "while it connects");
        app.app.set_account_setup_in_progress(false);
        app.app.set_account_form_open(false);
        app.settle();
    }
    app.app.hide().unwrap();
}

/// A new contact has the cursor in its first name, also after the question
/// about the one before it (#1809). A phone's keyboard waits for a tap.
#[test]
fn a_new_contact_starts_with_its_name() {
    let app = App::new();
    let weak = app.app.as_weak();
    app.app
        .on_new_contact(move || weak.unwrap().set_contact_has_selection(true));
    app.app.set_active_view("contacts".into());
    app.settle();
    app.press("New contact").unwrap();
    assert_eq!(app.focused_label(), "FIRST NAME");
    let unsaved = Rc::new(Cell::new(true));
    let editor = app.app.global::<ContactEditor>();
    editor.on_unsaved({
        let unsaved = unsaved.clone();
        move || unsaved.get()
    });
    editor.on_discard(move || unsaved.set(false));
    app.click(&app.button("New contact").unwrap());
    app.press("Discard changes").unwrap();
    assert_eq!(app.focused_label(), "FIRST NAME");
    app.app.global::<FormFocus>().set_on_screen_keyboard(true);
    app.click(&app.button("New contact").unwrap());
    assert!(!app.keyboard_up());
    app.app.hide().unwrap();
}

/// On a phone too a new contact shows the top of its form, where the one
/// before it was scrolled down.
#[test]
fn a_new_contact_shows_its_top_without_a_keyboard() {
    let app = App::new();
    let weak = app.app.as_weak();
    app.app
        .on_new_contact(move || weak.unwrap().set_contact_has_selection(true));
    app.app.global::<FormFocus>().set_on_screen_keyboard(true);
    app.app
        .window()
        .set_size(slint::PhysicalSize::new(1320, 500));
    app.app.set_active_view("contacts".into());
    app.settle();
    app.press("New contact").unwrap();
    let top = || {
        let name = app.find(|item| label(item).as_deref() == Some("FIRST NAME"));
        let name = name.unwrap();
        name.map_to_window(name.geometry().origin).y
    };
    let first = top();
    app.app
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(1000.0, 300.0),
            delta_x: 0.0,
            delta_y: -300.0,
        });
    app.settle();
    // The wheel's glide ends first.
    std::thread::sleep(std::time::Duration::from_millis(200));
    app.settle();
    assert_ne!(top(), first, "it is scrolled");
    app.press("New contact").unwrap();
    assert_eq!(top(), first, "the top shows");
    assert!(!app.keyboard_up());
    app.app.hide().unwrap();
}

/// The page behind a message has the keyboard again as the message closes
/// (#1842).
#[test]
fn the_page_has_the_keyboard_as_a_message_closes() {
    let app = App::new();
    let composed = Rc::new(Cell::new(0));
    app.app.on_open_compose({
        let composed = composed.clone();
        move |_| composed.set(composed.get() + 1)
    });
    let close = || {
        app.app.global::<ComposerUi>().set_open(false);
        app.settle();
    };
    // A button that was pressed leaves it to the list.
    app.click(&app.button("New email").unwrap());
    assert_eq!(composed.get(), 1);
    app.compose();
    close();
    let list = app.focused();
    assert!(list.is_some(), "the list has the focus");
    assert_ne!(app.focused_label(), "New email");
    app.app.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    app.key("n");
    app.app.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    assert_eq!(composed.get(), 2, "its shortcuts work");
    app.compose();
    assert_ne!(app.focused(), list);
    close();
    assert_eq!(app.focused(), list);
    // What asks something keeps the focus.
    app.compose();
    app.app.global::<WhenUi>().set_open(true);
    app.settle();
    let form = app.focused_form();
    assert!(form.is_some());
    close();
    assert_eq!(app.focused_form(), form);
    app.key(Key::Escape);
    // A field of another page has the cursor again, but not on a phone.
    app.app.set_active_view("contacts".into());
    app.settle();
    for phone in [false, true] {
        app.app.global::<FormFocus>().set_on_screen_keyboard(phone);
        let field = app
            .find(|item| item.downcast::<TextInput>().is_some())
            .unwrap();
        app.click(&field);
        assert!(app.keyboard_up());
        app.compose();
        close();
        assert_eq!(app.keyboard_up(), !phone);
    }
    app.app.set_active_view("mail".into());
    app.settle();
    app.compose();
    close();
    assert!(!app.keyboard_up());
    assert!(app.focused().is_some());
    app.app.hide().unwrap();
}

/// The folders have the keyboard again once the form that one of their rows
/// opened closes (#1902).
#[test]
fn the_folders_take_the_keyboard_back() {
    let app = App::new();
    // As the app finds the row that has the cursor. There is only one.
    let folders = app.app.global::<SidebarNavigation>();
    folders.on_index(|_, _| 0);
    folders.on_target(|rows, _, _, _, _, _| SidebarTarget {
        key: rows.row_data(0).unwrap().key,
        ..Default::default()
    });
    let created = Rc::new(Cell::new(0));
    let count = created.clone();
    app.app
        .on_create_folder(move |_, _, _| count.set(count.get() + 1));
    // The list has the keyboard first.
    let notice = app.app.global::<Notice>();
    notice.set_keys_back(notice.get_keys_back() + 1);
    app.settle();
    for _ in 0..3 {
        if app.focused_label() != "Folders" {
            app.key(Key::F6);
        }
    }
    for (last, folders) in [(Key::Escape, 0), (Key::Return, 1)] {
        assert_eq!(app.focused_label(), "Folders");
        app.key(Key::Return);
        assert!(app.focused_form().is_some(), "the form has the keyboard");
        app.key("n");
        app.key(last);
        assert_eq!(app.focused_form(), None);
        assert_eq!(created.get(), folders);
    }
    assert_eq!(app.focused_label(), "Folders");
    app.app.hide().unwrap();
}

/// What lies over the whole window keeps the keyboard while a message opens
/// beneath it, as when another app shares something. The message has it once
/// that closes, and the page after the message.
#[test]
fn a_message_opens_beneath_what_has_the_keyboard() {
    let app = App::new();
    let composer = app.app.global::<ComposerUi>();
    let text = "Write your message…";
    let ask: fn(&App) -> Opened = |app| {
        app.app
            .global::<UnsavedChanges>()
            .invoke_ask(UnsavedForm::Contact);
        Ok(())
    };
    let over = [
        "Save search",
        "Move to",
        "Snooze until",
        "Unsubscribe from Weekly news?",
        "Import contacts",
        "New email template",
        "Import accounts and mail",
        "Company directory",
        "Quarterly plan.pdf",
        "OpenPGP message",
    ];
    let damage: fn(&App) -> Opened = |app| {
        let damage = app.app.global::<StoreDamage>();
        damage.set_store("mail".into());
        damage.set_open(true);
        Ok(())
    };
    let forms = over.map(|name| {
        let form = FORMS.iter().find(|form| form.0 == name).unwrap();
        (form.0, form.1)
    });
    let others = [("a question", ask), ("the damaged database", damage)];
    for (name, open) in forms.into_iter().chain(others) {
        app.app.set_active_view("contacts".into());
        app.settle();
        let search = app
            .find(|item| item.downcast::<TextInput>().is_some())
            .unwrap();
        app.click(&search);
        let page = app.focused();
        open(&app).unwrap();
        app.settle();
        let field = app.focused();
        assert!(field.is_some() && field != page, "{name} has the keyboard");
        composer.set_to("ann@example.com".into());
        app.compose();
        assert!(app.focused() == field, "{name} keeps the keyboard");
        // Held any longer, it would keep the closed form in being.
        drop(field);
        if app.app.global::<StoreDamage>().get_open() {
            // It takes no key before half a second has gone by without one,
            // counted in turns of a timer.
            for _ in 0..12 {
                std::thread::sleep(std::time::Duration::from_millis(60));
                app.settle();
            }
        }
        app.key(Key::Escape);
        app.settle();
        assert!(composer.get_open(), "{name}");
        assert_eq!(app.focused_label(), text, "once {name} is closed");
        composer.set_open(false);
        app.settle();
        assert!(app.focused() == page, "the page after {name}");
        app.reset();
    }

    // A form of the page itself is beneath the message, and has it again.
    app.app.set_active_view("files".into());
    app.app.global::<FilesUi>().set_dialog("folder".into());
    app.settle();
    let field = app.focused();
    assert_eq!(app.focused_form().as_deref(), Some("New folder"));
    app.compose();
    assert_eq!(app.focused_label(), text);
    composer.set_open(false);
    app.settle();
    assert!(app.focused() == field, "the form of the page has it again");
    app.reset();
    // Also a button of it, in the mail, whose list has keys of its own.
    let label = FORMS.iter().find(|form| form.0 == "Create label").unwrap();
    label.1(&app).unwrap();
    app.settle();
    app.tab_to("Cancel");
    let button = app.focused();
    app.compose();
    assert_eq!(app.focused_label(), text);
    composer.set_open(false);
    app.settle();
    assert!(app.focused() == button, "its button has it again");
    app.key(Key::Escape);
    app.reset();

    // A minimized message that comes back up waits as well.
    composer.set_to("".into());
    app.compose();
    composer.set_minimized(true);
    app.settle();
    app.app.global::<MovePickerUi>().set_open(true);
    app.settle();
    let field = app.focused();
    assert_eq!(app.focused_form().as_deref(), Some("Move to"));
    composer.set_minimized(false);
    app.settle();
    assert!(app.focused() == field, "the picker keeps the keyboard");
    drop(field);
    app.key(Key::Escape);
    app.settle();
    assert_eq!(app.focused_label(), text);
    app.reset();
    // Settings is a page too.
    app.settings("General");
    composer.set_to("ann@example.com".into());
    app.compose();
    assert_eq!(app.focused_label(), text);
    app.app.hide().unwrap();
}

/// What is new opens by itself after an update. It takes no key and no click
/// before half a second has gone by without one, and gives the focus back.
#[test]
fn what_is_new_waits_for_what_was_meant_for_the_page() {
    let app = App::new();
    let page = app.app.global::<WhatsNew>();
    page.set_offered(true);
    page.set_system("linux".into());
    let title = "What's new in Flectar Mail";
    // Counted in turns of a timer.
    let quiet = || {
        for _ in 0..12 {
            std::thread::sleep(std::time::Duration::from_millis(60));
            app.settle();
        }
    };
    app.app.set_active_view("contacts".into());
    app.settle();
    let field = app
        .find(|item| item.downcast::<TextInput>().is_some())
        .unwrap();
    app.click(&field);
    let searched = app.focused();
    for last in [Key::Escape, Key::Return] {
        page.set_by_itself(true);
        page.set_open(true);
        app.settle();
        assert_eq!(app.focused_form().as_deref(), Some(title));
        for key in [Key::Return, Key::Escape, Key::Space] {
            app.key(key);
        }
        app.click(&app.button("Close").unwrap());
        app.app.invoke_navigate_back();
        app.settle();
        assert!(page.get_open(), "it was typed for the page");
        assert!(!page.get_was_there());
        quiet();
        assert!(page.get_was_there(), "it was seen");
        page.set_was_there(false);
        app.key(last);
        assert!(!page.get_open());
        assert!(app.focused() == searched, "the page has the focus again");
    }

    // It's there at once for who asks for it, and a mouse's or a phone's back
    // closes it. The button that opened it has the focus again.
    for back in [false, true] {
        app.settings("About");
        app.tab_to("What's new");
        app.key(Key::Return);
        assert_eq!(app.focused_form().as_deref(), Some(title));
        if back {
            assert!(app.app.invoke_navigate_back());
            app.settle();
        } else {
            app.click(&app.button("Close").unwrap());
        }
        assert!(!page.get_open());
        assert_eq!(app.focused_label(), "What's new");
    }

    // All changes leaves it open. A store's copy doesn't have it.
    let asked = Rc::new(Cell::new(0));
    page.on_all_changes({
        let asked = asked.clone();
        move || asked.set(asked.get() + 1)
    });
    app.key(Key::Return);
    app.tab_to("All changes");
    app.key(Key::Return);
    assert_eq!((asked.get(), page.get_open()), (1, true));
    app.key(Key::Escape);
    page.set_links_to_all_changes(false);
    app.key(Key::Return);
    assert_eq!(app.focused_form().as_deref(), Some(title));
    assert!(app.button("All changes").is_err());
    app.key(Key::Escape);
    assert!(!page.get_open());

    // A point about some systems shows on those alone.
    let points = [
        ("More in your calendar", ["linux", "android"].as_slice()),
        ("The mail list as a table", &["linux"]),
        ("Share to Flectar Mail", &["android"]),
    ];
    page.set_open(true);
    for system in ["linux", "android", "ohos"] {
        page.set_system(system.into());
        app.settle();
        for (title, systems) in points {
            let shows = app
                .find(|item| label(item).is_some_and(|label| label.starts_with(title)))
                .is_some();
            assert_eq!(shows, systems.contains(&system), "{title} on {system}");
        }
    }
    app.key(Key::Escape);

    // Older than the page.
    page.set_offered(false);
    app.settle();
    assert!(app.button("What's new").is_err());
    app.app.hide().unwrap();
}

/// A link closes the page about what is new, and the message that opens in its
/// place has the focus as it has without the page.
#[test]
fn a_message_takes_the_focus_from_what_is_new() {
    let app = App::new();
    let page = app.app.global::<WhatsNew>();
    app.app.set_active_view("contacts".into());
    app.settle();
    let field = app
        .find(|item| item.downcast::<TextInput>().is_some())
        .unwrap();
    app.click(&field);
    let searched = app.focused();
    let composer = app.app.global::<ComposerUi>();
    app.compose();
    let in_message = app.focused_label();
    composer.set_open(false);
    app.settle();
    assert!(app.focused() == searched);
    for at_once in [false, true] {
        page.set_by_itself(true);
        page.set_open(true);
        app.settle();
        page.set_open(false);
        if !at_once {
            app.settle();
            assert!(app.focused() == searched);
        }
        app.compose();
        assert_eq!(app.focused_label(), in_message, "at once: {at_once}");
        assert!(app.focused() != searched);
        composer.set_open(false);
        app.settle();
        assert!(app.focused() == searched, "at once: {at_once}");
    }
    app.app.hide().unwrap();
}

/// Tab stays in a message that lies over the page (#1848), and leaves the bar
/// of one that is minimized.
#[test]
fn tab_goes_round_in_a_message() {
    let app = App::new();
    app.compose();
    let in_message = |item: &ItemRc| {
        // The window's rail and sidebar are left of the message.
        let area = item.geometry();
        item.map_to_window(area.center()).x > 250.0
    };
    for key in [Key::Tab, Key::Backtab] {
        let first = app.focused().unwrap();
        let mut stops = 0;
        loop {
            app.step(key);
            stops += 1;
            let item = app.focused().unwrap();
            assert!(in_message(&item), "it went to {:?}", app.focused_label());
            assert!(stops < 60, "{key:?} doesn't come round");
            if item == first {
                break;
            }
        }
        assert!(stops > 8, "{stops}");
    }
    app.app.global::<ComposerUi>().set_minimized(true);
    app.settle();
    let mut left = false;
    for _ in 0..60 {
        app.step(Key::Tab);
        left |= app.focused().is_some_and(|item| !in_message(&item));
    }
    assert!(left, "the app belongs to the person again");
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

const SAVED: &str = "https://files.example.net/dav/";

/// The form that connects a storage.
struct StorageForm {
    app: App,
    /// The addresses the two accounts have saved.
    saved: Rc<Cell<[&'static str; 2]>>,
    /// What Connect asked for last.
    asked: Rc<RefCell<Option<(String, String)>>>,
}

impl StorageForm {
    /// Without an account chosen. The second has a storage already.
    fn new() -> Self {
        let app = App::new();
        app.app.set_active_view("files".into());
        let saved = Rc::new(Cell::new(["", SAVED]));
        let asked = Rc::new(RefCell::new(None));
        let (addresses, connected) = (saved.clone(), asked.clone());
        let weak = app.app.as_weak();
        let files = app.app.global::<FilesUi>();
        files.on_command(move |command, value, kind| {
            let app = weak.unwrap();
            let files = app.global::<FilesUi>();
            if command == "account-id" {
                let id = value.parse().unwrap();
                let address = addresses.get()[usize::from(id == 2)];
                files.set_account(id);
                files.set_selected_account_id(id);
                files.set_webdav(!address.is_empty());
                files.set_endpoint(address.into());
            } else if command == "connect" {
                connected.replace(Some((value.to_string(), kind.to_string())));
            }
        });
        files.set_setup_open(true);
        app.settle();
        Self { app, saved, asked }
    }

    /// Chooses an account as a screen reader does.
    fn choose(&self, name: &str) {
        let row = self.app.find(|item| {
            item.accessible_role() == AccessibleRole::RadioButton
                && label(item).as_deref() == Some(name)
        });
        row.unwrap()
            .accessible_action(&AccessibilityAction::Default);
        self.app.settle();
    }

    /// Types at the end of the address.
    fn type_on(&self, text: &str) {
        self.app.tab_to("Storage URL");
        self.app.key(Key::End);
        self.app.key(text);
    }

    /// The address and the kind of storage that Connect asks for.
    fn connect(&self) -> (String, String) {
        self.app.tab_to("Connect");
        self.app.key(Key::Return);
        self.asked.take().unwrap()
    }
}

const ALEX: &str = "alex@example.com";
const SAM: &str = "sam@example.net";

/// The accounts of the storage form are one stop for Tab, and the arrow keys go
/// between them (#2161).
#[test]
fn the_storage_forms_account_is_chosen_with_the_keyboard() {
    let form = StorageForm::new();
    let app = &form.app;
    let files = app.app.global::<FilesUi>();
    let radio = || {
        let item = app.focused().unwrap();
        assert_eq!(item.accessible_role(), AccessibleRole::RadioButton);
        let checked = item.accessible_string_property(AccessibleStringProperty::Checked);
        (app.focused_label(), checked.as_deref() == Some("true"))
    };
    app.tab_to(ALEX);
    for (key, there) in [
        (Key::DownArrow, SAM),
        (Key::DownArrow, ALEX),
        (Key::UpArrow, SAM),
        (Key::LeftArrow, ALEX),
        (Key::RightArrow, SAM),
        (Key::Home, ALEX),
        (Key::End, SAM),
    ] {
        app.key(key);
        assert_eq!(radio(), (there.into(), false));
    }
    assert_eq!(files.get_selected_account_id(), -1, "only looked at so far");
    app.key(Key::Return);
    assert_eq!(radio(), (SAM.into(), true));

    // One Tab leaves the accounts from any of them, and Tab and Shift+Tab come
    // back to the chosen one.
    app.key(Key::UpArrow);
    assert_eq!(radio(), (ALEX.into(), false));
    app.key(Key::Tab);
    assert_eq!(app.focused_label(), "Server storage");
    app.key(Key::Backtab);
    assert_eq!(radio(), (SAM.into(), true));
    app.key(Key::UpArrow);
    app.key(" ");
    assert_eq!(radio(), (ALEX.into(), true));
    assert_eq!(form.connect(), (String::new(), "jmap".into()));
    app.app.hide().unwrap();
}

/// A chosen account brings its own storage into the form, but leaves one that
/// was filled in before (#2161).
#[test]
fn an_account_chosen_last_leaves_the_storage_that_was_filled_in() {
    let form = StorageForm::new();
    let app = &form.app;
    form.choose(ALEX);
    // An address that was taken out again counts for nothing.
    form.type_on("x");
    app.key(Key::Backspace);
    form.choose(SAM);
    assert_eq!(form.connect(), (SAVED.into(), "dav".into()));

    form.choose(ALEX);
    form.type_on("https://mine.example.org/");
    form.choose(SAM);
    let filled = ("https://mine.example.org/".into(), "jmap".into());
    assert_eq!(form.connect(), filled);

    // The form opens anew with the storage of the account.
    let files = app.app.global::<FilesUi>();
    files.set_setup_open(false);
    app.settle();
    files.set_setup_open(true);
    app.settle();
    assert_eq!(form.connect(), (SAVED.into(), "dav".into()));
    app.app.hide().unwrap();
}

/// A change to the address that an account has saved is for that account, and
/// another one brings its own, also when both have the same (#2161).
#[test]
fn another_account_doesnt_take_over_a_changed_address() {
    let form = StorageForm::new();
    for own in ["", SAVED] {
        form.saved.set([own, SAVED]);
        form.choose(SAM);
        form.type_on("mine/");
        let changed = (format!("{SAVED}mine/"), "dav".to_owned());
        assert_eq!(form.connect(), changed);
        form.choose(ALEX);
        let kind = if own.is_empty() { "jmap" } else { "dav" };
        assert_eq!(form.connect(), (own.into(), kind.into()));
    }
    form.app.app.hide().unwrap();
}

/// The question over the storage form gives the keyboard back to it, and not
/// to the files behind it.
#[test]
fn the_disconnect_question_goes_back_to_its_form() {
    let app = App::new();
    app.app.set_active_view("files".into());
    let files = app.app.global::<FilesUi>();
    files.set_account(1);
    files.set_onedrive(true);
    files.set_account_is_microsoft(true);
    let dropped = Rc::new(Cell::new(false));
    let answered = dropped.clone();
    let weak = app.app.as_weak();
    files.on_command(move |command, value, _| {
        let app = weak.unwrap();
        let files = app.global::<FilesUi>();
        if command == "disconnect" && value == "anyway" {
            answered.set(true);
        } else if command == "disconnect" && files.get_waiting() > 0 {
            files.set_dialog("disconnect".into());
        } else if command == "cancel" {
            files.set_signing_in(false);
        }
    });
    files.set_waiting(2);
    files.set_setup_open(true);
    app.settle();
    app.tab_to("Disconnect");
    let opener = app.focused();
    app.key(Key::Return);
    assert_eq!(app.focused_form().as_deref(), Some("Disconnect OneDrive?"));
    app.key(Key::Escape);
    assert!(files.get_setup_open() && !dropped.get());
    assert!(app.focused() == opener, "the question gives it back");

    app.key(Key::Return);
    app.key(Key::Tab);
    app.key(Key::Return);
    assert!(dropped.get());
    files.set_onedrive(false);
    app.settle();
    assert_eq!(app.focused_form().as_deref(), Some("Connect storage"));
    app.key(Key::Escape);
    assert!(!files.get_setup_open());

    // With nothing waiting there is no question.
    files.set_waiting(0);
    files.set_onedrive(true);
    files.set_setup_open(true);
    app.settle();
    app.tab_to("Disconnect");
    app.key(Key::Return);
    assert_eq!(files.get_dialog(), "");
    files.set_onedrive(false);
    app.settle();
    assert_eq!(app.focused_form().as_deref(), Some("Connect storage"));
    app.key(Key::Escape);
    assert!(!files.get_setup_open());

    // Another account without a connection leaves the focus alone.
    files.set_onedrive(true);
    files.set_setup_open(true);
    app.settle();
    app.tab_to("Close");
    let close = app.focused();
    files.set_onedrive(false);
    app.settle();
    assert!(app.focused() == close);

    // Calling off a sign-in takes "Cancel" away.
    files.set_signing_in(true);
    app.settle();
    app.tab_to("Cancel");
    app.key(Key::Return);
    assert!(!files.get_signing_in());
    assert_eq!(app.focused_form().as_deref(), Some("Connect storage"));
    app.key(Key::Escape);
    assert!(!files.get_setup_open());
    app.app.hide().unwrap();
}

/// A preview opened by a click, or by a download that failed, gives the
/// keyboard back where it was. A phone's own keyboard stays away.
#[test]
fn a_preview_gives_the_keyboard_back() {
    let app = App::new();
    let attachments = app.app.global::<MailAttachments>();
    attachments.set_name("plan.zip".into());
    app.tab_to("Calendar");
    let before = app.focused();
    for phone in [false, true] {
        app.app.global::<FormFocus>().set_on_screen_keyboard(phone);
        attachments.set_open(true);
        app.settle();
        assert_eq!(app.focused_form().as_deref(), Some("plan.zip"));
        app.key(Key::Escape);
        assert!(!attachments.get_open());
        assert_eq!(app.focused() == before, !phone, "on a phone: {phone}");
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

const FILLED: [Filled; 15] = [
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
        "Gmail with an app password",
        |app| {
            app.settings("Accounts");
            app.press("Add Gmail")
        },
        &["Email address", "Google app password"],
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

/// Mail in the list, one of them open, and what was done to it.
fn with_mail(app: &App) -> Rc<RefCell<Vec<String>>> {
    let rows: Vec<EmailRow> = (1..=9)
        .map(|id| EmailRow {
            id,
            account_id: 1,
            sender: format!("Sender {id}").into(),
            subject: format!("Message {id}").into(),
            selected: id == 2,
            ..Default::default()
        })
        .collect();
    app.app.set_mail_list_entries(model(
        rows.iter()
            .zip(0..)
            .map(|(email, email_index)| MailListEntry {
                email: email.clone(),
                email_index,
                ..Default::default()
            })
            .collect(),
    ));
    app.app.set_emails(model(rows));
    app.app
        .global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    app.app.set_has_selected(true);
    let done = Rc::new(RefCell::new(Vec::new()));
    let note = done.clone();
    app.app.on_message_action_for_email(move |id, action| {
        note.borrow_mut().push(format!("{action} {id}"));
    });
    let note = done.clone();
    app.app
        .on_message_action(move |action| note.borrow_mut().push(action.into()));
    let note = done.clone();
    app.app
        .on_open_compose(move |_| note.borrow_mut().push("compose".into()));
    app.settle();
    done
}

/// Runs the test twice, each time with an app of its own. A window that changes
/// in one step, as when it is maximized, can be drawn before the timers run or
/// after them.
fn in_both_orders(run: fn(App)) {
    for draws_first in [false, true] {
        std::thread::spawn(move || {
            run(App {
                draws_first,
                ..App::new()
            });
        })
        .join()
        .unwrap_or_else(|_| panic!("drawn first: {draws_first}"));
    }
}

/// Makes the window this wide and lets what follows from it happen.
fn width(app: &App, width: u32) {
    app.app
        .window()
        .set_size(slint::PhysicalSize::new(width, 900));
    if app.draws_first {
        app.draw();
    }
    for _ in 0..3 {
        app.settle();
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

/// What the field with the cursor holds.
fn typed(app: &App) -> Option<String> {
    let field = app.focused()?.downcast::<TextInput>()?;
    Some(field.as_pin_ref().text().into())
}

/// What a letter typed into the field with the cursor makes of it.
fn with_letter(app: &App, letter: &str) -> Option<String> {
    let field = app.focused()?.downcast::<TextInput>()?;
    let field = field.as_pin_ref();
    let mut text = String::from(field.text());
    let cursor = field.cursor_position_byte_offset() as usize;
    text.insert_str(cursor, letter);
    Some(text)
}

fn keeps_the_keyboard((name, open, _): Form, draws_first: bool) -> Result<(), String> {
    let app = App {
        draws_first,
        ..App::new()
    };
    let done = with_mail(&app);
    open(&app)?;
    app.settle();
    // One that starts on a button can have a field further on.
    for _ in 0..12 {
        if app.keyboard_up() || app.focused_form().as_deref() != Some(name) {
            break;
        }
        app.step(Key::Tab);
    }
    app.settle();
    let wanted = with_letter(&app, "a");
    app.key("a");
    let writes = wanted.is_some() && typed(&app) == wanted;
    if writes {
        app.key("b");
        app.key(Key::LeftArrow);
    }
    done.take();
    for size in [900, 1320] {
        let label = app.focused_label();
        let wanted = with_letter(&app, "c");
        width(&app, size);
        if app.focused_form().as_deref() != Some(name) {
            return Err(format!(
                "at {size} the focus is on {:?} in {:?}",
                app.focused_label(),
                app.focused_form()
            ));
        }
        app.key(if writes { "c" } else { "j" });
        if writes && (app.focused_label() != label || typed(&app) != wanted) {
            return Err(format!(
                "at {size} {wanted:?} in {label:?} is {:?} in {:?}",
                typed(&app),
                app.focused_label()
            ));
        }
    }
    let done = done.take();
    if !done.is_empty() {
        return Err(format!("the mail had {done:?}"));
    }
    app.app.hide().unwrap();
    Ok(())
}

/// Every form keeps the keyboard in a window that gets narrower and wider, with
/// the cursor where it was, and no key does anything to the mail (#2152).
#[test]
fn every_form_keeps_the_keyboard_in_a_narrower_window() {
    // Each has an app of its own, which belongs to its thread.
    let problems: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = FORMS
            .chunks(FORMS.len().div_ceil(4))
            .map(|forms| {
                scope.spawn(move || {
                    let problem = |(form, draws_first): (Form, bool)| {
                        std::thread::spawn(move || keeps_the_keyboard(form, draws_first))
                            .join()
                            .unwrap_or_else(|_| Err("it panics".into()))
                            .err()
                            .map(|problem| {
                                format!("{}, drawn first {draws_first}: {problem}", form.0)
                            })
                    };
                    forms
                        .iter()
                        .flat_map(|form| [(*form, false), (*form, true)])
                        .filter_map(problem)
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        runs.into_iter()
            .flat_map(|run| run.join().unwrap())
            .collect()
    });
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// A narrow window lays the fields of these forms out anew. Each of them keeps
/// the cursor, wherever it is in the text, also as the window gets wide again.
#[test]
fn every_field_keeps_the_cursor_in_another_layout() {
    in_both_orders(each_field_keeps_the_cursor);
}

fn each_field_keeps_the_cursor(app: App) {
    // How each opens, and how many fields it has at least.
    type Fields = (&'static str, fn(&App), usize);
    let forms: [Fields; 4] = [
        (
            "a rule",
            |app| {
                app.settings("Rules");
                let rules = app.app.global::<MailRules>();
                rules.set_conditions(model(vec![RuleConditionRow::default(); 2]));
                rules.set_editing(true);
            },
            3,
        ),
        (
            "an account",
            |app| {
                app.settings("Accounts");
                app.app.set_account_form_open(true);
            },
            6,
        ),
        (
            "a proxy",
            |app| {
                app.app.global::<Network>().set_mode_index(2);
                app.settings("Network");
            },
            5,
        ),
        ("an account's name", |app| app.account(1), 1),
    ];
    let mut problems = Vec::new();
    for (name, open, least) in forms {
        open(&app);
        app.settle();
        let mut fields = Vec::new();
        for _ in 0..80 {
            // A narrow window has no search for the settings.
            if !app.keyboard_up() || app.focused_label() == "Search settings" {
                app.step(Key::Tab);
                continue;
            }
            // The first one again.
            if typed(&app).is_some_and(|text| text.contains("1332")) {
                break;
            }
            app.key("1");
            app.key("2");
            app.key(Key::LeftArrow);
            let label = app.focused_label();
            for size in [900, 1320] {
                let wanted = with_letter(&app, "3");
                width(&app, size);
                app.key("3");
                if app.focused_label() != label || typed(&app) != wanted {
                    problems.push(format!(
                        "{name} at {size}: {wanted:?} in {label:?} is {:?} in {:?}",
                        typed(&app),
                        app.focused_label()
                    ));
                }
            }
            fields.push(label);
            app.step(Key::Tab);
        }
        if fields.len() < least {
            problems.push(format!("{name} has only {fields:?}"));
        }
        app.app.global::<MailRules>().set_editing(false);
        app.app.set_account_form_open(false);
        app.reset();
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    app.app.hide().unwrap();
}

/// A word that an input method is still at stays in the name of an account, and
/// a change of the window saves nothing.
#[test]
fn an_unfinished_name_stays_in_another_layout() {
    in_both_orders(|app| {
        let saved = Rc::new(Cell::new(0));
        let saves = saved.clone();
        app.app
            .on_save_account_name(move |_, _| saves.set(saves.get() + 1));
        app.account(1);
        app.tab_to("Account name");
        app.key("a");
        app.compose_word("wo");
        for size in [900, 1320] {
            width(&app, size);
            assert_eq!(app.focused_label(), "Account name", "at {size}");
            let field = app.focused().unwrap().downcast::<TextInput>().unwrap();
            assert_eq!(field.as_pin_ref().preedit_text(), "wo", "at {size}");
            assert_eq!(saved.get(), 0, "at {size}");
        }
        app.app.hide().unwrap();
    });
}

/// What screen readers call the text of a message.
const TEXT: &str = "Write your message…";

/// The same for a message in each of its fields, for its menus and for what
/// opens over it.
#[test]
fn a_message_keeps_the_keyboard_in_a_narrower_window() {
    in_both_orders(message_keeps_the_keyboard);
}

fn message_keeps_the_keyboard(app: App) {
    let done = with_mail(&app);
    let composer = app.app.global::<ComposerUi>();
    app.compose();
    for field in ["Subject", TEXT] {
        app.tab_to(field);
        for size in [900, 1320, 700, 1320] {
            let before = typed(&app).unwrap_or_default();
            width(&app, size);
            assert_eq!(app.focused_label(), field, "at {size}");
            for letter in ["a", "j"] {
                app.key(letter);
            }
            assert_eq!(
                typed(&app).unwrap_or_default().len(),
                before.len() + 2,
                "{field} at {size}"
            );
        }
    }
    // Without the app's editor each letter goes to the start.
    assert_eq!(composer.get_body(), "jajajajaHello there");
    // Bigger text and another place for the message.
    app.app.set_workspace_layout("minimal".into());
    width(&app, 1320);
    app.app.set_mail_sidebar_collapsed(true);
    width(&app, 1320);
    assert_eq!(app.focused_label(), TEXT);
    // One that waits as a bar comes back up in a narrow window.
    composer.set_minimized(true);
    app.settle();
    width(&app, 900);
    assert_eq!(app.focused_label(), TEXT);
    app.key("a");
    assert_eq!(done.take(), Vec::<String>::new());
    composer.set_open(false);
    width(&app, 900);
    app.key(Key::Control);
    let focused = app.focused();
    assert!(
        focused.is_some_and(|item| !hidden(&item)),
        "the page has the keys"
    );
    app.app.hide().unwrap();
}

/// A menu keeps the keys while the window changes, and gives them to the page
/// that shows then.
#[test]
fn a_menu_keeps_the_keys_in_a_narrower_window() {
    in_both_orders(menu_keeps_the_keys);
}

fn menu_keeps_the_keys(app: App) {
    let done = with_mail(&app);
    app.press("More message actions").unwrap();
    let menus = || {
        WindowInner::from_pub(app.app.window())
            .active_popups()
            .len()
    };
    assert_eq!(menus(), 1);
    for size in [900, 1320, 900] {
        width(&app, size);
        assert_eq!(menus(), 1, "at {size}");
        app.key("a");
        assert_eq!(done.take(), Vec::<String>::new(), "at {size}");
    }
    app.key(Key::Escape);
    assert_eq!(menus(), 0);
    width(&app, 900);
    app.key("a");
    assert_eq!(done.take().len(), 1, "the page has the keys again");
    app.app.hide().unwrap();
}

/// Whatever has the focus, no key acts on a view that something lies over.
#[test]
fn no_key_reaches_a_view_beneath_something() {
    let app = App::new();
    let done = with_mail(&app);
    app.key(Key::DownArrow);
    let list = app.focused().unwrap();
    done.take();
    app.key("a");
    assert_eq!(done.take().len(), 1, "keys act on the mail");
    let focus_list = || {
        WindowInner::from_pub(app.app.window()).set_focus_item(
            &list,
            true,
            FocusReason::Programmatic,
        );
    };
    app.compose();
    type Cover = (&'static str, fn(&AppWindow, bool));
    let covers: [Cover; 3] = [
        ("a message", |_, _| ()),
        ("What's new", |app, open| {
            app.global::<WhatsNew>().set_open(open)
        }),
        ("a form", |app, open| app.global::<WhenUi>().set_open(open)),
    ];
    for (name, open) in covers {
        open(&app.app, true);
        app.settle();
        focus_list();
        for key in ["a", "j", "i", "u"] {
            app.key(key);
        }
        app.key(Key::Delete);
        app.key(Key::Return);
        assert_eq!(done.take(), Vec::<String>::new(), "beneath {name}");
        open(&app.app, false);
        app.settle();
    }
    app.app.hide().unwrap();
}

/// A click on a button of a dialog over the mail gives the button the keyboard,
/// as it does over the files, so that Tab goes on from it. On the mail itself
/// the mail keeps it.
#[test]
fn a_button_takes_the_keyboard_outside_the_mail() {
    let app = App::new();
    let done = with_mail(&app);
    let attachments = app.app.global::<MailAttachments>();
    attachments.set_name("plan.zip".into());
    for view in ["mail", "files"] {
        app.app.set_active_view(view.into());
        app.settle();
        attachments.set_open(true);
        app.settle();
        app.click(&app.button("Download").unwrap());
        assert_eq!(app.focused_label(), "Download", "over {view}");
        assert_eq!(app.focused_form().as_deref(), Some("plan.zip"));
        attachments.set_open(false);
        app.settle();
    }
    for (view, button) in [("files", "Refresh"), ("contacts", "Reload contacts")] {
        app.app.set_active_view(view.into());
        app.settle();
        app.click(&app.button(button).unwrap());
        assert_eq!(app.focused_label(), button, "in {view}");
    }
    app.app.set_active_view("mail".into());
    app.settle();
    app.key(Key::DownArrow);
    let list = app.focused();
    done.take();
    app.click(&app.button("Archive message").unwrap());
    assert_eq!(done.take(), ["archive"]);
    assert!(app.focused() == list, "the mail keeps it");
    app.app.hide().unwrap();
}

/// What had the focus is gone. A form over the mail gets the next key then, and
/// never the mail beneath it.
#[test]
fn a_form_gets_the_keys_of_a_control_that_is_gone() {
    let app = App::new();
    let done = with_mail(&app);
    app.key(Key::DownArrow);
    let list = app.focused().unwrap();
    let window = WindowInner::from_pub(app.app.window());
    for (name, open, _) in FORMS
        .iter()
        .filter(|form| ["Move to", "Snooze until"].contains(&form.0))
    {
        open(&app).unwrap();
        app.settle();
        window.set_focus_item(&list, true, FocusReason::Programmatic);
        window.set_focus_item(&list, false, FocusReason::Programmatic);
        done.take();
        app.key("a");
        assert_eq!(done.take(), [""; 0], "{name}");
        assert_eq!(app.focused_form().as_deref(), Some(*name));
        app.key(Key::Escape);
        app.settle();
    }
    app.app.hide().unwrap();
}

/// On Files and in Settings a key still gets there once the button that had
/// the focus is gone.
#[test]
fn files_and_settings_have_the_keys_of_a_button_that_is_gone() {
    let app = App::new();
    let window = WindowInner::from_pub(app.app.window());
    // The rail is beside the page, so the page is asked and not the closest
    // part around the button.
    let button_goes = || {
        let rail = app.button("Calendar").unwrap();
        window.set_focus_item(&rail, true, FocusReason::TabNavigation);
        app.settle();
        let held = app.focused().unwrap();
        window.set_focus_item(&held, false, FocusReason::TabNavigation);
        assert!(app.focused().is_none());
    };
    app.app.set_active_view("files".into());
    app.settle();
    let files = app.app.global::<FilesUi>();
    files.set_preview_open(true);
    app.settle();
    button_goes();
    app.key(Key::Escape);
    assert!(!files.get_preview_open(), "files");
    app.settings("General");
    let page = app.focused().expect("the page has the keys");
    button_goes();
    app.key(Key::DownArrow);
    assert!(app.focused() == Some(page), "settings");
    app.app.hide().unwrap();
}

/// A message in a window of its own has its keys back after a click above it,
/// also from a button that had them.
#[test]
fn a_message_in_its_own_window_has_its_keys_after_a_click() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let reader = ReaderWindow::new().unwrap();
    flectar_mail::form_focus::connect(&reader);
    reader.global::<MotionSettings>().set_enabled(false);
    reader
        .window()
        .set_size(slint::PhysicalSize::new(1000, 800));
    let message = reader.global::<ReaderUi>();
    message.set_selected_sender("Ann".into());
    message.set_selected_subject("A plan".into());
    message.set_selected_plain_text("Hello there".into());
    let done = Rc::new(RefCell::new(Vec::new()));
    let note = done.clone();
    reader.on_message_action(move |action| note.borrow_mut().push(action.to_string()));
    reader.show().unwrap();
    let settle = || {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                let mut pixels = vec![Rgb8Pixel::default(); 1000 * 800];
                renderer.render(&mut pixels, 1000);
            });
        }
    };
    settle();
    let inner = WindowInner::from_pub(reader.window());
    let button = |name: &str| {
        ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                let fits = !hidden(item)
                    && item.accessible_role() == AccessibleRole::Button
                    && label(item).as_deref() == Some(name);
                if fits {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("no button is called {name:?}"))
    };
    let focused = || inner.focus_item.borrow().upgrade();
    let text = focused().expect("the message has the keys");
    for held in [false, true] {
        if held {
            let star = button("Star message");
            inner.set_focus_item(&star, true, FocusReason::TabNavigation);
            settle();
        }
        let archive = button("Archive message");
        let place = archive.map_to_window(archive.geometry().center());
        let position = slint::LogicalPosition::new(place.x, place.y);
        let left = slint::platform::PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed {
                position,
                button: left,
            },
            WindowEvent::PointerReleased {
                position,
                button: left,
            },
        ] {
            reader.window().dispatch_event(event);
        }
        settle();
        assert_eq!(done.take(), ["archive"], "the click, held: {held}");
        for event in [
            WindowEvent::KeyPressed { text: "a".into() },
            WindowEvent::KeyReleased { text: "a".into() },
        ] {
            reader.window().dispatch_event(event);
        }
        settle();
        assert_eq!(done.take(), ["archive"], "the key, held: {held}");
        assert!(focused().as_ref() == Some(&text), "held: {held}");
    }
    reader.hide().unwrap();
}

/// A button at the top of a message being written takes the keyboard from the
/// field that had it, which finishes an address that is still typed there.
#[test]
fn a_button_above_a_message_being_written_takes_the_keyboard() {
    let app = App::new();
    app.compose();
    let maximize = app.button("Maximize").unwrap();
    app.click(&maximize);
    assert!(app.app.global::<ComposerUi>().get_maximized());
    assert_eq!(app.focused_label(), "Restore size");
    app.app.hide().unwrap();
}

/// The list has the keys, and the arrows go on in it.
fn list_goes_on(app: &App, list: &ItemRc, what: &str) {
    assert!(app.focused().as_ref() == Some(list), "{what}");
    let opened = Rc::new(Cell::new(0));
    let count = opened.clone();
    app.app.on_select_email(move |_| count.set(count.get() + 1));
    app.key(Key::DownArrow);
    assert_eq!(opened.get(), 1, "{what}");
}

/// Mail in the rail opens nothing while mail shows, and the list keeps the keys.
/// The other pages' buttons take them, so that Tab goes on from there.
#[test]
fn a_click_on_mail_in_the_rail_leaves_the_keys() {
    let app = App::new();
    with_mail(&app);
    app.key(Key::DownArrow);
    let list = app.focused().unwrap();
    app.click(&app.button("Mail").unwrap());
    list_goes_on(&app, &list, "Mail");
    app.click(&app.button("Contacts").unwrap());
    assert_eq!(app.app.get_active_view(), "contacts");
    assert_eq!(app.focused_label(), "Contacts");
    app.app.hide().unwrap();
}

/// The list has the keys again once the profiles' menu closes, whether one was
/// chosen or not.
#[test]
fn a_click_on_the_profiles_leaves_the_keys() {
    let app = App::new();
    with_mail(&app);
    let menu = app.app.global::<ProfileMenu>();
    let work = MailProfileRow {
        id: "work".into(),
        name: "Work".into(),
        account_count: 1,
        ..Default::default()
    };
    let entry = menu.invoke_entry(work.clone(), "".into());
    menu.set_entries(model(vec![entry]));
    app.app.set_mail_profiles(model(vec![work]));
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let note = chosen.clone();
    app.app
        .on_select_mail_profile(move |id| note.borrow_mut().push(id.to_string()));
    app.settle();
    app.key(Key::DownArrow);
    let list = app.focused().unwrap();
    let menus = || {
        WindowInner::from_pub(app.app.window())
            .active_popups()
            .len()
    };
    app.click(&app.button("Profile").unwrap());
    assert_eq!(menus(), 1);
    app.key(Key::Escape);
    assert_eq!(menus(), 0);
    list_goes_on(&app, &list, "closed with Escape");
    app.click(&app.button("Profile").unwrap());
    app.press_where("Work", |label| label.starts_with("Work"))
        .unwrap();
    assert_eq!((menus(), chosen.take()), (0, vec!["work".to_string()]));
    list_goes_on(&app, &list, "chosen");
    app.app.hide().unwrap();
}
