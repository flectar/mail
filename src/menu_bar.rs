//! The Mac's menu bar (#813): what its items do now, and the keys they show.
//!
//! ui/menu-bar.slint has the menus with their titles, and `native` makes them
//! in AppKit. An item does what a button or a key of the app does already, in
//! the window in front. One that can't do anything now is gray and never
//! missing, as Apple's guidelines ask, so people learn where it is.

use super::*;
use crate::composer::HostRef;
use crate::shortcuts::{Chord, Press};
use i_slint_core::window::WindowInner;
use slint::platform::{Key, WindowEvent, WindowEventDispatchResult};
use std::rc::Weak;

#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
pub(crate) use native::{connect, install, reload};

/// The app's window in front, which the menus act on.
enum Front {
    Main(AppWindow),
    /// A conversation's own window.
    Conversation(ReaderRef),
    /// A message's own window, while it is written.
    Message(ComposerWindow),
}

impl Front {
    fn window(&self) -> &slint::Window {
        match self {
            Self::Main(app) => app.window(),
            Self::Conversation(reader) => reader.window(),
            Self::Message(window) => window.window(),
        }
    }

    /// Whether the cursor is in a text field, or in the message being written.
    fn typing(&self) -> bool {
        WindowInner::from_pub(self.window()).text_input_focused()
    }

    /// A key pressed in the window hands help to the keyboard, as in the
    /// window's own events.
    #[cfg(target_os = "macos")]
    fn key_pressed(&self) {
        match self {
            Self::Main(app) => app.global::<ActionTooltip>(),
            Self::Conversation(reader) => reader.global(),
            Self::Message(window) => window.global(),
        }
        .set_keyboard(true);
    }

    /// The main window, while nothing in it waits for an answer.
    fn main(&self) -> Option<AppWindow> {
        match self {
            Self::Main(app) => (app.get_has_mail() && free(app)).then(|| app.clone_strong()),
            _ => None,
        }
    }

    /// The reader, while it shows a conversation that nothing covers.
    fn reader(&self) -> Option<ReaderRef> {
        match self {
            Self::Main(_) => {
                let app = self.main()?;
                // On one page the conversation takes the list's place.
                let one_page = app.get_compact_layout() || app.get_workspace_layout() == "minimal";
                (app.get_active_view() == "mail"
                    && app.get_has_selected()
                    && !app.global::<MailAttachments>().get_open()
                    && (!one_page || app.get_mail_compact_page() == "message"))
                    .then(|| ReaderRef::main(&app))
            }
            Self::Conversation(reader) => match reader {
                ReaderRef::Window { window, .. } if !window.get_dialog_open() => {
                    reader.host().upgrade()
                }
                _ => None,
            },
            Self::Message(_) => None,
        }
    }

    /// Whether a message or a signature is being written here.
    fn writes(&self) -> bool {
        match self {
            Self::Main(app) => app.global::<ComposerUi>().get_modal(),
            Self::Conversation(_) => false,
            Self::Message(_) => true,
        }
    }

    /// What is being written here, while nothing is asked about it and it
    /// isn't on its way.
    fn composer(&self) -> Option<HostRef> {
        let composer = match self {
            _ if !self.writes() => return None,
            Self::Main(app) => HostRef::Main(app.clone_strong()),
            Self::Message(window) => HostRef::Window(window.clone_strong()),
            Self::Conversation(_) => return None,
        };
        let free = !composer.ui().get_sending()
            && !composer.global::<MenuCommands>().get_composer_asks()
            && !composer.global::<WhenUi>().get_open();
        free.then_some(composer)
    }

    /// The message being written, where there is one and no signature.
    fn message(&self) -> Option<HostRef> {
        self.composer()
            .filter(|composer| composer.ui().get_mode() != "signature")
    }
}

/// Whether nothing in the main window waits for an answer.
fn free(app: &AppWindow) -> bool {
    app.get_startup_ready()
        && !app.get_dialog_open()
        && !app.global::<ComposerUi>().get_modal()
        && !app.get_calendar_editor_shown()
}

/// Asks a window's views for what only they can do.
fn ask(commands: &MenuCommands<'_>, command: &str, argument: &str) {
    commands.set_command(command.into());
    commands.set_argument(argument.into());
    commands.set_asked(commands.get_asked().wrapping_add(1));
}

