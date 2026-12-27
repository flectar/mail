//! Background startup snapshot and coalesced core-event ingestion.

use crate::{
    AccountPresentationSettings, AccountRow, AppTheme, AppWindow, InboxState, InvitationSettings,
    MessageColors, PAGE_SIZE, SwipeSettings, SyncUi, ThemeDraft, Updates,
    account_controller::apply_connected_account_rows,
    avatar_initials,
    calendar::{
        LocalCalendarAccount, LocalCalendarEvent, LocalCalendarSource, calendar_accounts,
        calendar_sources, load_shown_events,
    },
    list_columns,
    mail::{self, CoreMailSource, MailCursor, MailMessage, MailboxEntry},
    mail_scope::Scope,
    mail_view_model::{refresh_list_metadata, refresh_rows_only},
    startup_metrics::StartupMetrics,
    theme::CustomPalette,
    ui_dispatch::UiWake,
};
use flectar_mail_core::tasks::SpawnTask as _;
use flectar_mail_core::{
    config::Paths,
    db::StoreKind,
    events::{CoreEvent, TransferReport},
    models::{
        Account, AccountConfig, Archivable, CalendarConnection, CardDavConnection, Favorite,
        InTrash, JmapContacts, Label, ListOrder, MailGrouping, MailRights, MessageCursor,
        RowRights, Settings, ThreadCursor, normalized_workspace_list_pane_width,
        normalized_workspace_sidebar_width,
    },
};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hasher as _},
    io::Read as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

// Version 4 keys account mailboxes by id instead of display name. Version 5
// stores the provider and mail protocol names of the current account model.
// Version 6 keeps message dates as timestamps instead of English text.
// Version 7 records whether the rows are conversations or single messages.
// Version 8 stores mailbox badges as numbers.
// Version 9 drops the sender badges that the store has cleared.
const WARM_START_FORMAT_VERSION: u32 = 9;
const MAX_WARM_START_BYTES: u64 = 2 * 1024 * 1024;
const MAX_WARM_START_ACCOUNTS: usize = 64;
const MAX_WARM_START_MESSAGES: usize = 25;
const MAX_WARM_START_MAILBOXES: usize = 512;
const MAX_WARM_START_LABELS: usize = 512;
/// Each account's built-in mailboxes that hold mail.
const MAX_WARM_START_NON_EMPTY: usize =
    MAX_WARM_START_ACCOUNTS * flectar_mail_core::models::SidebarView::ALL.len();

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WarmStartMessage {
    pub(crate) id: i32,
    pub(crate) thread_id: Option<i64>,
    #[serde(default)]
    pub(crate) message_id: Option<i64>,
    #[serde(default = "missing_folder_id")]
    pub(crate) account_id: i64,
    pub(crate) account: String,
    pub(crate) folder: String,
    pub(crate) sender: String,
    #[serde(default)]
    pub(crate) to_others: bool,
    pub(crate) address: String,
    pub(crate) domain: String,
    pub(crate) initials: String,
    pub(crate) subject: String,
    pub(crate) preview: String,
    pub(crate) date_ms: i64,
    pub(crate) label: String,
    pub(crate) unread: bool,
    pub(crate) starred: bool,
    pub(crate) has_attachments: bool,
    #[serde(default = "single_message")]
    pub(crate) message_count: i64,
    #[serde(default)]
    pub(crate) has_replied: bool,
    #[serde(default)]
    pub(crate) high_importance: bool,
    #[serde(default)]
    pub(crate) labels: Vec<i64>,
    pub(crate) sender_verification: String,
    #[serde(default)]
    pub(crate) account_uses_labels: bool,
    #[serde(default)]
    pub(crate) rights: RowRights,
    #[serde(default)]
    pub(crate) in_trash: InTrash,
    #[serde(default)]
    pub(crate) from_trash: bool,
    #[serde(default)]
    pub(crate) in_drafts: bool,
    #[serde(default)]
    pub(crate) archivable: Archivable,
    #[serde(default)]
    pub(crate) archive_list: mail::ArchiveList,
    #[serde(default)]
    pub(crate) in_scheduled: bool,
    // Verification codes come from message bodies, which stay out of this
    // file as recipients do, and file chips act on attachment ids that a
    // stored body can replace; the list shows them once the mail store
    // answers.
}

impl From<&mail::MailMessage> for WarmStartMessage {
    fn from(message: &mail::MailMessage) -> Self {
        Self {
            id: message.id,
            thread_id: message.thread_id,
            message_id: message.message_id,
            account_id: message.account_id,
            account: message.account.clone(),
            folder: message.folder.clone(),
            sender: message.sender.clone(),
            to_others: message.to_others,
            address: message.address.clone(),
            domain: message.domain.clone(),
            initials: message.initials.clone(),
            subject: message.subject.clone(),
            preview: message.preview.clone(),
            date_ms: message.date_ms,
            label: message.label.clone(),
            unread: message.unread,
            starred: message.starred,
            has_attachments: message.has_attachments,
            message_count: message.message_count,
            has_replied: message.has_replied,
            high_importance: message.high_importance,
            labels: message.labels.clone(),
            sender_verification: message.sender_verification.clone(),
            account_uses_labels: message.account_uses_labels,
            rights: message.rights,
            in_trash: message.in_trash,
            from_trash: message.from_trash,
            in_drafts: message.in_drafts,
            archivable: message.archivable,
            archive_list: message.archive_list,
            in_scheduled: message.in_scheduled,
        }
    }
}

impl From<WarmStartMessage> for mail::MailMessage {
    fn from(message: WarmStartMessage) -> Self {
        Self::from(mail::MailContent {
            id: message.id,
            thread_id: message.thread_id,
            message_id: message.message_id,
            account_id: message.account_id,
            account: message.account,
            folder: message.folder,
            sender: message.sender,
            to_others: message.to_others,
            address: message.address,
            domain: message.domain,
            initials: message.initials,
            subject: message.subject,
            preview: message.preview,
            date_ms: message.date_ms,
            snoozed_until: None,
            send_at: None,
            send_error: None,
            send_uncertain: false,
            send_waiting: false,
            being_sent: false,
            reply_reminder_at: None,
            reply_reminder_due: false,
            to: String::new(),
            to_people: Vec::new(),
            cc_people: Vec::new(),
            reply_to_people: Vec::new(),
            reply_to_line: None,
            repeated_end: Default::default(),
            label: message.label,
            unread: message.unread,
            starred: message.starred,
            has_attachments: message.has_attachments,
            message_count: message.message_count.max(1),
            has_replied: message.has_replied,
            high_importance: message.high_importance,
            is_outgoing: false,
            labels: message.labels,
            html: None,
            html_part: false,
            text: None,
            attachments: Vec::new(),
            body_pending: true,
            body_failure: String::new(),
            sender_verification: message.sender_verification,
            // The banner waits for the message itself.
            remote_image_sender: None,
            can_unsubscribe: false,
            can_block: false,
            reply_list: None,
            in_drafts: message.in_drafts,
            in_scheduled: message.in_scheduled,
            in_shared_mailbox: false,
            sender_blocked: false,
            text_repair: Default::default(),
            invitation: None,
            receipt: None,
            returned_receipts: Vec::new(),
            refused_recipients: Vec::new(),
            verification_code: None,
            account_uses_labels: message.account_uses_labels,
            rights: message.rights,
            in_trash: message.in_trash,
            from_trash: message.from_trash,
            archivable: message.archivable,
            archive_list: message.archive_list,
            first_attachment: None,
            attachment_total: 0,
            details: None,
            detached: false,
        })
    }
}

const fn single_message() -> i64 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WarmStartMailbox {
    pub(crate) account_id: i64,
    #[serde(default = "missing_folder_id")]
    pub(crate) folder_id: i64,
    #[serde(default = "missing_folder_id")]
    pub(crate) parent_folder_id: i64,
    #[serde(default)]
    pub(crate) depth: usize,
    #[serde(default)]
    pub(crate) has_children: bool,
    #[serde(default)]
    pub(crate) is_standard: bool,
    #[serde(default = "selectable_mailbox")]
    pub(crate) is_selectable: bool,
    #[serde(default)]
    pub(crate) can_create_children: bool,
    #[serde(default)]
    pub(crate) can_rename: bool,
    #[serde(default)]
    pub(crate) can_delete: bool,
    #[serde(default)]
    pub(crate) can_hide: bool,
    #[serde(default)]
    pub(crate) mail_rights: MailRights,
    pub(crate) label: String,
    /// Absent for account headings, which are not navigation targets.
    #[serde(default)]
    pub(crate) scope: Option<Scope>,
    pub(crate) context: String,
    pub(crate) detail: String,
    pub(crate) avatar: String,
    pub(crate) is_account: bool,
    #[serde(default)]
    pub(crate) spam_trash_overlap: u32,
    pub(crate) count: u32,
}

fn missing_folder_id() -> i64 {
    -1
}

fn selectable_mailbox() -> bool {
    true
}

impl From<&mail::MailboxEntry> for WarmStartMailbox {
    fn from(mailbox: &mail::MailboxEntry) -> Self {
        Self {
            account_id: mailbox.account_id,
            folder_id: mailbox.folder_id,
            parent_folder_id: mailbox.parent_folder_id,
            depth: mailbox.depth,
            has_children: mailbox.has_children,
            is_standard: mailbox.is_standard,
            is_selectable: mailbox.is_selectable,
            can_create_children: mailbox.can_create_children,
            can_rename: mailbox.can_rename,
            can_delete: mailbox.can_delete,
            can_hide: mailbox.can_hide,
            mail_rights: mailbox.mail_rights,
            label: mailbox.label.clone(),
            scope: mailbox.scope,
            context: mailbox.context.clone(),
            detail: mailbox.detail.clone(),
            avatar: mailbox.avatar.clone(),
            is_account: mailbox.is_account,
            spam_trash_overlap: mailbox.spam_trash_overlap,
            count: mailbox.count,
        }
    }
}

impl From<WarmStartMailbox> for mail::MailboxEntry {
    fn from(mailbox: WarmStartMailbox) -> Self {
        Self {
            account_id: mailbox.account_id,
            folder_id: mailbox.folder_id,
            parent_folder_id: mailbox.parent_folder_id,
            depth: mailbox.depth,
            has_children: mailbox.has_children,
            is_standard: mailbox.is_standard,
            is_selectable: mailbox.is_selectable,
            can_create_children: mailbox.can_create_children,
            can_rename: mailbox.can_rename,
            can_delete: mailbox.can_delete,
            can_hide: mailbox.can_hide,
            mail_rights: mailbox.mail_rights,
            label: mailbox.label,
            scope: mailbox.scope,
            context: mailbox.context,
            detail: mailbox.detail,
            avatar: mailbox.avatar,
            is_account: mailbox.is_account,
            spam_trash_overlap: mailbox.spam_trash_overlap,
            count: mailbox.count,
        }
    }
}

/// Where the saved rows' mailbox continues: after a conversation, or after a
/// message in lists without conversations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WarmStartCursor {
    Thread(ThreadCursor),
    Message(MessageCursor),
}

impl WarmStartCursor {
    /// Search results are not saved, so neither is a search cursor.
    pub(crate) fn of(cursor: MailCursor) -> Option<Self> {
        match cursor {
            MailCursor::Thread(cursor) => Some(Self::Thread(cursor)),
            MailCursor::Message(cursor) => Some(Self::Message(cursor)),
            MailCursor::Search(_) | MailCursor::MessageSearch(_) => None,
        }
    }

