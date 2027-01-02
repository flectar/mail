//! Browser-style tabs.
//!
//! A tab is a saved place: a workspace plus, for mail, the mailbox, search,
//! filter and open conversation; the Settings page when Settings shows instead
//! of that place; and how far the mail list and reader were scrolled. Only the
//! active tab is live. An inactive mail tab keeps a copy of its list rows
//! without message bodies, so switching back shows its list and conversation
//! at once, and the refresh that follows re-reads every row so none of them
//! stays stale. Rendered email documents are never kept per tab.

use super::*;
use crate::kept_messages::LoadedImages;
use crate::mail_scope::{LabelKind, category_named};
use chrono::NaiveDate;
use flectar_mail_core::autolabel::Category;
use i_slint_core::model::{ModelChangeListener, ModelChangeListenerContainer};
use std::path::Path;
use std::pin::Pin;
use std::rc::Weak;

/// Tabs beyond this many are refused; each inactive mail tab keeps its rows.
const MAX_TABS: usize = 32;
/// Closed tabs that can be reopened, the newest last.
const MAX_CLOSED: usize = 16;
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// How often, and for how long, a shown tab's reader looks for its laid-out
/// message to scroll back to.
const READER_POLL: Duration = Duration::from_millis(50);
const READER_DEADLINE: Duration = Duration::from_secs(10);
/// Settings pages a tab can reopen: the `settings_tab` values of the UI.
const SETTINGS_PAGES: [&str; 12] = [
    "General",
    "Accounts",
    "Contacts",
    "Rules",
    "Translation",
    "AI",
    "Notifications",
    "Shortcuts",
    "Data",
    "Network",
    "Services",
    "About",
];

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "workspace", rename_all = "lowercase")]
pub(crate) enum Location {
    Mail {
        #[serde(deserialize_with = "saved_scope")]
        scope: Scope,
        #[serde(default)]
        query: String,
        #[serde(default = "default_filter")]
        filter: String,
        /// Open conversation (thread row id); `None` shows an empty reader.
        #[serde(default)]
        conversation: Option<i32>,
    },
    Calendar {
        date: NaiveDate,
        mode: String,
    },
    Contacts,
    Files,
}

fn default_filter() -> String {
    "All mail".to_owned()
}

/// Tabs saved before account mailboxes were keyed by id named them by display
/// name. Reopen such a tab at the inbox instead of discarding every tab.
fn saved_scope<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Scope, D::Error> {
    let key = <String as serde::Deserialize>::deserialize(deserializer)?;
    Ok(key.parse().unwrap_or_default())
}

impl Location {
    fn inbox() -> Self {
        Self::Mail {
            scope: Scope::UNIFIED_INBOX,
            query: String::new(),
            filter: default_filter(),
            conversation: None,
        }
    }

    /// The same place in mail with `open` as its conversation.
    fn with_conversation(&self, open: Option<i32>) -> Self {
        let mut location = self.clone();
        if let Self::Mail { conversation, .. } = &mut location {
            *conversation = open;
        }
        location
    }

    fn workspace(&self) -> &'static str {
        match self {
            Self::Mail { .. } => "mail",
            Self::Calendar { .. } => "calendar",
            Self::Contacts => "contacts",
            Self::Files => "files",
        }
    }
}

impl Default for Location {
    fn default() -> Self {
        Self::inbox()
    }
}

/// How far a tab's views were scrolled, in logical pixels from the top: the
/// mail list, and the body of the message open in the reader.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Scroll {
    #[serde(default)]
    list: f32,
    #[serde(default)]
    reader: f32,
}

impl Scroll {
    /// Saved offsets come from a file; keep them finite and on the page.
    fn sanitized(self) -> Self {
        let offset = |value: f32| {
            if value.is_finite() {
                value.clamp(0.0, 10_000_000.0)
            } else {
                0.0
            }
        };
        Self {
            list: offset(self.list),
            reader: offset(self.reader),
        }
    }
}

/// Where a tab is: its location, the Settings page shown instead of it, the
/// message open in its conversation, and how far its views were scrolled.
#[derive(Clone, Debug, Default, PartialEq)]
struct Place {
    location: Location,
    settings: Option<String>,
    /// Message open in a multi-message conversation; `None` opens the newest.
    thread_message: Option<i32>,
    /// The open message's images were loaded once. Not saved.
    images: Option<LoadedImages>,
    /// Account of the open conversation, so the tab forgets it with the
    /// account.
    account: Option<i64>,
    scroll: Scroll,
    /// A conversation opened in the background and not shown yet. Showing it
    /// opens it, so it is marked read like any other opened conversation.
    unseen: bool,
}

impl Place {
    fn conversation(&self) -> Option<i32> {
        match self.location {
            Location::Mail { conversation, .. } => conversation,
            _ => None,
        }
    }
}

/// List rows an inactive mail tab returns to, without message bodies, and
/// the date groups it had collapsed and the conversations it had opened.
struct CachedRows {
    messages: Vec<MailMessage>,
    next_cursor: Option<MailCursor>,
    /// The order of `messages`, which `next_cursor` continues.
    order: ListOrder,
    /// Where `messages` start when the list's earlier rows aren't loaded.
    window_start: Option<MailCursor>,
    collapsed: HashSet<String>,
    /// The conversations it had opened, and the message marked in one.
    opened: crate::opened_threads::OpenedThreads,
}

struct Tab {
    id: i32,
    place: Place,
    /// Title shown while the tab is inactive; the active tab shows live state.
    title: MailTitle,
    rows: Option<CachedRows>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct SavedTab {
    location: Location,
    #[serde(default)]
    title: String,
    /// The standard mailbox the tab is named after instead of `title`, which
    /// the window names in its language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title_mailbox: Option<SavedMailboxTitle>,
    /// The keyword of the automatic category the tab is named after, which
    /// the window names in its language. `title` keeps its English name for
    /// versions that don't know the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title_category: Option<String>,
    /// Settings page shown instead of the location, which closing it shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_message: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<i64>,
    #[serde(default)]
    scroll: Scroll,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unseen: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct SavedTabs {
    tabs: Vec<SavedTab>,
    #[serde(default)]
    active: usize,
}

/// A standard mailbox a saved tab is named after: its scope, as `Location`
/// keeps it, and its account's name. See [`MailTitle::Mailbox`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct SavedMailboxTitle {
    scope: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    account: String,
}

impl SavedTab {
    fn new(place: &Place, title: &MailTitle) -> Self {
        let (title, title_mailbox, title_category) = match title {
            MailTitle::Text(text) => (text.clone(), None, None),
            MailTitle::Mailbox { scope, account } => (
                String::new(),
                Some(SavedMailboxTitle {
                    scope: scope.to_string(),
                    account: account.clone(),
                }),
                None,
            ),
            MailTitle::Category(category) => (
                category.default_name().to_owned(),
                None,
                Some(category.keyword().to_owned()),
            ),
        };
        Self {
            location: place.location.clone(),
            title,
            title_mailbox,
            title_category,
            settings: place.settings.clone(),
            thread_message: place.thread_message,
            account: place.account,
            scroll: place.scroll,
            unseen: place.unseen,
        }
    }

    fn into_place(self) -> (Place, MailTitle) {
        let title = match self.title_mailbox {
            // A mailbox this version doesn't know names the workspace.
            Some(saved) => saved
                .scope
                .parse()
                .map(|scope| MailTitle::Mailbox {
                    scope,
                    account: saved.account,
                })
                .unwrap_or_default(),
            None => self
                .title_category
                .as_deref()
                .and_then(Category::from_keyword)
                .map(MailTitle::Category)
                .or_else(|| english_mailbox_title(&self.location, &self.title))
                .unwrap_or(MailTitle::Text(self.title)),
        };
        let settings = self
            .settings
            .filter(|page| SETTINGS_PAGES.contains(&page.as_str()))
            .filter(|page| page != "AI" || flectar_mail_core::ai::offered());
        (
            Place {
                location: self.location,
                settings,
                thread_message: self.thread_message,
                images: None,
                account: self.account,
                scroll: self.scroll.sanitized(),
                unseen: self.unseen,
            },
            title,
        )
    }
}

/// Tabs saved before titles named standard mailboxes kept their mailbox's
/// English title as text: the mailbox, after its account's name unless it
/// spans every account, or an automatic category's built-in name. Such a
/// title names its mailbox or category again, so the window shows it in its
/// own language. A tab showing a conversation is named by its subject, which
/// may be any words, so it keeps its title.
fn english_mailbox_title(location: &Location, title: &str) -> Option<MailTitle> {
    let Location::Mail {
        scope,
        conversation: None,
        ..
    } = location
    else {
        return None;
    };
    if let Scope::Label {
        kind: LabelKind::Category,
        ..
    } = scope
    {
        return category_named(title).map(MailTitle::Category);
    }
    let account = match *scope {
        Scope::Unified(_) | Scope::Important | Scope::Other | Scope::Snoozed | Scope::Scheduled => {
            (title == scope.to_string()).then(String::new)?
        }
        Scope::Account { mailbox, .. } if title == mailbox.label() => String::new(),
        Scope::Account { mailbox, .. } => title
            .strip_suffix(&format!(" / {}", mailbox.label()))?
            .to_owned(),
        Scope::Folder(_) | Scope::Label { .. } => return None,
    };
    Some(MailTitle::Mailbox {
        scope: *scope,
        account,
    })
}

/// A closed tab that can be reopened where it was.
struct ClosedTab {
    index: usize,
    place: Place,
    title: MailTitle,
}

#[derive(Debug, PartialEq, Eq)]
enum Closed {
    /// Nothing was closed.
    Missing,
    /// The active tab stayed open.
    Inactive,
    /// The active tab changed; the tab at this index is now active.
    Active(usize),
}

struct TabStrip {
    tabs: Vec<Tab>,
    active: usize,
    next_id: i32,
    closed: Vec<ClosedTab>,
}

impl TabStrip {
    fn new(place: Place) -> Self {
        let mut strip = Self {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            closed: Vec::new(),
        };
        strip.insert(0, place, MailTitle::default(), None);
        strip
    }

    fn restore(saved: SavedTabs) -> Self {
        let mut tabs = saved
            .tabs
            .into_iter()
            .take(MAX_TABS)
            .map(SavedTab::into_place);
        let Some((place, title)) = tabs.next() else {
            return Self::new(Place::default());
        };
        let mut strip = Self::new(place);
        strip.tabs[0].title = title;
        for (place, title) in tabs {
            let index = strip.tabs.len();
            strip.insert(index, place, title, None);
        }
        strip.active = saved.active.min(strip.tabs.len() - 1);
        strip
    }

    fn saved(&self) -> SavedTabs {
        SavedTabs {
            tabs: self
                .tabs
                .iter()
                .map(|tab| SavedTab::new(&tab.place, &tab.title))
                .collect(),
            active: self.active,
        }
    }

    fn insert(
        &mut self,
        index: usize,
        place: Place,
        title: MailTitle,
        rows: Option<CachedRows>,
    ) -> usize {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.tabs.insert(
            index,
            Tab {
                id,
                place,
                title,
                rows,
            },
        );
        if index <= self.active && self.tabs.len() > 1 {
            self.active += 1;
        }
        index
    }

    /// Open a tab to the right of the active one, as browsers do.
    fn open(&mut self, place: Place, title: MailTitle, rows: Option<CachedRows>) -> Option<usize> {
        if self.tabs.len() >= MAX_TABS {
            return None;
        }
        Some(self.insert(self.active + 1, place, title, rows))
    }

    fn index_of(&self, id: i32) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// Keep a closed tab so it can be reopened.
    fn remember(&mut self, index: usize, tab: &Tab) {
        if self.closed.len() == MAX_CLOSED {
            self.closed.remove(0);
        }
        self.closed.push(ClosedTab {
            index,
            place: Place {
                images: None,
                ..tab.place.clone()
            },
            title: tab.title.clone(),
        });
    }

    /// Close a tab. The only tab stays and returns to `home`, the inbox.
    fn close(&mut self, id: i32, home: &Place) -> Closed {
        let Some(index) = self.index_of(id) else {
            return Closed::Missing;
        };
        if self.tabs.len() == 1 {
            if self.tabs[0].place == *home {
                return Closed::Missing;
            }
            let tab = std::mem::replace(
                &mut self.tabs[0],
                Tab {
                    id,
                    place: home.clone(),
                    title: MailTitle::default(),
                    rows: None,
                },
            );
            self.remember(0, &tab);
            return Closed::Active(0);
        }
        let tab = self.tabs.remove(index);
        self.remember(index, &tab);
        if index == self.active {
            // Browsers activate the tab that took the closed tab's place.
            self.active = index.min(self.tabs.len() - 1);
            Closed::Active(self.active)
        } else {
            if index < self.active {
                self.active -= 1;
            }
            Closed::Inactive
        }
    }

    /// Close every tab but `id`. Closed tabs are remembered right to left, so
    /// reopening them one by one puts each back where it was.
    fn close_others(&mut self, id: i32) -> Closed {
        let Some(keep) = self.index_of(id) else {
            return Closed::Missing;
        };
        if self.tabs.len() == 1 {
            return Closed::Missing;
        }
        let active_closed = keep != self.active;
        let mut tabs = std::mem::take(&mut self.tabs);
        let kept = tabs.remove(keep);
        for (index, tab) in tabs.iter().enumerate().rev() {
            let index = if index >= keep { index + 1 } else { index };
            self.remember(index, tab);
        }
        self.tabs.push(kept);
        self.active = 0;
        if active_closed {
            Closed::Active(0)
        } else {
            Closed::Inactive
        }
    }

    /// Close the tabs to the right of `id`.
    fn close_to_right(&mut self, id: i32) -> Closed {
        let Some(keep) = self.index_of(id) else {
            return Closed::Missing;
        };
        if keep + 1 == self.tabs.len() {
            return Closed::Missing;
        }
        let closed = self.tabs.split_off(keep + 1);
        for (offset, tab) in closed.iter().enumerate().rev() {
            self.remember(keep + 1 + offset, tab);
        }
        if self.active > keep {
            self.active = keep;
            Closed::Active(keep)
        } else {
            Closed::Inactive
        }
    }

    /// Reopen the most recently closed tab where it was.
    fn reopen(&mut self) -> Option<usize> {
        if self.tabs.len() >= MAX_TABS {
            return None;
        }
        let closed = self.closed.pop()?;
        let index = closed.index.min(self.tabs.len());
        Some(self.insert(index, closed.place, closed.title, None))
    }

    fn move_tab(&mut self, id: i32, to: usize) {
        let Some(from) = self.index_of(id) else {
            return;
        };
        let to = to.min(self.tabs.len() - 1);
        if from == to {
            return;
        }
        let active_id = self.tabs[self.active].id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.index_of(active_id).unwrap_or(0);
    }

    fn cycled(&self, delta: isize) -> usize {
        let count = self.tabs.len() as isize;
        (self.active as isize + delta).rem_euclid(count) as usize
    }
}

/// Keyboard commands, matching browser conventions on each platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    New,
    Close,
    Reopen,
    Next,
    Previous,
    /// Zero-based tab index.
    Select(usize),
    Last,
}

impl Command {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "new" => Self::New,
            "close" => Self::Close,
            "reopen" => Self::Reopen,
            "next" => Self::Next,
            "previous" => Self::Previous,
            "last" => Self::Last,
            index => Self::Select(index.parse::<usize>().ok()?),
        })
    }

    #[cfg(any(test, desktop))]
    pub(crate) fn key(self) -> String {
        match self {
            Self::New => "new".into(),
            Self::Close => "close".into(),
            Self::Reopen => "reopen".into(),
            Self::Next => "next".into(),
            Self::Previous => "previous".into(),
            Self::Last => "last".into(),
            Self::Select(index) => index.to_string(),
        }
    }
}

/// Map a key press to a tab command: the keys Settings gives the tab
/// actions, and Control+1 to Control+9 (Command on macOS) for a tab by its
/// place. None while Settings waits for a key to give an action.
#[cfg(desktop)]
pub(crate) fn shortcut(
    key: &slint::winit_030::winit::keyboard::Key,
    modifiers: slint::winit_030::winit::keyboard::ModifiersState,
) -> Option<Command> {
    if crate::shortcuts::recording() {
        return None;
    }
    let press = crate::shortcuts::winit_press(key, modifiers)?;
    let action = crate::shortcuts::pressed(
        &press,
        &[
            "new-tab",
            "close-tab",
            "reopen-tab",
            "next-tab",
            "previous-tab",
        ],
    );
    match action {
        Some("new-tab") => return Some(Command::New),
        Some("close-tab") => return Some(Command::Close),
        Some("reopen-tab") => return Some(Command::Reopen),
        Some("next-tab") => return Some(Command::Next),
        Some("previous-tab") => return Some(Command::Previous),
        _ => {}
    }
    if !press.control || press.alt || press.shift || press.meta {
        return None;
    }
    match press.text.as_str() {
        "9" => Some(Command::Last),
        digit => digit
            .parse::<usize>()
            .ok()
            .filter(|digit| (1..=8).contains(digit))
            .map(|digit| Command::Select(digit - 1)),
    }
}