/// What an item does now, and how it shows.
struct Command {
    run: Box<dyn FnOnce()>,
    /// It has a check mark.
    checked: bool,
    /// It has its other title, as it takes back what it did.
    opposite: bool,
    /// The title it has for this mail, in place of its own.
    title: Option<slint::SharedString>,
}

/// `run` for an item that `can` run now.
fn when(can: bool, run: impl FnOnce() + 'static) -> Option<Command> {
    can.then(|| Command {
        run: Box::new(run),
        checked: false,
        opposite: false,
        title: None,
    })
}

impl Command {
    fn checked(self, checked: bool) -> Self {
        Self { checked, ..self }
    }

    fn opposite(self, opposite: bool) -> Self {
        Self { opposite, ..self }
    }
}

/// The mail the Message menu's actions act on: the checked rows, else the one
/// the list's cursor is on, else the open conversation. The list's own keys
/// go by the same rule.
struct Target {
    /// The open conversation's reader, or `None` for the list's rows.
    reader: Option<ReaderRef>,
    app: AppWindow,
    unread: bool,
    starred: bool,
    draft: bool,
    /// A draft in another folder than Drafts, which can move.
    draft_moves: bool,
    /// Mail kept on this device, which has no archive or spam.
    local: bool,
    /// What its folders don't allow, as in a mailbox shared to be read, and
    /// whether Delete is for good.
    limits: MailLimits,
}

impl Target {
    fn of_rows(app: AppWindow, rows: &[&MailMessage], limits: MailLimits) -> Self {
        let local = app.global::<LocalMailUi>().get_account_id();
        Self {
            unread: rows.iter().any(|row| row.unread),
            starred: rows.iter().all(|row| row.starred),
            draft: rows.iter().all(|row| is_draft(row)),
            draft_moves: rows
                .iter()
                .all(|row| row.is_draft_elsewhere() && !row.rights.unsent),
            local: rows.iter().all(|row| row.account_id == i64::from(local)),
            limits,
            reader: None,
            app,
        }
    }

    fn open(reader: ReaderRef) -> Self {
        let ui = reader.ui();
        Self {
            unread: ui.get_selected_unread(),
            starred: ui.get_selected_starred(),
            draft: ui.get_selected_is_draft(),
            draft_moves: ui.get_selected_draft_moves(),
            local: reader.global::<LocalMailUi>().get_selected(),
            limits: reader.global::<MailLimitsUi>().get_selected(),
            app: reader.app().clone_strong(),
            reader: Some(reader),
        }
    }

    /// `id`, one of the Message menu's items, for this mail.
    fn command(self, id: &str) -> Option<Command> {
        let limits = &self.limits;
        let can = match id {
            "trash" if limits.deletes_for_good => !limits.no_moving,
            "trash" => !limits.no_trash,
            "move-to" if self.draft => self.draft_moves && !limits.no_moving,
            _ if self.draft => false,
            "archive" => !self.local && !limits.no_archive,
            "spam" => !self.local && !limits.no_spam,
            "move-to" => !limits.no_moving,
            "toggle-read" => !limits.no_marking,
            "toggle-star" => !limits.no_starring,
            _ => true,
        };
        let opposite = match id {
            "toggle-read" => !self.unread,
            "toggle-star" => self.starred,
            "trash" => limits.deletes_for_good,
            _ => false,
        };
        // The names the views and Rust have for these.
        let action = match id {
            "toggle-read" if self.reader.is_none() => "toggle_read",
            "toggle-read" if self.unread => "mark_read",
            "toggle-read" => "mark_unread",
            "toggle-star" if self.reader.is_none() => "toggle_star",
            "toggle-star" if self.starred => "unstar",
            "toggle-star" => "star",
            "move-to" => "move",
            "copy-to" => "copy",
            "archive" => "archive",
            "spam" => "spam",
            _ if limits.deletes_for_good => "delete_permanently",
            _ => "trash",
        };
        when(can, move || self.act(action)).map(|command| command.opposite(opposite))
    }