    fn mail_cursor(self) -> MailCursor {
        match self {
            Self::Thread(cursor) => MailCursor::Thread(cursor),
            Self::Message(cursor) => MailCursor::Message(cursor),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WarmStartSnapshot {
    format_version: u32,
    pub(crate) saved_at_ms: i64,
    pub(crate) scope: Scope,
    pub(crate) inbox_count: usize,
    /// Whether the saved rows are conversations or single messages.
    pub(crate) grouping: MailGrouping,
    /// The order of the saved rows, which `next_cursor` continues.
    #[serde(default)]
    pub(crate) order: ListOrder,
    /// The columns of the list, as the store has them.
    #[serde(default)]
    pub(crate) columns: String,
    pub(crate) next_cursor: Option<WarmStartCursor>,
    pub(crate) accounts: Vec<Account>,
    /// The active profile's accounts, which the saved rows show.
    #[serde(default)]
    pub(crate) profile_accounts: Option<Vec<i64>>,
    pub(crate) messages: Vec<WarmStartMessage>,
    pub(crate) mailboxes: Vec<WarmStartMailbox>,
    pub(crate) unified_mailboxes: Vec<WarmStartMailbox>,
    /// The built-in mailboxes that held mail, by account and
    /// `SidebarView::id`, so the sidebar shows those that show only while
    /// they hold mail at once (#665).
    #[serde(default)]
    pub(crate) non_empty_views: Vec<(i64, String)>,
    /// The folders and labels kept at the top of the sidebar, in their order.
    #[serde(default)]
    pub(crate) favorites: Vec<Favorite>,
    /// What the labels of the rows and of the sidebar are called.
    #[serde(default)]
    pub(crate) labels: Vec<Label>,
}

pub(crate) struct WarmStartProjection<'a> {
    pub(crate) scope: Scope,
    pub(crate) inbox_count: usize,
    pub(crate) grouping: MailGrouping,
    pub(crate) order: ListOrder,
    pub(crate) columns: String,
    pub(crate) next_cursor: Option<WarmStartCursor>,
    pub(crate) accounts: &'a [Account],
    pub(crate) profile_accounts: Option<&'a [i64]>,
    pub(crate) messages: &'a [mail::MailMessage],
    pub(crate) mailboxes: &'a [mail::MailboxEntry],
    pub(crate) unified_mailboxes: &'a [mail::MailboxEntry],
    pub(crate) non_empty_views: &'a crate::sidebar_views::NonEmptyViews,
    pub(crate) favorites: &'a [Favorite],
    pub(crate) labels: &'a [Label],
}

impl WarmStartSnapshot {
    pub(crate) fn capture(projection: WarmStartProjection<'_>) -> Self {
        // Local mail is left out: until the core is open, nothing names it.
        let connected = |account_id: i64| {
            projection
                .accounts
                .iter()
                .any(|account| account.id == account_id)
        };
        Self {
            format_version: WARM_START_FORMAT_VERSION,
            saved_at_ms: chrono::Utc::now().timestamp_millis(),
            scope: projection.scope,
            inbox_count: projection.inbox_count,
            grouping: projection.grouping,
            order: projection.order,
            columns: projection.columns,
            next_cursor: projection.next_cursor,
            accounts: projection
                .accounts
                .iter()
                .take(MAX_WARM_START_ACCOUNTS)
                .cloned()
                .collect(),
            profile_accounts: projection.profile_accounts.map(<[i64]>::to_vec),
            // A row listed for the reader alone has rows before it that
            // were not loaded, so it is no part of the page a launch shows.
            messages: projection
                .messages
                .iter()
                .filter(|message| connected(message.account_id) && !message.detached)
                .take(MAX_WARM_START_MESSAGES)
                .map(WarmStartMessage::from)
                .collect(),
            mailboxes: projection
                .mailboxes
                .iter()
                .filter(|mailbox| connected(mailbox.account_id))
                .take(MAX_WARM_START_MAILBOXES)
                .map(WarmStartMailbox::from)
                .collect(),
            unified_mailboxes: projection
                .unified_mailboxes
                .iter()
                .take(MAX_WARM_START_MAILBOXES)
                .map(WarmStartMailbox::from)
                .collect(),
            non_empty_views: projection
                .non_empty_views
                .saved()
                .into_iter()
                .filter(|(account_id, _)| connected(*account_id))
                .take(MAX_WARM_START_NON_EMPTY)
                .collect(),
            favorites: projection
                .favorites
                .iter()
                .copied()
                .take(MAX_WARM_START_MAILBOXES)
                .collect(),
            labels: projection
                .labels
                .iter()
                .filter(|label| label.owner_account_id.is_none_or(connected))
                .take(MAX_WARM_START_LABELS)
                .cloned()
                .collect(),
        }
    }

    fn is_valid(&self) -> bool {
        self.format_version == WARM_START_FORMAT_VERSION
            && !self.accounts.is_empty()
            && self.accounts.len() <= MAX_WARM_START_ACCOUNTS
            && self.messages.len() <= MAX_WARM_START_MESSAGES
            && self.mailboxes.len() <= MAX_WARM_START_MAILBOXES
            && self.unified_mailboxes.len() <= MAX_WARM_START_MAILBOXES
            && self.non_empty_views.len() <= MAX_WARM_START_NON_EMPTY
            && self.favorites.len() <= MAX_WARM_START_MAILBOXES
            && self.labels.len() <= MAX_WARM_START_LABELS
    }
}

pub(crate) fn apply_warm_start_snapshot(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    snapshot: WarmStartSnapshot,
) {
    // The cache contains account summaries, not connection settings. Project
    // these directly: the full settings projection requires AccountConfig and
    // would filter every cached account out before the database has opened.
    let now = chrono::Local::now();
    let account_rows = snapshot
        .accounts
        .iter()
        .filter_map(|account| {
            let name = account.label();
            let (checked_day, checked_at) =
                crate::account_status::last_checked(account.caught_up_at, &now);
            Some(AccountRow {
                id: i32::try_from(account.id).ok()?,
                drag_key: account.id.to_string().into(),
                name: name.into(),
                custom_name: account.name.as_deref().unwrap_or_default().into(),
                email: account.email.as_str().into(),
                provider: account.provider.as_str().into(),
                mail_protocol: account.mail_protocol.as_str().into(),
                status: account.sync_state.as_str().into(),
                sync_error: account.sync_error.as_deref().unwrap_or_default().into(),
                checked_day,
                checked_at: checked_at.into(),
                initials: avatar_initials(name).into(),
                ..Default::default()
            })
        })
        .collect();
    {
        let mut state = state.borrow_mut();
        // Core remains unset: cached rows are only a presentation until local
        // storage is ready, and the startup guard keeps actions inert.
        state.using_core = true;
        // The saved rows show the profile's accounts; so do the sidebar and
        // scope until settings load.
        state.profile_accounts = snapshot.profile_accounts;
        let _ = state.set_connected_accounts(snapshot.accounts);
        state.set_scope(snapshot.scope);
        state.inbox_count = snapshot.inbox_count;
        state.grouping = snapshot.grouping;
        state.list_order = snapshot.order;
        state.next_cursor = snapshot.next_cursor.map(WarmStartCursor::mail_cursor);
        state.messages = snapshot
            .messages
            .into_iter()
            .map(MailMessage::from)
            .collect();
        state.mailboxes = snapshot
            .mailboxes
            .into_iter()
            .map(MailboxEntry::from)
            .collect();
        state.unified_mailboxes = snapshot
            .unified_mailboxes
            .into_iter()
            .map(MailboxEntry::from)
            .collect();
        state.non_empty_views =
            crate::sidebar_views::NonEmptyViews::from_saved(&snapshot.non_empty_views);
        state.favorites = snapshot.favorites;
        state.labels = Rc::new(snapshot.labels);
        state.preview_closed = true;
    }
    // The mailbox is a conditional element keyed on Slint's account model.
    // Publishing only the cached rows leaves that entire view uninstantiated.
    apply_connected_account_rows(app, account_rows);
    let scope = state.borrow().scope;
    let own_mail = scope.lists_own_mail("");
    let mut columns = list_columns::Columns::parse(&snapshot.columns);
    if own_mail {
        columns = columns.of_own_mail();
    }
    list_columns::show_columns(app, &columns, scope, own_mail);
    refresh_rows_only(app, state, runtime);
    refresh_list_metadata(app, state);
    app.set_startup_hydrated(true);
}

/// How long a change to the list waits to be saved for the next start, for
/// others to come with it.
const WARM_START_DELAY: Duration = Duration::from_secs(2);

/// What the list shown has changed since it was last saved for the next start.
#[derive(Default)]
pub(crate) struct WarmStartChange {
    /// The mailbox whose list changed. Once another one is chosen, its own
    /// list says when there is something to save.
    scope: Cell<Option<Scope>>,
    /// The accounts at the last change, to notice one that was removed.
    accounts: RefCell<Vec<i64>>,
    timer: slint::Timer,
}

/// The list shown changed, or may have: save it a moment later for the next
/// start, once for all changes until then.
pub(crate) fn warm_start_changed(state: &Rc<RefCell<InboxState>>) {
    // A warm projection loaded before Core exists is not authoritative and
    // must never overwrite a newer cache if startup subsequently fails.
    if state.borrow().core.is_some() {
        note_warm_start_change(state);
    }
}

fn note_warm_start_change(state: &Rc<RefCell<InboxState>>) {
    let now = state.borrow();
    let change = &now.warm_start_change;
    let accounts: Vec<i64> = now.connected_accounts.iter().map(|a| a.id).collect();
    let removed = (change.accounts.borrow().iter()).any(|id| !accounts.contains(id));
    let kept = now.is_warm_start_list();
    // An account that was removed must not show again, so what was saved of
    // it goes at once.
    if accounts.is_empty() || removed && !kept {
        change.scope.set(None);
        now.warm_start_cache.clear();
    }
    let any = !accounts.is_empty();
    change.accounts.replace(accounts);
    if !any || !kept {
        return;
    }
    change.scope.set(Some(now.scope));
    if removed {
        now.save_warm_start(false);
    } else if !change.timer.running() {
        let state = Rc::downgrade(state);
        change
            .timer
            .start(slint::TimerMode::SingleShot, WARM_START_DELAY, move || {
                if let Some(state) = state.upgrade()
                    && let Ok(state) = state.try_borrow()
                {
                    state.save_warm_start(false);
                }
            });
    }
}

impl InboxState {
    /// Whether the next start may show this list. Search results and
    /// temporary filters are intentionally session-only; the last ordinary
    /// mailbox page stays the repeat-launch surface. A list opened further
    /// down starts at its start next time.
    fn is_warm_start_list(&self) -> bool {
        self.query.trim().is_empty()
            && self.search_filter == "All mail"
            && self.window_start.is_none()
    }

    /// Saves the list for the next start if a change of it waits; `blocking`
    /// writes before returning, for an application that is about to exit.
    pub(crate) fn save_warm_start(&self, blocking: bool) {
        let changed = self.warm_start_change.scope.take();
        if changed != Some(self.scope) || !self.is_warm_start_list() {
            return;
        }
        let snapshot = WarmStartSnapshot::capture(WarmStartProjection {
            scope: self.scope,
            inbox_count: self.inbox_count,
            grouping: self.grouping,
            order: self.list_order,
            columns: (self.core.as_ref())
                .map(|core| core.columns(self.scope).to_string())
                .unwrap_or_default(),
            next_cursor: self.next_cursor.and_then(WarmStartCursor::of),
            accounts: &self.connected_accounts,
            profile_accounts: self.profile_accounts.as_deref(),
            messages: &self.messages,
            mailboxes: &self.mailboxes,
            unified_mailboxes: &self.unified_mailboxes,
            non_empty_views: &self.non_empty_views,
            favorites: &self.favorites,
            labels: &self.labels,
        });
        self.warm_start_cache.save(snapshot, blocking);
    }
}

/// Writes the list that the next start shows first. Writes run one at a time,
/// and one that finds a newer one done skips, so an older list never replaces
/// a newer one or comes back after it was cleared.
#[derive(Clone)]
pub(crate) struct WarmStartCacheWriter {
    runtime: tokio::runtime::Handle,
    path: PathBuf,
    asked: Arc<AtomicU64>,
    file: Arc<Mutex<WarmStartFile>>,
}

#[derive(Default)]
struct WarmStartFile {
    /// The number of the newest save or clearing that was carried out.
    newest: u64,
    holds: Option<Holds>,
}

/// What this session left in the file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holds {
    Nothing,
    /// A list, by the hash of its bytes without the time it was saved.
    List(u64),
}

impl WarmStartCacheWriter {
    pub(crate) fn new(runtime: &tokio::runtime::Handle, path: PathBuf) -> Self {
        Self {
            runtime: runtime.clone(),
            path,
            asked: Arc::default(),
            file: Arc::default(),
        }
    }

    fn save(&self, snapshot: WarmStartSnapshot, blocking: bool) {
        let number = self.asked.fetch_add(1, Ordering::Relaxed) + 1;
        let (path, file) = (self.path.clone(), Arc::clone(&self.file));
        let write = move || {
            let mut file = file.lock().unwrap_or_else(|error| error.into_inner());
            if file.newest > number {
                return;
            }
            file.newest = number;
            match write_changed_warm_start(&path, snapshot, file.holds) {
                Ok(holds) => file.holds = Some(holds),
                Err(error) => {
                    file.holds = None;
                    tracing::warn!(%error, "warm-start mailbox cache update failed");
                }
            }
        };
        if blocking {
            write();
        } else {
            self.runtime.spawn_blocking_task(write);
        }
    }

    /// Deletes the saved list, and drops one still on its way to the file.
    fn clear(&self) {
        let number = self.asked.fetch_add(1, Ordering::Relaxed) + 1;
        let mut file = self.file.lock().unwrap_or_else(|error| error.into_inner());
        file.newest = number;
        if file.holds == Some(Holds::Nothing) {
            return;
        }
        match clear_warm_start_snapshot(&self.path) {
            Ok(()) => file.holds = Some(Holds::Nothing),
            Err(error) => {
                file.holds = None;
                tracing::warn!(%error, "could not delete the warm-start mailbox cache");
            }
        }
    }
}

/// The list of mail the last run saved.
#[derive(Default)]
pub(crate) struct SavedList {
    pub(crate) snapshot: Option<Box<WarmStartSnapshot>>,
    /// There is a file, but nothing in it that this version can show.
    pub(crate) broken: bool,
}

/// Reads the list and leaves the file as it is.
pub(crate) fn read_saved_list(path: &Path) -> SavedList {
    let Ok(file) = std::fs::File::open(path) else {
        return SavedList::default();
    };
    let mut bytes = Vec::new();
    let read = file.take(MAX_WARM_START_BYTES + 1).read_to_end(&mut bytes);
    let snapshot = (read.is_ok() && bytes.len() as u64 <= MAX_WARM_START_BYTES)
        .then(|| serde_json::from_slice::<WarmStartSnapshot>(&bytes).ok())
        .flatten()
        .filter(WarmStartSnapshot::is_valid)
        .map(Box::new);
    SavedList {
        broken: snapshot.is_none(),
        snapshot,
    }
}

/// Writes `snapshot` unless the file `holds` the same list already.
fn write_changed_warm_start(
    path: &Path,
    mut snapshot: WarmStartSnapshot,
    holds: Option<Holds>,
) -> Result<Holds, String> {
    let saved_at_ms = std::mem::take(&mut snapshot.saved_at_ms);
    let list = serde_json::to_vec(&snapshot).map_err(|error| error.to_string())?;
    let mut hash = DefaultHasher::new();
    hash.write(&list);
    let list = Holds::List(hash.finish());
    if holds != Some(list) {
        snapshot.saved_at_ms = saved_at_ms;
        write_warm_start_snapshot(path, &snapshot)?;
    }
    Ok(list)
}

fn write_warm_start_snapshot(path: &Path, snapshot: &WarmStartSnapshot) -> Result<(), String> {
    let bytes = serde_json::to_vec(snapshot).map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_WARM_START_BYTES {
        return Err("warm-start mailbox cache exceeded its size limit".into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "warm-start mailbox cache has no parent directory".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| error.to_string())?;
    }
    #[cfg(windows)]
    if path.exists() {
        std::fs::remove_file(path).map_err(|error| error.to_string())?;
    }
    std::fs::rename(&temporary, path).map_err(|error| error.to_string())
}

pub(crate) fn clear_warm_start_snapshot(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) struct StartupSnapshot {
    pub(crate) core: CoreMailSource,
    pub(crate) scope: Scope,
    pub(crate) page: Option<mail::MailPage>,
    pub(crate) remote_images_enabled: bool,
    pub(crate) accounts: Vec<Account>,
    pub(crate) account_configs: Vec<AccountConfig>,
    pub(crate) local_mail: Option<flectar_mail_core::models::LocalMail>,
    pub(crate) settings: Option<Settings>,
    /// What a start over of the mail database kept, where the user has not
    /// been told yet (#948).
    pub(crate) started_over: Option<flectar_mail_core::start_over::MailKept>,
    /// The message the active tab had open, with its row, where it was read
    /// before the list shows.
    pub(crate) opens: Option<OpenMessage>,
}

/// A row, with the conversation it opens.
pub(crate) type OpenMessage = (MailMessage, mail::MailConversation);

/// The message that opens beside the first list, and the colors it shows in.
pub(crate) struct FirstMessage {
    pub(crate) row: i32,
    pub(crate) message: Option<i32>,
    pub(crate) colors: crate::message_appearance::EmailAppearance,
}

impl FirstMessage {
    /// Reads it from this device beside whatever else the start does, so that
    /// it shows together with its list. One that isn't stored yet loads the
    /// usual way.
    pub(crate) fn read(
        self,
        core: &CoreMailSource,
        page: &mail::MailPage,
    ) -> Option<tokio::task::JoinHandle<Option<OpenMessage>>> {
        let row = page.messages.iter().find(|row| row.id == self.row)?.clone();
        let core = core.clone();
        core.repeated_ends.set_appearance(self.colors);
        Some(flectar_mail_core::tasks::spawn(async move {
            let message = self.message.map(i64::from);
            let conversation = core
                .load_stored_message(&row, message, mail::REPEATED_END_WAIT)
                .await
                .ok()??;
            Some((row, conversation))
        }))
    }