fn read_file(path: &Path) -> Option<SavedTabs> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() > 256 * 1024 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn write_file(path: &Path, tabs: &SavedTabs) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path.parent().ok_or("tab state has no parent directory")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, tabs)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Everything a tab switch needs from the mail, calendar and window state.
pub(crate) struct TabContext {
    pub(crate) app: slint::Weak<AppWindow>,
    pub(crate) state: Rc<RefCell<InboxState>>,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) calendar: Rc<RefCell<LocalCalendarState>>,
    pub(crate) mail_pagination_generation: Rc<Cell<u64>>,
    pub(crate) mail_pagination_in_progress: Rc<Cell<bool>>,
    pub(crate) path: PathBuf,
}

/// The reader position a shown tab is scrolling back to.
#[derive(Clone, Copy, Debug)]
struct ReaderRestore {
    conversation: i32,
    /// The message of the conversation the offset belongs to, when known.
    message: Option<i32>,
    offset: f32,
    /// The message has been laid out for a poll, so the reader's own resets
    /// for a newly shown message have run.
    settled: bool,
    /// Where it was last scrolled to, which tells the user's own scrolling
    /// apart.
    applied: Option<f32>,
    started: Instant,
}

struct Tabs {
    context: TabContext,
    strip: RefCell<TabStrip>,
    /// The strip's rows. They are updated in place: a new model would
    /// recreate every tab element and drop a press or drag under way.
    rows: Rc<VecModel<TabRow>>,
    save_timer: slint::Timer,
    /// The tabs last written, so an unchanged strip is not written again.
    written: RefCell<Option<SavedTabs>>,
    /// Writes of the file, numbered in the order they were asked for.
    writes: Cell<u64>,
    /// The newest write done. Writes take turns, and one older than it skips.
    newest_write: Arc<Mutex<u64>>,
    reader_timer: slint::Timer,
    reader_restore: Cell<Option<ReaderRestore>>,
    /// Where the mail view was when another screen, such as Settings,
    /// replaced it in this tab. Showing mail again returns there.
    mail_return: RefCell<Option<Place>>,
    /// The list's top row while the hidden window has no mail view.
    away_row: RefCell<Option<Pin<Box<ModelChangeListenerContainer<AwayRow>>>>>,
    /// The screen a shown tab switched to. The window reports mail hidden or
    /// shown for that switch after the tab has set where mail is, so that
    /// report is skipped.
    restored_view: RefCell<Option<String>>,
    /// Tabs respond, and navigation is saved, only once the saved active tab
    /// has been shown; until then the window shows the startup inbox, which
    /// must not overwrite a tab's place.
    restored: Cell<bool>,
    weak: Weak<Tabs>,
}