    fn act(self, action: &'static str) {
        let Some(reader) = self.reader else {
            ask(&self.app.global(), "message", action);
            return;
        };
        match (action, &reader) {
            ("move" | "copy", _) => {
                let picker = reader.global::<MovePickerUi>();
                picker.set_return_to("reader".into());
                picker.invoke_request(action.into(), "open".into(), -1);
            }
            // Deleting for good asks first.
            ("delete_permanently", ReaderRef::Main(app)) => {
                app.invoke_confirm_trash_deletion("selected".into(), -1);
            }
            ("delete_permanently", ReaderRef::Window { window, .. }) => {
                window.invoke_confirm_trash_deletion();
            }
            (_, ReaderRef::Main(app)) => app.invoke_message_action(action.into()),
            (_, ReaderRef::Window { window, .. }) => window.invoke_message_action(action.into()),
        }
    }
}

/// What the menus act on: the app, and its mail once that is there.
struct Menus {
    app: slint::Weak<AppWindow>,
    mail: RefCell<Weak<RefCell<InboxState>>>,
}

impl Menus {
    fn new(app: &AppWindow) -> Self {
        Self {
            app: app.as_weak(),
            mail: RefCell::default(),
        }
    }

    /// What the item `id` does now with this window in front, or `None` while
    /// it can't do anything.
    fn command(&self, front: Option<&Rc<Front>>, id: &str) -> Option<Command> {
        let app = self.app.upgrade()?;
        let (name, argument) = id.split_once(':').unwrap_or((id, ""));
        match name {
            // ---- Flectar Mail, and Help ----
            "settings" => when(free(&app), move || {
                window_controller::activate(&app, None);
                crate::whats_new::give_way(&app);
                app.invoke_open_settings();
            }),
            "shortcuts" => when(free(&app), move || {
                window_controller::activate(&app, None);
                crate::whats_new::give_way(&app);
                app.set_settings_tab("Shortcuts".into());
                app.invoke_open_settings();
            }),

            // ---- File ----
            "compose" => {
                let can_send = app.global::<LocalMailUi>().get_can_send();
                match front.map(Rc::as_ref) {
                    None | Some(Front::Main(_)) => {
                        when(can_send && app.get_has_mail() && free(&app), move || {
                            if !app.get_compose_in_window() {
                                window_controller::activate(&app, None);
                            }
                            app.invoke_open_compose("".into());
                        })
                    }
                    Some(_) => when(can_send && app.get_startup_ready(), move || {
                        composer::open_new_window(&app);
                    }),
                }
            }
            "new-tab" | "close-tab" | "reopen-tab" | "previous-tab" | "next-tab" => {
                let app = front?.main()?;
                let tabs = app.global::<TabsUi>();
                let can = tabs.get_enabled()
                    && match name {
                        "reopen-tab" => tabs.get_can_reopen(),
                        "previous-tab" | "next-tab" => tabs.get_rows().row_count() > 1,
                        _ => true,
                    };
                let command: slint::SharedString = name.trim_end_matches("-tab").into();
                when(can, move || {
                    app.global::<TabsUi>().invoke_command(command);
                })
            }
            "open-message-in-window" => {
                let front = front?;
                let app = front.main()?;
                let windows = app.global::<ReaderWindows>();
                let row = app.global::<MenuCommands>().get_cursor_row();
                let row = if row != -1 {
                    row
                } else {
                    front.reader()?;
                    self.mail
                        .borrow()
                        .upgrade()?
                        .try_borrow()
                        .ok()?
                        .marked_row()?
                        .id
                };
                when(windows.get_available(), move || {
                    app.global::<ReaderWindows>().invoke_open(row);
                })
            }
            "attach" => {
                let message = front?.message()?;
                when(true, move || message.ui().invoke_pick_attachments())
            }
            "save-eml" if app.get_mail_selection_count() > 0 && front?.main().is_some() => {
                let all = app.global::<WholeListUi>().get_past_loaded();
                let mail = self.mail.borrow().upgrade()?;
                let mail = mail.try_borrow().ok()?;
                let any = mail
                    .messages
                    .iter()
                    .any(|row| mail.checked_ids.contains(&row.id) && !is_draft(row));
                when(!all && any, move || {
                    app.invoke_bulk_message_action("save_eml".into());
                })
            }
            "save-eml" => {
                let reader = front?.reader()?;
                when(!reader.ui().get_selected_is_draft(), move || {
                    reader.global::<MessageFiles>().invoke_save();
                })
            }
            "print" => {
                let reader = front?.reader()?;
                let can = app.get_print_supported() && !reader.ui().get_selected_is_draft();
                when(can, move || match &reader {
                    ReaderRef::Main(app) => app.invoke_print_message(),
                    ReaderRef::Window { window, .. } => window.invoke_print_message(),
                })
            }

            // ---- Edit ----
            "undo" | "redo" | "cut" | "copy" | "paste" | "paste-plain" | "select-all" => {
                self.edit(app, front?, name)
            }
            "find" => {
                let front = front?;
                if let Some(composer) = front.composer() {
                    return when(true, move || ask(&composer.global(), "find-in-text", ""));
                }
                let reader = front.reader()?;
                when(true, move || ask(&reader.global(), "find", ""))
            }
            "search" => {
                let app = front?.main()?;
                when(app.get_active_view() == "mail", move || {
                    ask(&app.global(), "search", "");
                })
            }

            // ---- Format ----
            "format" => format(front?.composer()?, argument),
            "fonts" => {
                let composer = front?.composer()?;
                let can = !composer.ui().get_plain_text();
                when(can, move || ask(&composer.global(), "fonts", ""))
            }
            "insert-image" => {
                let composer = front?.composer()?;
                when(!composer.ui().get_plain_text(), move || {
                    composer.ui().invoke_insert_images();
                })
            }

            // ---- View ----
            "sidebar" => {
                let app = front?.main()?;
                let (hidden, set): (bool, fn(&AppWindow, bool)) =
                    match app.get_active_view().as_str() {
                        "mail" => (
                            app.get_mail_sidebar_collapsed(),
                            AppWindow::set_mail_sidebar_collapsed,
                        ),
                        "calendar" => (
                            app.get_calendar_sidebar_collapsed(),
                            AppWindow::set_calendar_sidebar_collapsed,
                        ),
                        "contacts" => (
                            app.get_contacts_sidebar_collapsed(),
                            AppWindow::set_contacts_sidebar_collapsed,
                        ),
                        "files" => (
                            app.get_files_sidebar_collapsed(),
                            AppWindow::set_files_sidebar_collapsed,
                        ),
                        _ => return None,
                    };
                when(!app.get_compact_layout(), move || set(&app, !hidden))
                    .map(|command| command.opposite(hidden))
            }
            "layout" => {
                let app = front?.main()?;
                let layout = slint::SharedString::from(argument);
                let current = app.get_workspace_layout() == layout;
                when(!app.get_compact_layout(), move || {
                    app.set_workspace_layout(layout.clone());
                    app.invoke_save_workspace_layout(layout);
                })
                .map(|command| command.checked(current))
            }
            "zoom-in" | "zoom-out" | "zoom-reset" => {
                let front = front?;
                let reader = front.reader();
                let replying = reader
                    .as_ref()
                    .is_some_and(|reader| reader.global::<QuickReply>().get_focused());
                if replying || front.composer().is_some() {
                    let action = name.to_owned();
                    return when(crate::compose_zoom::can(name), move || {
                        crate::compose_zoom::change(&action);
                    });
                }
                let reader = reader?;
                let command = slint::SharedString::from(name);
                when(true, move || reader.email().invoke_command(command))
            }
            "view" => {
                let view = slint::SharedString::from(argument);
                let current = matches!(front.map(Rc::as_ref), Some(Front::Main(_)))
                    && app.get_active_view() == view;
                when(app.get_has_mail() && free(&app), move || {
                    window_controller::activate(&app, None);
                    app.set_active_view(view);
                })
                .map(|command| command.checked(current))
            }

            // ---- Mailbox ----
            "check-all-mail" => when(app.get_startup_ready() && app.get_has_mail(), move || {
                app.invoke_sync_mail();
            }),
            "mark-all-read" => {
                let app = front?.main()?;
                let mail = self.mail.borrow().upgrade()?;
                let mail = mail.try_borrow().ok()?;
                let unread = mail.messages.iter().any(|row| row.unread);
                // As in the sidebar, not for a folder that is only read here.
                let marks = mail
                    .mailboxes
                    .iter()
                    .find(|entry| entry.scope == Some(mail.scope))
                    .is_none_or(|entry| entry.mail_rights.mark_read);
                when(
                    app.get_active_view() == "mail" && marks && (unread || app.get_can_load_more()),
                    move || {
                        app.invoke_ask_to_mark_all_read(
                            app.get_selected_scope(),
                            app.get_display_scope_title(),
                        );
                    },
                )
            }

            // ---- Message ----
            "send" => {
                let message = front?.message()?;
                let ui = message.ui();
                let can = ui.get_account_id() > 0
                    && !(ui.get_to().is_empty()
                        && ui.get_cc().is_empty()
                        && ui.get_bcc().is_empty())
                    && !ui.get_shrinking_photos()
                    && !ui.get_attaching_files()
                    && message.preferences().get_composer_preferences_ready();
                when(can, move || ask(&message.global(), "send", ""))
            }
            "forward-attachment"
                if app.get_mail_selection_count() > 0 && front?.main().is_some() =>
            {
                let all = app.global::<WholeListUi>().get_past_loaded();
                when(
                    !all && app.global::<LocalMailUi>().get_can_send(),
                    move || {
                        app.invoke_bulk_message_action("forward_attachment".into());
                    },
                )
            }
            "edit-draft" => {
                let reader = front?.reader()?;
                let can = reader.ui().get_selected_is_draft() || reader.ui().get_draft_beside();
                when(can, move || {
                    reader.compose_message_action("edit_draft".into())
                })
            }
            "reply" | "reply-all" | "forward" | "forward-attachment" | "edit-as-new" => {
                let reader = front?.reader()?;
                let can = !reader.ui().get_selected_is_draft()
                    && reader.global::<LocalMailUi>().get_can_send();
                let action = name.replace('-', "_");
                when(can, move || reader.compose_message_action(action.into()))
            }
            "reply-list" => {
                let reader = front?.reader()?;
                let can = !reader.ui().get_selected_is_draft()
                    && !reader.email().get_reply_list().is_empty()
                    && reader.global::<LocalMailUi>().get_can_send();
                let title = reader.email().invoke_reply_list_title(LIST_ROOM);
                when(can, move || {
                    reader.compose_message_action("reply_list".into())
                })
                .map(|command| Command {
                    title: Some(title),
                    ..command
                })
            }
            "toggle-read" | "toggle-star" | "move-to" | "copy-to" | "archive" | "spam"
            | "trash" => self.target(front?)?.command(name),
            "open-in-browser" => {
                let reader = front?.reader()?;
                let can = app.get_browser_supported() && !reader.ui().get_selected_is_draft();
                when(can, move || match &reader {
                    ReaderRef::Main(app) => app.invoke_open_message_in_browser(),
                    ReaderRef::Window { window, .. } => window.invoke_open_message_in_browser(),
                })
            }
            "message-source" => {
                let reader = front?.reader()?;
                let shown = reader.global::<MessageSource>().get_shown();
                when(true, move || {
                    let source = reader.global::<MessageSource>();
                    if shown {
                        source.set_shown(false);
                    } else {
                        source.invoke_show();
                    }
                })
                .map(|command| command.opposite(shown))
            }
            _ => {
                debug_assert!(system_action(id).is_some(), "no command for {id}");
                None
            }
        }
    }

