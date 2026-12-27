//! The command palette (#255): what the app can do now, its mailboxes and
//! labels, the accounts and the settings, found by their names.
//!
//! Its commands are those of the Mac's menu bar (menu_bar.rs), so both offer
//! the same ones at the same time, for the same mail. Mailboxes come from the
//! sidebar's rows and settings from ui/dialogs/command-palette.slint.
use super::*;
use crate::mail_scope::LabelKind;
use crate::menu_bar::{self, Front, Menus};
use crate::shortcuts::{self, Press};
use flectar_mail_core::search::fold;
use i_slint_core::properties::ChangeTracker;

/// The commands, in the order the palette lists them in before anything is
/// typed. What works on text stays with the field that has the cursor, which
/// loses it to the palette.
const COMMANDS: &[&str] = &[
    "compose",
    "edit-draft",
    "reply",
    "reply-all",
    "reply-list",
    "forward",
    "forward-attachment",
    "edit-as-new",
    "archive",
    "move-to",
    "copy-to",
    "spam",
    "trash",
    "toggle-read",
    "toggle-star",
    "open-message-in-window",
    "find",
    "message-source",
    "save-eml",
    "print",
    "search",
    "check-all-mail",
    "mark-all-read",
    "view:mail",
    "view:calendar",
    "view:files",
    "view:contacts",
    "sidebar",
    "zoom-in",
    "zoom-out",
    "zoom-reset",
    "new-tab",
    "close-tab",
    "reopen-tab",
    "previous-tab",
    "next-tab",
    "settings",
];

/// The rows the palette shows, at most. Typing more finds the others.
const MOST_ROWS: usize = 50;

/// What choosing a row does.
#[derive(Clone)]
enum Choice {
    Command(&'static str),
    Mailbox(Scope),
    /// Opens this page of Settings, and searches it for the setting.
    Setting {
        page: slint::SharedString,
        find: slint::SharedString,
    },
}

/// Something the palette can find.
struct Entry {
    choice: Choice,
    row: CommandPaletteRow,
    /// The row's name and detail as the search compares them.
    name: String,
    detail: String,
}

impl Entry {
    fn new(choice: Choice, row: CommandPaletteRow) -> Self {
        Self {
            choice,
            name: fold(&row.name),
            detail: fold(&row.detail),
            row,
        }
    }
}

struct Palette {
    app: slint::Weak<AppWindow>,
    menus: Menus,
    /// What there was to find as the palette opened.
    entries: RefCell<Vec<Entry>>,
}

/// Serves the palette of the main window.
pub(super) fn register(app: &AppWindow, state: &Rc<RefCell<InboxState>>) {
    let menus = Menus::new(app);
    menus.mail.replace(Rc::downgrade(state));
    let palette = Rc::new(Palette {
        app: app.as_weak(),
        menus,
        entries: RefCell::default(),
    });
    let ui = app.global::<CommandPaletteUi>();
    ui.on_request({
        let palette = Rc::clone(&palette);
        move || palette.open()
    });
    ui.on_search({
        let palette = Rc::clone(&palette);
        move |query| palette.search(&query)
    });
    ui.on_choose(move |key| palette.choose(key));
}

/// The palette's key opens it, wherever the focus in the main window is, and
/// closes it again. A dialog waits for its answer first. Returns whether
/// `press` was that key.
pub(super) fn key_pressed(app: &AppWindow, press: &Press) -> bool {
    if shortcuts::recording() || shortcuts::pressed(press, &["command-palette"]).is_none() {
        return false;
    }
    let ui = app.global::<CommandPaletteUi>();
    if ui.get_open() {
        ui.set_open(false);
        return true;
    }
    if !app.get_has_mail() || !menu_bar::free(app) {
        return false;
    }
    if popup_back::close_top_popup(app.window()) {
        // The list has the focus back, and says which row its cursor is on.
        ChangeTracker::run_change_handlers();
    }
    // Before the next key, which is the palette's.
    ui.invoke_request();
    true
}

impl Palette {
    fn open(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        // While the list still has the focus, and so the row the commands
        // act on.
        let mut entries = self.commands(&app);
        if let Some(mail) = self.menus.mail.borrow().upgrade() {
            entries.extend(mailboxes(&app, &mail.borrow()));
        }
        entries.extend(settings(&app));
        self.entries.replace(entries);
        self.search("");
        let ui = app.global::<CommandPaletteUi>();
        ui.set_query("".into());
        ui.set_open(true);
    }