    /// The message if it is there by now. Its list doesn't wait for one that
    /// takes longer, which then loads the usual way.
    pub(crate) async fn if_read(
        reading: Option<tokio::task::JoinHandle<Option<OpenMessage>>>,
    ) -> Option<OpenMessage> {
        let read = reading.filter(tokio::task::JoinHandle::is_finished)?;
        read.await.ok().flatten()
    }
}

pub(crate) struct StartupCalendarSnapshot {
    pub(crate) calendar_connections: Vec<CalendarConnection>,
    pub(crate) carddav_connections: Vec<CardDavConnection>,
    pub(crate) jmap_contacts: Vec<JmapContacts>,
    pub(crate) calendar_events: Vec<LocalCalendarEvent>,
    pub(crate) calendar_accounts: Vec<LocalCalendarAccount>,
    pub(crate) calendar_sources: Vec<LocalCalendarSource>,
    /// The calendars the filter hides, None where that couldn't be read.
    pub(crate) hidden_calendars: Option<std::collections::HashSet<i64>>,
}

pub(crate) enum StartupUpdate {
    Warm {
        snapshot: Box<WarmStartSnapshot>,
        applied: tokio::sync::oneshot::Sender<()>,
    },
    Ready(Result<Box<StartupSnapshot>, mail::StartFailure>),
    MailMetadata(Result<mail::MailMetadata, String>),
    Calendar {
        generation: u64,
        month: chrono::NaiveDate,
        date: chrono::NaiveDate,
        snapshot: StartupCalendarSnapshot,
    },
    Connections {
        calendar: Vec<CalendarConnection>,
        contacts: Vec<CardDavConnection>,
        jmap_contacts: Vec<JmapContacts>,
        /// The user chose something in Settings that these answer.
        answers_choice: bool,
    },
}

const MAX_PENDING_THREAD_UPDATES: usize = 2_048;
const MAX_PENDING_PAIRING_STEPS: usize = 16;

/// An account's latest sync state, as its last `AccountState` event told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccountSyncState {
    pub(crate) state: String,
    pub(crate) error: Option<String>,
    /// When a check waiting for the server goes ahead, in milliseconds since
    /// the Unix epoch.
    pub(crate) retry_at: Option<i64>,
    /// When the check began that shows as syncing.
    pub(crate) checking_since: Option<std::time::Instant>,
}

/// Changes to mail that won't be made on the server, with why the last of
/// them failed. However many there are, one notice tells of them.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FailedChanges {
    pub(crate) action_ids: HashSet<i64>,
    pub(crate) why: flectar_mail_core::events::ChangeFailure,
}

/// Cross-thread core events are collapsed to the latest meaningful state.
/// A massive backfill can therefore never grow an unbounded UI queue or make
/// one Slint callback drain thousands of historical notifications.
#[derive(Default)]
pub(crate) struct PendingCoreUpdates {
    pub(crate) changed_threads: HashSet<i64>,
    pub(crate) all_mail_changed: bool,
    pub(crate) account_states: HashMap<i64, AccountSyncState>,
    /// When each account's latest check caught its Inbox up.
    pub(crate) caught_up: HashMap<i64, i64>,
    pub(crate) failed_changes: Option<FailedChanges>,
    /// A send ended without the mail server confirming it.
    pub(crate) send_uncertain: bool,
    /// The server refused some of a message's recipients.
    pub(crate) recipients_refused: bool,
    /// A send was tried, so the Scheduled view shows how it went.
    pub(crate) send_tried: bool,
    pub(crate) send_permissions: Option<Vec<flectar_mail_core::SendPermissionRequest>>,
    /// The mailboxes no longer shared whose unsent messages moved (#1494).
    pub(crate) moved_drafts: Option<Vec<flectar_mail_core::unshared_drafts::MovedDrafts>>,
    /// What became of the latest mail copied or moved to other accounts.
    pub(crate) transfers: Option<TransferReport>,
    /// A sync counted older unread mail only on the server again.
    pub(crate) server_only_changed: bool,
    /// A sync changed which folders the server turns down, or what it said
    /// of one (#979).
    pub(crate) folder_refusals_changed: bool,
    /// The device's network came back, or changed for the better.
    pub(crate) network_back: bool,
    pub(crate) calendar_changed: bool,
    pub(crate) contacts_changed: bool,
    pub(crate) device_sync: DeviceSyncUpdates,
    /// The stores SQLite called damaged, with its words for each.
    pub(crate) damaged_stores: Vec<(StoreKind, String)>,
}

/// What Flectar Mail Sync reported since the window last looked.
#[derive(Default)]
pub(crate) struct DeviceSyncUpdates {
    /// Where sync stands, as last reported.
    pub(crate) status: Option<flectar_mail_core::device_sync::DeviceSyncStatus>,
    /// Steps of adding a device, by pairing, oldest first. A pairing the
    /// user ended can still report one; the window keeps only its own.
    pub(crate) pairing: Vec<(u64, flectar_mail_core::device_sync::PairingEvent)>,
    /// Another device changed synced preferences.
    pub(crate) settings_changed: bool,
    /// Another device changed accounts.
    pub(crate) accounts_changed: bool,
    /// Another device blocked a sender, or stopped blocking one.
    pub(crate) blocked_changed: bool,
    /// Events were lost, or shared mailboxes came or went as their server
    /// shares them, so the accounts are read again, without saying another
    /// device changed them.
    pub(crate) accounts_reread: bool,
}

impl PendingCoreUpdates {
    /// The core's damaged stores, each kept once.
    fn record_damaged(&mut self, stores: Vec<(StoreKind, String)>) {
        for (store, words) in stores {
            if !self.damaged_stores.iter().any(|(known, _)| *known == store) {
                self.damaged_stores.push((store, words));
            }
        }
    }

    pub(crate) fn record_failed_change(
        &mut self,
        action_id: i64,
        why: flectar_mail_core::events::ChangeFailure,
    ) {
        let failed = self.failed_changes.get_or_insert_default();
        failed.action_ids.insert(action_id);
        failed.why = why;
    }

    fn record_threads(&mut self, thread_ids: Vec<i64>) {
        if self.all_mail_changed {
            return;
        }
        if thread_ids.is_empty()
            || self.changed_threads.len().saturating_add(thread_ids.len())
                > MAX_PENDING_THREAD_UPDATES
        {
            self.changed_threads.clear();
            self.all_mail_changed = true;
            return;
        }
        self.changed_threads.extend(thread_ids);
    }
}

pub(crate) async fn load_startup_snapshot(
    paths: Paths,
    credentials: flectar_mail_core::accounts::credentials::CredentialStoreHandle,
    oauth_redirects: flectar_mail_core::oauth::redirect::OAuthRedirectBrokerHandle,
    preferred_scope: Scope,
    metrics: &StartupMetrics,
) -> Result<StartupSnapshot, mail::StartFailure> {
    let core = CoreMailSource::start(paths, credentials, oauth_redirects).await?;
    metrics.emit("core_opened", serde_json::Value::Null);
    // The first page shows only the active profile's accounts.
    let mut settings = core.load_settings().await.ok();
    if let Some(settings) = &mut settings {
        list_columns::give_room_back_at_start(&core, settings).await;
    }
    // The first page is listed the way the saved preference groups mail.
    let _ = core.set_grouping(
        settings
            .as_ref()
            .map_or(MailGrouping::Conversations, Settings::mail_grouping),
    );
    let _ = core.set_profile_accounts(settings.as_ref().and_then(|settings| {
        AccountPresentationSettings::from_settings(settings).active_profile_accounts()
    }));
    let (mail, configs, local_mail) = tokio::join!(
        // Counts walk every mailbox and can dominate startup on a large local
        // store. The first useful frame only needs one bounded page; sidebar
        // totals arrive as a separate progressive update.
        core.load_startup_page(preferred_scope, PAGE_SIZE as i64),
        core.load_account_configs(),
        core.load_local_mail(),
    );

    let (accounts, scope, page) = mail.unwrap_or_else(|_| (Vec::new(), Scope::UNIFIED_INBOX, None));
    // The database says it until the dialog that tells it is closed: the
    // launch that started over can end before it gets here.
    let started_over = core.file_core().started_over().await.ok().flatten();
    metrics.emit(
        "startup_queries_loaded",
        serde_json::json!({
            "accounts": accounts.len(),
            "has_page": page.is_some(),
        }),
    );

    Ok(StartupSnapshot {
        core,
        scope,
        page,
        remote_images_enabled: settings
            .as_ref()
            .is_some_and(|settings| settings.load_remote_images),
        accounts,
        account_configs: configs.unwrap_or_default(),
        local_mail: local_mail.ok().flatten(),
        settings,
        started_over,
        opens: None,
    })
}

pub(crate) async fn load_startup_mail_metadata(
    core: &CoreMailSource,
    scope: Scope,
) -> Result<mail::MailMetadata, String> {
    core.load_mail_metadata(scope).await
}

pub(crate) async fn load_startup_calendar_snapshot(
    core: &CoreMailSource,
    accounts: &[Account],
    visible_month: chrono::NaiveDate,
    selected_date: chrono::NaiveDate,
) -> StartupCalendarSnapshot {
    let (connections, carddav_connections, jmap_contacts, events, calendars, hidden) = tokio::join!(
        core.load_calendar_connections(),
        core.load_carddav_connections(),
        core.load_jmap_contacts(),
        load_shown_events(core, visible_month, selected_date),
        core.load_calendars(None),
        core.hidden_calendars(),
    );

    StartupCalendarSnapshot {
        calendar_connections: connections.unwrap_or_default(),
        carddav_connections: carddav_connections.unwrap_or_default(),
        jmap_contacts: jmap_contacts.unwrap_or_default(),
        calendar_events: events.unwrap_or_default(),
        calendar_accounts: calendar_accounts(accounts),
        calendar_sources: calendar_sources(calendars.unwrap_or_default()),
        hidden_calendars: hidden
            .inspect_err(
                |error| tracing::warn!(%error, "could not read which calendars are hidden"),
            )
            .ok(),
    }
}

/// How long the core must stay quiet after a burst of work before its SQLite
/// caches and the allocator's free pages go back to the operating system.
const IDLE_RELEASE_DELAY: std::time::Duration = std::time::Duration::from_secs(10);

/// How the memory that work of the core freed goes back to the system.
#[derive(Debug, PartialEq, Eq)]
enum Release {
    /// With the page caches, once the core was quiet for a while.
    WhenQuiet,
    /// At once, and only the heap: a check ended that brought nothing. It
    /// reads the same few pages each time, so they can stay.
    HeapNow,
    /// Not on account of this event.
    Not,
}

/// Follows the checks of the accounts, which come every few minutes and
/// mostly bring nothing.
#[derive(Default)]
struct Checks {
    /// The accounts that show as syncing now.
    under_way: std::collections::HashSet<i64>,
}

impl Checks {
    /// What to release after `event`. `waits` says that a release is due once
    /// the core is quiet, and `used` whether the window was used since the
    /// last one.
    fn release(&mut self, event: &CoreEvent, waits: bool, used: impl FnOnce() -> bool) -> Release {
        let ended = match event {
            CoreEvent::AccountState {
                account_id,
                sync_state,
                ..
            } => {
                if sync_state == "syncing" {
                    self.under_way.insert(*account_id);
                    false
                } else {
                    self.under_way.remove(account_id);
                    true
                }
            }
            // A pass that doesn't show as a sync, as most checks, tells only
            // of this.
            CoreEvent::AccountCaughtUp { account_id, .. } => !self.tells_later(*account_id),
            CoreEvent::NetworkState { online: true } => false,
            _ => return Release::WhenQuiet,
        };
        if waits || (ended && used()) {
            Release::WhenQuiet
        } else if ended {
            Release::HeapNow
        } else {
            Release::Not
        }
    }

    /// Whether the end of the account's sync is still to come, which shows
    /// what the check noted meanwhile.
    fn tells_later(&self, account_id: i64) -> bool {
        self.under_way.contains(&account_id)
    }
}

async fn until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