    fn target(&self, front: &Front) -> Option<Target> {
        if let Some(app) = front.main()
            && app.get_active_view() == "mail"
            && let Some(mail) = self.mail.borrow().upgrade()
        {
            let mail = mail.try_borrow().ok()?;
            let cursor = app.global::<MenuCommands>().get_cursor_row();
            let checked = app.get_mail_selection_count() > 0;
            let rows: Vec<_> = match checked {
                true => {
                    let rows = mail.messages.iter();
                    rows.filter(|row| mail.checked_ids.contains(&row.id))
                        .collect()
                }
                false => mail.listed_row(cursor).into_iter().collect(),
            };
            if let Some(first) = rows.first() {
                let limits = match checked {
                    true => mail.selected_limits(),
                    false => mail_limits::of(first),
                };
                return Some(Target::of_rows(app, &rows, limits));
            }
        }
        front.reader().map(Target::open)
    }

    /// Edit's commands for the text with the cursor, by the keys Slint's own
    /// fields have for them.
    fn edit(&self, app: AppWindow, front: &Rc<Front>, name: &str) -> Option<Command> {
        let typing = front.typing();
        let front = Rc::clone(front);
        let key = match name {
            "undo" if !typing => {
                // Without text to go back in, it takes back what was done to
                // mail, as the notice offers.
                let can = app.global::<Notice>().get_can_undo();
                return when(can, move || app.global::<Notice>().invoke_act());
            }
            "undo" => "Control z",
            "redo" => "Control Shift z",
            "cut" => "Control x",
            "copy" if !typing => {
                let reader = front.reader()?;
                let can = reader.ui().get_has_selection();
                return when(can, move || {
                    let ui = reader.ui();
                    ui.invoke_email_key_event("c".into(), true, false, true, false, false, false);
                });
            }
            "copy" => "Control c",
            "paste" => "Control v",
            "paste-plain" => {
                // The message pastes without formatting by a key of its own,
                // and every other field has only plain text.
                return when(typing, move || {
                    if !press(front.window(), "Control Shift v") {
                        press(front.window(), "Control v");
                    }
                });
            }
            _ if !typing && front.reader().is_some() && !self.list_has_the_keys(&app) => {
                let reader = front.reader()?;
                return when(true, move || reader.ui().invoke_select_email_text());
            }
            _ => {
                // The list checks all its rows by the same key.
                let can = typing || self.list_has_the_keys(&app);
                return when(can, move || {
                    press(front.window(), "Control a");
                });
            }
        };
        when(typing, move || {
            press(front.window(), key);
        })
    }