    /// The commands that can do something now, but the view that shows.
    fn commands(&self, app: &AppWindow) -> Vec<Entry> {
        let ui = app.global::<CommandPaletteUi>();
        let front = Rc::new(Front::Main(app.clone_strong()));
        COMMANDS
            .iter()
            .filter_map(|id| {
                let command = self.menus.command(Some(&front), id)?;
                if command.checked {
                    return None;
                }
                let name = command
                    .title
                    .unwrap_or_else(|| ui.invoke_title((*id).into(), command.opposite));
                Some(Entry::new(
                    Choice::Command(id),
                    CommandPaletteRow {
                        kind: CommandPaletteKind::Command,
                        name,
                        action: (*id).into(),
                        ..Default::default()
                    },
                ))
            })
            .collect()
    }

    /// Lists what `query` finds, or every command without one.
    fn search(&self, query: &str) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let query = fold(query.trim());
        let entries = self.entries.borrow();
        let mut found: Vec<(u8, usize)> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let rank = if query.is_empty() {
                    matches!(entry.choice, Choice::Command(_)).then_some(0)
                } else {
                    rank(&entry.name, &entry.detail, &query)
                };
                Some((rank?, index))
            })
            .collect();
        found.sort_unstable();
        let rows: Vec<_> = found
            .iter()
            .take(MOST_ROWS)
            .map(|(_, index)| CommandPaletteRow {
                key: *index as i32,
                ..entries[*index].row.clone()
            })
            .collect();
        let ui = app.global::<CommandPaletteUi>();
        ui.set_matches(found.len() as i32);
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    /// Does what the row says, once the palette is closed and the focus is
    /// back where it was: a command acts on the row under the list's cursor,
    /// which only a list with the focus has.
    fn choose(self: &Rc<Self>, key: i32) {
        let entries = self.entries.borrow();
        let Some(entry) = usize::try_from(key).ok().and_then(|key| entries.get(key)) else {
            return;
        };
        let (palette, choice) = (Rc::clone(self), entry.choice.clone());
        Timer::single_shot(Duration::ZERO, move || {
            // They give the focus back. A key and a click run them, but a
            // screen reader's press doesn't.
            ChangeTracker::run_change_handlers();
            palette.run(choice);
        });
    }

    fn run(&self, choice: Choice) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        match choice {
            Choice::Command(id) => {
                let front = Rc::new(Front::Main(app));
                if let Some(command) = self.menus.command(Some(&front), id) {
                    (command.run)();
                }
            }
            Choice::Mailbox(scope) => {
                if let Some(state) = self.menus.mail.borrow().upgrade() {
                    app.invoke_show_mail_list();
                    mail_view_model::go_to(&app, &state, scope, "", None);
                }
            }
            Choice::Setting { page, find } => {
                app.set_settings_tab(page);
                app.set_settings_search(find);
                app.set_settings_search_requested(true);
                app.invoke_open_settings();
            }
        }
    }
}

/// How well a name fits `query`, the best first: it starts with the query,
/// each word of the query starts one of its words, or each is somewhere in it
/// or in the detail. All three are folded.
fn rank(name: &str, detail: &str, query: &str) -> Option<u8> {
    let starts_a_word = |word: &str| {
        name.split(|character: char| !character.is_alphanumeric())
            .any(|part| part.starts_with(word))
    };
    if name.starts_with(query) {
        Some(0)
    } else if query.split_whitespace().all(starts_a_word) {
        Some(1)
    } else if query
        .split_whitespace()
        .all(|word| name.contains(word) || detail.contains(word))
    {
        Some(2)
    } else {
        None
    }
}