pub(crate) fn spawn_core_event_listener(
    runtime: &tokio::runtime::Handle,
    core: CoreMailSource,
    pending: Arc<Mutex<PendingCoreUpdates>>,
    wake: UiWake,
) {
    let mut events = core.subscribe_events();
    // A store found damaged before anyone listened, as by a query of the
    // launch, was told of to no one.
    let damaged = core.file_core().damaged_stores();
    if !damaged.is_empty() {
        pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record_damaged(damaged);
        wake.wake();
    }
    // Weak, so the loop still ends when the core and its event bus are gone.
    let stores = Arc::downgrade(&core.file_core());
    let accounts_changed = core.account_change_notice();
    runtime.spawn_task(async move {
        use tokio::sync::broadcast::error::RecvError;

        // Subscribe first, then recover requests from before startup. A burst
        // of events always collapses to the latest durable list.
        let permissions = async || {
            if let Some(core) = stores.upgrade() {
                match core.waiting_send_permissions().await {
                    Ok(requests) => {
                        pending
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .send_permissions = Some(requests)
                    }
                    Err(error) => {
                        tracing::warn!(%error, "could not load waiting Microsoft submissions")
                    }
                }
            }
        };
        permissions().await;
        // Nothing else tells of a send that the app's end cut off (#1621).
        if let Some(core) = stores.upgrade() {
            match core.untold_uncertain_sends().await {
                Ok(sends) => {
                    pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .send_uncertain |= !sends.is_empty()
                }
                Err(error) => tracing::warn!(%error, "could not read which sends may be out"),
            }
            match core.untold_refused_recipients().await {
                Ok(messages) => {
                    pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recipients_refused |= !messages.is_empty()
                }
                Err(error) => tracing::warn!(%error, "could not read whom the server refused"),
            }
        }
        // So does what a mailbox left that is no longer shared, until the user
        // has closed the notice of it.
        let moved_drafts = async || {
            if let Some(core) = stores.upgrade() {
                match core.moved_drafts().await {
                    Ok(moved) => {
                        pending
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .moved_drafts = Some(moved)
                    }
                    Err(error) => tracing::warn!(%error, "could not read which drafts moved"),
                }
            }
        };
        moved_drafts().await;
        wake.wake();

        // Core events come from database work: sync steps, new and changed
        // mail, actions, calendar and contact pulls. A sync leaves the page
        // caches full and the freed pages with the allocator, so hand both
        // back once no event has arrived for a while.
        // The launch filled them too.
        let mut release_at = Some(tokio::time::Instant::now() + IDLE_RELEASE_DELAY);
        let mut checks = Checks::default();
        loop {
            let event = tokio::select! {
                event = events.recv() => event,
                () = until(release_at) => {
                    release_at = None;
                    crate::memory::take_used();
                    // On its own task: the release waits behind any job
                    // still queued on a database thread.
                    let stores = stores.clone();
                    flectar_mail_core::tasks::spawn(async move {
                        if let Some(core) = stores.upgrade() {
                            let _ = core.release_cache_memory().await;
                        }
                        crate::memory::release_free_heap();
                    });
                    continue;
                }
            };
            let release = match &event {
                Ok(event) => checks.release(event, release_at.is_some(), crate::memory::take_used),
                // Those missed can have told of the end of a sync.
                Err(_) => {
                    checks = Checks::default();
                    Release::WhenQuiet
                }
            };
            let should_wake = match event {
                Ok(CoreEvent::MailUpdated { thread_ids }) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .record_threads(thread_ids);
                    true
                }
                Ok(CoreEvent::AccountState {
                    account_id,
                    sync_state,
                    sync_error,
                    sync_retry_at,
                    checked_for_ms,
                }) => {
                    let now = std::time::Instant::now();
                    let ran = std::time::Duration::from_millis(checked_for_ms.into());
                    let began = now.checked_sub(ran).unwrap_or(now);
                    let checking_since = (sync_state == "syncing").then_some(began);
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .account_states
                        .insert(
                            account_id,
                            AccountSyncState {
                                state: sync_state,
                                error: sync_error,
                                retry_at: sync_retry_at,
                                checking_since,
                            },
                        );
                    true
                }
                Ok(CoreEvent::AccountCaughtUp { account_id, at }) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .caught_up
                        .insert(account_id, at);
                    !checks.tells_later(account_id)
                }
                Ok(CoreEvent::ChangeFailed { action_id, why }) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .record_failed_change(action_id, why);
                    true
                }
                // A send the mail server may have taken without saying so.
                Ok(CoreEvent::ActionState { state, .. }) if state == "uncertain" => {
                    let mut pending = pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    pending.send_uncertain = true;
                    pending.send_tried = true;
                    true
                }
                Ok(CoreEvent::ActionState { state, .. }) if state == "partly-refused" => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recipients_refused = true;
                    true
                }
                // An action failed or waits to be tried again, as a send after
                // a sign-in the server refused.
                Ok(CoreEvent::ActionState { state, .. })
                    if matches!(state.as_str(), "failed" | "paused" | "retrying") =>
                {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .send_tried = true;
                    true
                }
                Ok(CoreEvent::SendPermissionsChanged) => {
                    permissions().await;
                    true
                }
                Ok(CoreEvent::TransfersFinished(report)) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .transfers = Some(report);
                    true
                }
                Ok(CoreEvent::CalendarUpdated { .. })
                | Ok(CoreEvent::CalendarEventsAdded { .. }) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .calendar_changed = true;
                    true
                }
                Ok(CoreEvent::ContactsUpdated { .. }) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .contacts_changed = true;
                    true
                }
                Ok(CoreEvent::ServerOnlyUnreadChanged { .. }) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .server_only_changed = true;
                    true
                }
                Ok(CoreEvent::FolderRefusalsChanged { .. }) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .folder_refusals_changed = true;
                    true
                }
                Ok(CoreEvent::NetworkBack) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .network_back = true;
                    true
                }
                Ok(CoreEvent::DeviceSync(status)) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .device_sync
                        .status = Some(*status);
                    true
                }
                Ok(CoreEvent::DeviceSyncPairing { pairing, event }) => {
                    let mut pending = pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let steps = &mut pending.device_sync.pairing;
                    // A pairing has a handful of steps; never let a stalled
                    // window queue more.
                    if steps.len() == MAX_PENDING_PAIRING_STEPS {
                        steps.remove(0);
                    }
                    steps.push((pairing, event));
                    true
                }
                Ok(CoreEvent::SettingsChanged) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .device_sync
                        .settings_changed = true;
                    true
                }
                Ok(CoreEvent::BlockedSendersChanged) => {
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .device_sync
                        .blocked_changed = true;
                    true
                }
                // Shared mailboxes their server started or stopped sharing:
                // the accounts and the mail lists are read again, quietly.
                Ok(CoreEvent::SharedMailboxesChanged) => {
                    accounts_changed.note();
                    moved_drafts().await;
                    let mut pending = pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    pending.all_mail_changed = true;
                    pending.device_sync.accounts_reread = true;
                    true
                }
                Ok(CoreEvent::StoreDamaged { .. }) => {
                    let damaged = stores
                        .upgrade()
                        .map(|core| core.damaged_stores())
                        .unwrap_or_default();
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .record_damaged(damaged);
                    true
                }
                Ok(CoreEvent::AccountsChanged) => {
                    // Before the window reads the accounts again, so a
                    // snapshot read earlier can't put back what changed.
                    accounts_changed.note();
                    pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .device_sync
                        .accounts_changed = true;
                    true
                }
                Err(RecvError::Lagged(_)) => {
                    permissions().await;
                    moved_drafts().await;
                    // Settings and accounts may have changed by sync, and
                    // the status it reported is lost: read them again.
                    accounts_changed.note();
                    let core = stores.upgrade();
                    let status = core.as_ref().map(|core| core.device_sync_status());
                    let damaged = core.map(|core| core.damaged_stores()).unwrap_or_default();
                    let mut pending = pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    pending.record_damaged(damaged);
                    pending.recipients_refused = true;
                    pending.changed_threads.clear();
                    pending.all_mail_changed = true;
                    pending.calendar_changed = true;
                    pending.contacts_changed = true;
                    // The window asks the store which sends may be out, and
                    // shows nothing without any.
                    pending.send_uncertain = true;
                    pending.send_tried = true;
                    if status.is_some() {
                        pending.device_sync.status = status;
                    }
                    pending.device_sync.settings_changed = true;
                    pending.device_sync.blocked_changed = true;
                    pending.device_sync.accounts_reread = true;
                    true
                }
                Ok(_) => false,
                Err(RecvError::Closed) => break,
            };
            if should_wake {
                wake.wake();
            }
            match release {
                Release::WhenQuiet => {
                    release_at = Some(tokio::time::Instant::now() + IDLE_RELEASE_DELAY);
                }
                Release::HeapNow => crate::memory::release_free_heap(),
                Release::Not => {}
            }
        }
    });
}

pub(crate) fn refresh_oauth_availability(app: &AppWindow) {
    use flectar_mail_core::{models::Provider, oauth::providers::resolve_credentials};
    app.set_google_oauth_available(crate::platform::google_sign_in_available());
    app.set_microsoft_oauth_available(resolve_credentials(Provider::Microsoft).is_ok());
}

/// Whether the user saved their own app keys here. A Google client ID counts
/// only where Google sign-in uses one, which isn't where Google picks the
/// project from the app's signing key.
pub(crate) fn custom_oauth_configured(google_client_id: &str, ms_client_id: &str) -> bool {
    let google = crate::platform::app_signing().is_none() && !google_client_id.trim().is_empty();
    google || !ms_client_id.trim().is_empty()
}

/// What Sign-in settings show of the key that signed this copy.
pub(crate) fn show_app_signing(app: &AppWindow) {
    let Some(signing) = crate::platform::app_signing() else {
        return;
    };
    let global = app.global::<crate::AndroidSigning>();
    global.set_flectar_key(signing.flectar_key);
    global.set_sha1(signing.sha1.as_str().into());
    global.set_sha1_shown(signing.sha1_shown().into());
    global.set_microsoft_hash(signing.microsoft_hash.as_str().into());
}

/// What brings saved settings to the window, which decides which of them
/// `apply_settings` shows (#794).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsChange {
    /// The app starts. The language applies even when it matches the
    /// window's default, as it may not have applied yet.
    Startup,
    /// A backup restored some of the saved choices.
    Restored,
    /// Deleting all local data reset the settings to their defaults.
    Reset,
    /// A look chosen on this device takes over from the current palette.
    LookChanged,
    /// Another device changed the choices that sync
    /// (`device_sync::SYNCED_PREFERENCES` in the core). Those that stay on
    /// each device, such as its window, notification and accessibility
    /// choices, stay as they are.
    Synced,
}

impl SettingsChange {
    /// Whether this device's own choices apply too.
    fn includes_device_choices(self) -> bool {
        self != Self::Synced
    }
}

/// How messages show when they open, and how plain text looks (#544). The
/// fixed width for plain text stays on each device.
fn apply_reading(app: &AppWindow, settings: &Settings, change: SettingsChange) {
    let fixed_width = if change.includes_device_choices() {
        settings.plain_text_fixed_width
    } else {
        app.get_plain_text_fixed_width()
    };
    app.set_message_view(settings.message_view.as_str().into());
    app.set_plain_text_fixed_width(fixed_width);
    crate::plain_text_view::apply_settings(settings.message_view, fixed_width);
}

/// The settings the window shows mail with: its look, language and date
/// formats, the mail list's rows, tabs and layout. Startup applies the saved
/// ones before the window is first shown, so its first frame doesn't change
/// once the database opens, and again with the rest of the settings.
pub(crate) fn apply_presentation(app: &AppWindow, settings: &Settings, change: SettingsChange) {
    app.global::<MessageColors>()
        .set_preference(settings.message_appearance.as_str().into());
    if change.includes_device_choices() {
        // A notification can reopen the app before the mail store is ready.
        app.set_notification_open_in_window(settings.notification_open_in_window);
        app.global::<crate::MotionSettings>()
            .set_preference(settings.reduce_motion.as_str().into());
        crate::text_size::apply(app, settings.interface_text_size);
    }
    let formats_changed = app.get_time_format().as_str() != settings.time_format.as_str()
        || app.get_first_weekday().as_str() != settings.first_weekday.as_str();
    app.set_time_format(settings.time_format.as_str().into());
    app.set_first_weekday(settings.first_weekday.as_str().into());
    // Switching the language lays out every text again and reloads the date
    // formats, so only a new one switches.
    if change == SettingsChange::Startup
        || app.get_language_mode().as_str()
            != crate::ui_language::normalized_language_preference(&settings.language)
    {
        crate::apply_language(app, &settings.language);
    } else if formats_changed {
        crate::date_format::reload(app);
    }
    app.set_show_avatars(settings.show_avatars);
    crate::apply_list_rows(app, settings);
    app.set_group_mail_by_date(settings.group_mail_by_date);
    app.global::<crate::SidebarViewsUi>()
        .set_include_spam_trash(!settings.exclude_spam_trash_from_account_unread);
    app.set_show_tabs(settings.show_tabs);
    app.set_conversation_view(settings.conversation_view);
    app.set_show_account_markers(settings.show_account_badges);
    app.set_workspace_layout(
        match settings.workspace_layout.as_str() {
            "minimal" => "minimal",
            _ => "default",
        }
        .into(),
    );
    apply_look(app, settings, change);
}

/// Show the saved theme, corners and sidebar icons under this device's look.
pub(crate) fn apply_look(app: &AppWindow, settings: &Settings, change: SettingsChange) {
    // The look stays on each device, where another device's choices show
    // under the one in use.
    let look = if change.includes_device_choices() {
        settings.look
    } else {
        crate::look::shown(app)
    };
    app.set_monochrome_sidebar_icons(settings.monochrome_sidebar_icons);
    crate::corners::apply(app, settings.corners);
    apply_theme(app, settings, change);
    crate::look::apply(app, look);
}

/// Shows saved settings: at startup once the mail store opens, after a
/// backup restore or a data reset, and after another device changed the
/// synced ones. Every saved choice the window shows applies here, the way
/// its own setting applies it, so none of the four misses one (#794).
pub(crate) fn apply_settings(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    settings: &Settings,
    change: SettingsChange,
) {
    // Choices whose change does more than set the window's property.
    let regroup_by_date = app.get_group_mail_by_date() != settings.group_mail_by_date;
    let closes_kept_messages = app.get_keep_messages_open() && !settings.keep_messages_open;
    let remote_images = settings.load_remote_images && cfg!(feature = "remote-content");
    let remote_images_changed = app.get_remote_images_enabled() != remote_images;

    // Update both parts of the policy before other settings can redraw a
    // message. The global switch already refreshes every reader on change.
    crate::remote_images::settings_applied(
        app,
        state,
        runtime,
        &settings.remote_image_senders,
        change != SettingsChange::Startup && !remote_images_changed,
    );
    if remote_images_changed && change != SettingsChange::Startup {
        app.invoke_set_remote_images(remote_images);
    }

    apply_presentation(app, settings, change);
    apply_reading(app, settings, change);
    app.global::<SyncUi>()
        .set_sync_sign_ins(settings.sync_sign_ins);
    crate::mail_rules::apply_cleanup(
        app,
        settings.empty_trash_after_days,
        settings.empty_junk_after_days,
    );
    app.global::<InvitationSettings>()
        .set_add(settings.add_invitations.as_str().into());
    let swipes = app.global::<SwipeSettings>();
    swipes.set_left(settings.swipe_left_action.as_str().into());
    swipes.set_right(settings.swipe_right_action.as_str().into());
    app.set_undo_send_seconds(i32::try_from(settings.undo_send_seconds.clamp(0, 30)).unwrap_or(10));
    app.set_compose_font(settings.compose_font.as_str().into());
    app.set_compose_in_window(settings.compose_in_window);
    app.set_compose_markdown(settings.compose_markdown);
    crate::quick_reply::offer(app, settings.reply_under_message);
    crate::composer::offer_archive(app, settings.send_and_archive);
    app.set_compose_text_size(settings.compose_text_size.as_str().into());
    app.set_mark_read(settings.mark_read.as_str().into());
    app.global::<crate::ReadReceipts>()
        .set_policy(settings.read_receipts.as_str().into());
    crate::settings_controller::apply_link_tracking(app, settings.remove_link_tracking);
    crate::shortcuts::apply(app, &settings.keyboard_shortcuts);
    app.set_collect_outgoing_contacts(settings.collect_outgoing_contacts);
    app.set_collect_incoming_contacts(settings.collect_incoming_contacts);
    app.set_contact_suggest_all_accounts(settings.contact_suggest_all_accounts);
    app.set_suggest_learned_contacts(settings.suggest_learned_contacts);
    app.set_keep_messages_open(settings.keep_messages_open);
    if change.includes_device_choices() {
        apply_device_settings(app, settings);
    }

    crate::sidebar_views::apply(
        app,
        state,
        &settings.sidebar_views,
        settings.exclude_spam_trash_from_account_unread,
    );
    state.borrow_mut().mark_read = settings.mark_read;
    if regroup_by_date {
        state.borrow_mut().mail_groups.clear();
        refresh_rows_only(app, state, runtime);
    }
    if crate::apply_mail_grouping(app, state, runtime, settings.mail_grouping()) {
        // The app icon's count counts in the grouping.
        crate::notifications::recount();
    }
    if state.borrow().account_presentation != AccountPresentationSettings::from_settings(settings) {
        crate::settings_controller::apply_account_presentation_settings(
            app, state, runtime, settings,
        );
    }
    // Turned off, only the active message stays open.
    if closes_kept_messages
        && let Err(error) = crate::mail_view_model::render_current(app, state, runtime)
    {
        tracing::warn!(%error, "closing the messages kept open failed");
    }
}