    fn list_has_the_keys(&self, app: &AppWindow) -> bool {
        app.global::<MenuCommands>().get_cursor_row() != -1
    }
}

/// Whether a list row is a message still to be sent.
fn is_draft(row: &MailMessage) -> bool {
    row.in_drafts || row.send_at.is_some() || row.is_draft()
}

/// A tool of the composer's toolbar, which plain-text messages don't have.
fn format(composer: HostRef, tool: &str) -> Option<Command> {
    let ui = composer.ui();
    let (name, value) = tool.split_once(':').unwrap_or((tool, ""));
    let can = !ui.get_plain_text()
        && match name {
            "link" => ui.get_selection_start() != ui.get_selection_end() && !ui.get_active_layout(),
            "indent" => ui.get_active_indent() < rich_compose::MAX_INDENT as i32,
            "outdent" => ui.get_active_indent() > 0,
            _ => true,
        };
    let on = match name {
        "bold" => ui.get_bold_active(),
        "italic" => ui.get_italic_active(),
        "underline" => ui.get_underline_active(),
        "strike" => ui.get_strike_active(),
        "code" => ui.get_code_active(),
        "family" => ui.get_active_family() == value,
        "size" => ui.get_active_size() == value,
        "color" => ui.get_active_color() == value,
        "align" => ui.get_active_align() == value,
        "direction" => ui.get_active_direction() == value,
        "heading" => ui.get_active_heading().to_string() == value,
        _ => false,
    };
    let tool = tool.to_owned();
    when(can, move || ask(&composer.global(), "format", &tool)).map(|command| command.checked(on))
}