pub(crate) fn register(app: &AppWindow, context: TabContext) {
    let tabs = Tabs::new(app, context);
    let global = app.global::<TabsUi>();

    // The UI callbacks own the tab state: nothing else keeps it alive, and
    // `Tabs` refers back to the window only weakly, so there is no cycle.
    let owner = Rc::clone(&tabs);
    global.on_select(move |id| {
        // Release the strip borrow before activating, which mutates it.
        let index = owner.strip.borrow().index_of(id);
        if let Some(index) = index
            && owner.restored.get()
        {
            owner.activate(index);
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_close(move |id| {
        if owner.restored.get() {
            owner.close(id);
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_close_others(move |id| {
        if owner.restored.get() {
            owner.capture(false);
            let closed = owner.strip.borrow_mut().close_others(id);
            owner.closed(closed);
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_close_to_right(move |id| {
        if owner.restored.get() {
            owner.capture(false);
            let closed = owner.strip.borrow_mut().close_to_right(id);
            owner.closed(closed);
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_create(move || {
        if owner.restored.get() {
            owner.create();
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_reopen(move || {
        if owner.restored.get() {
            owner.reopen();
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_move(move |id, to| {
        if owner.restored.get() {
            owner
                .strip
                .borrow_mut()
                .move_tab(id, usize::try_from(to).unwrap_or(0));
            owner.changed();
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_open_conversation(move |id, activate| {
        if owner.restored.get() {
            owner.open_conversation(id, activate);
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_open_checked(move || {
        if owner.restored.get() {
            owner.open_checked();
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_command(move |command| {
        if let Some(command) = Command::parse(&command)
            && owner.restored.get()
        {
            owner.command(command);
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_account_removed(move |account| {
        if let Ok(account) = account.parse() {
            owner.account_removed(account);
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_regroup(move || owner.regroup());
    let owner = Rc::clone(&tabs);
    global.on_navigated(move || {
        if owner.restored.get() {
            owner.schedule_save();
        }
    });
    let owner = Rc::clone(&tabs);
    global.on_reset(move || owner.reset());
    let owner = Rc::clone(&tabs);
    global.on_mail_hidden(move || owner.mail_hidden());
    let owner = Rc::clone(&tabs);
    global.on_mail_shown(move || owner.mail_shown());
    let owner = Rc::clone(&tabs);
    global.on_mail_released(move || owner.mail_released());
    let owner = Rc::clone(&tabs);
    global.on_restore_active(move || {
        owner.restored.set(true);
        let active = owner.strip.borrow().active;
        owner.restore(active);
    });
    global.on_flush(move || {
        tabs.save_timer.stop();
        tabs.save(true);
    });
}

impl Tabs {
    /// Load the saved tabs and show them in the strip.
    fn new(app: &AppWindow, context: TabContext) -> Rc<Self> {
        let strip = read_file(&context.path)
            .map_or_else(|| TabStrip::new(Place::default()), TabStrip::restore);
        let tabs = Rc::new_cyclic(|weak| Self {
            context,
            strip: RefCell::new(strip),
            rows: Rc::new(VecModel::default()),
            save_timer: slint::Timer::default(),
            written: RefCell::new(None),
            writes: Cell::new(0),
            newest_write: Arc::new(Mutex::new(0)),
            reader_timer: slint::Timer::default(),
            reader_restore: Cell::new(None),
            mail_return: RefCell::new(None),
            away_row: RefCell::default(),
            restored_view: RefCell::new(None),
            restored: Cell::new(false),
            weak: weak.clone(),
        });
        app.global::<TabsUi>()
            .set_rows(ModelRc::from(Rc::clone(&tabs.rows)));
        tabs.publish();
        tabs.show_saved_screen(app);
        tabs
    }

    /// Open the window on the saved active tab's screen, so that it does not
    /// show mail first and switch once the store is open. The tab's place
    /// follows with [`Self::restore`]: until then mail shows the rows kept
    /// from the last run, and another screen holds its place empty.
    fn show_saved_screen(&self, app: &AppWindow) {
        let (location, settings) = {
            let strip = self.strip.borrow();
            let place = &strip.tabs[strip.active].place;
            (place.location.clone(), place.settings.clone())
        };
        let screen = match &settings {
            Some(page) => {
                app.set_settings_tab(page.as_str().into());
                app.set_settings_return_view(location.workspace().into());
                "settings"
            }
            None => location.workspace(),
        };
        if let Location::Calendar { date, mode } = location {
            // The month the store is asked for first.
            let mut calendar = self.context.calendar.borrow_mut();
            calendar.selected_date = date;
            calendar.visible_month = first_of_month(date);
            // A view this version doesn't know opens the week.
            calendar.set_view(&mode);
        }
        if screen != "mail" {
            // The window reports mail hidden for this switch, as it does for
            // a tab being shown.
            *self.restored_view.borrow_mut() = Some(screen.to_owned());
            app.set_active_view(screen.into());
        }
    }

    fn app(&self) -> Option<AppWindow> {
        self.context.app.upgrade()
    }

    fn command(&self, command: Command) {
        let Some(app) = self.app() else {
            return;
        };
        // Tabs can be turned off; the composer and the calendar editor keep
        // their keys. A minimized composer leaves them to the tabs.
        if !app.global::<TabsUi>().get_enabled()
            || app.global::<ComposerUi>().get_modal()
            || app.get_calendar_editor_shown()
        {
            return;
        }
        let (count, active) = {
            let strip = self.strip.borrow();
            (strip.tabs.len(), strip.active)
        };
        match command {
            Command::New => self.create(),
            Command::Close => {
                let id = self.strip.borrow().tabs[active].id;
                self.close(id);
            }
            Command::Reopen => self.reopen(),
            Command::Next => {
                let index = self.strip.borrow().cycled(1);
                self.activate(index);
            }
            Command::Previous => {
                let index = self.strip.borrow().cycled(-1);
                self.activate(index);
            }
            Command::Last => self.activate(count - 1),
            Command::Select(index) if index < count => self.activate(index),
            Command::Select(_) => {}
        }
    }

    fn create(&self) {
        let opened = self
            .strip
            .borrow_mut()
            .open(Place::default(), MailTitle::default(), None);
        match opened {
            Some(index) => self.activate(index),
            None => self.refuse(),
        }
    }

    fn reopen(&self) {
        let reopened = self.strip.borrow_mut().reopen();
        match reopened {
            Some(index) => self.activate(index),
            None if !self.strip.borrow().closed.is_empty() => self.refuse(),
            None => {}
        }
    }

    fn refuse(&self) {
        if let Some(app) = self.app() {
            app.set_sync_status(UiMessage::detail(
                "At most {} tabs can be open. Close a tab to open another.",
                MAX_TABS,
            ));
        }
    }

    /// Open a conversation from the current mail list in a new tab.
    fn open_conversation(&self, id: i32, activate: bool) {
        let Some(app) = self.app() else {
            return;
        };
        let Some((place, title, rows)) = self.conversation_place(&app, id) else {
            return;
        };
        let opened = self.strip.borrow_mut().open(place, title, Some(rows));
        match opened {
            Some(index) if activate => self.activate(index),
            Some(_) => self.changed(),
            None => self.refuse(),
        }
    }

    /// Open the checked conversations of the mail list in background tabs,
    /// in list order, and clear the selection.
    fn open_checked(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let ids = {
            let state = self.context.state.borrow();
            state
                .messages
                .iter()
                .filter(|row| state.checked_ids.contains(&row.id))
                .map(|row| row.id)
                .collect::<Vec<_>>()
        };
        if ids.is_empty() {
            return;
        }
        let room = MAX_TABS.saturating_sub(self.strip.borrow().tabs.len());
        // Each tab opens beside the active one, so the last opens first.
        for &id in ids[..ids.len().min(room)].iter().rev() {
            if let Some((place, title, rows)) = self.conversation_place(&app, id) {
                self.strip.borrow_mut().open(place, title, Some(rows));
            }
        }
        self.context.state.borrow_mut().clear_checks();
        refresh_rows_only(&app, &self.context.state, &self.context.runtime);
        self.changed();
        if ids.len() > room {
            self.refuse();
        }
    }

    /// A conversation of the current mail list as a new tab opens it: its
    /// place, its title, and a copy of the list rows.
    fn conversation_place(
        &self,
        app: &AppWindow,
        id: i32,
    ) -> Option<(Place, MailTitle, CachedRows)> {
        let state = self.context.state.borrow();
        let row = state.conversation_row(id)?;
        let message = state.opened_threads.place(id);
        let place = Place {
            location: Location::Mail {
                scope: state.scope,
                query: state.query.clone(),
                filter: state.search_filter.clone(),
                conversation: Some(row.id),
            },
            thread_message: message.map(|(_, message)| message),
            account: Some(row.account_id),
            // The new tab's list starts where this one is.
            scroll: Scroll {
                list: app.global::<TabsUi>().get_list_offset().max(0.0),
                reader: 0.0,
            },
            unseen: true,
            ..Place::default()
        };
        let title = if row.subject.is_empty() {
            mail_view_model::list_title(&state)
        } else {
            MailTitle::Text(row.subject.clone())
        };
        let mut rows = cached_rows(&state);
        rows.opened.marked = message;
        Some((place, title, rows))
    }

    fn close(&self, id: i32) {
        // Remember where the active tab is now, so reopening it returns there.
        let active_id = {
            let strip = self.strip.borrow();
            strip.tabs[strip.active].id
        };
        if id == active_id {
            self.capture(false);
        }
        let home = self.home();
        let closed = self.strip.borrow_mut().close(id, &home);
        self.closed(closed);
    }

    /// The inbox as the window names it: by its account when it shows only
    /// one.
    fn home(&self) -> Place {
        let state = self.context.state.borrow();
        Place {
            location: Location::Mail {
                scope: Scope::UNIFIED_INBOX.visible_for(&state.mail_accounts()),
                query: String::new(),
                filter: default_filter(),
                conversation: None,
            },
            ..Place::default()
        }
    }

    fn closed(&self, closed: Closed) {
        match closed {
            Closed::Missing => return,
            Closed::Active(index) => self.restore(index),
            Closed::Inactive => {}
        }
        self.changed();
    }

    fn activate(&self, index: usize) {
        {
            let strip = self.strip.borrow();
            if index == strip.active || index >= strip.tabs.len() {
                return;
            }
        }
        self.capture(true);
        self.strip.borrow_mut().active = index;
        self.restore(index);
        self.changed();
    }

    /// Save where the active tab is now, and with `with_rows` the list rows
    /// it returns to.
    fn capture(&self, with_rows: bool) {
        let Some(app) = self.app() else {
            return;
        };
        let (mut place, title, rows) = self.live(&app, with_rows);
        let mut strip = self.strip.borrow_mut();
        let active = strip.active;
        let tab = &mut strip.tabs[active];
        // A conversation still loading has no row to name its account yet.
        if place.account.is_none() && place.conversation() == tab.place.conversation() {
            place.account = tab.place.account;
        }
        tab.place = place;
        if let Some(title) = title {
            tab.title = title;
        }
        if with_rows {
            tab.rows = rows;
        }
    }

    /// The active tab's live place, its title when known, and with
    /// `with_rows` a copy of its list rows.
    fn live(
        &self,
        app: &AppWindow,
        with_rows: bool,
    ) -> (Place, Option<MailTitle>, Option<CachedRows>) {
        // Settings shows instead of the screen it goes back to, which is
        // where the tab is.
        let shown = app.get_active_view();
        let settings = (shown == "settings").then(|| app.get_settings_tab().to_string());
        let view = if settings.is_some() {
            app.get_settings_return_view()
        } else {
            shown.clone()
        };
        let mut place = Place {
            settings: settings.clone(),
            ..Place::default()
        };
        let (title, rows) = match view.as_str() {
            "calendar" => {
                let calendar = self.context.calendar.borrow();
                place.location = Location::Calendar {
                    date: calendar.selected_date,
                    mode: calendar.view_mode.clone(),
                };
                (Some(MailTitle::default()), None)
            }
            "contacts" => {
                place.location = Location::Contacts;
                (Some(MailTitle::default()), None)
            }
            "files" => {
                place.location = Location::Files;
                (Some(MailTitle::default()), None)
            }
            _ => {
                let (mail, title, rows) = self.live_mail(app, with_rows);
                place = mail;
                place.settings = settings;
                // A hidden mail view has no positions of its own; it returns
                // to where it was.
                if !mail_view_model::mail_shows(app)
                    && let Some(saved) = self.mail_return.borrow().as_ref()
                    && saved.location == place.location
                {
                    place.thread_message = saved.thread_message;
                    place.scroll = saved.scroll;
                }
                (title, rows)
            }
        };
        (place, title, rows)
    }

    /// Where the mail view is, its title when known, and with `with_rows` a
    /// copy of its list rows.
    fn live_mail(
        &self,
        app: &AppWindow,
        with_rows: bool,
    ) -> (Place, Option<MailTitle>, Option<CachedRows>) {
        let mut place = Place::default();
        let ui = app.global::<TabsUi>();
        let state = self.context.state.borrow();
        let shown = state.selected_id.filter(|_| !state.preview_closed);
        // A shown tab may still be loading the conversation it reopens.
        let conversation = state.pending_selection.or(shown);
        let row = conversation.and_then(|id| state.messages.iter().find(|row| row.id == id));
        let title = match (conversation, row) {
            (None, _) => Some(mail_view_model::list_title(&state)),
            (Some(_), Some(row)) if row.subject.is_empty() => {
                Some(mail_view_model::list_title(&state))
            }
            (Some(_), Some(row)) => Some(MailTitle::Text(row.subject.clone())),
            // Unknown while loading; the tab keeps its saved title.
            (Some(_), None) => None,
        };
        place.account = row.map(|row| row.account_id);
        // A background tab shown before its first page arrived has
        // still not been seen.
        place.unseen = state.pending_selection_opens && state.pending_selection == conversation;
        place.thread_message = conversation.and_then(|id| {
            // A conversation still loading may be another tab's.
            if state.conversation_owner_id == Some(id) && state.rendered_id == Some(id) {
                mail_view_model::message_to_reopen(&state, id)
            } else {
                state
                    .restore_thread_message
                    .filter(|(owner, _)| *owner == id)
                    .map(|(_, message)| message)
            }
        });
        place.images = conversation.and_then(|id| {
            if state.conversation_owner_id == Some(id) && state.rendered_id == Some(id) {
                state.kept.loaded_images(&state.conversation_messages)
            } else {
                state.kept.restore_images
            }
        });
        let reader_restore = self
            .reader_restore
            .get()
            .filter(|restore| Some(restore.conversation) == conversation);
        place.scroll = Scroll {
            // Positions still being restored count as where the tab is. A
            // list that is loading starts at its top, whatever still shows.
            list: if ui.get_list_restore() >= 0.0 {
                ui.get_list_restore()
            } else if mail_work::replacing(&state) {
                0.0
            } else {
                ui.get_list_offset().max(0.0)
            },
            reader: match (reader_restore, conversation) {
                (Some(restore), _) => restore.offset,
                (None, Some(_)) => (-app.global::<ReaderUi>().get_email_scroll_y()).max(0.0),
                (None, None) => 0.0,
            },
        };
        place.location = Location::Mail {
            scope: state.scope,
            query: state.query.clone(),
            filter: state.search_filter.clone(),
            conversation,
        };
        // A list still loading has no rows to return to.
        let rows = (with_rows && state.using_core && !mail_work::replacing(&state))
            .then(|| cached_rows(&state));
        (place, title, rows)
    }

    /// Show a tab's place through the app's normal navigation state.
    fn restore(&self, index: usize) {
        let Some(app) = self.app() else {
            return;
        };
        let (place, rows) = {
            let mut strip = self.strip.borrow_mut();
            let tab = &mut strip.tabs[index];
            let place = tab.place.clone();
            // Showing the tab is what it waited for; the live state owns its
            // rows while it is active.
            tab.place.unseen = false;
            (place, tab.rows.take())
        };
        self.reader_timer.stop();
        self.reader_restore.set(None);
        let ui = app.global::<TabsUi>();
        // Single-pane layouts show the reader page for a conversation.
        let shows_conversation = place.conversation().is_some();
        let Place {
            location,
            settings,
            thread_message,
            images,
            scroll,
            unseen,
            ..
        } = place;
        if !matches!(location, Location::Mail { .. }) {
            // A mail tab left before its page arrived has saved that its
            // conversation is unseen; the page must not open it now.
            self.context.state.borrow_mut().pending_selection_opens = false;
        }
        // The tab's own place replaces whatever mail kept from this or another
        // tab.
        *self.mail_return.borrow_mut() = None;
        // Settings shows instead of the place it goes back to, which is set
        // without being shown.
        let behind_settings = settings.is_some();
        if let Some(page) = &settings {
            app.set_settings_tab(page.as_str().into());
            app.set_settings_return_view(location.workspace().into());
            app.set_active_view("settings".into());
        }
        match location {
            Location::Mail {
                scope,
                query,
                filter,
                conversation,
            } => self.restore_mail(
                &app,
                MailPlace {
                    scope,
                    query,
                    filter,
                    conversation,
                    thread_message,
                    images,
                    scroll,
                },
                unseen,
                rows,
                !behind_settings,
            ),
            Location::Calendar { date, mode } => {
                ui.set_list_restore(-1.0);
                self.restore_calendar(&app, date, mode, !behind_settings);
            }
            Location::Contacts | Location::Files => {
                ui.set_list_restore(-1.0);
                if !behind_settings {
                    app.set_active_view(location.workspace().into());
                }
            }
        }
        *self.restored_view.borrow_mut() = Some(app.get_active_view().to_string());
        ui.set_shown_conversation(shows_conversation);
        ui.set_shown(ui.get_shown().wrapping_add(1));
    }

    /// Set the calendar to a tab's date and view, showing it when `show`.
    fn restore_calendar(&self, app: &AppWindow, date: NaiveDate, mode: String, show: bool) {
        {
            let mut calendar = self.context.calendar.borrow_mut();
            calendar.selected_date = date;
            calendar.visible_month = first_of_month(date);
            // A view this version doesn't know opens the week.
            calendar.set_view(&mode);
        }
        // Showing the calendar later loads its month.
        if !show {
            return;
        }
        if app.get_active_view() != "calendar" {
            // Entering the calendar loads the visible month.
            app.set_active_view("calendar".into());
            return;
        }
        let mut calendar = self.context.calendar.borrow_mut();
        let core = self.context.state.borrow().core.clone();
        if let Some(core) = core
            && let Err(error) = refresh_calendar_events(
                &core,
                &self.context.runtime,
                &mut calendar,
                &self.context.state.borrow().connected_accounts,
            )
        {
            crate::undo::warn(app, UiMessage::detail("Could not load calendar: {}", error));
        }
        apply_calendar(app, &calendar, Local::now().date_naive());
    }

    /// Set mail to a tab's mailbox, search and conversation, showing it when
    /// `show`. Mail set behind Settings returns to the tab's positions once
    /// it shows.
    fn restore_mail(
        &self,
        app: &AppWindow,
        place: MailPlace,
        unseen: bool,
        rows: Option<CachedRows>,
        show: bool,
    ) {
        let MailPlace {
            scope,
            query,
            filter,
            conversation,
            thread_message,
            images,
            scroll,
        } = place;
        let context = &self.context;
        context
            .mail_pagination_generation
            .set(context.mail_pagination_generation.get().wrapping_add(1));
        context.mail_pagination_in_progress.set(false);
        app.set_mail_loading_more(false);
        app.set_mail_page_loading(false);
        let (using_core, shown, view, conversation, thread_message, scroll) = {
            let mut state = context.state.borrow_mut();
            // A mailbox that is gone reopens at the top of the inbox, without
            // its rows or conversation.
            let (scope, rows, conversation, thread_message, scroll) =
                match available_scope(scope, &state) {
                    Some(scope) => (scope, rows, conversation, thread_message, scroll),
                    None => (Scope::UNIFIED_INBOX, None, None, None, Scroll::default()),
                };
            // A tab shown after a restart has no rows of its own; reuse the
            // loaded list when it already shows the same mailbox and search.
            let rows = rows
                .map(|mut rows| {
                    // Mail of an account removed meanwhile is gone, and tabs
                    // share every profile: mail of an account the active
                    // profile leaves out is not shown.
                    if state.using_core {
                        let accounts = &state.connected_accounts;
                        rows.messages.retain(|row| {
                            accounts.iter().any(|account| account.id == row.account_id)
                                && state.shows_account(row.account_id)
                        });
                    }
                    rows
                })
                .or_else(|| {
                    (state.using_core
                        && state.scope == scope.visible_for(&state.mail_accounts())
                        && state.query == query)
                        .then(|| cached_rows(&state))
                })
                // Rows without the conversation cannot show it at once; the
                // rows loaded below reopen it if it is still there.
                .filter(|rows| {
                    conversation.is_none_or(|id| rows.messages.iter().any(|row| row.id == id))
                });
            mail_work::invalidate(&mut state);
            state.set_scope(scope);
            state.query = query;
            state.search_filter = filter;
            // Rows in the order the list had before it was turned around
            // load again.
            let rows = rows.filter(|rows| rows.order == state.list_order_for_view());
            // So do those read before a column of the list showed more.
            let lacks_details = |rows: &CachedRows| {
                let shows = |core: &CoreMailSource| core.columns(state.scope).show_details();
                state.core.as_ref().is_some_and(shows)
                    && rows.messages.iter().any(|row| row.details.is_none())
            };
            let rows = rows.filter(|rows| !lacks_details(rows));
            state.mail_groups.clear();
            state.opened_threads.clear();
            state.page = 1;
            state.clear_checks();
            state.preview_closed = conversation.is_none();
            // The conversation loads again with this tab's open message, even
            // when another tab showed it last.
            state.rendered_id = None;
            state.restore_thread_message = conversation.zip(thread_message);
            state.kept.restore_images = images.filter(|_| conversation.is_some());
            let shown = rows.is_some();
            match rows {
                Some(rows) => {
                    state.messages = rows.messages;
                    state.new_list = true;
                    state.next_cursor = rows.next_cursor;
                    state.list_order = rows.order;
                    state.window_start = rows.window_start;
                    state.mail_groups.collapsed = rows.collapsed;
                    state.opened_threads = rows.opened;
                    state.selected_id = conversation;
                    state.pending_selection = None;
                    state.pending_selection_opens = false;
                }
                None => {
                    state.messages.clear();
                    state.next_cursor = None;
                    state.window_start = None;
                    state.selected_id = None;
                    state.pending_selection = conversation;
                    state.pending_selection_opens = unseen && conversation.is_some();
                }
            }
            // The list shows this as its mailbox, search and filter.
            let view = format!("{}\n{}\n{}", state.scope, state.query, state.search_filter);
            (
                state.using_core,
                shown,
                view,
                conversation,
                thread_message,
                scroll,
            )
        };
        if show {
            // The list scrolls back once its rows are laid out.
            request_list_restore(app, scroll.list, view);
            // It is another list than the last tab's, also of the same
            // mailbox, so the cursor there isn't for it.
            let list = app.global::<TabsUi>();
            list.set_list_replaced(list.get_list_replaced().wrapping_add(1));
            app.set_active_view("mail".into());
            let result = match conversation {
                // Showing a background tab opens its conversation, which marks
                // it read like any opened conversation; returning to a tab does
                // not.
                Some(id) if shown && unseen => {
                    // At the opened message the tab is for.
                    let marked = context.state.borrow().opened_threads.marked;
                    let message = marked.map(|(_, message)| crate::opened_threads::row_id(message));
                    app.invoke_select_email(message.unwrap_or(id));
                    Ok(())
                }
                Some(id) if shown => select_message(app, &context.state, &context.runtime, id),
                _ => render_current(app, &context.state, &context.runtime),
            };
            if let Err(error) = result {
                app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
            }
        }
        if using_core {
            // Re-read every row the tab returned to, or load its first page:
            // the list pages in further rows to reach its position, and a
            // conversation further down is looked for once the page lands.
            let result = refresh_from_source(app, &context.state, &context.runtime, shown, &[]);
            if let Err(error) = result {
                app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
            }
        }
        if !show {
            let (mut place, ..) = self.live_mail(app, false);
            place.thread_message = thread_message;
            place.scroll = scroll;
            *self.mail_return.borrow_mut() = Some(place);
            return;
        }
        // Even at the top: a conversation another tab showed too keeps that
        // tab's position otherwise.
        if let Some(conversation) = conversation {
            self.restore_reader(conversation, thread_message, scroll.reader);
        }
    }

    /// Mail gave way to another screen: keep where it was for when it shows
    /// again in this tab.
    fn mail_hidden(&self) {
        let Some(app) = self.app() else {
            return;
        };
        // A shown tab has already set what mail returns to.
        if self.restored_view.take().as_deref() == Some(app.get_active_view().as_str()) {
            return;
        }
        let (place, ..) = self.live_mail(&app, false);
        *self.mail_return.borrow_mut() = Some(place);
        self.away_row.take();
        // A position still being restored belongs to the view that is gone.
        app.global::<TabsUi>().set_list_restore(-1.0);
        self.reader_timer.stop();
        self.reader_restore.set(None);
    }

    /// The hidden window lets go of the mail view. No tab was shown meanwhile,
    /// so mail returns to where it is now.
    fn mail_released(&self) {
        self.restored_view.take();
        self.mail_hidden();
        let (Some(app), Some(offset)) = (
            self.app(),
            self.mail_return
                .borrow()
                .as_ref()
                .map(|place| place.scroll.list),
        ) else {
            return;
        };
        let entries = Rc::clone(&self.context.state.borrow().mail_list_entries);
        let height =
            app.global::<TabsUi>().get_list_content_height() / entries.row_count().max(1) as f32;
        if height <= 0.0 {
            return;
        }
        let was = (offset / height) as usize;
        let row = Box::pin(ModelChangeListenerContainer::new(AwayRow {
            was,
            height,
            now: Cell::new(was),
        }));
        entries
            .model_tracker()
            .attach_peer(row.as_ref().model_peer());
        *self.away_row.borrow_mut() = Some(row);
    }

    /// Mail shows again: return to where it was, unless it was sent
    /// somewhere else meanwhile.
    fn mail_shown(&self) {
        let Some(app) = self.app() else {
            return;
        };
        let restored = self.restored_view.take();
        let moved = self.away_row.take().map_or(0.0, |row| row.moved());
        let Some(saved) = self.mail_return.borrow_mut().take() else {
            return;
        };
        // A shown tab requested its own positions.
        if restored.as_deref() == Some("mail") {
            return;
        }
        let (place, ..) = self.live_mail(&app, false);
        // The conversation that was open can be gone by now, and the next one
        // is open. The list stays where it was then, and the reader starts at
        // the top.
        let gone = place.location != saved.location
            && saved.conversation().is_some_and(|open| {
                let state = self.context.state.borrow();
                !state.messages.iter().any(|row| row.id == open)
            });
        let expected = if gone {
            saved.location.with_conversation(place.conversation())
        } else {
            saved.location.clone()
        };
        if place.location != expected {
            return;
        }
        let view = {
            let state = self.context.state.borrow();
            format!("{}\n{}\n{}", state.scope, state.query, state.search_filter)
        };
        request_list_restore(&app, (saved.scroll.list + moved).max(0.0), view);
        if !gone && let Some(conversation) = saved.conversation() {
            self.restore_reader(conversation, saved.thread_message, saved.scroll.reader);
        }
    }

    /// Scroll a shown tab's conversation back to where it was read once its
    /// body is laid out, following it while late images make it taller.
    fn restore_reader(&self, conversation: i32, message: Option<i32>, offset: f32) {
        self.reader_restore.set(Some(ReaderRestore {
            conversation,
            message,
            offset,
            settled: false,
            applied: None,
            started: Instant::now(),
        }));
        let weak = self.weak.clone();
        self.reader_timer
            .start(slint::TimerMode::Repeated, READER_POLL, move || {
                if let Some(tabs) = weak.upgrade()
                    && !tabs.step_reader_restore()
                {
                    tabs.reader_timer.stop();
                    tabs.reader_restore.set(None);
                }
            });
    }

    /// Move the reader toward its restored position; false once there is
    /// nothing more to do.
    fn step_reader_restore(&self) -> bool {
        let (Some(app), Some(mut restore)) = (self.app(), self.reader_restore.get()) else {
            return false;
        };
        if restore.started.elapsed() > READER_DEADLINE || !mail_view_model::mail_shows(&app) {
            return false;
        }
        {
            let state = self.context.state.borrow();
            // The page that reopens the conversation is still loading.
            if state.pending_selection == Some(restore.conversation) {
                return true;
            }
            // Another conversation, or none, is open now.
            if state.selected_id != Some(restore.conversation) || state.preview_closed {
                return false;
            }
            if state.conversation_owner_id != Some(restore.conversation) {
                return true;
            }
            let Some(message) = state
                .conversation_messages
                .get(state.conversation_selected_index)
            else {
                return true;
            };
            // Another message of the conversation is open now.
            if restore.message.is_some_and(|id| id != message.id) {
                return false;
            }
            if message.body_pending {
                return true;
            }
        }
        // Wait one more poll: the reader resets its position for a newly
        // shown message after this one is laid out.
        if !restore.settled {
            restore.settled = true;
            self.reader_restore.set(Some(restore));
            return true;
        }
        let current = -app.global::<ReaderUi>().get_email_scroll_y();
        // The user scrolled.
        if restore
            .applied
            .is_some_and(|applied| (current - applied).abs() > 1.0)
        {
            return false;
        }
        let viewport = app.global::<ReaderUi>().get_email_viewport_height();
        let bottom =
            (app.global::<ReaderUi>().get_email_scroll_document_height() - viewport).max(0.0);
        let y = restore.offset.min(bottom);
        if restore.applied != Some(y) {
            app.global::<ReaderUi>().set_email_scroll_y(-y);
            restore.applied = Some(y);
            self.reader_restore.set(Some(restore));
        }
        // Keep following the message until it is tall enough.
        y < restore.offset
    }

    /// Deleting local data also deletes saved tabs, whose titles are message
    /// subjects. A pending save is cancelled so it cannot write them back.
    fn reset(&self) {
        self.save_timer.stop();
        *self.written.borrow_mut() = None;
        self.reader_timer.stop();
        self.reader_restore.set(None);
        *self.strip.borrow_mut() = TabStrip::new(Place::default());
        {
            // The window's mail view still names the deleted mailbox and
            // search; the next save would write them back.
            let mut state = self.context.state.borrow_mut();
            state.set_scope(Scope::UNIFIED_INBOX);
            state.query.clear();
            state.search_filter = default_filter();
            state.pending_selection = None;
            state.pending_selection_opens = false;
            state.restore_thread_message = None;
        }
        // The title the next save captures, which still names the mailbox.
        if let Some(app) = self.app() {
            refresh_list_metadata(&app, &self.context.state);
        }
        self.publish();
        self.write(None, false);
    }

    /// Forget a removed account's mail in the inactive tabs, before the window
    /// drops its mailboxes: tabs on its mailboxes reopen at the inbox, and
    /// its conversations close, so none of its subjects outlive it.
    fn account_removed(&self, account_id: i64) {
        {
            let state = self.context.state.borrow();
            let owned = |place: &Place| match place.location {
                Location::Mail { scope, .. } => scope_owned_by(&state, scope, account_id),
                _ => false,
            };
            let forget =
                |place: &mut Place, title: &mut MailTitle, rows: Option<&mut CachedRows>| {
                    if owned(place) {
                        *place = Place {
                            settings: place.settings.take(),
                            ..Place::default()
                        };
                        *title = MailTitle::default();
                        return true;
                    }
                    let conversation = place.conversation();
                    let in_rows = rows.as_ref().is_some_and(|rows| {
                        rows.messages
                            .iter()
                            .any(|row| Some(row.id) == conversation && row.account_id == account_id)
                    });
                    if let Some(rows) = rows {
                        rows.messages.retain(|row| row.account_id != account_id);
                    }
                    if place.account == Some(account_id) || in_rows {
                        if let Location::Mail { conversation, .. } = &mut place.location {
                            *conversation = None;
                        }
                        place.thread_message = None;
                        place.images = None;
                        place.account = None;
                        place.scroll.reader = 0.0;
                        place.unseen = false;
                        *title = MailTitle::default();
                    }
                    false
                };
            let mut strip = self.strip.borrow_mut();
            let active = strip.active;
            for (index, tab) in strip.tabs.iter_mut().enumerate() {
                // The window forgets the active tab's mail itself.
                if index != active && forget(&mut tab.place, &mut tab.title, tab.rows.as_mut()) {
                    tab.rows = None;
                }
            }
            for closed in &mut strip.closed {
                forget(&mut closed.place, &mut closed.title, None);
            }
        }
        self.changed();
    }

    /// Mail is grouped differently: an open conversation's id, a message's
    /// in lists without conversations, and the rows and positions tabs kept
    /// all belong to the old grouping. Tabs keep their mailboxes and searches,
    /// and are written at once, so no old id is ever read in the new grouping.
    fn regroup(&self) {
        fn forget_open(place: &mut Place, title: &mut MailTitle) {
            if let Location::Mail { conversation, .. } = &mut place.location
                && conversation.take().is_some()
            {
                *title = MailTitle::default();
            }
            place.thread_message = None;
            place.images = None;
            place.account = None;
            place.scroll = Scroll::default();
            place.unseen = false;
        }
        self.reader_timer.stop();
        self.reader_restore.set(None);
        {
            let mut strip = self.strip.borrow_mut();
            for tab in &mut strip.tabs {
                forget_open(&mut tab.place, &mut tab.title);
                tab.rows = None;
            }
            for closed in &mut strip.closed {
                forget_open(&mut closed.place, &mut closed.title);
            }
        }
        self.publish();
        self.save_timer.stop();
        self.save(true);
    }

    /// Publish rows, then save once the tab strip has been quiet briefly.
    fn changed(&self) {
        self.publish();
        self.schedule_save();
    }

    fn schedule_save(&self) {
        let weak = self.weak.clone();
        self.save_timer
            .start(slint::TimerMode::SingleShot, SAVE_DELAY, move || {
                if let Some(tabs) = weak.upgrade() {
                    tabs.save(false);
                }
            });
    }

    /// Save every tab, the active one where it is now; `blocking` writes
    /// before returning, for an application that is about to exit.
    fn save(&self, blocking: bool) {
        if self.restored.get() {
            self.capture(false);
            self.publish();
        }
        let saved = self.strip.borrow().saved();
        if self.written.borrow().as_ref() == Some(&saved) {
            return;
        }
        *self.written.borrow_mut() = Some(saved.clone());
        self.write(Some(saved), blocking);
    }

    /// Write the tabs, or with `None` delete the file. Writes run one at a
    /// time, and one that finds a newer write done skips, so an older strip
    /// can never replace a newer one.
    fn write(&self, tabs: Option<SavedTabs>, blocking: bool) {
        let number = self.writes.get() + 1;
        self.writes.set(number);
        let newest = Arc::clone(&self.newest_write);
        let path = self.context.path.clone();
        let write = move || {
            let mut newest = newest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *newest > number {
                return;
            }
            *newest = number;
            match tabs {
                Some(tabs) => {
                    if let Err(error) = write_file(&path, &tabs) {
                        tracing::warn!(%error, "could not save tabs");
                    }
                }
                None => {
                    if let Err(error) = std::fs::remove_file(&path)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        tracing::warn!(%error, "could not delete saved tabs");
                    }
                }
            }
        };
        if blocking {
            write();
        } else {
            self.context.runtime.spawn_blocking(write);
        }
    }

    fn publish(&self) {
        let strip = self.strip.borrow();
        let rows = strip.tabs.iter().enumerate().map(|(index, tab)| {
            let settings = tab.place.settings.is_some();
            let (mailbox, title) = if settings {
                Default::default()
            } else {
                tab.title.ui()
            };
            TabRow {
                id: tab.id,
                workspace: if settings {
                    "settings"
                } else {
                    tab.place.location.workspace()
                }
                .into(),
                title,
                mailbox,
                active: index == strip.active,
            }
        });
        sync_rows(&self.rows, rows);
        if let Some(app) = self.app() {
            app.global::<TabsUi>()
                .set_can_reopen(!strip.closed.is_empty());
        }
    }
}

/// A shown tab's mail location, with the message its reader returns to and
/// how far the list and reader were scrolled.
struct MailPlace {
    scope: Scope,
    query: String,
    filter: String,
    conversation: Option<i32>,
    thread_message: Option<i32>,
    images: Option<LoadedImages>,
    scroll: Scroll,
}

/// Follows the list's top row while no list shows it. A list that shows keeps
/// that row in place when rows above it come and go, and one that is built
/// anew is scrolled by as much.
struct AwayRow {
    /// The number of the row when the list went, and the height of a row.
    was: usize,
    height: f32,
    now: Cell<usize>,
}

impl AwayRow {
    /// How much further down the row is by now.
    fn moved(&self) -> f32 {
        (self.now.get() as f32 - self.was as f32) * self.height
    }
}

impl ModelChangeListener for AwayRow {
    fn row_changed(self: Pin<&Self>, _row: usize) {}

    fn row_added(self: Pin<&Self>, index: usize, count: usize) {
        if index < self.now.get() {
            self.now.set(self.now.get() + count);
        }
    }

    fn row_removed(self: Pin<&Self>, index: usize, count: usize) {
        let now = self.now.get();
        if index < now {
            self.now.set(now.saturating_sub(count).max(index));
        }
    }

    fn reset(self: Pin<&Self>) {}
}

/// Scroll the list to `offset` once the rows of `view`, its mailbox, search
/// and filter, are laid out.
fn request_list_restore(app: &AppWindow, offset: f32, view: String) {
    let ui = app.global::<TabsUi>();
    ui.set_list_restore(offset);
    ui.set_list_restore_view(view.into());
    ui.set_list_restore_request(ui.get_list_restore_request().wrapping_add(1));
}

/// Update rows in place, so each tab keeps its element.
fn sync_rows(model: &VecModel<TabRow>, rows: impl Iterator<Item = TabRow>) {
    let mut count = 0;
    for (index, row) in rows.enumerate() {
        count = index + 1;
        match model.row_data(index) {
            Some(current) if current == row => {}
            Some(_) => model.set_row_data(index, row),
            None => model.push(row),
        }
    }
    while model.row_count() > count {
        model.remove(model.row_count() - 1);
    }
}

/// The mailbox a saved tab reopens, or `None` once it is gone: a deleted
/// folder or label, or a removed account. A mailbox of an account the active
/// profile leaves out is not shown either.
fn available_scope(scope: Scope, state: &InboxState) -> Option<Scope> {
    match scope {
        Scope::Unified(_) | Scope::Important | Scope::Other | Scope::Snoozed | Scope::Scheduled => {
            Some(scope)
        }
        // A label can move between sections, e.g. when it becomes automatic.
        Scope::Label { id, .. } => state
            .labels
            .iter()
            .find(|label| label.id == id)
            .filter(|label| {
                label
                    .owner_account_id
                    .is_none_or(|owner| state.shows_account(owner))
            })
            .map(|label| Scope::Label {
                kind: mail_scope::LabelKind::of(label.is_auto, label.owner_account_id),
                id,
            }),
        Scope::Folder(_) => state
            .mailboxes
            .iter()
            .any(|mailbox| mailbox.scope == Some(scope) && state.shows_account(mailbox.account_id))
            .then_some(scope),
        Scope::Account { account_id, .. } => (state.shows_account(account_id)
            && state
                .connected_accounts
                .iter()
                .any(|account| account.id == account_id))
        .then_some(scope),
    }
}

/// Copy the current list rows without message bodies.
fn cached_rows(state: &InboxState) -> CachedRows {
    let mut messages = state.messages.clone();
    release_unselected_bodies(&mut messages, None);
    CachedRows {
        messages,
        next_cursor: state.next_cursor,
        order: state.list_order,
        window_start: state.window_start,
        collapsed: state.mail_groups.collapsed.clone(),
        opened: state.opened_threads.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::MinimalSoftwareWindow;

    const A: Scope = Scope::Folder(1);
    const B: Scope = Scope::Folder(2);
    const C: Scope = Scope::Folder(3);
    const D: Scope = Scope::Folder(4);

    fn mail(scope: Scope) -> Place {
        Place {
            location: Location::Mail {
                scope,
                query: String::new(),
                filter: default_filter(),
                conversation: None,
            },
            ..Place::default()
        }
    }

    fn scopes(strip: &TabStrip) -> Vec<Scope> {
        strip
            .tabs
            .iter()
            .filter_map(|tab| match tab.place.location {
                Location::Mail { scope, .. } => Some(scope),
                _ => None,
            })
            .collect()
    }

    fn strip_of(places: &[Scope]) -> TabStrip {
        let mut strip = TabStrip::new(mail(places[0]));
        for (index, scope) in places.iter().enumerate().skip(1) {
            strip.insert(index, mail(*scope), MailTitle::default(), None);
        }
        strip
    }

    #[test]
    fn tabs_open_beside_the_active_tab_and_close_like_a_browser() {
        let mut strip = TabStrip::new(mail(A));
        strip.open(mail(B), MailTitle::default(), None);
        strip.open(mail(C), MailTitle::default(), None);
        // Each opens right after the active tab, which stays A.
        assert_eq!(scopes(&strip), [A, C, B]);
        assert_eq!(strip.active, 0);

        strip.active = 1;
        let c = strip.tabs[1].id;
        // The tab that takes the closed tab's place becomes active.
        assert_eq!(strip.close(c, &Place::default()), Closed::Active(1));
        assert_eq!(scopes(&strip), [A, B]);
        assert_eq!(strip.active, 1);

        // Closing the last tab in the strip activates its left neighbour.
        let b = strip.tabs[1].id;
        assert_eq!(strip.close(b, &Place::default()), Closed::Active(0));
        // The only tab stays and returns to the inbox, once.
        let a = strip.tabs[0].id;
        assert_eq!(strip.close(a, &Place::default()), Closed::Active(0));
        assert_eq!(scopes(&strip), [Scope::UNIFIED_INBOX]);
        assert_eq!(strip.close(a, &Place::default()), Closed::Missing);
        assert_eq!(strip.close(9999, &Place::default()), Closed::Missing);
        // With one account the window names the inbox by that account.
        let home = mail(Scope::Account {
            account_id: 4,
            mailbox: StandardMailbox::Inbox,
        });
        assert_eq!(strip.close(a, &home), Closed::Active(0));
        assert_eq!(strip.close(a, &home), Closed::Missing);
    }

    #[test]
    fn closing_an_inactive_tab_keeps_the_active_tab() {
        let mut strip = TabStrip::new(mail(A));
        strip.open(mail(B), MailTitle::default(), None);
        strip.active = 1;
        let a = strip.tabs[0].id;
        assert_eq!(strip.close(a, &Place::default()), Closed::Inactive);
        assert_eq!(strip.active, 0);
        assert_eq!(scopes(&strip), [B]);
    }

    #[test]
    fn closed_tabs_reopen_where_they_were() {
        let mut strip = strip_of(&[A, B, C]);
        let b = strip.tabs[1].id;
        strip.close(b, &Place::default());
        let c = strip.tabs[1].id;
        strip.close(c, &Place::default());
        assert_eq!(scopes(&strip), [A]);
        // The newest closed tab comes back first.
        assert_eq!(strip.reopen(), Some(1));
        assert_eq!(scopes(&strip), [A, C]);
        assert_eq!(strip.reopen(), Some(1));
        assert_eq!(scopes(&strip), [A, B, C]);
        assert_eq!(strip.reopen(), None);
        // Reopened tabs are new tabs.
        assert!(strip.tabs.iter().all(|tab| tab.id != b && tab.id != c));
    }

    #[test]
    fn closing_other_tabs_or_those_to_the_right_can_be_undone_one_by_one() {
        let mut strip = strip_of(&[A, B, C, D]);
        strip.active = 3;
        let c = strip.tabs[2].id;
        // The active tab D closes, so the kept tab becomes active.
        assert_eq!(strip.close_others(c), Closed::Active(0));
        assert_eq!(scopes(&strip), [C]);
        while strip.reopen().is_some() {}
        assert_eq!(scopes(&strip), [A, B, C, D]);

        strip.active = 0;
        let b = strip.tabs[1].id;
        assert_eq!(strip.close_to_right(b), Closed::Inactive);
        assert_eq!(scopes(&strip), [A, B]);
        let last = strip.tabs[1].id;
        assert_eq!(strip.close_to_right(last), Closed::Missing);
        while strip.reopen().is_some() {}
        assert_eq!(scopes(&strip), [A, B, C, D]);

        strip.active = 3;
        let a = strip.tabs[0].id;
        assert_eq!(strip.close_to_right(a), Closed::Active(0));
        assert_eq!(scopes(&strip), [A]);
    }

    #[test]
    fn moving_tabs_keeps_the_active_tab_and_cycling_wraps() {
        let mut strip = TabStrip::new(mail(A));
        strip.open(mail(C), MailTitle::default(), None);
        strip.open(mail(B), MailTitle::default(), None);
        let a = strip.tabs[0].id;
        strip.move_tab(a, 9);
        assert_eq!(scopes(&strip), [B, C, A]);
        assert_eq!(strip.active, 2);
        assert_eq!(strip.cycled(1), 0);
        assert_eq!(strip.cycled(-1), 1);
    }

    #[test]
    fn the_number_of_tabs_is_bounded() {
        let mut strip = TabStrip::new(mail(A));
        for _ in 1..MAX_TABS {
            assert!(strip.open(mail(B), MailTitle::default(), None).is_some());
        }
        assert!(strip.open(mail(B), MailTitle::default(), None).is_none());
        let first = strip.tabs[1].id;
        strip.close(first, &Place::default());
        strip.open(mail(C), MailTitle::default(), None);
        assert_eq!(strip.reopen(), None, "a full strip reopens nothing");
        assert_eq!(strip.closed.len(), 1, "and keeps the closed tab");
    }

    #[test]
    fn saved_tabs_round_trip_and_recover_from_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tabs.json");
        assert!(read_file(&path).is_none());

        let mut strip = TabStrip::new(mail(Scope::UNIFIED_INBOX));
        strip.open(
            Place {
                location: Location::Calendar {
                    date: NaiveDate::from_ymd_opt(2026, 9, 9).unwrap(),
                    mode: "week".into(),
                },
                settings: Some("Accounts".into()),
                ..Place::default()
            },
            MailTitle::default(),
            None,
        );
        strip.open(
            Place {
                location: Location::Mail {
                    scope: Scope::Folder(7),
                    query: "invoice".into(),
                    filter: "Unread".into(),
                    conversation: Some(42),
                },
                settings: None,
                thread_message: Some(420),
                account: Some(3),
                scroll: Scroll {
                    list: 960.0,
                    reader: 1_234.5,
                },
                // A background tab is still marked read when first shown
                // after a restart.
                unseen: true,
                images: None,
            },
            MailTitle::Text("Invoice".into()),
            None,
        );
        strip.active = 1;
        write_file(&path, &strip.saved()).unwrap();
        let restored = TabStrip::restore(read_file(&path).unwrap());
        assert_eq!(restored.saved(), strip.saved());

        std::fs::write(&path, "{").unwrap();
        assert!(read_file(&path).is_none());
        let empty = TabStrip::restore(SavedTabs::default());
        assert_eq!(empty.tabs.len(), 1);
        let out_of_range = TabStrip::restore(SavedTabs {
            tabs: vec![SavedTab::default()],
            active: 7,
        });
        assert_eq!(out_of_range.active, 0);

        // Tabs saved before account mailboxes were keyed by id keep their
        // place and reopen at the inbox; the rest of the strip survives.
        // Files from before Settings, thread messages and scroll positions
        // were saved still load.
        std::fs::write(
            &path,
            r#"{"tabs":[
                {"location":{"workspace":"mail","scope":"Person / Sent"},"title":"Sent"},
                {"location":{"workspace":"mail","scope":"Folder:7","query":"invoice"}}
            ],"active":1}"#,
        )
        .unwrap();
        let legacy = TabStrip::restore(read_file(&path).unwrap());
        assert_eq!(scopes(&legacy), [Scope::UNIFIED_INBOX, Scope::Folder(7)]);
        assert_eq!(legacy.tabs[0].title, MailTitle::Text("Sent".into()));
        assert_eq!(legacy.active, 1);
        assert_eq!(legacy.tabs[1].place.scroll, Scroll::default());

        // Unknown Settings pages and unusable offsets are dropped.
        std::fs::write(
            &path,
            r#"{"tabs":[{"location":{"workspace":"contacts"},"settings":"Gone",
                "scroll":{"list":-5,"reader":1e30}}]}"#,
        )
        .unwrap();
        let odd = TabStrip::restore(read_file(&path).unwrap());
        assert_eq!(odd.tabs[0].place.settings, None);
        assert_eq!(odd.tabs[0].place.scroll.list, 0.0);
        assert_eq!(odd.tabs[0].place.scroll.reader, 10_000_000.0);
    }

    #[test]
    fn commands_parse_from_ui_keys() {
        for command in [
            Command::New,
            Command::Close,
            Command::Reopen,
            Command::Next,
            Command::Previous,
            Command::Last,
            Command::Select(3),
        ] {
            assert_eq!(Command::parse(&command.key()), Some(command));
        }
        assert_eq!(Command::parse("bogus"), None);
    }

    #[test]
    fn strip_rows_update_in_place() {
        let model = VecModel::<TabRow>::default();
        let row = |id: i32, active: bool| TabRow {
            id,
            workspace: "mail".into(),
            active,
            ..Default::default()
        };
        sync_rows(&model, [row(1, true), row(2, false)].into_iter());
        sync_rows(
            &model,
            [row(1, false), row(2, true), row(3, false)].into_iter(),
        );
        assert_eq!(
            model.iter().collect::<Vec<_>>(),
            [row(1, false), row(2, true), row(3, false)]
        );
        sync_rows(&model, [row(3, true)].into_iter());
        assert_eq!(model.iter().collect::<Vec<_>>(), [row(3, true)]);
    }

    /// A window and mail state without a display server or mail core.
    fn headless() -> (
        AppWindow,
        TabContext,
        tempfile::TempDir,
        Rc<MinimalSoftwareWindow>,
    ) {
        use slint::platform::software_renderer::RepaintBufferType;
        use slint::platform::{Platform, WindowAdapter};
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        // Tests in one process share the platform.
        let _ = slint::platform::set_platform(Box::new(Headless(window.clone())));
        let app = AppWindow::new().unwrap();
        app.set_startup_ready(true);
        // Contexts hold handles, which don't keep a runtime alive, so all the
        // tests here share one that is never dropped.
        static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
        let runtime = RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        });
        let dir = tempfile::tempdir().unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let state = Rc::new(RefCell::new(InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        )));
        let context = TabContext {
            app: app.as_weak(),
            state,
            runtime: runtime.handle().clone(),
            calendar: Rc::new(RefCell::new(LocalCalendarState::new(
                NaiveDate::from_ymd_opt(2026, 10, 10).unwrap(),
            ))),
            mail_pagination_generation: Rc::new(Cell::new(0)),
            mail_pagination_in_progress: Rc::new(Cell::new(false)),
            path: dir.path().join("tabs.json"),
        };
        (app, context, dir, window)
    }

    #[test]
    fn standard_mailbox_titles_are_saved_by_mailbox_and_old_english_ones_upgrade() {
        let inbox = |account_id| Scope::Account {
            account_id,
            mailbox: StandardMailbox::Inbox,
        };
        let sent = Scope::Account {
            account_id: 4,
            mailbox: StandardMailbox::Sent,
        };
        let unified_archive = Scope::Unified(StandardMailbox::Archive);
        let mailbox = |scope, account: &str| MailTitle::Mailbox {
            scope,
            account: account.into(),
        };
        let text = |text: &str| MailTitle::Text(text.into());
        let tab = |scope, query: &str, conversation, title: &str| SavedTab {
            location: Location::Mail {
                scope,
                query: query.into(),
                filter: default_filter(),
                conversation,
            },
            title: title.into(),
            ..SavedTab::default()
        };
        // Files from before kept every title as English text.
        let strip = TabStrip::restore(SavedTabs {
            tabs: vec![
                tab(inbox(3), "", None, "Person / Inbox"),
                tab(sent, "", None, "Work / Personal / Sent"),
                // Mail kept on this device names no account.
                tab(inbox(9), "", None, "Inbox"),
                tab(unified_archive, "", None, "Unified Archive"),
                tab(Scope::Important, "", None, "Important"),
                tab(Scope::Snoozed, "", None, "Snoozed"),
                // A search was named after its mailbox too.
                tab(Scope::UNIFIED_INBOX, "from:bob", None, "Unified Inbox"),
                // A conversation is named by its subject, whatever the words,
                // so it stays, as do the names of saved searches and folders
                // and a title another mailbox had.
                tab(Scope::UNIFIED_INBOX, "", Some(10), "Unified Inbox"),
                tab(inbox(3), "", Some(11), "Lunch"),
                tab(Scope::UNIFIED_INBOX, "from:bob", None, "Bob"),
                tab(Scope::Folder(7), "", None, "Receipts"),
                tab(Scope::UNIFIED_INBOX, "", None, "Sent"),
            ],
            active: 0,
        });
        assert_eq!(
            strip
                .tabs
                .iter()
                .map(|tab| tab.title.clone())
                .collect::<Vec<_>>(),
            [
                mailbox(inbox(3), "Person"),
                mailbox(sent, "Work / Personal"),
                mailbox(inbox(9), ""),
                mailbox(unified_archive, ""),
                mailbox(Scope::Important, ""),
                mailbox(Scope::Snoozed, ""),
                mailbox(Scope::UNIFIED_INBOX, ""),
                text("Unified Inbox"),
                text("Lunch"),
                text("Bob"),
                text("Receipts"),
                text("Sent"),
            ]
        );

        // A mailbox is saved as one, by its scope and its account's name.
        let saved = strip.saved();
        assert_eq!(saved.tabs[1].title, "");
        assert_eq!(
            saved.tabs[1].title_mailbox,
            Some(SavedMailboxTitle {
                scope: "Account:4:Sent".into(),
                account: "Work / Personal".into(),
            })
        );
        assert_eq!(saved.tabs[8].title, "Lunch");
        assert_eq!(saved.tabs[8].title_mailbox, None);
        let json = serde_json::to_string(&saved).unwrap();
        assert!(json.contains(r#""title_mailbox":{"scope":"Unified Archive"}"#));
        let reloaded = TabStrip::restore(serde_json::from_str(&json).unwrap());
        assert_eq!(reloaded.saved(), saved);

        // A mailbox this version doesn't know names the workspace.
        let unknown = serde_json::from_str(
            r#"{"tabs":[{"location":{"workspace":"mail","scope":"Unified Inbox"},
                "title":"","title_mailbox":{"scope":"Unified Outbox"}}]}"#,
        )
        .unwrap();
        assert_eq!(
            TabStrip::restore(unknown).tabs[0].title,
            MailTitle::default()
        );
    }

    /// Saved searches load with the mail after the active tab is shown: an
    /// inactive tab still showed the inbox's name in place of its search's.
    #[test]
    fn restored_tabs_keep_their_names_while_mail_loads() {
        let (app, context, _dir, _) = headless();
        let inbox = Scope::Account {
            account_id: 3,
            mailbox: StandardMailbox::Inbox,
        };
        let search = SavedTab {
            location: Location::Mail {
                scope: Scope::UNIFIED_INBOX,
                query: "from:bob".into(),
                filter: default_filter(),
                conversation: None,
            },
            title: "Bob".into(),
            ..SavedTab::default()
        };
        let mailbox = MailTitle::Mailbox {
            scope: inbox,
            account: "Person".into(),
        };
        let social = Scope::Label {
            kind: LabelKind::Category,
            id: 8,
        };
        write_file(
            &context.path,
            &SavedTabs {
                tabs: vec![
                    SavedTab::default(),
                    search,
                    SavedTab::new(&mail(inbox), &mailbox),
                    SavedTab::new(&mail(social), &MailTitle::Category(Category::Social)),
                ],
                active: 0,
            },
        )
        .unwrap();
        register(&app, context);
        let ui = app.global::<TabsUi>();
        ui.invoke_restore_active();
        let rows = ui.get_rows();
        let row = |index| rows.row_data(index).unwrap();
        assert_eq!(row(1).title, "Bob");
        assert_eq!(row(1).mailbox, MailboxTitle::default());
        assert_eq!(
            row(2).mailbox,
            MailboxTitle {
                role: MailboxRole::Inbox,
                account: "Person".into(),
                unified: false,
            }
        );
        assert_eq!(row(2).title, "");
        assert_eq!(
            row(3).mailbox,
            MailboxTitle {
                role: MailboxRole::Social,
                account: "".into(),
                unified: false,
            }
        );
        assert_eq!(row(3).title, "");

        // The window names the mailbox in its language as it shows it.
        let words = app.global::<MailboxWords>();
        let shown = |index| {
            let row = row(index);
            words.invoke_title(row.mailbox, row.title)
        };
        // Whatever language the host starts the window in.
        slint::select_bundled_translation("en").unwrap();
        assert_eq!(shown(2), "Person / Inbox");
        slint::select_bundled_translation("zh_Hans").unwrap();
        let inbox_name = words.invoke_name(MailboxRole::Inbox);
        assert_ne!(inbox_name, "Inbox");
        assert_eq!(shown(2), format!("Person / {inbox_name}"));
        assert_eq!(shown(1), "Bob");
        // A category is named as its role is, whatever the catalog holds.
        assert_eq!(shown(3), words.invoke_name(MailboxRole::Social));
        slint::select_bundled_translation("en").unwrap();
        assert_eq!(shown(3), "Social");
    }

    #[test]
    fn category_titles_are_saved_by_category_and_old_english_ones_upgrade() {
        let category = |id| Scope::Label {
            kind: LabelKind::Category,
            id,
        };
        let tab = |scope, title: &str| SavedTab {
            location: Location::Mail {
                scope,
                query: String::new(),
                filter: default_filter(),
                conversation: None,
            },
            title: title.into(),
            ..SavedTab::default()
        };
        let titles = |strip: &TabStrip| {
            strip
                .tabs
                .iter()
                .map(|tab| tab.title.clone())
                .collect::<Vec<_>>()
        };
        // Files from before kept the label's name as text: a category with
        // the name the app gave it is named by the app again, while a name
        // of the user's, a manual label's and a folder's stay.
        let strip = TabStrip::restore(SavedTabs {
            tabs: vec![
                tab(category(5), "Marketing"),
                tab(category(6), "Offers"),
                tab(
                    Scope::Label {
                        kind: LabelKind::Global,
                        id: 7,
                    },
                    "Social",
                ),
                tab(Scope::Folder(7), "News"),
                tab(Scope::UNIFIED_INBOX, "Pitch"),
            ],
            active: 0,
        });
        assert_eq!(
            titles(&strip),
            [
                MailTitle::Category(Category::Marketing),
                MailTitle::Text("Offers".into()),
                MailTitle::Text("Social".into()),
                MailTitle::Text("News".into()),
                MailTitle::Text("Pitch".into()),
            ]
        );

        // It is saved by the category's keyword, and by its name too, which
        // earlier versions read.
        let saved = strip.saved();
        assert_eq!(saved.tabs[0].title, "Marketing");
        assert_eq!(
            saved.tabs[0].title_category.as_deref(),
            Some("FlectarMailAutoMarketing")
        );
        assert_eq!(saved.tabs[0].title_mailbox, None);
        assert_eq!(saved.tabs[1].title_category, None);
        let json = serde_json::to_string(&saved).unwrap();
        assert!(json.contains(r#""title_category":"FlectarMailAutoMarketing""#));
        assert_eq!(json.matches("title_category").count(), 1);
        let reloaded = TabStrip::restore(serde_json::from_str(&json).unwrap());
        assert_eq!(titles(&reloaded), titles(&strip));
        assert_eq!(reloaded.saved(), saved);

        // The keyword counts, not the text beside it; one this version
        // doesn't know leaves the text.
        let read = |json: &str| {
            let strip = TabStrip::restore(serde_json::from_str(json).unwrap());
            strip.tabs[0].title.clone()
        };
        assert_eq!(
            read(
                r#"{"tabs":[{"location":{"workspace":"mail","scope":"Category:5"},
                    "title":"","title_category":"FlectarMailAutoNews"}]}"#
            ),
            MailTitle::Category(Category::News)
        );
        assert_eq!(
            read(
                r#"{"tabs":[{"location":{"workspace":"mail","scope":"Category:5"},
                    "title":"Offers","title_category":"FlectarMailAutoOutreach"}]}"#
            ),
            MailTitle::Text("Offers".into())
        );
    }

    #[test]
    fn restored_conversation_tabs_keep_their_subjects() {
        let category = Scope::Label {
            kind: LabelKind::Category,
            id: 5,
        };
        let restored = |scope, conversation, title: &str| {
            let strip = TabStrip::restore(SavedTabs {
                tabs: vec![SavedTab {
                    location: Location::Mail {
                        scope,
                        query: String::new(),
                        filter: default_filter(),
                        conversation,
                    },
                    title: title.into(),
                    ..SavedTab::default()
                }],
                active: 0,
            });
            strip.tabs[0].title.clone()
        };
        // A list named like a category or a mailbox is named again, but a
        // conversation opened from it is named by its subject, whatever the
        // words.
        assert_eq!(
            restored(category, None, "News"),
            MailTitle::Category(Category::News)
        );
        assert_eq!(
            restored(category, Some(3), "News"),
            MailTitle::Text("News".into())
        );
        assert_eq!(
            restored(Scope::UNIFIED_INBOX, None, "Unified Inbox"),
            MailTitle::Mailbox {
                scope: Scope::UNIFIED_INBOX,
                account: String::new(),
            }
        );
        assert_eq!(
            restored(Scope::UNIFIED_INBOX, Some(3), "Unified Inbox"),
            MailTitle::Text("Unified Inbox".into())
        );
        assert_eq!(
            restored(Scope::Important, Some(3), "Important"),
            MailTitle::Text("Important".into())
        );
    }

    #[test]
    fn tabs_are_named_after_their_search_subject_or_mailbox() {
        let (app, context, _dir, _) = headless();
        let tabs = Tabs::new(&app, context);
        let state = Rc::clone(&tabs.context.state);
        let title = || tabs.live_mail(&app, false).1;
        let inbox = MailTitle::Mailbox {
            scope: Scope::UNIFIED_INBOX,
            account: String::new(),
        };
        assert_eq!(title(), Some(inbox.clone()));
        {
            let mut state = state.borrow_mut();
            state.saved_searches.push(mail::SavedSearchEntry {
                id: 1,
                name: "Bob".into(),
                query: "from:bob".into(),
                profile_id: None,
                unread: 0,
            });
            state.query = "from:bob".into();
        }
        assert_eq!(title(), Some(MailTitle::Text("Bob".into())));
        state.borrow_mut().query = "from:alice".into();
        assert_eq!(title(), Some(inbox.clone()), "a search names its mailbox");

        let messages = {
            let mut state = state.borrow_mut();
            state.query.clear();
            let mut messages = mail::fixture_messages();
            messages.truncate(2);
            messages[1].subject.clear();
            state.messages = messages.clone();
            state.selected_id = Some(messages[0].id);
            state.preview_closed = false;
            messages
        };
        assert_eq!(title(), Some(MailTitle::Text(messages[0].subject.clone())));
        state.borrow_mut().selected_id = Some(messages[1].id);
        assert_eq!(title(), Some(inbox.clone()), "no subject names the mailbox");

        // Conversations opened in new tabs are named the same way.
        tabs.open_conversation(messages[1].id, false);
        tabs.open_conversation(messages[0].id, false);
        let strip = tabs.strip.borrow();
        assert_eq!(
            strip.tabs[1].title,
            MailTitle::Text(messages[0].subject.clone())
        );
        assert_eq!(strip.tabs[2].title, inbox);
    }

    /// Drives the registered callbacks the way the tab strip and keyboard
    /// shortcuts do, so a strip borrow held across activation would panic.
    #[test]
    fn selecting_cycling_and_closing_tabs_through_the_ui() {
        let (app, context, _dir, _) = headless();
        let path = context.path.clone();
        register(&app, context);
        let ui = app.global::<TabsUi>();
        ui.set_enabled(true);
        // Tabs ignore input until the saved tabs are shown.
        ui.invoke_create();
        assert_eq!(ui.get_rows().row_count(), 1);
        ui.invoke_restore_active();
        let rows = ui.get_rows();
        let active = || rows.iter().position(|row| row.active).unwrap();
        let id = |index: usize| rows.row_data(index).unwrap().id;

        ui.invoke_create();
        ui.invoke_create();
        assert_eq!(rows.row_count(), 3);
        assert_eq!(active(), 2);
        ui.invoke_select(id(0));
        assert_eq!(active(), 0);
        ui.invoke_command("next".into());
        assert_eq!(active(), 1);
        ui.invoke_command("previous".into());
        ui.invoke_command("previous".into());
        assert_eq!(active(), 2, "cycling wraps around");
        ui.invoke_command("0".into());
        assert_eq!(active(), 0);
        ui.invoke_command("close".into());
        assert_eq!(rows.row_count(), 2);
        assert!(ui.get_can_reopen());
        ui.invoke_command("reopen".into());
        assert_eq!(rows.row_count(), 3);
        assert_eq!(active(), 0, "the reopened tab is shown where it was");
        assert!(!ui.get_can_reopen());

        // Settings belongs to the tab it was opened in, and goes back to
        // that tab's place.
        app.set_settings_tab("Data".into());
        app.invoke_open_settings();
        ui.invoke_select(id(1));
        assert_eq!(
            app.get_active_view(),
            "mail",
            "another tab shows its own place"
        );
        let settings_tab = rows.row_data(0).unwrap();
        assert_eq!(settings_tab.workspace, "settings");
        app.set_settings_tab("General".into());
        ui.invoke_select(id(0));
        assert_eq!(app.get_active_view(), "settings");
        assert_eq!(app.get_settings_tab(), "Data");
        assert_eq!(app.get_settings_return_view(), "mail");
        app.invoke_close_settings();
        assert_eq!(app.get_active_view(), "mail");

        // Settings opened from the calendar goes back to the calendar.
        app.set_active_view("calendar".into());
        app.invoke_open_settings();
        ui.invoke_select(id(1));
        ui.invoke_select(id(0));
        assert_eq!(app.get_active_view(), "settings");
        app.invoke_close_settings();
        assert_eq!(app.get_active_view(), "calendar");
        app.set_active_view("mail".into());

        // A calendar tab stays a calendar tab.
        app.set_active_view("calendar".into());
        ui.invoke_select(id(2));
        assert_eq!(app.get_active_view(), "mail");
        assert_eq!(rows.row_data(0).unwrap().workspace, "calendar");
        ui.invoke_select(id(0));
        assert_eq!(app.get_active_view(), "calendar");

        ui.invoke_close_others(id(1));
        assert_eq!(rows.row_count(), 1);
        ui.invoke_reopen();
        ui.invoke_reopen();
        assert_eq!(rows.row_count(), 3);
        ui.invoke_close_to_right(id(0));
        assert_eq!(rows.row_count(), 1);
        ui.invoke_move(id(0), 1);
        ui.invoke_close(id(0));
        assert_eq!(rows.row_count(), 1, "the last tab stays open");

        ui.invoke_flush();
        assert!(read_file(&path).is_some(), "exiting saves the tabs at once");
        ui.invoke_create();
        ui.invoke_reset();
        assert_eq!(rows.row_count(), 1, "reset leaves one Inbox tab");
        assert_eq!(rows.row_data(0).unwrap().title, "");
        assert!(!ui.get_can_reopen());
    }

    /// Presses, drags and clicks on the rendered strip, where a rebuilt row
    /// model used to drop the drag of a tab that was not active yet.
    #[test]
    fn the_strip_selects_drags_and_closes_tabs_with_the_pointer() {
        use slint::platform::{PointerEventButton, WindowEvent};
        let (app, context, _dir, window) = headless();
        window.set_size(slint::PhysicalSize::new(1320, 800));
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            ..Default::default()
        }])));
        register(&app, context);
        let ui = app.global::<TabsUi>();
        ui.invoke_restore_active();
        let draw = || {
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| {
                let mut buffer = vec![slint::Rgb8Pixel::default(); 1320 * 800];
                renderer.render(&mut buffer, 1320);
            });
        };
        ui.invoke_create();
        ui.invoke_create();
        draw();
        assert!(ui.get_enabled(), "tabs are on once there is mail");
        let ids = || ui.get_rows().iter().map(|row| row.id).collect::<Vec<_>>();
        let active = || ui.get_rows().iter().position(|row| row.active).unwrap();
        let [a, b, c] = ids()[..] else {
            panic!("three tabs");
        };
        assert_eq!(active(), 2);
        // The tabs start after the profile pill. Three tabs share the bar at
        // their widest, 240px each.
        let origin = {
            use i_slint_core::items::AccessibleRole;
            let window = i_slint_core::window::WindowInner::from_pub(app.window());
            let root = i_slint_core::item_tree::ItemRc::new_root(window.component());
            let mut strip = None;
            root.visit_descendants(|item| {
                if item.accessible_role() == AccessibleRole::TabList {
                    strip = Some(item.map_to_window(item.geometry().origin).x);
                    return std::ops::ControlFlow::Break(());
                }
                std::ops::ControlFlow::Continue(())
            });
            strip.expect("the tab strip")
        };
        assert!(origin > 0.0, "the profile pill comes first");
        let at = |x: f32| slint::LogicalPosition::new(origin + x, 22.0);
        let pointer = |event| app.window().dispatch_event(event);
        let left = PointerEventButton::Left;

        pointer(WindowEvent::PointerMoved {
            position: at(120.0),
        });
        pointer(WindowEvent::PointerPressed {
            position: at(120.0),
            button: left,
        });
        assert_eq!(active(), 0, "a press selects the tab");
        pointer(WindowEvent::PointerMoved {
            position: at(130.0),
        });
        pointer(WindowEvent::PointerMoved {
            position: at(420.0),
        });
        draw();
        pointer(WindowEvent::PointerReleased {
            position: at(420.0),
            button: left,
        });
        assert_eq!(ids(), [b, a, c], "the tab lands where it was dropped");
        assert_eq!(active(), 1, "and stays active");
        draw();

        // An inactive tab shows its close button on hover; it closes the tab
        // without selecting it.
        pointer(WindowEvent::PointerMoved {
            position: at(600.0),
        });
        draw();
        let close = at(480.0 + 240.0 - 18.0);
        pointer(WindowEvent::PointerMoved { position: close });
        pointer(WindowEvent::PointerPressed {
            position: close,
            button: left,
        });
        pointer(WindowEvent::PointerReleased {
            position: close,
            button: left,
        });
        assert_eq!(ids(), [b, a]);
        assert_eq!(active(), 1);
        draw();

        // A middle click closes a tab as well.
        let middle = PointerEventButton::Middle;
        pointer(WindowEvent::PointerMoved {
            position: at(120.0),
        });
        pointer(WindowEvent::PointerPressed {
            position: at(120.0),
            button: middle,
        });
        pointer(WindowEvent::PointerReleased {
            position: at(120.0),
            button: middle,
        });
        assert_eq!(ids(), [a]);
    }

    #[test]
    fn a_shown_conversation_scrolls_back_once_its_body_is_laid_out() {
        let (app, context, _dir, _) = headless();
        let state = Rc::clone(&context.state);
        let tabs = Tabs::new(&app, context);
        app.set_active_view("mail".into());
        app.global::<ReaderUi>().set_email_viewport_height(500.0);
        app.global::<ReaderUi>()
            .set_email_scroll_document_height(1000.0);
        let message = |id: i32| {
            let mut message = fixture_messages()[0].clone();
            message.id = id;
            message.body_pending = true;
            message
        };
        // The tab is restored before the page with its conversation arrives.
        state.borrow_mut().pending_selection = Some(7);
        let step = || tabs.step_reader_restore();
        tabs.restore_reader(7, Some(70), 1200.0);
        assert!(step(), "waits for the page");
        {
            let mut state = state.borrow_mut();
            state.pending_selection = None;
            state.selected_id = Some(7);
            state.preview_closed = false;
        }
        assert!(step(), "waits for the conversation");
        {
            let mut state = state.borrow_mut();
            state.conversation_owner_id = Some(7);
            state.conversation_messages = vec![message(69), message(70)];
            state.conversation_selected_index = 1;
        }
        assert!(step(), "waits for the body");
        state.borrow_mut().conversation_messages[1].body_pending = false;
        assert!(step(), "waits one more poll for the reader's own reset");
        assert_eq!(app.global::<ReaderUi>().get_email_scroll_y(), 0.0);
        // The message is shorter than the offset for now: scroll to its end
        // and follow it while it grows.
        assert!(step());
        assert_eq!(app.global::<ReaderUi>().get_email_scroll_y(), -500.0);
        app.global::<ReaderUi>()
            .set_email_scroll_document_height(3000.0);
        assert!(!step(), "the offset is reached");
        assert_eq!(app.global::<ReaderUi>().get_email_scroll_y(), -1200.0);

        // The user's own scrolling ends the restore.
        app.global::<ReaderUi>()
            .set_email_scroll_document_height(1000.0);
        app.global::<ReaderUi>().set_email_scroll_y(0.0);
        tabs.restore_reader(7, Some(70), 1200.0);
        assert!(step());
        assert!(step());
        app.global::<ReaderUi>().set_email_scroll_y(-100.0);
        app.global::<ReaderUi>()
            .set_email_scroll_document_height(3000.0);
        assert!(!step());
        assert_eq!(app.global::<ReaderUi>().get_email_scroll_y(), -100.0);

        // So does opening another message of the conversation, or another
        // conversation.
        tabs.restore_reader(7, Some(69), 1200.0);
        assert!(!step());
        tabs.restore_reader(7, Some(70), 1200.0);
        state.borrow_mut().selected_id = Some(8);
        assert!(!step());
        assert_eq!(app.global::<ReaderUi>().get_email_scroll_y(), -100.0);
    }

    /// Loading a message's remote images once lasts while its tab shows
    /// another one, but not once the tab closes, another message opens, the
    /// setting for every message changes or the tabs are saved.
    #[test]
    fn a_tab_keeps_the_images_loaded_in_its_message() {
        let (app, context, _dir, _) = headless();
        let state = Rc::clone(&context.state);
        let runtime = context.runtime.clone();
        let tabs = Tabs::new(&app, context);
        app.set_active_view("mail".into());
        type Change = fn(&mut MailMessage);
        let same: Change = |_| {};
        let changed = Cell::new(same);
        let message = |id: i32| {
            let mut message = MailMessage {
                id,
                folder: "Inbox".into(),
                ..MailMessage::default()
            };
            changed.get()(&mut message);
            message
        };
        // The conversation's messages arrive after its row is selected.
        let load = |shown: usize| {
            {
                let mut state = state.borrow_mut();
                state.messages = vec![message(7), message(8)];
                state.selected_id = Some(7);
                state.preview_closed = false;
                state.pending_selection = None;
            }
            render_current(&app, &state, &runtime).unwrap();
            {
                let mut state = state.borrow_mut();
                state.conversation_owner_id = Some(7);
                state.conversation_messages = vec![message(69), message(70)];
                state.conversation_selected_index = shown;
            }
            render_current(&app, &state, &runtime).unwrap();
        };
        let loaded = |id| state.borrow().kept.open.images_loaded(id);
        // Shows a second tab, then the first one again.
        let switch = || {
            tabs.strip.borrow_mut().tabs[0].place = tabs.live_mail(&app, false).0;
            tabs.restore(1);
            let mut state = state.borrow_mut();
            state.kept.clear();
        };
        tabs.strip
            .borrow_mut()
            .insert(1, Place::default(), MailTitle::default(), None);
        load(0);
        state.borrow_mut().kept.open.load_images(69);

        switch();
        assert_eq!(tabs.live_mail(&app, false).0.images, None, "another tab");
        tabs.restore(0);
        // Left again before its conversation loaded, the tab still knows.
        switch();
        tabs.restore(0);
        load(0);
        assert!(loaded(69) && !loaded(70));

        // Neither a saved nor a closed tab keeps the choice.
        let place = tabs.live_mail(&app, false).0;
        assert!(place.images.is_some());
        let saved = SavedTab::new(&place, &MailTitle::default());
        assert_eq!(saved.into_place().0.images, None);
        {
            let mut strip = tabs.strip.borrow_mut();
            strip.tabs[0].place = place;
            let tab = strip.tabs.remove(0);
            strip.remember(0, &tab);
            assert_eq!(strip.closed.pop().unwrap().place.images, None);
            strip.tabs.insert(0, tab);
        }

        // Another message opens in the conversation instead.
        switch();
        tabs.restore(0);
        load(1);
        assert!(!loaded(69) && !loaded(70));

        state.borrow_mut().kept.open.load_images(70);
        switch();
        state.borrow_mut().kept.allow_remote_images(false);
        tabs.restore(0);
        load(1);
        assert!(!loaded(70), "the setting changed meanwhile");

        // Nor does a message whose sender was blocked meanwhile get them, one
        // moved to Spam, or a later one that was given the id of a deleted one.
        let cases: [(Change, bool); 4] = [
            (same, true),
            (|message| message.sender_blocked = true, false),
            (|message| message.in_spam = true, false),
            (|message| message.date_ms = 1, false),
        ];
        for (index, (change, shown)) in cases.into_iter().enumerate() {
            changed.set(same);
            load(1);
            state.borrow_mut().kept.open.load_images(70);
            switch();
            changed.set(change);
            tabs.restore(0);
            load(1);
            assert_eq!(loaded(70), shown, "case {index}");
        }
    }

    /// A tab on a draft that Drafts opened by itself doesn't name it, as it can
    /// be sent before the tab shows again. Other mail opened there it does.
    #[test]
    fn a_tab_in_drafts_reopens_on_the_draft_there_is_then() {
        let (app, context, _dir, _) = headless();
        let state = Rc::clone(&context.state);
        let tabs = Tabs::new(&app, context);
        let message = |id: i32, label: &str| MailMessage {
            id,
            label: label.into(),
            ..MailMessage::default()
        };
        {
            let mut state = state.borrow_mut();
            state.messages = vec![message(7, "DRAFT")];
            state.selected_id = Some(7);
            state.rendered_id = Some(7);
            state.preview_closed = false;
            state.conversation_owner_id = Some(7);
            state.conversation_messages = vec![
                message(69, "MAIL"),
                message(70, "DRAFT"),
                message(71, "DRAFT"),
                message(72, "MAIL"),
            ];
        }
        let saved = |shown| {
            state.borrow_mut().conversation_selected_index = shown;
            tabs.live_mail(&app, false).0.thread_message
        };
        assert_eq!(
            [0, 1, 2, 3].map(saved),
            [Some(69), Some(70), None, Some(72)]
        );
        state.borrow_mut().messages[0].label = "MAIL".into();
        assert_eq!(saved(2), Some(71));
    }

    /// Another screen, such as Settings, replaces mail in the same tab, and
    /// product changes report mail hidden and shown again. Mail returns to
    /// where its list and reader were, unless it was sent somewhere else
    /// meanwhile.
    #[test]
    fn mail_returns_to_where_it_was_after_another_screen() {
        let (app, context, _dir, _) = headless();
        let state = Rc::clone(&context.state);
        let tabs = Tabs::new(&app, context);
        let ui = app.global::<TabsUi>();
        app.set_active_view("mail".into());
        {
            let mut state = state.borrow_mut();
            state.messages = vec![MailMessage {
                id: 7,
                ..MailMessage::default()
            }];
            state.selected_id = Some(7);
            state.preview_closed = false;
        }
        ui.set_list_offset(640.0);
        app.global::<ReaderUi>().set_email_scroll_y(-300.0);
        let view = || {
            let state = state.borrow();
            format!("{}\n{}\n{}", state.scope, state.query, state.search_filter)
        };

        app.invoke_open_settings();
        tabs.mail_hidden();
        assert_eq!(app.get_active_view(), "settings");
        assert_eq!(app.get_settings_return_view(), "mail");
        // The new mail view starts at the top, as the window resets it.
        app.global::<ReaderUi>().set_email_scroll_y(0.0);
        ui.set_list_offset(0.0);
        // Saved meanwhile, the tab is Settings over where mail was.
        let (place, ..) = tabs.live(&app, false);
        assert_eq!(place.settings.as_deref(), Some("General"));
        assert_eq!(place.conversation(), Some(7));
        assert_eq!(
            place.scroll,
            Scroll {
                list: 640.0,
                reader: 300.0
            }
        );

        app.invoke_close_settings();
        tabs.mail_shown();
        assert_eq!(app.get_active_view(), "mail");
        assert_eq!(ui.get_list_restore(), 640.0);
        assert_eq!(ui.get_list_restore_view(), view());
        let reader = tabs.reader_restore.get().expect("the reader scrolls back");
        assert_eq!((reader.conversation, reader.offset), (7, 300.0));

        // A notification opened another conversation while mail was hidden:
        // mail shows that one from the top.
        ui.set_list_offset(640.0);
        app.invoke_open_settings();
        tabs.mail_hidden();
        assert_eq!(
            ui.get_list_restore(),
            -1.0,
            "the pending restore is dropped"
        );
        assert!(tabs.reader_restore.get().is_none());
        state.borrow_mut().selected_id = Some(8);
        app.set_active_view("mail".into());
        tabs.mail_shown();
        assert_eq!(ui.get_list_restore(), -1.0);
        assert!(tabs.reader_restore.get().is_none());
    }

    /// A hidden window lets go of the mail view and comes back to it, although
    /// mail stays the view that is chosen.
    #[test]
    fn a_hidden_window_comes_back_to_where_mail_was() {
        let (app, context, _dir, _) = headless();
        let state = Rc::clone(&context.state);
        let tabs = Tabs::new(&app, context);
        let ui = app.global::<TabsUi>();
        app.set_active_view("mail".into());
        {
            let mut state = state.borrow_mut();
            state.selected_id = Some(7);
            state.preview_closed = false;
        }
        ui.set_list_offset(640.0);
        app.global::<ReaderUi>().set_email_scroll_y(-300.0);
        // A tab that was just shown had mail on it already.
        *tabs.restored_view.borrow_mut() = Some("mail".into());

        app.invoke_release_view();
        tabs.mail_released();
        app.global::<ReaderUi>().set_email_scroll_y(0.0);
        ui.set_list_offset(0.0);
        let scroll = Scroll {
            list: 640.0,
            reader: 300.0,
        };
        // What is saved while the window is hidden, as when the app ends.
        let (place, ..) = tabs.live(&app, false);
        assert_eq!((place.conversation(), place.scroll), (Some(7), scroll));

        app.invoke_restore_view();
        tabs.mail_shown();
        assert_eq!(ui.get_list_restore(), 640.0);
        let reader = tabs.reader_restore.get().expect("the reader scrolls back");
        assert_eq!((reader.conversation, reader.offset), (7, 300.0));

        // The open message went while the window was hidden, and the next one
        // is open: the list stays, and that message starts at its top.
        ui.set_list_offset(640.0);
        app.invoke_release_view();
        tabs.mail_released();
        assert_eq!(ui.get_list_restore(), -1.0);
        ui.set_list_offset(0.0);
        {
            let mut state = state.borrow_mut();
            state.messages = vec![MailMessage {
                id: 8,
                ..MailMessage::default()
            }];
            state.selected_id = Some(8);
        }
        app.invoke_restore_view();
        tabs.mail_shown();
        assert_eq!(ui.get_list_restore(), 640.0);
        assert!(tabs.reader_restore.get().is_none());

        // The list goes on at the row it showed, whatever comes and goes above
        // it meanwhile.
        let entries = Rc::clone(&state.borrow().mail_list_entries);
        entries.set_vec(vec![MailListEntry::default(); 20]);
        let change = |change: &dyn Fn()| {
            ui.set_list_content_height(100.0 * entries.row_count() as f32);
            ui.set_list_restore(-1.0);
            ui.set_list_offset(640.0);
            app.invoke_release_view();
            tabs.mail_released();
            change();
            app.invoke_restore_view();
            tabs.mail_shown();
            ui.get_list_restore()
        };
        let row = MailListEntry::default;
        assert_eq!(change(&|| drop(entries.remove(0))), 540.0);
        assert_eq!(change(&|| entries.insert(0, row())), 740.0);
        assert_eq!(change(&|| entries.insert(6, row())), 640.0);
        assert_eq!(change(&|| drop(entries.remove(7))), 640.0);
        // A reply takes a conversation from below to the top.
        let email = |id| MailListEntry {
            email: crate::EmailRow {
                id,
                ..Default::default()
            },
            ..Default::default()
        };
        entries.set_vec((0..20).map(email).collect::<Vec<_>>());
        let replied = || {
            let mut rows: Vec<_> = (0..20).map(email).collect();
            rows[..=9].rotate_right(1);
            let key = |row: &MailListEntry| row.email.id;
            crate::reconcile_model_rows_by(&entries, rows, key, PartialEq::eq);
        };
        assert_eq!(change(&replied), 740.0);
        // At its top it shows what is new.
        ui.set_list_restore(-1.0);
        ui.set_list_offset(0.0);
        app.invoke_release_view();
        tabs.mail_released();
        entries.insert(0, row());
        app.invoke_restore_view();
        tabs.mail_shown();
        assert_eq!(ui.get_list_restore(), 0.0);
    }

    /// A tab shown with Settings open goes back to its own mail place when
    /// Settings closes, not to where the tab shown before it had mail.
    #[test]
    fn a_settings_tab_goes_back_to_its_own_mail_place() {
        let (app, context, _dir, _) = headless();
        let tabs = Tabs::new(&app, context);
        let ui = app.global::<TabsUi>();
        app.set_active_view("mail".into());
        ui.set_list_offset(300.0);
        let search = Place {
            location: Location::Mail {
                scope: Scope::UNIFIED_INBOX,
                query: "invoice".into(),
                filter: default_filter(),
                conversation: None,
            },
            settings: Some("Data".into()),
            scroll: Scroll {
                list: 900.0,
                reader: 0.0,
            },
            ..Place::default()
        };
        tabs.strip
            .borrow_mut()
            .open(search, MailTitle::Text("Search".into()), None);

        tabs.activate(1);
        assert_eq!(app.get_active_view(), "settings");
        assert_eq!(app.get_settings_tab(), "Data");
        assert_eq!(app.get_settings_return_view(), "mail");
        assert_eq!(tabs.context.state.borrow().query, "invoice");
        // Mail stays hidden: nothing scrolls yet, and mail being hidden is
        // the tab's own doing.
        assert_eq!(ui.get_list_restore(), -1.0);
        tabs.mail_hidden();

        app.invoke_close_settings();
        tabs.mail_shown();
        assert_eq!(ui.get_list_restore(), 900.0);
        assert!(ui.get_list_restore_view().contains("invoice"));

        // The first tab returns to its own position.
        tabs.activate(0);
        assert_eq!(app.get_active_view(), "mail");
        assert_eq!(ui.get_list_restore(), 300.0);
        assert_eq!(tabs.context.state.borrow().query, "");
    }

    /// The window opens on the saved tab's screen without waiting for the
    /// store, so it never shows mail first and then switches.
    #[test]
    fn the_window_opens_on_the_saved_tabs_settings_page() {
        let (app, context, _dir, _) = headless();
        let search = Place {
            location: Location::Mail {
                scope: Scope::UNIFIED_INBOX,
                query: "invoice".into(),
                filter: default_filter(),
                conversation: None,
            },
            settings: Some("Data".into()),
            scroll: Scroll {
                list: 900.0,
                reader: 0.0,
            },
            ..Place::default()
        };
        write_file(
            &context.path,
            &SavedTabs {
                tabs: vec![SavedTab::new(&search, &MailTitle::Text("Search".into()))],
                active: 0,
            },
        )
        .unwrap();

        let tabs = Tabs::new(&app, context);
        assert_eq!(app.get_active_view(), "settings");
        assert_eq!(app.get_settings_tab(), "Data");
        assert_eq!(app.get_settings_return_view(), "mail");
        // Mail being hidden is the tab's own doing: the mail shown so far is
        // not where the tab goes back to.
        tabs.mail_hidden();
        assert!(tabs.mail_return.borrow().is_none());
        assert_eq!(tabs.context.state.borrow().query, "");

        // The store is open: the tab's place follows, behind Settings.
        tabs.restored.set(true);
        tabs.restore(0);
        assert_eq!(app.get_active_view(), "settings");
        assert_eq!(app.get_settings_tab(), "Data");
        assert_eq!(tabs.context.state.borrow().query, "invoice");
        let ui = app.global::<TabsUi>();
        assert_eq!(ui.get_list_restore(), -1.0);

        app.invoke_close_settings();
        tabs.mail_shown();
        assert_eq!(ui.get_list_restore(), 900.0);
        assert!(ui.get_list_restore_view().contains("invoice"));
    }

    /// A mail tab and a calendar tab, saved with one of them active.
    fn mail_and_calendar_tabs(active: usize) -> (SavedTabs, NaiveDate) {
        let date = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap();
        let calendar = Place {
            location: Location::Calendar {
                date,
                mode: "month".into(),
            },
            ..Place::default()
        };
        let tabs = SavedTabs {
            tabs: vec![
                SavedTab::default(),
                SavedTab::new(&calendar, &MailTitle::default()),
            ],
            active,
        };
        (tabs, date)
    }

    /// A calendar tab opens on the calendar, set to the month the store is
    /// asked for.
    #[test]
    fn the_window_opens_on_the_saved_tabs_month() {
        let (app, context, _dir, _) = headless();
        let (saved, date) = mail_and_calendar_tabs(1);
        write_file(&context.path, &saved).unwrap();

        let tabs = Tabs::new(&app, context);
        assert_eq!(app.get_active_view(), "calendar");
        let shown = tabs.context.calendar.borrow();
        assert_eq!(shown.selected_date, date);
        assert_eq!(shown.visible_month, first_of_month(date));
        assert_eq!(shown.view_mode, "month");
    }

    /// A view saved by a version that had others opens the week.
    #[test]
    fn a_saved_view_this_version_does_not_know_opens_the_week() {
        let (app, context, _dir, _) = headless();
        let (mut saved, date) = mail_and_calendar_tabs(1);
        let place = Place {
            location: Location::Calendar {
                date,
                mode: "year".into(),
            },
            ..Place::default()
        };
        saved.tabs[1] = SavedTab::new(&place, &MailTitle::default());
        write_file(&context.path, &saved).unwrap();

        let tabs = Tabs::new(&app, context);
        let shown = tabs.context.calendar.borrow();
        assert_eq!(shown.view_mode, "week");
        assert_eq!(shown.selected_date, date);
    }

    #[test]
    fn a_saved_mail_tab_leaves_the_window_on_mail() {
        let (app, context, _dir, _) = headless();
        let (saved, _) = mail_and_calendar_tabs(0);
        write_file(&context.path, &saved).unwrap();

        let tabs = Tabs::new(&app, context);
        assert_eq!(app.get_active_view(), "mail");
        assert!(tabs.restored_view.borrow().is_none());
        // The calendar of the other tab is left alone.
        let calendar = tabs.context.calendar.borrow();
        assert_eq!(
            calendar.selected_date,
            NaiveDate::from_ymd_opt(2026, 10, 10).unwrap()
        );
    }

    /// The window opened with a tab at `location` saved as the active one and
    /// `settings` showing instead of it: what it shows before the store is
    /// open, and that the tab's place changes nothing of it afterwards.
    fn opens_on_saved_screen(location: Location, settings: Option<&str>) {
        let (app, context, _dir, _) = headless();
        let screen = location.workspace();
        let place = Place {
            location,
            settings: settings.map(str::to_owned),
            ..Place::default()
        };
        write_file(
            &context.path,
            &SavedTabs {
                tabs: vec![
                    SavedTab::default(),
                    SavedTab::new(&place, &MailTitle::default()),
                ],
                active: 1,
            },
        )
        .unwrap();

        let tabs = Tabs::new(&app, context);
        let shown = if settings.is_some() {
            "settings"
        } else {
            screen
        };
        assert_eq!(app.get_active_view(), shown);
        if let Some(page) = settings {
            assert_eq!(app.get_settings_tab(), page);
            assert_eq!(app.get_settings_return_view(), screen);
        }
        // Mail being hidden is the tab's own doing, so nothing of the mail
        // shown so far is kept to go back to.
        tabs.mail_hidden();
        assert!(tabs.mail_return.borrow().is_none());

        tabs.restored.set(true);
        tabs.restore(1);
        assert_eq!(app.get_active_view(), shown);
        if settings.is_some() {
            app.invoke_close_settings();
            assert_eq!(app.get_active_view(), screen);
        }
    }

    #[test]
    fn the_window_opens_on_a_saved_contacts_tab() {
        opens_on_saved_screen(Location::Contacts, None);
    }

    #[test]
    fn the_window_opens_on_a_saved_files_tab() {
        opens_on_saved_screen(Location::Files, None);
    }

    /// A Settings page kept over another screen than mail goes back to that
    /// screen.
    #[test]
    fn the_window_opens_on_a_settings_page_saved_over_files() {
        opens_on_saved_screen(Location::Files, Some("Accounts"));
    }

    /// A folder of `account_id` in the sidebar's mailbox list.
    fn folder(account_id: i64, folder_id: i64) -> MailboxEntry {
        MailboxEntry {
            account_id,
            folder_id,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: false,
            is_selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            can_hide: false,
            label: "Folder".into(),
            scope: Some(Scope::Folder(folder_id)),
            context: String::new(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 0,
            mail_rights: Default::default(),
        }
    }

    #[test]
    fn gone_mailboxes_reopen_at_the_inbox() {
        let (_app, context, _dir, _) = headless();
        let mut state = context.state.borrow_mut();
        assert_eq!(
            available_scope(Scope::UNIFIED_INBOX, &state),
            Some(Scope::UNIFIED_INBOX)
        );
        assert_eq!(available_scope(Scope::Folder(7), &state), None);
        state.mailboxes.push(folder(1, 7));
        assert_eq!(
            available_scope(Scope::Folder(7), &state),
            Some(Scope::Folder(7))
        );
        let account = Scope::Account {
            account_id: 4,
            mailbox: StandardMailbox::Inbox,
        };
        assert_eq!(available_scope(account, &state), None);
    }

    fn account(id: i64) -> Account {
        Account {
            id,
            email: format!("person{id}@example.com"),
            display_name: None,
            name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: flectar_mail_core::models::AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            sync_state: "idle".into(),
            sync_error: None,
            sync_retry_at: None,
            can_create_top_level_mailbox: true,
            server_keeps_mail_days: None,
            caught_up_at: None,
            shared: false,
            read_only: false,
        }
    }

    #[test]
    fn mailboxes_of_accounts_outside_the_profile_give_way_to_its_own() {
        let (_app, context, _dir, _) = headless();
        let mut state = context.state.borrow_mut();
        state.connected_accounts = vec![account(1), account(2), account(3)];
        state.mailboxes = vec![folder(1, 7), folder(2, 8)];
        state.profile_accounts = Some(vec![2, 3]);
        let sent = |account_id| Scope::Account {
            account_id,
            mailbox: StandardMailbox::Sent,
        };

        // Saved tabs reopen only the profile's mailboxes.
        assert_eq!(available_scope(Scope::Folder(7), &state), None);
        assert_eq!(
            available_scope(Scope::Folder(8), &state),
            Some(Scope::Folder(8))
        );
        assert_eq!(available_scope(sent(1), &state), None);
        assert_eq!(available_scope(sent(2), &state), Some(sent(2)));
        assert_eq!(
            available_scope(Scope::UNIFIED_INBOX, &state),
            Some(Scope::UNIFIED_INBOX)
        );

        // The selection moves to the profile's same mailbox.
        state.set_scope(sent(1));
        assert_eq!(state.scope, Scope::Unified(StandardMailbox::Sent));
        state.set_scope(Scope::Folder(7));
        assert_eq!(state.scope, Scope::UNIFIED_INBOX);
        state.set_scope(Scope::Folder(8));
        assert_eq!(state.scope, Scope::Folder(8));
        // With one account shown, the unified mailboxes are that account's.
        state.profile_accounts = Some(vec![3]);
        state.set_scope(sent(1));
        assert_eq!(state.scope, sent(3));
        assert!(state.shows_account(3) && !state.shows_account(2));

        state.profile_accounts = None;
        state.set_scope(sent(1));
        assert_eq!(state.scope, sent(1));
        assert_eq!(state.mail_accounts().len(), 3);
    }

    #[test]
    fn a_tab_on_a_gone_folder_reopens_at_the_top_of_the_inbox() {
        let (app, context, _dir, _) = headless();
        let tabs = Tabs::new(&app, context);
        tabs.strip.borrow_mut().open(
            Place {
                scroll: Scroll {
                    list: 2400.0,
                    reader: 0.0,
                },
                ..mail(Scope::Folder(7))
            },
            MailTitle::Text("Gone".into()),
            None,
        );
        tabs.activate(1);
        assert_eq!(tabs.context.state.borrow().scope, Scope::UNIFIED_INBOX);
        assert_eq!(app.global::<TabsUi>().get_list_restore(), 0.0);
    }

    /// The cursor in one tab's list could be out of view in another's, so the
    /// list starts without one in a tab of the same mailbox too.
    #[test]
    fn a_tab_of_the_same_mailbox_has_a_list_of_its_own() {
        let (app, context, _dir, _) = headless();
        let tabs = Tabs::new(&app, context);
        let place = Place {
            scroll: Scroll {
                list: 900.0,
                reader: 0.0,
            },
            ..mail(Scope::UNIFIED_INBOX)
        };
        let title = MailTitle::Text("Inbox".into());
        tabs.strip.borrow_mut().open(place, title, None);
        let ui = app.global::<TabsUi>();
        let lists = ui.get_list_replaced();
        tabs.activate(1);
        assert_eq!(ui.get_list_replaced(), lists + 1);
        assert_eq!(ui.get_list_restore(), 900.0);
    }

    /// The list a tab was still loading is dropped as another tab shows, thus
    /// that one's rows take clicks.
    #[test]
    fn a_tab_that_shows_does_not_wait_for_the_list_of_the_one_before() {
        let (app, context, _dir, _) = headless();
        let tabs = Tabs::new(&app, context);
        let title = MailTitle::Text("Archive".into());
        let place = mail(Scope::Folder(7));
        tabs.strip.borrow_mut().open(place, title, None);
        app.set_mail_page_loading(true);
        tabs.activate(1);
        assert!(!app.get_mail_page_loading());
    }

    /// A tab shows with its list and its message at once. The message of the
    /// tab before doesn't stay until the next frame.
    #[test]
    fn a_tab_shows_with_its_message() {
        let (app, context, _dir, _) = headless();
        crate::next_frame::report_redraws();
        // As in a wide window, where the message is beside the list.
        app.global::<TabsUi>().set_compact(false);
        let messages = mail::fixture_messages();
        let (first, second) = (messages[0].id, messages[1].id);
        context.state.borrow_mut().messages = messages;
        let (weak, state) = (app.as_weak(), Rc::clone(&context.state));
        let runtime = context.runtime.clone();
        app.on_select_email(move |id| {
            select_message(&weak.unwrap(), &state, &runtime, id).unwrap();
        });
        let tabs = Tabs::new(&app, context);
        for id in [first, second] {
            tabs.open_conversation(id, true);
            assert_eq!(app.global::<EmailReader>().get_message_id(), id);
        }
    }

    /// A window with one account, its tabs registered and shown, and a way
    /// to draw it, which also runs the window's change handlers.
    fn shown_window(width: u32, height: u32) -> (AppWindow, Rc<RefCell<InboxState>>, impl Fn()) {
        let (app, context, dir, window) = headless();
        window.set_size(slint::PhysicalSize::new(width, height));
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            ..Default::default()
        }])));
        let state = Rc::clone(&context.state);
        register(&app, context);
        app.global::<TabsUi>().invoke_restore_active();
        let draw = move || {
            let _dir = &dir;
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| {
                let mut buffer = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
                renderer.render(&mut buffer, width as usize);
            });
        };
        draw();
        (app, state, draw)
    }

    fn click(app: &AppWindow, x: f32, y: f32) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        app.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        app.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        app.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    #[test]
    fn tabs_turned_off_are_hidden_and_kept() {
        let (app, _state, draw) = shown_window(1320, 800);
        let ui = app.global::<TabsUi>();
        ui.invoke_create();
        draw();
        assert!(ui.get_enabled());

        app.set_show_tabs(false);
        draw();
        assert!(!ui.get_enabled());
        ui.invoke_command("new".into());
        assert_eq!(ui.get_rows().row_count(), 2, "tab shortcuts do nothing");

        app.set_show_tabs(true);
        draw();
        assert!(ui.get_enabled());
        assert_eq!(ui.get_rows().row_count(), 2, "the tabs come back");
    }

    /// Compact layouts have a tab switcher in the toolbar; its overview shows
    /// a card per tab, and a tab with a conversation opens on the reader.
    #[test]
    fn compact_layouts_switch_tabs_from_the_overview() {
        let (app, state, draw) = shown_window(390, 844);
        let ui = app.global::<TabsUi>();
        assert!(ui.get_enabled() && ui.get_compact());
        state.borrow_mut().messages = mail::fixture_messages();
        let first = state.borrow().messages[0].id;
        ui.invoke_open_conversation(first, false);
        assert_eq!(ui.get_rows().row_count(), 2);
        draw();

        // The switcher ends the mail toolbar, inside its 10px inset.
        click(&app, 390.0 - 10.0 - 20.0, 30.0);
        draw();
        assert!(ui.get_overview_open());

        // Two cards a row below the overview's toolbar; the second is the
        // conversation opened in the background.
        let shown = ui.get_shown();
        click(&app, 290.0, 160.0);
        draw();
        assert!(
            !ui.get_overview_open(),
            "choosing a card closes the overview"
        );
        assert!(ui.get_rows().row_data(1).unwrap().active);
        assert_eq!(ui.get_shown(), shown + 1);
        assert!(ui.get_shown_conversation());

        app.set_show_tabs(false);
        ui.set_overview_open(true);
        draw();
        assert!(!ui.get_overview_open(), "the overview closes with the tabs");
    }

    #[test]
    fn checked_conversations_open_in_background_tabs_in_list_order() {
        let (app, state, _draw) = shown_window(390, 844);
        let ui = app.global::<TabsUi>();
        {
            let mut state = state.borrow_mut();
            state.messages = mail::fixture_messages().into_iter().take(3).collect();
            let ids = state.messages.iter().map(|row| row.id).collect::<Vec<_>>();
            state.checked_ids.extend([ids[2], ids[0]]);
        }
        ui.invoke_open_checked();
        let rows = ui.get_rows();
        let titles = rows
            .iter()
            .map(|row| row.title.to_string())
            .collect::<Vec<_>>();
        let subject = |index: usize| state.borrow().messages[index].subject.clone();
        assert_eq!(titles, ["".to_owned(), subject(0), subject(2)]);
        assert!(
            rows.row_data(0).unwrap().active,
            "the tabs open in the background"
        );
        assert!(
            state.borrow().checked_ids.is_empty(),
            "the selection is cleared"
        );
    }

    /// A middle click on a message of a conversation opened in the list opens a
    /// tab at that message, and only that one counts as opened there.
    #[test]
    fn a_message_opened_in_the_list_opens_in_a_tab_of_its_own() {
        use crate::opened_threads::{OpenedThreads, row_id};
        let (app, context, _dir, _) = headless();
        let state = Rc::clone(&context.state);
        let tabs = Tabs::new(&app, context);
        let list = || {
            let mut state = state.borrow_mut();
            let mut row = mail::fixture_messages().remove(0);
            row.id = 7;
            row.message_count = 2;
            let message = |id| MailMessage {
                id: row_id(id),
                message_id: Some(i64::from(id)),
                ..MailMessage::default()
            };
            state.opened_threads = OpenedThreads::with(7, vec![message(69), message(70)]);
            state.opened_threads.marked = Some((7, 70));
            state.messages = vec![row];
        };
        let opened = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&opened);
        app.on_select_email(move |id| log.borrow_mut().push(id));
        for (row, message, selected) in [(row_id(69), Some(69), row_id(69)), (7, None, 7)] {
            // Without a store of mail a tab that is left keeps no rows.
            list();
            tabs.open_conversation(row, false);
            {
                let strip = tabs.strip.borrow();
                let tab = &strip.tabs[1];
                assert_eq!(tab.place.thread_message, message);
                let Location::Mail { conversation, .. } = tab.place.location else {
                    panic!("no mail");
                };
                assert_eq!(conversation, Some(7));
            }
            tabs.activate(1);
            assert_eq!(opened.take(), [selected]);
            tabs.activate(0);
            let first = tabs.strip.borrow().tabs[1].id;
            tabs.close(first);
        }
    }

    /// Ids of open conversations and of single messages are different ids:
    /// after mail is grouped differently, no tab may reopen one by the other.
    #[test]
    fn regrouping_mail_forgets_what_tabs_had_open_and_saves_at_once() {
        let (app, context, _dir, _) = headless();
        let path = context.path.clone();
        let tabs = Tabs::new(&app, context);
        tabs.strip.borrow_mut().open(
            Place {
                location: Location::Mail {
                    scope: Scope::UNIFIED_INBOX,
                    query: "plans".into(),
                    filter: default_filter(),
                    conversation: Some(42),
                },
                thread_message: Some(420),
                account: Some(1),
                scroll: Scroll {
                    list: 300.0,
                    reader: 80.0,
                },
                unseen: true,
                ..Place::default()
            },
            MailTitle::Text("Plans".into()),
            None,
        );

        tabs.regroup();

        let strip = tabs.strip.borrow();
        let place = &strip.tabs[1].place;
        assert_eq!(place.conversation(), None);
        assert_eq!(place.thread_message, None);
        assert_eq!(place.account, None);
        assert_eq!(place.scroll, Scroll::default());
        assert!(!place.unseen);
        assert_eq!(strip.tabs[1].title, MailTitle::default());
        assert!(
            matches!(&place.location, Location::Mail { query, .. } if query == "plans"),
            "the tab keeps its search"
        );
        let saved = read_file(&path).expect("written at once");
        assert!(saved.tabs.iter().all(|tab| !matches!(
            tab.location,
            Location::Mail {
                conversation: Some(_),
                ..
            }
        )));
    }

    #[test]
    fn a_removed_account_leaves_no_subject_in_the_tabs() {
        let (app, context, _dir, _) = headless();
        let state = Rc::clone(&context.state);
        state.borrow_mut().mailboxes.push(folder(4, 7));
        let tabs = Tabs::new(&app, context);
        let conversation = |scope, id, account| Place {
            location: Location::Mail {
                scope,
                query: String::new(),
                filter: default_filter(),
                conversation: Some(id),
            },
            account: Some(account),
            ..Place::default()
        };
        {
            let mut strip = tabs.strip.borrow_mut();
            strip.open(
                conversation(Scope::Folder(7), 1, 4),
                MailTitle::Text("Folder mail".into()),
                None,
            );
            strip.open(
                conversation(Scope::UNIFIED_INBOX, 2, 4),
                MailTitle::Text("Removed".into()),
                None,
            );
            strip.open(
                conversation(Scope::UNIFIED_INBOX, 3, 5),
                MailTitle::Text("Kept".into()),
                None,
            );
        }
        tabs.account_removed(4);
        let strip = tabs.strip.borrow();
        let titles = strip
            .tabs
            .iter()
            .map(|tab| tab.title.clone())
            .collect::<Vec<_>>();
        let kept = MailTitle::Text("Kept".into());
        assert_eq!(
            titles,
            [
                MailTitle::default(),
                kept,
                MailTitle::default(),
                MailTitle::default()
            ]
        );
        // A tab on the account's folder starts over at the inbox; one on its
        // conversation keeps its mailbox.
        assert_eq!(strip.tabs[3].place, Place::default());
        assert_eq!(strip.tabs[2].place.conversation(), None);
        assert_eq!(strip.tabs[1].place.conversation(), Some(3));
    }

    #[cfg(desktop)]
    #[test]
    fn shortcuts_follow_browser_conventions() {
        use slint::winit_030::winit::keyboard::{Key, ModifiersState, NamedKey};
        let _list = crate::shortcuts::use_listed_defaults();
        let primary = if cfg!(target_os = "macos") {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        };
        let character = |text: &str| Key::Character(text.into());
        assert_eq!(shortcut(&character("t"), primary), Some(Command::New));
        assert_eq!(
            shortcut(&character("T"), primary | ModifiersState::SHIFT),
            Some(Command::Reopen)
        );
        assert_eq!(shortcut(&character("W"), primary), Some(Command::Close));
        assert_eq!(shortcut(&character("1"), primary), Some(Command::Select(0)));
        assert_eq!(shortcut(&character("9"), primary), Some(Command::Last));
        assert_eq!(shortcut(&character("t"), ModifiersState::empty()), None);
        assert_eq!(
            shortcut(&Key::Named(NamedKey::Tab), ModifiersState::CONTROL),
            Some(Command::Next)
        );
        assert_eq!(
            shortcut(
                &Key::Named(NamedKey::Tab),
                ModifiersState::CONTROL | ModifiersState::SHIFT
            ),
            Some(Command::Previous)
        );
        assert_eq!(
            shortcut(&Key::Named(NamedKey::PageDown), ModifiersState::CONTROL),
            Some(Command::Next)
        );
        assert_eq!(
            shortcut(&Key::Named(NamedKey::Tab), ModifiersState::empty()),
            None
        );
    }

    // While the shortcut editor in Settings waits for a key it gets every
    // key, the ones Rust handles too, so Control+T or Control+Q can be given
    // to an action rather than opening a tab or quitting.
    #[cfg(desktop)]
    #[test]
    fn keys_go_to_the_shortcut_editor_while_it_waits() {
        use slint::winit_030::winit::keyboard::{Key, ModifiersState};
        let _list = crate::shortcuts::use_listed_defaults();
        let primary = if cfg!(target_os = "macos") {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        };
        let t = Key::Character("t".into());
        #[cfg(linux_desktop)]
        let quits = || crate::window_chrome::is_quit(&Key::Character("q".into()), primary);
        crate::shortcuts::set_recording(true);
        assert_eq!(shortcut(&t, primary), None);
        assert_eq!(shortcut(&Key::Character("1".into()), primary), None);
        #[cfg(linux_desktop)]
        assert!(!quits());
        crate::shortcuts::set_recording(false);
        assert_eq!(shortcut(&t, primary), Some(Command::New));
        #[cfg(linux_desktop)]
        assert!(quits());
    }

    // Settings lists these keys from ui/shortcuts.slint, and Rust handles
    // them before Slint sees them: the tab keys here, and the quit key in
    // src/window_chrome.rs. Every listed key must work.
    #[cfg(desktop)]
    #[test]
    fn listed_shortcuts_are_the_handled_ones() {
        use crate::shortcuts::{listed, use_listed_defaults};
        use slint::ComponentHandle;
        use slint::winit_030::winit::keyboard::{Key, ModifiersState, NamedKey};

        let list = use_listed_defaults();
        let listed = list.global::<listed::Shortcuts>();
        // Slint calls Command `Control` and Control `Meta` on macOS.
        let (control, meta) = if cfg!(target_os = "macos") {
            (ModifiersState::SUPER, ModifiersState::CONTROL)
        } else {
            (ModifiersState::CONTROL, ModifiersState::SUPER)
        };
        let chord = |keys: &slint::Keys| {
            let mut modifiers = ModifiersState::empty();
            let mut key = None;
            for part in keys.to_parts() {
                match part {
                    "Control" => modifiers |= control,
                    "Meta" => modifiers |= meta,
                    "Shift" => modifiers |= ModifiersState::SHIFT,
                    "Alt" => modifiers |= ModifiersState::ALT,
                    "Shift?" | "Alt?" => {}
                    "\t" => key = Some(Key::Named(NamedKey::Tab)),
                    "\u{F72C}" => key = Some(Key::Named(NamedKey::PageUp)),
                    "\u{F72D}" => key = Some(Key::Named(NamedKey::PageDown)),
                    text => key = Some(Key::Character(text.into())),
                }
            }
            (key.unwrap(), modifiers)
        };
        let handled = |keys: &slint::Keys| {
            let (key, modifiers) = chord(keys);
            shortcut(&key, modifiers)
        };
        let every = |keys: slint::ModelRc<listed::Shortcut>| -> Vec<slint::Keys> {
            keys.iter().map(|shortcut| shortcut.keys).collect()
        };
        for (keys, command) in [
            (every(listed.get_new_tab()), Command::New),
            (every(listed.get_close_tab()), Command::Close),
            (every(listed.get_reopen_tab()), Command::Reopen),
            (every(listed.get_next_tab()), Command::Next),
            (every(listed.get_previous_tab()), Command::Previous),
        ] {
            assert!(!keys.is_empty());
            for key in &keys {
                assert_eq!(handled(key), Some(command), "{key:?}");
            }
        }
        assert_eq!(handled(&listed.get_first_tab()), Some(Command::Select(0)));
        assert_eq!(handled(&listed.get_eighth_tab()), Some(Command::Select(7)));
        assert_eq!(handled(&listed.get_last_tab()), Some(Command::Last));
        #[cfg(linux_desktop)]
        for key in every(listed.get_quit()) {
            let (key, modifiers) = chord(&key);
            assert!(crate::window_chrome::is_quit(&key, modifiers));
        }
    }
}