/// The choices that stay on each device: its window and tray, notifications,
/// updates, where news about the app goes, spelling, single-key shortcuts and
/// the app keys for signing in.
fn apply_device_settings(app: &AppWindow, settings: &Settings) {
    crate::settings_controller::apply_event_reminders(app, settings);
    refresh_oauth_availability(app);
    app.set_custom_oauth_configured(custom_oauth_configured(
        &settings.google_client_id,
        &settings.ms_client_id,
    ));
    app.set_google_client_id(settings.google_client_id.clone().into());
    app.set_google_client_secret(settings.google_client_secret.clone().into());
    app.set_ms_client_id(settings.ms_client_id.clone().into());
    app.set_download_directory(
        crate::documents::download_directory_label(&settings.download_directory).into(),
    );
    app.set_download_directory_available(cfg!(desktop));
    app.set_notifications_enabled(settings.notifications_enabled);
    #[cfg(any(mobile, test))]
    crate::notifications::ui::settings_applied(app);
    app.set_notification_sound_enabled(settings.sound_enabled);
    app.set_unread_badge_enabled(settings.unread_badge_enabled);
    crate::settings_controller::apply_single_keys(app, settings.single_key_shortcuts);
    app.global::<Updates>()
        .set_enabled(settings.check_for_updates);
    crate::updates::set_enabled(settings.check_for_updates);
    crate::product_news::show_address(app, &settings.news_address);
    app.set_notification_scope(settings.notification_scope.clone().into());
    app.set_sync_interval_minutes(match settings.sync_interval_minutes {
        1 | 5 | 15 => settings.sync_interval_minutes as i32,
        _ => 5,
    });
    crate::account_controller::apply_new_mail_account(app, settings.new_mail_account);
    crate::spelling::apply_settings(
        settings.spelling_enabled,
        settings.spelling_languages.clone(),
    );
    crate::spelling::apply_to_window(app);
    crate::window_controller::apply_background_settings(app, settings.background);
    crate::window_chrome::apply_preference(
        app,
        crate::window_chrome::WindowFrame::parse(&settings.window_frame),
    );
    crate::app_icon::apply(app, settings.app_icon);
    app.set_workspace_list_pane_width(normalized_workspace_list_pane_width(
        settings.workspace_list_pane_width,
    ) as f32);
    app.global::<crate::ListColumnsUi>().set_width_before(
        settings
            .list_pane_width_before_table
            .map_or(0, normalized_workspace_list_pane_width) as f32,
    );
    app.global::<crate::SidebarPane>().set_chosen(
        settings
            .workspace_sidebar_width
            .map_or(0, normalized_workspace_sidebar_width) as f32,
    );
}

/// The light or dark mode, palette and custom colors.
fn apply_theme(app: &AppWindow, settings: &Settings, change: SettingsChange) {
    app.set_theme_mode(
        match settings.theme.as_str() {
            "carbon" | "dark" => "dark",
            "snow" | "light" => "light",
            _ => "system",
        }
        .into(),
    );

    let theme = app.global::<AppTheme>();
    theme.set_preset(
        match settings.theme_preset.as_str() {
            "teal" | "green" | "purple" | "custom" => settings.theme_preset.as_str(),
            _ => "default",
        }
        .into(),
    );

    // Compare with the palette saved before the first edit, since the
    // window now shows the preview. A reset or a new look always replaces it.
    let saved = CustomPalette::saved(&settings.custom_theme);
    let draft = app.global::<ThemeDraft>();
    if matches!(change, SettingsChange::Synced | SettingsChange::Restored)
        && draft.get_dirty()
        && saved == CustomPalette::before_edit(&draft)
    {
        return;
    }

    draft.set_dirty(false);
    saved.apply(&theme);
}

#[cfg(test)]
mod check_tests {
    use super::{Checks, CoreEvent, Release};

    fn state(state: &str) -> CoreEvent {
        CoreEvent::AccountState {
            account_id: 1,
            sync_state: state.into(),
            sync_error: None,
            sync_retry_at: None,
            checked_for_ms: 0,
        }
    }

    const CAUGHT_UP: CoreEvent = CoreEvent::AccountCaughtUp {
        account_id: 1,
        at: 0,
    };

    #[test]
    fn a_check_without_news_gives_only_the_heap_back() {
        let mut checks = Checks::default();
        let mut after = |event: &CoreEvent, waits, used| checks.release(event, waits, || used);
        for end in ["idle", "offline"] {
            assert_eq!(after(&state("syncing"), false, true), Release::Not);
            assert_eq!(after(&CAUGHT_UP, false, true), Release::Not);
            assert_eq!(after(&state(end), false, false), Release::HeapNow);
        }
        // A pass that doesn't show as a sync.
        assert_eq!(after(&CAUGHT_UP, false, false), Release::HeapNow);
        // The window was used, so the page caches can be full.
        assert_eq!(after(&state("idle"), false, true), Release::WhenQuiet);
        // Mail came, and what the check tells after it comes before the
        // release.
        let news = CoreEvent::MailUpdated { thread_ids: vec![] };
        assert_eq!(after(&news, false, false), Release::WhenQuiet);
        assert_eq!(after(&state("idle"), true, false), Release::WhenQuiet);
    }

    #[test]
    fn the_end_of_a_sync_shows_what_it_noted_too() {
        let mut checks = Checks::default();
        assert!(!checks.tells_later(1));
        checks.release(&state("syncing"), false, || false);
        assert!(checks.tells_later(1));
        assert!(!checks.tells_later(2));
        checks.release(&state("idle"), false, || false);
        assert!(!checks.tells_later(1));
    }
}