/// The room for a mailing list's address in Reply to list, as wide as the More
/// menu of a message has it (ui/views/mail-reading-pane.slint).
const LIST_ROOM: i32 = 95;

/// The items the app's icon in the Dock has too. Apple's guidelines give a
/// mail app these two
/// (<https://developer.apple.com/design/human-interface-guidelines/dock-menus>).
const DOCK_ITEMS: &[&str] = &["compose", "check-all-mail"];

/// AppKit's own action for an item, which macOS also turns on and off.
fn system_action(id: &str) -> Option<&'static str> {
    Some(match id {
        "about" => "orderFrontStandardAboutPanel:",
        "hide" => "hide:",
        "hide-others" => "hideOtherApplications:",
        "show-all" => "unhideAllApplications:",
        "quit" => "terminate:",
        "close-window" => "performClose:",
        "full-screen" => "toggleFullScreen:",
        "minimize" => "performMiniaturize:",
        "zoom" => "performZoom:",
        "front" => "arrangeInFront:",
        _ => return None,
    })
}

/// The action every Mac app has for an Edit item. AppKit knows the menu by
/// them and adds Start Dictation and Emoji & Symbols to it (#899), and a file
/// dialog or another panel of the system acts on them itself.
fn edit_action(id: &str) -> Option<&'static str> {
    Some(match id {
        "undo" => "undo:",
        "redo" => "redo:",
        "cut" => "cut:",
        "copy" => "copy:",
        "paste" => "paste:",
        "paste-plain" => "pasteAsPlainText:",
        "select-all" => "selectAll:",
        _ => return None,
    })
}

// ---- Keys -------------------------------------------------------------------