/// The mailboxes, labels and accounts, in the sidebar's order.
fn mailboxes(app: &AppWindow, state: &InboxState) -> Vec<Entry> {
    use SidebarRowKind as Kind;

    let words = app.global::<MailboxWords>();
    // The account the rows belong to, and the folders the row is in, the
    // outermost first.
    let mut account = slint::SharedString::default();
    let mut path: Vec<slint::SharedString> = Vec::new();
    let mut entries = Vec::new();
    for SidebarRow {
        kind,
        mailbox,
        label,
        ..
    } in sidebar_model::every_row(state)
    {
        let shared = |scope, role| {
            let row = CommandPaletteRow {
                kind: CommandPaletteKind::Mailbox,
                name: words.invoke_name(role),
                role,
                ..Default::default()
            };
            Some((scope, row))
        };
        let of_label = |kind, detail| {
            let row = CommandPaletteRow {
                kind: CommandPaletteKind::Label,
                name: words.invoke_label_name(label.clone()),
                detail,
                color: label.color,
                ..Default::default()
            };
            let id = i64::from(label.id);
            Some((Scope::Label { kind, id }, row))
        };
        let found = match kind {
            Kind::UnifiedInbox | Kind::UnifiedMailbox => {
                let role = match kind {
                    Kind::UnifiedInbox => MailboxRole::Inbox,
                    _ => mailbox.role,
                };
                let title = MailboxTitle {
                    role,
                    unified: true,
                    ..Default::default()
                };
                let row = CommandPaletteRow {
                    kind: CommandPaletteKind::Mailbox,
                    name: words.invoke_title(title, "".into()),
                    role,
                    ..Default::default()
                };
                let scope = match kind {
                    Kind::UnifiedInbox => Some(Scope::UNIFIED_INBOX),
                    _ => mailbox.scope.parse().ok(),
                };
                scope.map(|scope| (scope, row))
            }
            Kind::Snoozed => shared(Scope::Snoozed, MailboxRole::Snoozed),
            Kind::Scheduled => shared(Scope::Scheduled, MailboxRole::Scheduled),
            Kind::Important => shared(Scope::Important, MailboxRole::Important),
            Kind::Other => shared(Scope::Other, MailboxRole::Other),
            Kind::Category => of_label(LabelKind::Category, "".into()),
            Kind::GlobalLabel => of_label(LabelKind::Global, "".into()),
            Kind::AccountLabel => of_label(LabelKind::Account, account.clone()),
            Kind::Account if mailbox.label.is_empty() => {
                // Mail kept on this device has folders and no account.
                let picker = app.global::<MovePickerUi>();
                account = picker.invoke_display_name("device".into(), "".into());
                None
            }
            Kind::Account => {
                account = mailbox.label.clone();
                let scope = Scope::Account {
                    account_id: mailbox.account_id.into(),
                    mailbox: StandardMailbox::Inbox,
                };
                let row = CommandPaletteRow {
                    kind: CommandPaletteKind::Account,
                    name: mailbox.label,
                    detail: mailbox.detail,
                    ..Default::default()
                };
                Some((scope, row))
            }
            Kind::Folder => {
                path.truncate(usize::try_from(mailbox.depth).unwrap_or(0));
                let standard = mailbox.role != MailboxRole::None;
                let name = if standard {
                    words.invoke_name(mailbox.role)
                } else {
                    mailbox.label
                };
                let place = match path.join(" / ") {
                    folders if folders.is_empty() => account.clone(),
                    folders => format!("{folders} · {account}").into(),
                };
                path.push(name.clone());
                let color = match mailbox.has_custom_color {
                    true => mailbox.color,
                    false => slint::Color::default(),
                };
                let row = CommandPaletteRow {
                    kind: CommandPaletteKind::Mailbox,
                    name,
                    detail: place,
                    role: mailbox.role,
                    color,
                    ..Default::default()
                };
                // One that only holds other folders has no mail to show.
                let scope = mailbox.scope.parse().ok();
                scope
                    .filter(|_| standard || mailbox.is_selectable)
                    .map(|scope| (scope, row))
            }
            _ => None,
        };
        entries.extend(found.map(|(scope, row)| Entry::new(Choice::Mailbox(scope), row)));
    }
    entries
}

/// The pages of Settings this device has, and the settings on them.
fn settings(app: &AppWindow) -> Vec<Entry> {
    let ui = app.global::<CommandPaletteUi>();
    let title = ui.get_settings_title();
    let entry = |setting: CommandPaletteSetting, detail, find| {
        let row = CommandPaletteRow {
            kind: CommandPaletteKind::Setting,
            name: setting.title,
            detail,
            ..Default::default()
        };
        let page = setting.page;
        Entry::new(Choice::Setting { page, find }, row)
    };
    let pages: Vec<_> = ui
        .invoke_pages()
        .iter()
        .filter(|page| page.offered)
        .collect();
    let listed = ui.invoke_settings(
        app.get_spelling_available(),
        app.get_integrations_available(),
        app.get_launch_at_login_available(),
        app.get_download_directory_available(),
    );
    let on_pages = listed
        .iter()
        .filter(|setting| setting.offered)
        .filter_map(|setting| {
            let page = pages.iter().find(|page| page.page == setting.page)?;
            let place = format!("{title} · {}", page.title).into();
            // Settings finds single settings on the General page alone. The
            // others are short enough to see them all.
            let find = match setting.page.as_str() {
                "General" => setting.title.clone(),
                _ => "".into(),
            };
            Some(entry(setting, place, find))
        })
        .collect::<Vec<_>>();
    let mut entries: Vec<_> = pages
        .into_iter()
        .map(|page| entry(page, title.clone(), "".into()))
        .collect();
    entries.extend(on_pages);
    entries
}

#[cfg(test)]
mod tests;