#[cfg(test)]
pub(crate) mod warm_start_tests {
    use super::*;
    use flectar_mail_core::models::{AuthKind, MailProtocol, Provider};
    use slint::platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    };
    use slint::{Model, Rgb8Pixel};
    use std::{cell::Cell, time::Duration};

    struct Headless(Rc<MinimalSoftwareWindow>, Rc<Cell<Duration>>);

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }

        fn duration_since_start(&self) -> Duration {
            self.1.get()
        }
    }

    const PERSON_INBOX: Scope = Scope::Account {
        account_id: 7,
        mailbox: crate::StandardMailbox::Inbox,
    };

    /// A headless window with a controlled clock and an empty inbox state.
    struct Harness {
        window: Rc<MinimalSoftwareWindow>,
        clock: Rc<Cell<Duration>>,
        app: AppWindow,
        runtime: tokio::runtime::Runtime,
        state: Rc<RefCell<InboxState>>,
        _cache: tempfile::TempDir,
    }

    impl Harness {
        fn new() -> Self {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            let clock = Rc::new(Cell::new(Duration::ZERO));
            slint::platform::set_platform(Box::new(Headless(window.clone(), clock.clone())))
                .unwrap();
            let app = AppWindow::new().unwrap();
            app.window().set_size(slint::PhysicalSize::new(1320, 800));
            app.show().unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let cache = tempfile::tempdir().unwrap();
            let (favicons, _) = crate::bounded_ui_channel();
            let (avatars, _) = crate::bounded_ui_channel();
            let state = InboxState::empty(
                None,
                crate::UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
                None,
                crate::UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
                false,
                false,
                WarmStartCacheWriter::new(runtime.handle(), cache.path().join("warm.json")),
            );
            app.set_mail_list_entries(state.mail_list_entries.clone().into());
            app.set_sidebar_rows(state.sidebar_rows.clone().into());
            Self {
                window,
                clock,
                app,
                runtime,
                state: Rc::new(RefCell::new(state)),
                _cache: cache,
            }
        }

        fn apply(&self, settings: &Settings, change: SettingsChange) {
            apply_settings(
                &self.app,
                &self.state,
                self.runtime.handle(),
                settings,
                change,
            );
        }

        fn apply_single_account_snapshot(&self) {
            apply_warm_start_snapshot(
                &self.app,
                &self.state,
                self.runtime.handle(),
                single_account_snapshot(),
            );
        }

        /// The next frame at the time it is now.
        fn render_once(&self) -> Vec<Rgb8Pixel> {
            let size = self.app.window().size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            slint::platform::update_timers_and_animations();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
            pixels
        }

        /// Paint a settled frame, saved as `<name>.png` when
        /// `FLECTAR_STARTUP_REVIEW_DIR` is set.
        fn render(&self, name: &str) -> Vec<Rgb8Pixel> {
            self.render_after(Duration::from_secs(1), name)
        }

        /// [`Self::render`], with the frame `later` than now.
        fn render_after(&self, later: Duration, name: &str) -> Vec<Rgb8Pixel> {
            let size = self.app.window().size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            // Evaluate bindings before advancing the clock: the compact drawer
            // starts its animation on the first frame. Clicks and snapshots
            // must see the settled layout even when PNG output is disabled.
            for elapsed in [Duration::ZERO, later] {
                self.clock.set(self.clock.get() + elapsed);
                slint::platform::update_timers_and_animations();
                self.app.window().request_redraw();
                self.window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, size.width as usize);
                });
            }
            if let Some(directory) = std::env::var_os("FLECTAR_STARTUP_REVIEW_DIR") {
                let directory = PathBuf::from(directory);
                std::fs::create_dir_all(&directory).unwrap();
                let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                image::save_buffer(
                    directory.join(format!("{name}.png")),
                    &bytes,
                    size.width,
                    size.height,
                    image::ColorType::Rgb8,
                )
                .unwrap();
            }
            pixels
        }

        fn click(&self, x: f32, y: f32) {
            let position = slint::LogicalPosition::new(x, y);
            let button = slint::platform::PointerEventButton::Left;
            self.app
                .window()
                .dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
            self.app
                .window()
                .dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
        }

        fn shows_unified_inbox(&self) -> bool {
            self.state
                .borrow()
                .sidebar_rows
                .iter()
                .any(|row| row.kind == crate::SidebarRowKind::UnifiedInbox)
        }
    }

    #[test]
    fn collapsed_account_counts_follow_the_switch_and_synced_settings() {
        let harness = Harness::new();
        let app = &harness.app;
        crate::sidebar_views::install(app, &harness.state, harness.runtime.handle());
        let ui = app.global::<crate::SidebarViewsUi>();
        let mut snapshot = single_account_snapshot();
        for row in &mut snapshot.mailboxes {
            if let Some(Scope::Account { mailbox, .. }) = row.scope {
                match mailbox {
                    // All three Inbox conversations are unread only in Trash.
                    crate::StandardMailbox::Inbox => row.spam_trash_overlap = 3,
                    crate::StandardMailbox::Trash => row.count = 3,
                    crate::StandardMailbox::Spam => row.count = 2,
                    _ => {}
                }
            }
        }
        apply_warm_start_snapshot(app, &harness.state, harness.runtime.handle(), snapshot);
        crate::sidebar_model::toggle_all_accounts(&mut harness.state.borrow_mut());
        crate::refresh_sidebar(&harness.state);
        let total = || {
            harness
                .state
                .borrow()
                .sidebar_rows
                .iter()
                .find(|row| row.kind == crate::SidebarRowKind::Account)
                .unwrap()
                .mailbox
                .count
        };
        assert!(ui.get_include_spam_trash());
        assert_eq!(total(), "8");
        ui.set_include_spam_trash(false);
        ui.invoke_choose_spam_trash(false);
        assert_eq!(total(), "");
        harness.apply(&Settings::default(), SettingsChange::Synced);
        assert!(ui.get_include_spam_trash());
        assert_eq!(total(), "8");
        let restored = Settings {
            exclude_spam_trash_from_account_unread: true,
            ..Settings::default()
        };
        harness.apply(&restored, SettingsChange::Restored);
        assert!(!ui.get_include_spam_trash());
        assert_eq!(total(), "");
    }

    /// One account whose cache was written while the unified inbox was
    /// selected, with every standard mailbox discovered.
    fn single_account_snapshot() -> WarmStartSnapshot {
        let mut mailboxes = vec![mail::MailboxEntry {
            is_account: true,
            is_standard: false,
            label: "Person".into(),
            scope: None,
            count: 0,
            ..mailbox()
        }];
        for (index, mailbox_kind) in crate::StandardMailbox::ALL.into_iter().enumerate() {
            mailboxes.push(mail::MailboxEntry {
                label: mailbox_kind.label().into(),
                scope: Some(Scope::Account {
                    account_id: 7,
                    mailbox: mailbox_kind,
                }),
                folder_id: index as i64 + 1,
                count: if index == 0 { 3 } else { 0 },
                ..mailbox()
            });
        }
        WarmStartSnapshot::capture(WarmStartProjection {
            scope: Scope::UNIFIED_INBOX,
            inbox_count: 3,
            grouping: MailGrouping::Conversations,
            order: ListOrder::NewestFirst,
            columns: String::new(),
            next_cursor: None,
            accounts: &[account()],
            profile_accounts: None,
            messages: &[message()],
            mailboxes: &mailboxes,
            unified_mailboxes: &[],
            non_empty_views: &Default::default(),
            favorites: &[],
            labels: &[],
        })
    }

    /// The saved list as the last run left it.
    pub(crate) fn write_saved_list(paths: &Paths, grouping: MailGrouping) {
        let mut snapshot = single_account_snapshot();
        snapshot.grouping = grouping;
        std::fs::write(
            paths.warm_start_file(),
            serde_json::to_vec(&snapshot).unwrap(),
        )
        .unwrap();
    }

    /// A list that is there before the event loop runs is in the window's
    /// first picture as it stays, with nothing of the loading view.
    #[test]
    fn the_first_picture_has_the_saved_list() {
        let harness = Harness::new();
        harness.apply_single_account_snapshot();
        let first = harness.render_once();
        // After a second the window says that the launch takes long.
        let later = harness.render_after(Duration::from_millis(900), "saved-list-first");
        let differs = first.iter().zip(&later).position(|(a, b)| a != b);
        assert_eq!(differs, None, "the first pixel that differs");
    }

    /// The store's first page comes without numbers. The saved ones stay until
    /// the real ones are read, or can't be.
    #[test]
    fn the_saved_numbers_stay_until_the_real_ones_come() {
        let harness = Harness::new();
        let app = &harness.app;
        let inbox = Scope::Account {
            account_id: 7,
            mailbox: crate::StandardMailbox::Inbox,
        };
        let folder = |id: i64, label: &str, count: u32| mail::MailboxEntry {
            folder_id: id,
            label: label.into(),
            scope: Some(Scope::Folder(id)),
            count,
            ..mailbox()
        };
        let archive = |count: u32| mail::MailboxEntry {
            account_id: 0,
            folder_id: -1,
            scope: Some(Scope::Unified(crate::StandardMailbox::Archive)),
            count,
            ..mailbox()
        };
        // Of the saved folders 21 is gone, and 22 is another one now.
        let start = || {
            let mut snapshot = single_account_snapshot();
            for row in [
                folder(20, "Kept", 4),
                folder(21, "Gone", 5),
                folder(22, "Before", 6),
            ] {
                snapshot.mailboxes.push((&row).into());
            }
            snapshot.unified_mailboxes = vec![(&archive(2)).into()];
            apply_warm_start_snapshot(app, &harness.state, harness.runtime.handle(), snapshot);
        };
        let first_page = || {
            let snapshot = single_account_snapshot();
            let mut rows: Vec<mail::MailboxEntry> =
                snapshot.mailboxes.into_iter().map(Into::into).collect();
            rows.extend([
                folder(20, "Kept", 0),
                folder(22, "After", 0),
                folder(23, "New", 0),
            ]);
            for row in &mut rows {
                row.count = 0;
            }
            rows
        };
        let numbers = || {
            let state = harness.state.borrow();
            let of = |scope| {
                let rows = state.mailboxes.iter().chain(&state.unified_mailboxes);
                rows.filter(|row| row.scope == Some(scope))
                    .map(|row| row.count)
                    .sum::<u32>()
            };
            [
                of(inbox),
                of(Scope::Folder(20)),
                of(Scope::Folder(21)),
                of(Scope::Folder(22)),
                of(Scope::Folder(23)),
                of(Scope::Unified(crate::StandardMailbox::Archive)),
                state.inbox_count as u32,
            ]
        };

        start();
        let accounts = harness.state.borrow().shown_accounts();
        harness
            .state
            .borrow_mut()
            .set_first_mailboxes(first_page(), &accounts);
        assert_eq!(numbers(), [3, 4, 0, 0, 0, 2, 3]);
        crate::refresh_list_metadata(app, &harness.state);
        let shown = harness
            .state
            .borrow()
            .sidebar_rows
            .iter()
            .any(|row| row.kind == crate::SidebarRowKind::Folder && row.mailbox.count == "3");
        assert!(shown, "the sidebar shows the saved number");

        // Reading the real ones failed.
        harness.state.borrow_mut().drop_saved_numbers();
        assert_eq!(numbers(), [0; 7]);

        // An account came or went since: no total is right any longer.
        start();
        harness
            .state
            .borrow_mut()
            .set_first_mailboxes(first_page(), &[7, 8]);
        assert_eq!(numbers(), [3, 4, 0, 0, 0, 0, 0]);

        // Once the real ones are in, a failure takes nothing away.
        harness
            .state
            .borrow_mut()
            .set_mail_metadata(mail::MailMetadata {
                account_revision: 0,
                scope: inbox,
                inbox_count: 1,
                mailboxes: vec![folder(20, "Kept", 1)],
                unified_mailboxes: vec![archive(1)],
                sidebar_badges: Default::default(),
                non_empty_views: Default::default(),
                saved_searches: Vec::new(),
                favorites: Vec::new(),
                local_mail: None,
                server_only_unread: 0,
                folder_refusals: Default::default(),
            });
        harness.state.borrow_mut().drop_saved_numbers();
        assert_eq!(numbers(), [0, 1, 0, 0, 0, 1, 1]);
    }

    /// The tags of the rows and the labels in the sidebar come with the saved
    /// list, so that neither moves the text of a row once the store answers.
    #[test]
    fn the_saved_list_has_its_labels() {
        let label = |id: i64, owner_account_id, name: &str| Label {
            id,
            name: name.into(),
            color: "#2563eb".into(),
            keyword: String::new(),
            position: id,
            owner_account_id,
            is_auto: owner_account_id.is_none(),
            list_visibility: Default::default(),
        };
        let mut row = message();
        row.labels = vec![3, 4];
        let labels = [
            label(3, None, "News"),
            label(4, Some(7), "Travel"),
            label(5, Some(8), "Of an account that is gone"),
        ];
        let saved = WarmStartSnapshot::capture(WarmStartProjection {
            scope: PERSON_INBOX,
            inbox_count: 3,
            grouping: MailGrouping::Conversations,
            order: ListOrder::NewestFirst,
            columns: String::new(),
            next_cursor: None,
            accounts: &[account()],
            profile_accounts: None,
            messages: &[row],
            mailboxes: &[mailbox()],
            unified_mailboxes: &[],
            non_empty_views: &Default::default(),
            favorites: &[],
            labels: &labels,
        });
        let json = serde_json::to_string(&saved).unwrap();
        assert!(!json.contains("Of an account that is gone"));

        let harness = Harness::new();
        apply_warm_start_snapshot(
            &harness.app,
            &harness.state,
            harness.runtime.handle(),
            serde_json::from_str(&json).unwrap(),
        );
        assert!(harness.state.borrow().core.is_none());
        let rows = harness.app.get_mail_list_entries();
        let row = rows.iter().find(|entry| !entry.is_header).unwrap();
        let names: Vec<_> = row.email.labels.iter().map(|label| label.name).collect();
        assert_eq!(names, ["News", "Travel"]);
    }

    /// A list saved before it had labels still shows.
    #[test]
    fn a_saved_list_without_labels_still_shows() {
        let mut json = serde_json::to_value(single_account_snapshot()).unwrap();
        json.as_object_mut().unwrap().remove("labels").unwrap();
        let saved: WarmStartSnapshot = serde_json::from_value(json).unwrap();
        assert!(saved.is_valid() && saved.labels.is_empty());
    }

    #[test]
    fn warm_start_paints_accounts_and_rows_before_core_ready() {
        let harness = Harness::new();
        let app = &harness.app;
        let mut loading_frames = Vec::new();
        for theme in ["light", "dark"] {
            app.set_theme_mode(theme.into());
            let frame = harness.render(&format!("loading-{theme}"));
            assert!(
                frame.iter().any(|pixel| *pixel != frame[0]),
                "account discovery must display a loading view instead of a blank window"
            );
            loading_frames.push(frame);
        }

        harness.apply_single_account_snapshot();

        let state = &harness.state;
        assert!(app.get_startup_hydrated());
        assert!(!app.get_startup_ready());
        assert!(state.borrow().core.is_none());
        assert!(state.borrow().messages[0].html.is_none());
        assert_eq!(app.get_connected_accounts().row_count(), 1);
        assert_eq!(app.get_connected_accounts().row_data(0).unwrap().id, 7);
        assert_eq!(app.get_email_count(), 1);
        let listed = app
            .get_mail_list_entries()
            .iter()
            .filter(|entry| !entry.is_header)
            .map(|entry| entry.email.subject)
            .collect::<Vec<_>>();
        assert_eq!(listed, ["Cached subject"]);
        // The cached unified selection resolves to the only account's inbox,
        // which the sidebar lists first, without a unified section.
        assert_eq!(state.borrow().scope, PERSON_INBOX);
        assert_eq!(app.get_selected_scope(), PERSON_INBOX.to_string());
        assert_eq!(
            app.global::<crate::MailboxWords>().invoke_title(
                app.get_selected_scope_mailbox(),
                app.get_selected_scope_title()
            ),
            "Person / Inbox"
        );
        let rows = state.borrow().sidebar_rows.iter().collect::<Vec<_>>();
        assert_eq!(rows[0].kind, crate::SidebarRowKind::Account);
        assert!(!harness.shows_unified_inbox());
        assert_eq!(
            rows.iter()
                .filter(|row| row.kind == crate::SidebarRowKind::Folder)
                .count(),
            crate::StandardMailbox::ALL.len()
        );
        for (index, theme) in ["light", "dark"].into_iter().enumerate() {
            app.set_theme_mode(theme.into());
            assert_ne!(
                harness.render(&format!("cached-{theme}")),
                loading_frames[index]
            );
        }
        app.window().set_size(slint::PhysicalSize::new(390, 844));
        harness.render("cached-compact");
        assert!(
            !app.get_startup_ready(),
            "rendering cached mail must not unlock storage actions"
        );
    }

    /// The accounts of the last run show before the stored settings are read,
    /// and the system's question about notifications waits for those (#1647).
    #[test]
    fn a_launch_asks_about_notifications_only_once_it_knows_they_are_on() {
        use crate::notifications::{Alert, AlertId, Availability, Failure, HostFuture};
        use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct Host(AtomicUsize);

        impl crate::notifications::NotificationHost for Host {
            fn show(&self, alerts: Vec<Alert>) -> HostFuture<Vec<Result<(), Failure>>> {
                Box::pin(std::future::ready(vec![Ok(()); alerts.len()]))
            }

            fn withdraw(&self, _ids: Vec<AlertId>) -> HostFuture<()> {
                Box::pin(std::future::ready(()))
            }

            fn availability(&self) -> HostFuture<Availability> {
                // Once asked, the user has answered.
                let asked = self.0.load(Ordering::Relaxed) > 0;
                Box::pin(std::future::ready(if asked {
                    Availability::Allowed
                } else {
                    Availability::NotAsked
                }))
            }

            fn request_permission(&self) -> HostFuture<Availability> {
                self.0.fetch_add(1, Ordering::Relaxed);
                self.availability()
            }
        }

        let harness = Harness::new();
        let app = &harness.app;
        let host = Arc::new(Host::default());
        let today = chrono::Local::now().date_naive();
        let calendar = crate::calendar::LocalCalendarState::new(today);
        crate::notifications::ui::attach(
            app,
            &harness.state,
            &Rc::new(RefCell::new(calendar)),
            harness.runtime.handle(),
            Some(host.clone()),
        );
        let asked = || {
            harness.runtime.block_on(async {
                for _ in 0..10 {
                    tokio::task::yield_now().await;
                }
            });
            host.0.swap(0, Ordering::Relaxed)
        };
        let off = Settings {
            notifications_enabled: false,
            ..Settings::default()
        };

        harness.apply_single_account_snapshot();
        assert_eq!(asked(), 0, "the stored settings aren't read yet");
        harness.apply(&off, SettingsChange::Startup);
        harness.apply_single_account_snapshot();
        assert_eq!(asked(), 0, "notifications are off");

        // On, it asks for the accounts that show already.
        harness.apply(&Settings::default(), SettingsChange::Startup);
        assert_eq!(asked(), 1);

        // Without an account there is nothing to tell of, until the first.
        apply_connected_account_rows(app, Vec::new());
        harness.apply(&Settings::default(), SettingsChange::Startup);
        assert_eq!(asked(), 0);
        harness.apply_single_account_snapshot();
        assert_eq!(asked(), 1);

        // On a new phone, a backup brings an account and the setting.
        apply_connected_account_rows(app, Vec::new());
        assert!(app.get_notifications_enabled());
        let core_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let data = tempfile::tempdir().unwrap();
        let core = core_runtime
            .block_on(CoreMailSource::start(
                Paths::for_tests(&data.path().join("data")),
                Arc::new(DevelopmentFileCredentialStore::new(
                    data.path().join("credentials.json"),
                )),
                Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
            ))
            .unwrap();
        let backup = serde_json::json!({
            "format": flectar_mail_core::accounts::backup::FORMAT,
            "version": 1,
            "accounts": [{
                "email": "person@example.test",
                "provider": "imap",
                "authKind": "password",
                "username": "person",
                "jmapUrl": "",
                "imapHost": "mail.example.test",
                "imapPort": 993,
                "smtpHost": "mail.example.test",
                "smtpPort": 587
            }],
            "preferences": {"notificationsEnabled": false}
        });
        let source =
            crate::mail::backup::AccountBackup::parse(backup.to_string().as_bytes()).unwrap();
        let restored = core_runtime
            .block_on(crate::data_controller::restore_account_backup(
                source, &core,
            ))
            .unwrap();
        crate::data_controller::show_restored_backup(
            app,
            &harness.state,
            core_runtime.handle(),
            restored,
        )
        .unwrap();
        assert_eq!(app.get_connected_accounts().row_count(), 1);
        assert!(!app.get_notifications_enabled());
        assert_eq!(asked(), 0, "the backup has notifications off");
    }

    /// The mail kept from the last run looks ready while nothing takes a
    /// click yet, so a launch that takes long says so over it: after a
    /// second, and until the store is open.
    #[test]
    fn a_long_launch_says_so_over_the_saved_mail() {
        let harness = Harness::new();
        let app = &harness.app;
        app.set_theme_mode("light".into());
        harness.apply_single_account_snapshot();
        assert!(app.get_startup_hydrated() && !app.get_startup_ready());
        // A place inside the notice, beside its words, and what a notice is
        // drawn in on a light window.
        let shows_notice = |after: Duration| {
            harness.clock.set(harness.clock.get() + after);
            slint::platform::update_timers_and_animations();
            let size = app.window().size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            app.window().request_redraw();
            harness.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
            let place = pixels[742 * size.width as usize + 552];
            [place.r, place.g, place.b] == [0x30, 0x31, 0x33]
        };
        assert!(!shows_notice(Duration::ZERO));
        assert!(
            !shows_notice(Duration::from_millis(900)),
            "a launch of under a second says nothing"
        );
        assert!(shows_notice(Duration::from_millis(200)));
        assert!(shows_notice(Duration::from_secs(30)));
        app.set_startup_ready(true);
        assert!(
            !shows_notice(Duration::ZERO),
            "the notice goes once the store is open"
        );
    }

    /// The projected account folders must be usable in the compact drawer as
    /// well as the desktop sidebar once startup unlocks the shell.
    #[test]
    fn single_account_inbox_is_selectable_in_compact_and_desktop_layouts() {
        let harness = Harness::new();
        let app = &harness.app;
        harness.apply_single_account_snapshot();
        app.set_startup_ready(true);
        app.global::<crate::MotionSettings>().set_enabled(false);
        let selected = Rc::new(RefCell::new(String::new()));
        let clicked = selected.clone();
        app.on_select_scope(move |scope| *clicked.borrow_mut() = scope.to_string());
        app.window().set_size(slint::PhysicalSize::new(390, 844));
        for theme in ["light", "dark"] {
            app.set_theme_mode(theme.into());
            harness.render(&format!("ready-compact-{theme}"));
            harness.click(31., 29.);
            harness.render(&format!("ready-compact-drawer-{theme}"));
            selected.borrow_mut().clear();
            harness.click(140., 165.);
            assert_eq!(selected.borrow().parse(), Ok(PERSON_INBOX));
            app.window().set_size(slint::PhysicalSize::new(1320, 800));
            harness.render(&format!("ready-desktop-{theme}"));
            selected.borrow_mut().clear();
            harness.click(140., 209.);
            assert_eq!(selected.borrow().parse(), Ok(PERSON_INBOX));
            app.window().set_size(slint::PhysicalSize::new(390, 844));
        }
    }

    /// A favorite's row in its account knows it is one while the sidebar is
    /// searched too, so its menu takes it off.
    #[test]
    fn a_favorite_is_marked_in_its_account_while_folders_are_searched() {
        let harness = Harness::new();
        harness.apply_single_account_snapshot();
        let state = &harness.state;
        state.borrow_mut().favorites = vec![Favorite::Folder(1)];
        for query in ["", "Inbox"] {
            state.borrow_mut().folder_filter = query.into();
            crate::refresh_sidebar(state);
            let rows = Rc::clone(&state.borrow().sidebar_rows);
            let inbox = rows.iter().find(|row| {
                row.kind == crate::SidebarRowKind::Folder && row.mailbox.folder_id == 1
            });
            assert!(inbox.unwrap().mailbox.favorite, "searched for {query:?}");
        }
    }

    #[test]
    fn account_inventory_controls_the_unified_section_and_visible_selection() {
        let harness = Harness::new();
        harness.apply_single_account_snapshot();
        let state = &harness.state;
        // A second account counts even before its folders arrive, and even
        // when offline. Adding it keeps the account's own selection.
        let mut offline = account();
        offline.id = 8;
        offline.sync_state = "error".into();
        offline.sync_error = Some("Offline".into());
        let both = vec![account(), offline];
        assert!(!state.borrow_mut().set_connected_accounts(both.clone()));
        // Searching folders must not redefine that inventory.
        for query in ["", "Inbox", ""] {
            state.borrow_mut().folder_filter = query.into();
            crate::refresh_sidebar(state);
            assert_eq!(harness.shows_unified_inbox(), query.is_empty());
            assert_eq!(state.borrow().scope, PERSON_INBOX);
        }

        // A unified selection that would disappear moves to the survivor.
        state
            .borrow_mut()
            .set_scope(Scope::Unified(crate::StandardMailbox::Sent));
        assert!(state.borrow_mut().set_connected_accounts(vec![account()]));
        assert_eq!(
            state.borrow().scope,
            Scope::Account {
                account_id: 7,
                mailbox: crate::StandardMailbox::Sent,
            }
        );
        crate::refresh_sidebar(state);
        assert!(!harness.shows_unified_inbox());
        assert!(!state.borrow_mut().set_connected_accounts(both));
        crate::refresh_sidebar(state);
        assert!(harness.shows_unified_inbox());
    }

    fn account() -> Account {
        Account {
            id: 7,
            email: "person@example.com".into(),
            display_name: Some("Person".into()),
            name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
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

    fn message() -> mail::MailMessage {
        mail::MailMessage::from(mail::MailContent {
            id: 9,
            thread_id: Some(19),
            message_id: None,
            account_id: 7,
            account: "Person".into(),
            folder: "Inbox".into(),
            sender: "Sender".into(),
            to_others: false,
            address: "sender@example.net".into(),
            domain: "example.net".into(),
            initials: "S".into(),
            subject: "Cached subject".into(),
            preview: "Cached preview".into(),
            date_ms: 1_700_000_000_000,
            snoozed_until: None,
            send_at: None,
            send_error: None,
            send_uncertain: false,
            send_waiting: false,
            being_sent: false,
            reply_reminder_at: None,
            reply_reminder_due: false,
            to: "secret-recipient@example.com".into(),
            to_people: Vec::new(),
            cc_people: Vec::new(),
            reply_to_people: Vec::new(),
            reply_to_line: None,
            repeated_end: Default::default(),
            label: "UNREAD".into(),
            unread: true,
            starred: false,
            has_attachments: false,
            message_count: 2,
            has_replied: true,
            high_importance: false,
            is_outgoing: false,
            labels: Vec::new(),
            html: Some("<p>body must not enter warm cache</p>".into()),
            html_part: true,
            text: Some("Plain body must not enter warm cache".into()),
            attachments: Vec::new(),
            body_pending: false,
            body_failure: String::new(),
            sender_verification: "domain".into(),
            remote_image_sender: None,
            can_unsubscribe: false,
            can_block: false,
            reply_list: None,
            in_drafts: false,
            in_scheduled: false,
            in_shared_mailbox: false,
            sender_blocked: false,
            text_repair: Default::default(),
            invitation: None,
            receipt: None,
            returned_receipts: Vec::new(),
            refused_recipients: Vec::new(),
            verification_code: Some("48291375".into()),
            account_uses_labels: true,
            first_attachment: Some(flectar_mail_core::models::AttachmentMeta {
                id: 3,
                filename: Some("cached-file-name.pdf".into()),
                mime_type: Some("application/pdf".into()),
                size: Some(42),
                is_inline: false,
                in_body: false,
                holds_files: false,
                inside_message: false,
            }),
            attachment_total: 1,
            details: None,
            detached: false,
            rights: Default::default(),
            in_trash: Default::default(),
            from_trash: false,
            archivable: Default::default(),
            archive_list: Default::default(),
        })
    }

    fn mailbox() -> mail::MailboxEntry {
        mail::MailboxEntry {
            account_id: 7,
            folder_id: 1,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: true,
            is_selectable: true,
            can_create_children: true,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            label: "Inbox".into(),
            scope: Some(PERSON_INBOX),
            context: "Person".into(),
            detail: "person@example.com".into(),
            avatar: "P".into(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 3,
            mail_rights: Default::default(),
        }
    }

    #[tokio::test]
    async fn warm_start_round_trip_excludes_bodies_and_recipient_details() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("warm.json");
        let accounts = [account()];
        let messages = [message()];
        let mailboxes = [mailbox()];
        let snapshot = WarmStartSnapshot::capture(WarmStartProjection {
            scope: PERSON_INBOX,
            inbox_count: 3,
            grouping: MailGrouping::Messages,
            order: ListOrder::NewestFirst,
            columns: String::new(),
            next_cursor: Some(WarmStartCursor::Message(MessageCursor {
                date: 123,
                message_id: 9,
            })),
            accounts: &accounts,
            profile_accounts: Some(&[7]),
            messages: &messages,
            mailboxes: &mailboxes,
            unified_mailboxes: &[],
            non_empty_views: &Default::default(),
            favorites: &[],
            labels: &[],
        });

        write_warm_start_snapshot(&path, &snapshot).unwrap();
        let bytes = tokio::fs::read(&path).await.unwrap();
        let json = String::from_utf8(bytes).unwrap();
        assert!(!json.contains("body must not enter"));
        assert!(!json.contains("secret-recipient"));
        assert!(!json.contains("48291375"));
        assert!(!json.contains("cached-file-name"));

        let restored = read_saved_list(&path).snapshot.unwrap();
        assert_eq!(restored.scope, PERSON_INBOX);
        assert_eq!(restored.grouping, MailGrouping::Messages);
        assert_eq!(
            restored.next_cursor,
            Some(WarmStartCursor::Message(MessageCursor {
                date: 123,
                message_id: 9,
            }))
        );
        assert_eq!(restored.profile_accounts, Some(vec![7]));
        assert_eq!(restored.messages.len(), 1);
        let restored_message = mail::MailMessage::from(restored.messages[0].clone());
        assert_eq!(restored_message.subject, "Cached subject");
        assert!(restored_message.has_replied);
        assert!(restored_message.html.is_none());
        assert!(restored_message.body_pending);
        assert!(restored_message.verification_code.is_none());
        assert!(restored_message.account_uses_labels);
    }

    impl Harness {
        /// With an account and its inbox, as they are once the core is open.
        fn with_mail() -> Self {
            let harness = Self::new();
            {
                let mut state = harness.state.borrow_mut();
                state.connected_accounts = vec![account()];
                state.messages = vec![message()];
                state.scope = PERSON_INBOX;
            }
            harness
        }

        fn after(&self, time: Duration) {
            self.clock.set(self.clock.get() + time);
            slint::platform::update_timers_and_animations();
        }

        /// What is saved for the next start, once every write asked for so
        /// far is done.
        fn saved(&self) -> Option<Box<WarmStartSnapshot>> {
            let writer = self.state.borrow().warm_start_cache.clone();
            for _ in 0..10_000 {
                let file = writer.file.lock().unwrap();
                if file.newest == writer.asked.load(Ordering::Relaxed) {
                    return read_saved_list(&writer.path).snapshot;
                }
                drop(file);
                std::thread::sleep(Duration::from_millis(1));
            }
            panic!("the list was not written");
        }

        fn writes(&self) -> u64 {
            let writer = self.state.borrow().warm_start_cache.clone();
            writer.asked.load(Ordering::Relaxed)
        }
    }

    #[test]
    fn many_changes_save_the_newest_list_once() {
        let harness = Harness::with_mail();
        for count in 1..=5 {
            harness.state.borrow_mut().inbox_count = count;
            note_warm_start_change(&harness.state);
            harness.after(Duration::from_millis(300));
        }
        assert_eq!(harness.writes(), 0);
        assert!(harness.saved().is_none());
        harness.after(Duration::from_millis(500));
        assert_eq!(harness.saved().unwrap().inbox_count, 5);
        harness.after(Duration::from_secs(60));
        assert_eq!(harness.writes(), 1);
    }

    #[test]
    fn an_unchanged_list_is_not_written_again() {
        let harness = Harness::with_mail();
        note_warm_start_change(&harness.state);
        harness.after(WARM_START_DELAY);
        assert!(harness.saved().is_some());
        let path = harness.state.borrow().warm_start_cache.path.clone();
        std::fs::remove_file(&path).unwrap();

        note_warm_start_change(&harness.state);
        harness.after(WARM_START_DELAY);
        assert!(harness.saved().is_none());

        harness.state.borrow_mut().messages[0].unread ^= true;
        note_warm_start_change(&harness.state);
        harness.after(WARM_START_DELAY);
        assert!(harness.saved().is_some());
    }

    #[test]
    fn closing_saves_the_list_that_waits() {
        let harness = Harness::with_mail();
        let path = harness.state.borrow().warm_start_cache.path.clone();
        harness.state.borrow().save_warm_start(true);
        assert!(!path.exists());
        note_warm_start_change(&harness.state);
        harness.state.borrow().save_warm_start(true);
        assert!(path.exists());
        harness.after(WARM_START_DELAY);
        assert_eq!(harness.writes(), 1);
    }

    #[test]
    fn only_a_list_that_belongs_to_its_mailbox_is_saved() {
        let harness = Harness::with_mail();
        note_warm_start_change(&harness.state);
        // Another mailbox is chosen, and its messages aren't here yet.
        harness.state.borrow_mut().scope = Scope::UNIFIED_INBOX;
        harness.after(WARM_START_DELAY);
        assert_eq!(harness.writes(), 0);
        note_warm_start_change(&harness.state);
        harness.state.borrow_mut().query = "invoice".into();
        harness.after(WARM_START_DELAY);
        assert_eq!(harness.writes(), 0);
    }

    #[test]
    fn a_removed_account_leaves_the_saved_list_at_once() {
        let harness = Harness::with_mail();
        let mut other = account();
        other.id = 8;
        harness.state.borrow_mut().connected_accounts.push(other);
        note_warm_start_change(&harness.state);
        harness.after(WARM_START_DELAY);
        assert_eq!(harness.saved().unwrap().accounts.len(), 2);

        // Of two accounts one goes: the list without it is saved.
        harness.state.borrow_mut().connected_accounts.pop();
        note_warm_start_change(&harness.state);
        assert_eq!(harness.saved().unwrap().accounts.len(), 1);

        // The last one goes, also with a change still waiting.
        harness.state.borrow_mut().inbox_count = 9;
        note_warm_start_change(&harness.state);
        harness.state.borrow_mut().connected_accounts.clear();
        note_warm_start_change(&harness.state);
        assert!(harness.saved().is_none());
        harness.after(WARM_START_DELAY);
        assert!(harness.saved().is_none());
    }

    #[test]
    fn an_account_removed_during_a_search_clears_the_saved_list() {
        let harness = Harness::with_mail();
        let mut other = account();
        other.id = 8;
        harness.state.borrow_mut().connected_accounts.push(other);
        note_warm_start_change(&harness.state);
        harness.after(WARM_START_DELAY);
        assert!(harness.saved().is_some());
        harness.state.borrow_mut().query = "invoice".into();
        harness.state.borrow_mut().connected_accounts.pop();
        note_warm_start_change(&harness.state);
        assert!(harness.saved().is_none());
    }

    /// Version 3 keyed account mailboxes by display name; such a cache is a
    /// miss rather than a selection of the wrong mailbox.
    #[test]
    fn a_list_in_the_previous_format_is_not_shown() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("warm.json");
        let mut json = serde_json::to_value(single_account_snapshot()).unwrap();
        json["format_version"] = 3.into();
        json["scope"] = "Person / Inbox".into();
        std::fs::write(&path, json.to_string()).unwrap();

        let list = read_saved_list(&path);
        assert!(list.snapshot.is_none() && list.broken);
    }

    #[tokio::test]
    async fn warm_start_projection_is_bounded_to_the_visible_page() {
        let messages = (0..100)
            .map(|id| {
                let mut value = message();
                value.id = id;
                value
            })
            .collect::<Vec<_>>();
        let accounts = [account()];
        let mailboxes = [mailbox()];
        let snapshot = WarmStartSnapshot::capture(WarmStartProjection {
            scope: Scope::UNIFIED_INBOX,
            inbox_count: messages.len(),
            grouping: MailGrouping::Conversations,
            order: ListOrder::NewestFirst,
            columns: String::new(),
            next_cursor: None,
            accounts: &accounts,
            profile_accounts: None,
            messages: &messages,
            mailboxes: &mailboxes,
            unified_mailboxes: &[],
            non_empty_views: &Default::default(),
            favorites: &[],
            labels: &[],
        });

        assert_eq!(snapshot.messages.len(), MAX_WARM_START_MESSAGES);
    }

    #[test]
    fn benchmark_warm_cache_fixture_matches_the_current_format() {
        // CI's startup benchmark copies this folder into the cache directory
        // of every run, so the file has to carry the name startup reads.
        let fixture = Paths::new(
            PathBuf::new(),
            Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/benchmarks/warm-cache"),
        )
        .warm_start_file();
        let snapshot: WarmStartSnapshot =
            serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();

        assert!(snapshot.is_valid());
        assert_eq!(snapshot.messages.len(), 3);
        // Caches written before profiles filtered mail show every account.
        assert_eq!(snapshot.profile_accounts, None);
        assert_eq!(snapshot.grouping, MailGrouping::Conversations);
        assert!(snapshot.messages.iter().all(|message| {
            snapshot
                .accounts
                .iter()
                .any(|account| account.id == message.account_id)
        }));
    }

    #[test]
    fn startup_applies_the_saved_reduce_motion_choice() {
        let harness = Harness::new();
        let app = &harness.app;
        assert_eq!(
            app.global::<crate::MotionSettings>().get_preference(),
            "system"
        );
        let settings = Settings {
            reduce_motion: flectar_mail_core::models::ReduceMotion::On,
            ..Settings::default()
        };

        harness.apply(&settings, SettingsChange::Startup);

        assert_eq!(app.global::<crate::MotionSettings>().get_preference(), "on");
        assert!(app.global::<crate::MotionSettings>().get_enabled());

        let settings = Settings {
            reduce_motion: flectar_mail_core::models::ReduceMotion::NoAnimations,
            ..Settings::default()
        };
        harness.apply(&settings, SettingsChange::Startup);

        let motion = app.global::<crate::MotionSettings>();
        assert_eq!(motion.get_preference(), "none");
        assert!(!motion.get_enabled());
        assert!(motion.get_reduced());
    }

    #[test]
    fn startup_applies_the_saved_interface_text_size() {
        use flectar_mail_core::models::InterfaceTextSize;
        let harness = Harness::new();
        let app = &harness.app;
        assert_eq!(app.global::<crate::InterfaceText>().get_size(), "default");
        let system = app.get_base_text_size();
        let settings = Settings {
            interface_text_size: InterfaceTextSize::Large,
            ..Settings::default()
        };

        harness.apply(&settings, SettingsChange::Startup);

        assert_eq!(app.global::<crate::InterfaceText>().get_size(), "large");
        assert_eq!(
            app.get_interface_text_size(),
            system * InterfaceTextSize::Large.factor()
        );
    }

    #[test]
    fn startup_applies_the_saved_read_receipts_choice() {
        let harness = Harness::new();
        let app = &harness.app;
        assert_eq!(app.global::<crate::ReadReceipts>().get_policy(), "never");
        let settings = Settings {
            read_receipts: flectar_mail_core::models::ReadReceiptPolicy::Ask,
            ..Settings::default()
        };

        harness.apply(&settings, SettingsChange::Startup);

        assert_eq!(app.global::<crate::ReadReceipts>().get_policy(), "ask");
    }

    /// A backup restore shows every saved choice, and a data reset every
    /// default, not only the choices each used to list (#794).
    #[test]
    fn a_restore_and_a_reset_show_every_saved_choice() {
        use flectar_mail_core::models::{
            AddInvitations, BackgroundSettings, CustomTheme, ReduceMotion, SwipeAction,
        };
        let harness = Harness::new();
        let app = &harness.app;
        harness.apply(&Settings::default(), SettingsChange::Startup);
        let restored = Settings {
            theme_preset: "custom".into(),
            custom_theme: CustomTheme {
                dark_surface: "#202020".into(),
                ..CustomTheme::default()
            },
            keep_messages_open: true,
            undo_send_seconds: 30,
            group_mail_by_date: false,
            add_invitations: AddInvitations::Answered,
            swipe_left_action: SwipeAction::Trash,
            swipe_right_action: SwipeAction::None,
            remove_link_tracking: false,
            sync_sign_ins: false,
            reduce_motion: ReduceMotion::On,
            notifications_enabled: false,
            notification_open_in_window: true,
            single_key_shortcuts: false,
            sync_interval_minutes: 15,
            background: BackgroundSettings {
                show_tray_icon: false,
                keep_running_on_close: true,
                start_in_background: true,
                hide_dock_icon: true,
            },
            ..Settings::default()
        };

        harness.apply(&restored, SettingsChange::Restored);

        let theme = app.global::<AppTheme>();
        assert_eq!(theme.get_preset(), "custom");
        assert_eq!(
            theme.get_custom_dark_surface(),
            slint::Color::from_rgb_u8(0x20, 0x20, 0x20)
        );
        assert!(app.get_keep_messages_open());
        assert_eq!(app.get_undo_send_seconds(), 30);
        assert!(!app.get_group_mail_by_date());
        assert_eq!(app.global::<InvitationSettings>().get_add(), "answered");
        let swipes = app.global::<SwipeSettings>();
        assert_eq!(swipes.get_left(), "trash");
        assert_eq!(swipes.get_right(), "none");
        assert!(!app.global::<crate::LinkTracking>().get_remove());
        assert!(!app.global::<SyncUi>().get_sync_sign_ins());
        assert_eq!(app.global::<crate::MotionSettings>().get_preference(), "on");
        assert!(!app.get_notifications_enabled());
        assert!(app.get_notification_open_in_window());
        assert!(!app.global::<crate::Shortcuts>().get_single_keys());
        assert_eq!(app.get_sync_interval_minutes(), 15);
        assert!(!app.get_show_tray_icon());
        assert_eq!(app.get_keep_running_on_close(), cfg!(desktop));
        assert_eq!(app.get_start_in_background(), cfg!(desktop));
        assert_eq!(app.get_hide_dock_icon(), cfg!(target_os = "macos"));

        // A data reset deletes the saved settings.
        harness.apply(&Settings::default(), SettingsChange::Reset);

        assert_eq!(theme.get_preset(), "default");
        assert_eq!(
            theme.get_custom_dark_surface(),
            slint::Color::from_rgb_u8(0x18, 0x19, 0x1A)
        );
        assert!(!app.get_keep_messages_open());
        assert_eq!(app.get_undo_send_seconds(), 10);
        assert!(app.get_group_mail_by_date());
        assert_eq!(app.global::<InvitationSettings>().get_add(), "known");
        assert_eq!(swipes.get_left(), "archive");
        assert_eq!(swipes.get_right(), "toggle_read");
        assert!(app.global::<crate::LinkTracking>().get_remove());
        assert!(app.global::<SyncUi>().get_sync_sign_ins());
        assert_eq!(
            app.global::<crate::MotionSettings>().get_preference(),
            "system"
        );
        assert!(app.get_notifications_enabled());
        assert!(!app.get_notification_open_in_window());
        assert!(app.global::<crate::Shortcuts>().get_single_keys());
        assert_eq!(app.get_sync_interval_minutes(), 5);
        assert!(!app.get_show_tray_icon());
        assert!(!app.get_keep_running_on_close());
        assert!(!app.get_start_in_background());
        assert!(!app.get_hide_dock_icon());
    }

    /// Another device's change shows the choices that sync and leaves those
    /// that stay on each device as they are (#794).
    #[test]
    fn a_synced_change_leaves_this_devices_own_choices() {
        use flectar_mail_core::models::{InterfaceTextSize, ReduceMotion};
        let harness = Harness::new();
        let app = &harness.app;
        let here = Settings {
            reduce_motion: ReduceMotion::On,
            interface_text_size: InterfaceTextSize::Large,
            notifications_enabled: false,
            notification_open_in_window: true,
            single_key_shortcuts: false,
            plain_text_fixed_width: !Settings::default().plain_text_fixed_width,
            workspace_list_pane_width: 500,
            ..Settings::default()
        };
        harness.apply(&here, SettingsChange::Startup);
        let elsewhere = Settings {
            theme_preset: "purple".into(),
            keep_messages_open: true,
            undo_send_seconds: 0,
            remove_link_tracking: false,
            ..Settings::default()
        };

        harness.apply(&elsewhere, SettingsChange::Synced);

        assert_eq!(app.global::<AppTheme>().get_preset(), "purple");
        assert!(app.get_keep_messages_open());
        assert_eq!(app.get_undo_send_seconds(), 0);
        assert!(!app.global::<crate::LinkTracking>().get_remove());
        assert_eq!(app.global::<crate::MotionSettings>().get_preference(), "on");
        assert_eq!(app.global::<crate::InterfaceText>().get_size(), "large");
        assert!(!app.get_notifications_enabled());
        assert!(app.get_notification_open_in_window());
        assert!(!app.global::<crate::Shortcuts>().get_single_keys());
        assert_eq!(
            app.get_plain_text_fixed_width(),
            here.plain_text_fixed_width
        );
        assert_eq!(app.get_workspace_list_pane_width(), 500.0);
    }

    /// An unsaved palette survives a synced change that leaves the palette
    /// alone, and ends when another device changes the palette itself
    /// (#943).
    #[test]
    fn a_synced_palette_change_ends_an_unsaved_draft() {
        use flectar_mail_core::models::CustomTheme;
        let harness = Harness::new();
        let app = &harness.app;
        let theme = app.global::<AppTheme>();
        let draft = app.global::<ThemeDraft>();
        let mut saved = Settings {
            theme: "light".into(),
            theme_preset: "custom".into(),
            custom_theme: CustomTheme {
                light_primary: "#1122AA".into(),
                ..CustomTheme::default()
            },
            ..Settings::default()
        };
        harness.apply(&saved, SettingsChange::Startup);
        let saved_color = theme.get_custom_light_primary();
        assert_eq!(saved_color, slint::Color::from_rgb_u8(0x11, 0x22, 0xaa));

        // The editor previews an unsaved color.
        draft.invoke_begin();
        let unsaved = slint::Color::from_rgb_u8(0xff, 0x00, 0x00);
        theme.set_custom_light_primary(unsaved);
        assert!(draft.get_dirty());

        // A mode change applies even while editing. The same color can
        // arrive with a different spelling.
        saved.theme = "dark".into();
        saved.custom_theme.light_primary = "#1122aa".into();
        harness.apply(&saved, SettingsChange::Synced);
        assert_eq!(app.get_theme_mode(), "dark");
        assert_eq!(theme.get_custom_light_primary(), unsaved);
        assert!(draft.get_dirty());

        // A change in the other mode replaces the whole palette. Closing
        // Settings must leave the new colors on screen.
        saved.custom_theme.dark_border = "#445566".into();
        harness.apply(&saved, SettingsChange::Synced);
        assert!(!draft.get_dirty());
        draft.invoke_revert();
        assert_eq!(theme.get_custom_light_primary(), saved_color);
        assert_eq!(
            theme.get_custom_dark_border(),
            slint::Color::from_rgb_u8(0x44, 0x55, 0x66)
        );
    }

    #[test]
    fn a_restore_keeps_edits_to_the_default_colors_until_a_data_reset() {
        let harness = Harness::new();
        let theme = harness.app.global::<AppTheme>();
        let draft = harness.app.global::<ThemeDraft>();
        let mut saved = Settings {
            theme_preset: "custom".into(),
            ..Settings::default()
        };
        harness.apply(&saved, SettingsChange::Startup);
        let default = theme.get_custom_light_primary();
        draft.invoke_begin();
        let unsaved = slint::Color::from_rgb_u8(0xff, 0, 0);
        theme.set_custom_light_primary(unsaved);

        saved.show_avatars = !saved.show_avatars;
        harness.apply(&saved, SettingsChange::Restored);
        assert_eq!(harness.app.get_show_avatars(), saved.show_avatars);
        assert!(draft.get_dirty());
        assert_eq!(theme.get_custom_light_primary(), unsaved);

        harness.apply(&Settings::default(), SettingsChange::Reset);
        assert!(!draft.get_dirty());
        assert_eq!(theme.get_custom_light_primary(), default);
    }

    /// Keys changed on a device with this operating system replace the
    /// defaults here, and keys changed on another system don't.
    #[test]
    fn synced_keyboard_shortcuts_apply_for_this_system_only() {
        use std::collections::BTreeMap;
        let harness = Harness::new();
        let app = &harness.app;
        harness.apply(&Settings::default(), SettingsChange::Startup);
        let shortcuts = app.global::<crate::Shortcuts>();
        let parts = |list: slint::ModelRc<crate::Shortcut>| -> Vec<Vec<String>> {
            list.iter()
                .map(|shortcut| shortcut.keys.to_parts().map(str::to_owned).collect())
                .collect()
        };
        assert_eq!(parts(shortcuts.get_archive()), [["a"]]);
        let here = crate::shortcuts::system();
        let other = if here == "windows" {
            "linux"
        } else {
            "windows"
        };
        let mut keyboard_shortcuts = BTreeMap::new();
        keyboard_shortcuts.insert(
            here.to_owned(),
            BTreeMap::from([("archive".to_owned(), vec![vec!["e".to_owned()]])]),
        );
        keyboard_shortcuts.insert(
            other.to_owned(),
            BTreeMap::from([("spam".to_owned(), Vec::new())]),
        );
        let elsewhere = Settings {
            keyboard_shortcuts,
            ..Settings::default()
        };

        harness.apply(&elsewhere, SettingsChange::Synced);
        assert_eq!(parts(shortcuts.get_archive()), [["e"]]);
        assert_eq!(parts(shortcuts.get_spam()), [["j"]]);

        // Gone from the settings, the change gives way to the defaults.
        harness.apply(&Settings::default(), SettingsChange::Synced);
        assert_eq!(parts(shortcuts.get_archive()), [["a"]]);
    }

    #[test]
    fn remote_image_exceptions_follow_sync_and_ignore_cached_badges() {
        use flectar_mail_core::remote_images::RemoteImageRule;

        let harness = Harness::new();
        let mut settings = Settings::default();
        let mut mail = message();
        let sender = RemoteImageRule::parse(&mail.address).unwrap();
        assert!(
            settings
                .remote_image_senders
                .extend(std::slice::from_ref(&sender))
        );
        harness.apply(&settings, SettingsChange::Startup);
        let allowed = |mail: &MailMessage| harness.state.borrow().allow_remote_images(mail, false);
        // The warm cache has a badge but no message-level permission.
        assert!(!allowed(&mail));
        mail.remote_image_sender = Some(sender);
        assert_eq!(allowed(&mail), cfg!(feature = "remote-content"));
        mail.sender_blocked = true;
        assert!(!allowed(&mail));
        mail.sender_blocked = false;
        harness.apply(&Settings::default(), SettingsChange::Synced);
        assert!(!allowed(&mail));
        assert_eq!(
            harness
                .app
                .global::<crate::RemoteImages>()
                .get_senders()
                .row_count(),
            0
        );
    }

    /// Remote images turned off by a restore, a reset or another device stop
    /// loading, through their switch's own handler. Startup sets them up
    /// with the mail store instead.
    #[test]
    fn remote_images_turned_off_go_through_their_switch() {
        let harness = Harness::new();
        let app = &harness.app;
        let switched = Rc::new(RefCell::new(Vec::new()));
        let calls = Rc::clone(&switched);
        app.on_set_remote_images(move |enabled| calls.borrow_mut().push(enabled));
        app.set_remote_images_enabled(true);

        harness.apply(&Settings::default(), SettingsChange::Startup);
        assert!(switched.borrow().is_empty());

        for change in [
            SettingsChange::Restored,
            SettingsChange::Reset,
            SettingsChange::Synced,
        ] {
            harness.apply(&Settings::default(), change);
            assert_eq!(switched.take(), [false]);
        }
    }

    #[test]
    fn the_first_frame_shows_the_saved_presentation() {
        use flectar_mail_core::models::{
            Corners, FirstWeekday, InterfaceTextSize, ListDensity, MessageAppearance, ReduceMotion,
            TimeFormat,
        };
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless(window.clone(), clock.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        let (width, height) = (1320, 800);
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        let system_text_size = app.get_base_text_size();
        let settings = Settings {
            theme: "dark".into(),
            theme_preset: "teal".into(),
            message_appearance: MessageAppearance::Light,
            reduce_motion: ReduceMotion::On,
            interface_text_size: InterfaceTextSize::Large,
            corners: Corners::Square,
            time_format: TimeFormat::TwelveHour,
            first_weekday: FirstWeekday::Sunday,
            monochrome_sidebar_icons: true,
            show_avatars: false,
            list_density: ListDensity::Compact,
            preview_lines: 2,
            group_mail_by_date: false,
            show_tabs: false,
            conversation_view: false,
            notification_open_in_window: true,
            show_account_badges: true,
            workspace_layout: "minimal".into(),
            ..Settings::default()
        };

        // As startup does, before the window is first shown.
        apply_presentation(&app, &settings, SettingsChange::Startup);
        assert!(app.get_notification_open_in_window());
        app.show().unwrap();

        assert_eq!(app.get_theme_mode(), "dark");
        assert_eq!(app.global::<AppTheme>().get_preset(), "teal");
        assert_eq!(app.global::<MessageColors>().get_preference(), "light");
        assert_eq!(app.global::<crate::MotionSettings>().get_preference(), "on");
        assert_eq!(app.global::<crate::InterfaceText>().get_size(), "large");
        assert_eq!(
            app.get_interface_text_size(),
            system_text_size * InterfaceTextSize::Large.factor()
        );
        assert_eq!(app.global::<crate::LayoutMetrics>().get_corners(), "square");
        assert_eq!(app.get_time_format(), "12h");
        assert_eq!(app.get_first_weekday(), "sunday");
        assert!(app.get_monochrome_sidebar_icons());
        assert!(!app.get_show_avatars());
        assert!(app.get_mail_compact_rows());
        assert_eq!(app.get_mail_preview_lines(), 2);
        assert!(!app.get_group_mail_by_date());
        assert!(!app.get_show_tabs());
        assert!(!app.get_conversation_view());
        assert!(app.get_show_account_markers());
        assert_eq!(app.get_workspace_layout(), "minimal");

        // The color scheme follows the theme in a changed handler. The event
        // loop runs those before it draws, as here before the first frame.
        let brightness = || {
            slint::platform::update_timers_and_animations();
            app.window().request_redraw();
            let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, width as usize);
            });
            pixels
                .iter()
                .map(|pixel| u64::from(pixel.r) + u64::from(pixel.g) + u64::from(pixel.b))
                .sum::<u64>()
        };
        let first_frame = brightness();
        assert!(app.global::<AppTheme>().get_dark());
        app.set_theme_mode("light".into());
        brightness();
        // Some controls fade to their new colors.
        clock.set(clock.get() + Duration::from_secs(1));
        let light_frame = brightness();
        assert!(
            first_frame * 2 < light_frame,
            "the first frame is not dark: {first_frame} against {light_frame}"
        );
    }
}