/// The keys of the composer's toolbar, in the parts `Keys::to_parts` gives.
const FORMAT_KEYS: &[(&str, &str)] = &[
    ("format:bold", "Control b"),
    ("format:italic", "Control i"),
    ("format:underline", "Control u"),
    ("format:strike", "Control Shift x"),
    ("format:clear", "Control Shift? \\"),
    ("format:heading:0", "Control Alt Shift? 0"),
    ("format:heading:1", "Control Alt Shift? 1"),
    ("format:heading:2", "Control Alt Shift? 2"),
    ("format:heading:3", "Control Alt Shift? 3"),
    ("format:indent", "Control Shift? ]"),
    ("format:outdent", "Control Shift? ["),
    ("format:align:left", "Control Shift l"),
    ("format:align:center", "Control Shift e"),
    ("format:align:right", "Control Shift r"),
    ("format:number", "Control Shift 7"),
    ("format:bullet", "Control Shift 8"),
    ("format:quote", "Control Shift 9"),
    ("format:link", "Control k"),
    ("send", "Control \n"),
];

/// The items people choose keys for, in Settings > Keyboard shortcuts.
const CHOSEN_KEYS: &[&str] = &[
    "compose",
    "new-tab",
    "close-tab",
    "reopen-tab",
    "previous-tab",
    "next-tab",
    "open-message-in-window",
    "search",
    "find",
    "zoom-in",
    "zoom-out",
    "zoom-reset",
    "check-all-mail",
    "reply",
    "reply-all",
    "reply-list",
    "forward",
    "edit-as-new",
    "toggle-read",
    "toggle-star",
    "move-to",
    "copy-to",
    "archive",
    "spam",
    "trash",
    "message-source",
    "open-in-browser",
];

/// The keys these items have in every Mac app. Without tabs Command-W closes
/// the window, as in Safari with one tab.
const STANDARD_KEYS: &[(&str, &str)] = &[
    ("settings", "Control Shift? ,"),
    ("hide", "Control h"),
    ("hide-others", "Control Alt h"),
    ("quit", "Control q"),
    ("close-window", "Control w"),
    ("close-window", "Control Shift w"),
    ("print", "Control p"),
    ("undo", "Control z"),
    ("redo", "Control Shift z"),
    ("cut", "Control x"),
    ("copy", "Control c"),
    ("paste", "Control v"),
    ("paste-plain", "Control Alt Shift v"),
    ("select-all", "Control a"),
    ("sidebar", "Meta Control s"),
    ("full-screen", "Meta Control f"),
    ("minimize", "Control m"),
];

/// Every item's keys now, the one it shows first. Where two items have the
/// same key, the first of them here keeps it: the composer's tools while a
/// message is written, then the keys people chose, then the standard ones.
fn keys(writing: bool, tabs: bool) -> Vec<(&'static str, Chord)> {
    let listed = |table: &'static [(&'static str, &'static str)]| {
        table
            .iter()
            .map(|(id, parts)| (*id, Chord::from_parts(parts.split(' '))))
    };
    let chosen = CHOSEN_KEYS
        .iter()
        .filter(|id| tabs || !id.ends_with("-tab"))
        .flat_map(|id| {
            let keys = crate::shortcuts::command_keys(id);
            keys.into_iter().map(|key| (*id, key))
        });
    let mut keys: Vec<(&'static str, Chord)> = Vec::new();
    let tools = listed(FORMAT_KEYS);
    let later = tools.clone().filter(|_| !writing);
    for (id, key) in tools
        .filter(|_| writing)
        .chain(chosen)
        .chain(listed(STANDARD_KEYS))
        .chain(later)
    {
        if !keys.iter().any(|(_, taken)| taken.overlaps(&key)) {
            keys.push((id, key));
        }
    }
    keys
}

/// Whether an item's key does nothing, as the folders have the keyboard and it
/// would act on the open or the checked mail (#1902). On other systems such
/// keys belong to the list and the message. A click on the item still works.
fn folders_have_keys(front: &Front, id: &str) -> bool {
    let acts_on_mail = matches!(
        id,
        "open-message-in-window"
            | "print"
            | "find"
            | "edit-draft"
            | "reply"
            | "reply-all"
            | "reply-list"
            | "forward"
            | "forward-attachment"
            | "edit-as-new"
            | "toggle-read"
            | "toggle-star"
            | "move-to"
            | "copy-to"
            | "archive"
            | "spam"
            | "trash"
            | "message-source"
            | "open-in-browser"
            | "save-eml"
            | "select-all"
    );
    acts_on_mail
        && front.main().is_some_and(|app| {
            app.get_active_view() == "mail"
                && app.global::<MenuCommands>().get_folders_have_keys()
        })
}

/// Whether an item's key works on text while the cursor is in some. The
/// window then has it in order with what is typed, through the input method.
fn works_on_text(id: &str) -> bool {
    // Paste without formatting has these two items' first keys by default.
    let mail_key = matches!(id, "move-to" | "copy-to");
    let edit_key = edit_action(id).is_some() && id != "paste-plain";
    edit_key || mail_key || id == "send" || id.starts_with("format:")
}

/// The key a press means to a menu, of the two texts AppKit has for it: what
/// it types without any modifier but Shift, and what it types with them. With
/// Command held, a layout without Latin letters types the letter a command is
/// named for, and so does one that turns into QWERTY.
fn command_text<'a>(plain: &'a str, typed: &'a str, option: bool) -> &'a str {
    let letter = typed.len() == 1 && typed.as_bytes()[0].is_ascii_alphabetic();
    let other = !typed.eq_ignore_ascii_case(plain);
    if letter && other && (!option || !plain.is_ascii()) {
        typed
    } else {
        plain
    }
}

/// The text Slint has for a key whose press AppKit reports as `text`. The
/// named keys that aren't here have the same codes in both.
fn pressed_key(text: &str) -> &str {
    match text {
        // The key a Mac's keyboard labels delete, and forward delete.
        "\u{7f}" => "\u{8}",
        "\u{F728}" => "\u{7f}",
        text => shown_key(text),
    }
}

/// The text Slint has for a key that a menu item has as `text`. Menu items
/// have codes of their own for the two delete keys, which are Slint's.
fn shown_key(text: &str) -> &str {
    match text {
        // Return, and Enter on the number pad.
        "\r" | "\u{3}" => "\n",
        // Shift+Tab, which Slint has as Tab with Shift.
        "\u{19}" => "\t",
        text => text,
    }
}

/// The text a menu item has for a key Slint has as `key`.
fn item_key(key: &str) -> &str {
    if key == "\n" { "\r" } else { key }
}

// ---- Keys in a window ---------------------------------------------------------

/// Tell Slint which modifiers are held for the key that comes next. It learns
/// of one only as its key goes down, so it misses Command while another app
/// had the keys, and on a key another app sends with nothing but the flag.
/// The digit on the key before goes, as it would count for the modifiers.
fn hold(window: &slint::Window, press: &Press) {
    crate::label_keys::forget_digit();
    release(window, press);
    for (held, key) in [
        (press.control, Key::Control),
        (press.alt, Key::Alt),
        (press.shift, Key::Shift),
        (press.meta, Key::Meta),
    ] {
        if held {
            window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        }
    }
}

/// Tell Slint that no modifiers are held but these.
fn release(window: &slint::Window, held: &Press) {
    let mut modifiers = i_slint_core::items::KeyboardModifiers::default();
    modifiers.control = held.control;
    modifiers.alt = held.alt;
    modifiers.shift = held.shift;
    modifiers.meta = held.meta;
    WindowInner::from_pub(window).release_modifiers_not_held(modifiers);
}

/// Send a key with the modifiers held for it, and tell whether the window had
/// a use for it.
fn send(window: &slint::Window, text: &str, repeat: bool) -> bool {
    let text = text.into();
    let event = if repeat {
        WindowEvent::KeyPressRepeated { text }
    } else {
        WindowEvent::KeyPressed { text }
    };
    window
        .dispatch_event_with_result(event)
        .is_ok_and(|result| result == WindowEventDispatchResult::Accepted)
}

/// Press a key in a window, given in the parts `Keys::to_parts` has.
pub(crate) fn press(window: &slint::Window, parts: &str) -> bool {
    let chord = Chord::from_parts(parts.split(' '));
    let press = Press {
        control: chord.control,
        alt: chord.alt,
        shift: chord.shift,
        meta: chord.meta,
        text: chord.key,
    };
    hold(window, &press);
    let taken = send(window, &press.text, false);
    window.dispatch_event(WindowEvent::KeyReleased {
        text: press.text.into(),
    });
    release(window, &Press::default());
    taken
}

#[cfg(test)]
mod tests;
