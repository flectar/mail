//! Selecting all of a mail list, the rows it hasn't loaded yet included
//! (#710).
//!
//! Select all, the box above the list or Ctrl+A, takes in the whole list, as
//! it does in lists on the desktop. A list loads only as far as it was
//! scrolled, so the rest is read here page by page, as the list itself reads
//! it and through the same filter. Rows unchecked since stay out of the
//! selection, and so does mail that arrived since. An action that reaches
//! past the loaded rows asks first and says how much mail it takes. Once
//! confirmed it reads the list again and acts on the selected mail still in
//! it. Showing another list, clearing the checks or acting ends the
//! selection.

use super::*;
use flectar_mail_core::models::ArchiveFrom;
use move_picker::{MoveTarget, PickerMode};

/// The rows one page of a read takes: the most the core lists at once.
const PAGE: i64 = 200;

/// A row of the whole list: what acting on it takes.
#[derive(Clone, Debug, PartialEq)]
struct ListedRow {
    id: i32,
    target: MailTarget,
    account_id: i64,
    unread: bool,
    starred: bool,
    labels: Box<[i64]>,
    rights: RowRights,
    in_trash: InTrash,
    archives: Option<ArchiveFrom>,
    deletes_for_good: bool,
    account_uses_labels: bool,
}

impl ListedRow {
    /// A row the core lists, which actions can reach.
    fn of(row: &MailMessage) -> Option<Self> {
        Some(Self {
            id: row.id,
            target: MailTarget::of(row)?,
            account_id: row.account_id,
            unread: row.unread,
            starred: row.starred,
            labels: row.labels.clone().into_boxed_slice(),
            rights: row.rights,
            in_trash: row.in_trash,
            archives: row.archives(),
            deletes_for_good: row.deletes_for_good(),
            account_uses_labels: row.account_uses_labels,
        })
    }

    /// What a label's key goes by.
    fn labeled(&self) -> label_keys::Labeled<'_> {
        label_keys::Labeled {
            account_id: self.account_id,
            rights: self.rights,
            labels: &self.labels,
        }
    }

    /// The row as the list has it, with only what a move reads: `folder` is
    /// what the list calls its mailbox, and `account` names the account.
    fn message(&self, folder: &str, account: &str) -> MailMessage {
        let (thread_id, message_id) = match self.target {
            MailTarget::Thread(thread_id)
            | MailTarget::Drafts(thread_id)
            | MailTarget::Scheduled(thread_id) => (thread_id, None),
            MailTarget::Message { id, thread_id } => (thread_id, Some(id)),
        };
        let of_drafts = matches!(self.target, MailTarget::Drafts(_))
            || message_id.is_some() && self.rights.unsent;
        let label = if of_drafts { "DRAFT" } else { "" };
        MailMessage {
            id: self.id,
            thread_id: Some(thread_id),
            message_id,
            account_id: self.account_id,
            account: account.to_owned(),
            folder: folder.to_owned(),
            label: label.to_owned(),
            in_scheduled: matches!(self.target, MailTarget::Scheduled(_)),
            unread: self.unread,
            starred: self.starred,
            labels: self.labels.to_vec(),
            rights: self.rights,
            in_trash: self.in_trash,
            account_uses_labels: self.account_uses_labels,
            ..MailMessage::default()
        }
    }
}

/// All of a list's rows, in its order, as one read found them.
#[derive(Default)]
struct Listed {
    rows: Vec<ListedRow>,
    ids: HashSet<i32>,
    /// What the list calls its mailbox, which moves read from each row.
    folder: String,
}

impl Listed {
    /// Takes in a page of the list's rows, those `list`'s filter keeps.
    fn take(&mut self, rows: &[MailMessage], list: &ListKey) {
        if self.folder.is_empty()
            && let Some(row) = rows.first()
        {
            self.folder.clone_from(&row.folder);
        }
        for row in filtered_messages(rows, list.scope, "", &list.filter, None) {
            // Mail that arrives as the list is read can move a row past the
            // page that read it, which lists it again.
            if let Some(row) = ListedRow::of(row)
                && self.ids.insert(row.id)
            {
                self.rows.push(row);
            }
        }
    }
}

/// A list as the mail view shows it: its mailbox, its search and its filter.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ListKey {
    scope: Scope,
    // The anchor can stay the same when another account's folder changes.
    profile_folders: Vec<(i64, i64)>,
    query: String,
    filter: String,
}

impl ListKey {
    fn of(state: &InboxState) -> Self {
        let mut profile_folders = match state.scope {
            Scope::ProfileFolder(id) if state.query.trim().is_empty() => {
                profile_folders::shown(state, id).to_vec()
            }
            _ => Vec::new(),
        };
        profile_folders.sort_unstable();
        Self {
            scope: state.scope,
            profile_folders,
            query: state.query.clone(),
            filter: state.search_filter.clone(),
        }
    }

    // Both the first read and the one after confirmation can span a change
    // on the server. Never take a page from a replacement folder.
    fn keeps_sources(&self, rows: &[MailMessage]) -> bool {
        !matches!(self.scope, Scope::ProfileFolder(_))
            || !self.query.trim().is_empty()
            || rows.iter().all(|row| {
                matches!(row.archive_list, mail::ArchiveList::Folder(folder)
                    if self.profile_folders.binary_search(&(row.account_id, folder)).is_ok())
            })
    }

    /// A search or a filter narrows the list.
    fn narrowed(&self) -> bool {
        !self.query.trim().is_empty() || self.filter != "All mail"
    }
}

/// The mail an action that waits for the user's answer acts on, and the
/// list it was selected in.
struct Asked {
    list: ListKey,
    operations: Vec<(i32, MailTarget, mail_work::Operation)>,
}

/// What waits for the read of the list to land.
type Waiting = Box<dyn FnOnce(&AppWindow)>;

#[derive(Default)]
pub(super) struct WholeList {
    /// Counts the reads and the ends of a selection, so that a read for one
    /// that ended never lands.
    generation: u64,
    /// The list all of which is selected, but `except`.
    list: Option<ListKey>,
    /// The read under way.
    task: Option<tokio::task::AbortHandle>,
    /// The list's rows, once read.
    listed: Option<Listed>,
    /// The rows unchecked since.
    except: HashSet<i32>,
    /// The action asked for before the first read landed.
    waiting: Option<Waiting>,
    asking: Option<Asked>,
}

impl WholeList {
    /// Ends the selection of all of the list: a read under way stops and
    /// never lands.
    fn end(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    /// Selects all of `list`. Returns the read to start, unless the one
    /// under way will do.
    fn select(&mut self, list: ListKey) -> Option<u64> {
        if self.list.as_ref() != Some(&list) {
            self.end();
            self.list = Some(list);
        }
        self.except.clear();
        if self.task.is_some() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        Some(self.generation)
    }

    /// The list's rows still selected, once it is read.
    fn rows(&self) -> impl Iterator<Item = &ListedRow> + Clone {
        self.listed
            .iter()
            .flat_map(|listed| &listed.rows)
            .filter(|row| !self.except.contains(&row.id))
    }

    /// The selected rows that `checked`, the loaded rows checked, adds to
    /// all of the list: mail that arrived since it was read.
    fn more<'a>(&'a self, checked: &'a HashSet<i32>) -> impl Iterator<Item = i32> + 'a {
        let listed = self.listed.as_ref();
        checked
            .iter()
            .copied()
            .filter(move |id| listed.is_some_and(|listed| !listed.ids.contains(id)))
    }

    /// How many conversations or messages are selected, with `checked` the
    /// loaded rows checked. Until the list is read, it is those.
    fn count(&self, checked: &HashSet<i32>) -> usize {
        let Some(listed) = &self.listed else {
            return checked.len();
        };
        let unchecked = self.except.iter().filter(|id| listed.ids.contains(id));
        listed.rows.len() - unchecked.count() + self.more(checked).count()
    }

    /// What the selected mail allows, as any of it does, with `checked` the
    /// rows checked among the loaded ones, `messages`. Until the list is
    /// read, that is everything.
    fn rights(&self, messages: &[MailMessage], checked: &HashSet<i32>) -> RowRights {
        if self.list.is_some() && self.listed.is_none() {
            return RowRights::ALL;
        }
        let loaded = messages
            .iter()
            .filter(|message| checked.contains(&message.id))
            .map(|message| message.rights);
        mail_limits::any_of(loaded.chain(self.rows().map(|row| row.rights)))
    }

    /// Whether Archive has something to do with any of the selected mail, and
    /// whether the folders of some of that let it go.
    fn archives(&self, messages: &[MailMessage], checked: &HashSet<i32>) -> (bool, bool) {
        if self.list.is_some() && self.listed.is_none() {
            return (true, true);
        }
        let loaded = messages
            .iter()
            .filter(|message| checked.contains(&message.id))
            .map(|message| (message.archives(), message.rights));
        let mut archives = loaded
            .chain(self.rows().map(|row| (row.archives, row.rights)))
            .filter_map(|(archives, rights)| archives.map(|_| rights.archive))
            .peekable();
        (archives.peek().is_some(), archives.any(|goes| goes))
    }

    /// Whether Delete is for good for all the selected mail, as nothing of it
    /// is left to move to Trash. Until the list is read, the loaded rows
    /// decide.
    fn deletes_for_good(&self, messages: &[MailMessage], checked: &HashSet<i32>) -> bool {
        let loaded = messages
            .iter()
            .filter(|message| checked.contains(&message.id))
            .map(MailMessage::deletes_for_good);
        let mut rows = loaded
            .chain(self.rows().map(|row| row.deletes_for_good))
            .peekable();
        rows.peek().is_some() && rows.all(|deletes| deletes)
    }

    /// The rows `ids` left the list, so they're no longer selected.
    pub(super) fn left(&mut self, ids: &[i32]) {
        if let Some(listed) = &mut self.listed
            && ids.iter().filter(|id| listed.ids.remove(id)).count() > 0
        {
            listed.rows.retain(|row| listed.ids.contains(&row.id));
        }
    }

    /// The rows among `visible` that show checked: `checked`, those checked
    /// by hand, and with all of the list selected its rows.
    fn checked_rows(&self, checked: &HashSet<i32>, visible: &HashSet<i32>) -> HashSet<i32> {
        let mut rows = checked
            .intersection(visible)
            .copied()
            .collect::<HashSet<_>>();
        if let Some(listed) = &self.listed {
            rows.extend(
                visible
                    .iter()
                    .filter(|id| listed.ids.contains(id) && !self.except.contains(id)),
            );
        }
        rows
    }
}

impl InboxState {
    /// The rows among `visible` that show checked: those checked by hand
    /// and, with all of the list selected, its rows.
    pub(super) fn checked_rows(&self, visible: &HashSet<i32>) -> HashSet<i32> {
        self.whole_list.checked_rows(&self.checked_ids, visible)
    }

    /// What the selected mail allows, as any of it does, past the loaded
    /// rows too.
    pub(super) fn selected_rights(&self) -> RowRights {
        self.whole_list.rights(&self.messages, &self.checked_ids)
    }

    /// What the windows leave out for the selected mail, and what Delete does
    /// to it.
    pub(super) fn selected_limits(&self) -> MailLimits {
        let (archives, goes) = self.whole_list.archives(&self.messages, &self.checked_ids);
        let chosen = self.whole_list.count(&self.checked_ids) > 0;
        MailLimits {
            no_archive: chosen && !goes,
            archives_nothing: chosen && !archives,
            deletes_for_good: self
                .whole_list
                .deletes_for_good(&self.messages, &self.checked_ids),
            ..mail_limits::limits(self.selected_rights())
        }
    }

    pub(super) fn check(&mut self, id: i32) {
        self.checked_ids.insert(id);
        self.whole_list.except.remove(&id);
    }

    /// Unchecks a row. With all of the list selected, the rest of it stays.
    pub(super) fn uncheck(&mut self, id: i32) {
        self.checked_ids.remove(&id);
        if self.whole_list.list.is_some() {
            self.whole_list.except.insert(id);
        }
    }

    /// Unchecks every row, and ends a selection of all of the list.
    pub(super) fn clear_checks(&mut self) {
        self.checked_ids.clear();
        self.whole_list.end();
    }

    /// The list goes on past its loaded rows.
    fn list_goes_on(&self) -> bool {
        self.using_core && (self.next_cursor.is_some() || self.window_start.is_some())
    }

    /// Whether the selection reaches past the loaded rows, as it may until
    /// the list is read. An action on it asks first.
    pub(super) fn selects_past_loaded(&self) -> bool {
        let whole = &self.whole_list;
        whole.list.is_some()
            && (whole.listed.is_none() || whole.count(&self.checked_ids) > self.checked_ids.len())
    }
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<WholeListUi>();
    let weak = app.as_weak();
    let confirm_state = Rc::clone(state);
    let confirm_runtime = runtime.clone();
    ui.on_confirm(move || {
        if let Some(app) = weak.upgrade() {
            confirm(&app, &confirm_state, &confirm_runtime);
        }
    });
    let cancel_state = Rc::clone(state);
    ui.on_cancel(move || {
        cancel_state.borrow_mut().whole_list.asking = None;
    });
}

/// Selects all of the list the mail view shows. Its loaded rows, `loaded`,
/// are checked at once, and the rest is read when the list goes on.
pub(super) fn select(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    loaded: Vec<i32>,
) {
    let read = {
        let mut state = state.borrow_mut();
        state.checked_ids.extend(loaded);
        match state.core.clone().filter(|_| state.list_goes_on()) {
            Some(core) => {
                let list = ListKey::of(&state);
                state
                    .whole_list
                    .select(list.clone())
                    .map(|generation| (generation, core, list))
            }
            None => {
                state.whole_list.end();
                None
            }
        }
    };
    if let Some((generation, core, list)) = read {
        start_read(app, state, runtime, generation, core, list);
    }
}

/// Shows the selection above the list as it is rendered, with `loaded` rows:
/// how much is selected, and whether that is all of the list.
pub(super) fn show(app: &AppWindow, state: &Rc<RefCell<InboxState>>, loaded: usize) {
    let mut state = state.borrow_mut();
    let list = ListKey::of(&state);
    if state
        .whole_list
        .list
        .as_ref()
        .is_some_and(|selected| *selected != list)
    {
        state.whole_list.end();
    }
    let count = state.whole_list.count(&state.checked_ids);
    if count == 0 {
        state.whole_list.end();
    }
    let whole = &state.whole_list;
    let all = if whole.list.is_some() {
        whole.except.is_empty()
    } else {
        !state.list_goes_on()
    };
    app.set_mail_selection_count(i32::try_from(count).unwrap_or(i32::MAX));
    let ui = app.global::<WholeListUi>();
    ui.set_all(loaded > 0 && state.checked_ids.len() == loaded && all);
    ui.set_past_loaded(state.selects_past_loaded());
    mail_limits::show_checked(app, &state);
}

fn start_read(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    generation: u64,
    core: CoreMailSource,
    list: ListKey,
) {
    let task = runtime.spawn(async move { read(&core, &list).await });
    let abort = task.abort_handle();
    state.borrow_mut().whole_list.task = Some(abort.clone());
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    let spawned = slint::spawn_local(async move {
        // An aborted read was for a selection that ended.
        let Ok(result) = task.await else {
            return;
        };
        if let Some(app) = weak.upgrade() {
            read_done(&app, &state, &runtime, generation, result);
        }
    });
    if spawned.is_err() {
        abort.abort();
    }
}

/// Reads all of `list`, page by page as the list reads it.
async fn read(core: &CoreMailSource, list: &ListKey) -> Result<Listed, String> {
    let mut listed = Listed::default();
    let mut cursor = None;
    let mut revision = None;
    loop {
        let page = core
            .load_page(list.scope, &list.query, cursor, PAGE, false)
            .await?;
        if *revision.get_or_insert(page.account_revision) != page.account_revision
            || !list.keeps_sources(&page.messages)
        {
            return Err("accounts changed while the list was read".to_owned());
        }
        listed.take(&page.messages, list);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(listed),
        }
    }
}

fn read_done(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    generation: u64,
    result: Result<Listed, String>,
) {
    let waiting = {
        let mut state = state.borrow_mut();
        let whole = &mut state.whole_list;
        if whole.generation != generation {
            return;
        }
        whole.task = None;
        let waiting = whole.waiting.take();
        match result {
            Ok(listed) => {
                whole.listed = Some(listed);
                Ok(waiting)
            }
            // What an earlier read found stays selected, and otherwise the
            // loaded rows alone.
            Err(error) => {
                tracing::debug!(%error, "the whole mail list couldn't be read");
                if whole.listed.is_none() {
                    whole.end();
                }
                Err(waiting.map(|_| error))
            }
        }
    };
    refresh_rows_only(app, state, runtime);
    match waiting {
        Ok(Some(then)) => then(app),
        Err(Some(error)) => failed(app, &error),
        Ok(None) | Err(None) => {}
    }
}

fn failed(app: &AppWindow, error: &str) {
    crate::undo::warn(app, UiMessage::detail("Message action failed: {}", error));
}

/// Keeps `then` until the read of the list lands, and says so with `true`.
/// `false` when no read is awaited.
pub(super) fn once_read(
    state: &RefCell<InboxState>,
    then: impl FnOnce(&AppWindow) + 'static,
) -> bool {
    let whole = &mut state.borrow_mut().whole_list;
    let awaited = whole.list.is_some() && whole.listed.is_none();
    if awaited {
        whole.waiting = Some(Box::new(then));
    }
    awaited
}

/// Whether a picker of `reader` acts on a selection that reaches past the
/// loaded rows: the main window's checked rows, or a row checked with them.
pub(super) fn picks_past_loaded(
    state: &InboxState,
    reader: ReaderKey,
    source: &str,
    id: i32,
) -> bool {
    let checked = match source {
        "checked" => true,
        "row" => state.checked_ids.contains(&id),
        _ => false,
    };
    reader == ReaderKey::Main && checked && state.selects_past_loaded()
}

/// The account of each selected row, past the loaded ones too.
pub(super) fn accounts(state: &InboxState) -> Vec<i64> {
    let whole = &state.whole_list;
    let more = whole
        .more(&state.checked_ids)
        .filter_map(|id| state.messages.iter().find(|message| message.id == id))
        .map(|message| message.account_id);
    whole.rows().map(|row| row.account_id).chain(more).collect()
}

/// The mail of the selection, each with the folder of its account that the
/// list shows.
pub(super) fn filed_mail(state: &InboxState) -> Vec<(MailTarget, Option<i64>)> {
    let whole = &state.whole_list;
    let listed_in = state.listed_in();
    let more = whole
        .more(&state.checked_ids)
        .filter_map(|id| state.messages.iter().find(|message| message.id == id))
        .filter_map(|message| Some((MailTarget::of(message)?, message.account_id)));
    whole
        .rows()
        .map(|row| (row.target, row.account_id))
        .chain(more)
        .map(|(target, account_id)| (target, listed_folder(state, account_id, listed_in)))
        .collect()
}

/// Where the mail of the selection is already.
pub(super) fn filed(state: &InboxState, runtime: &tokio::runtime::Handle) -> Filed {
    Filed::read(state.core.as_ref(), runtime, filed_mail(state))
}

/// What an action does to the selection.
#[derive(Clone)]
pub(super) enum Intent {
    /// An action of the bulk toolbar or a key, such as "archive".
    Action(String),
    /// A move or a copy to a folder the picker offers, from the list's
    /// mailbox `from`, unless it is a search. Mail stays that is there
    /// already, as `filed` says.
    Pick {
        mode: PickerMode,
        target: MoveTarget,
        from: Option<Scope>,
        filed: Rc<Filed>,
    },
    /// A move or a copy to a folder just made on this device, named `name`,
    /// with `local` the account of the mail kept here. A move goes from the
    /// list's mailbox `from`, unless it is a search.
    DeviceFolder {
        mode: PickerMode,
        from: Option<Scope>,
        local: Option<i64>,
        folder_id: i64,
        name: String,
    },
    /// The key of a label, or 0 for the one that takes all labels off.
    Label(i32),
    /// A drop on a mailbox of the sidebar, where mail stays that is there
    /// already, as `filed` says.
    Drop {
        scope: Scope,
        account_id: i32,
        folder_id: i32,
        filed: Rc<Filed>,
    },
}

/// What the question before an action says it does.
#[derive(Debug, PartialEq)]
struct Question {
    /// "archive", "trash", "spam", "delete_permanently", "mark_read",
    /// "mark_unread", "star", "unstar", "move", "copy", "label", "labels",
    /// "unlabel", "unlabels" or "unlabel_all".
    action: &'static str,
    /// The folder a move or a copy takes the mail to, or the labels it gets
    /// or loses.
    destination: String,
}

/// What an action would do to the selection.
struct Planned {
    question: Question,
    /// The mail it goes to.
    operations: Vec<(i32, MailTarget, mail_work::Operation)>,
    /// How much of that its folders let it change. The core leaves the rest
    /// as it is.
    allowed: usize,
}

/// Asks before `intent` acts on the selection, once the list is read.
pub(super) fn ask(app: &AppWindow, state: &Rc<RefCell<InboxState>>, intent: Intent) {
    let (later, kept) = (Rc::clone(state), intent.clone());
    if !once_read(state, move |app| question(app, &later, &kept)) {
        question(app, state, &intent);
    }
}

/// Shows the question before `intent` acts on the selection.
fn question(app: &AppWindow, state: &Rc<RefCell<InboxState>>, intent: &Intent) {
    let planned = {
        let state = state.borrow();
        let names = |scope: Scope| {
            let (mailbox, text) = scope_title(scope, &state.mailboxes, &state.labels).ui();
            app.global::<MailboxWords>()
                .invoke_title(mailbox, text)
                .to_string()
        };
        operations(&state, intent, &names)
    };
    let Planned {
        question,
        operations,
        allowed,
    } = match planned {
        Ok(Some(planned)) => planned,
        // A forward, a snooze or saved files take loaded mail only.
        Ok(None) => return,
        Err(error) => return failed(app, &error),
    };
    if allowed == 0 {
        return crate::undo::not_allowed(app);
    }
    let undoable = operations
        .first()
        .and_then(|(_, _, operation)| operation.undo_kind())
        .is_some_and(|kind| {
            operations
                .iter()
                .all(|(_, _, operation)| operation.undo_kind() == Some(kind))
        });
    let mut state = state.borrow_mut();
    let list = ListKey::of(&state);
    let ui = app.global::<WholeListUi>();
    ui.set_conversations(state.grouping == MailGrouping::Conversations);
    ui.set_narrowed(list.narrowed());
    ui.set_action(question.action.into());
    ui.set_destination(question.destination.into());
    ui.set_asked_count(i32::try_from(allowed).unwrap_or(i32::MAX));
    ui.set_undoable(undoable);
    ui.set_asking(true);
    state.whole_list.asking = Some(Asked { list, operations });
}

/// What `intent` does to the selection. `None` for an action that takes
/// loaded mail only. `names` names a mailbox of the sidebar.
fn operations(
    state: &InboxState,
    intent: &Intent,
    names: &dyn Fn(Scope) -> String,
) -> Result<Option<Planned>, String> {
    let whole = &state.whole_list;
    let Some(listed) = &whole.listed else {
        return Err("no message is selected".to_owned());
    };
    // The list's rows, then the loaded rows checked besides.
    let more = whole
        .more(&state.checked_ids)
        .filter_map(|id| state.messages.iter().find(|message| message.id == id))
        .filter_map(ListedRow::of)
        .collect::<Vec<_>>();
    let rows = whole.rows().chain(&more);
    let account = |account_id: i64| {
        state
            .connected_accounts
            .iter()
            .find(|account| account.id == account_id)
            .map(mail::account_label)
            .unwrap_or_default()
    };
    let moving = |from: Option<Scope>,
                  filed: &Filed,
                  scope: Scope,
                  account_id: i32,
                  folder_id: i32,
                  copies: bool| {
        // Mail with the label already has where it goes.
        let has_label = |row: &ListedRow| match scope {
            Scope::Label { id, .. } => row.labels.contains(&id),
            _ => false,
        };
        let moves = rows.clone().filter(|row| !has_label(row)).map(|row| {
            if filed.holds(state, row.target, scope, i64::from(folder_id)) {
                return (
                    true,
                    Err("message is already in this destination".to_owned()),
                );
            }
            let message = row.message(&listed.folder, &account(row.account_id));
            let found = resolve_mail_move(state, &message, from, scope, account_id, folder_id);
            let operation = found.map(|(_, destination)| {
                let operation = drop_operation(state, row.account_id, from, destination, copies);
                (row, operation)
            });
            (draft_stays(&message, scope, account_id), operation)
        });
        without_mail_that_stays(moves, false)
    };
    let (question, operations) = match intent {
        // Drafts have neither, so their keys do nothing there.
        Intent::Action(action)
            if matches!(action.as_str(), "archive" | "spam")
                && rows.clone().all(|row| row.rights.unsent) =>
        {
            return Ok(None);
        }
        Intent::Action(action) => {
            let local = state.local_mail.map(|local| local.account_id);
            let Some(acted) = acting(rows.collect(), action, local) else {
                return Ok(None);
            };
            acted
        }
        Intent::Pick {
            mode: PickerMode::Move,
            target,
            from,
            filed,
        } => {
            let operations = moving(
                *from,
                filed,
                target.scope,
                i32::try_from(target.account_id).unwrap_or(-1),
                i32::try_from(target.folder_id).unwrap_or(-1),
                false,
            )?;
            (dropped(target.scope, target.label.clone()), operations)
        }
        Intent::Pick {
            mode: PickerMode::Copy,
            target,
            from,
            ..
        } => {
            let operations = rows
                .map(|row| {
                    let account_id = row.account_id;
                    let there = (target.folder_id, account_id != target.account_id);
                    let operation = move_picker::copy_into(state, account_id, *from, there);
                    (row, operation)
                })
                .collect();
            let question = Question {
                action: "copy",
                destination: target.label.clone(),
            };
            (question, operations)
        }
        Intent::DeviceFolder {
            mode,
            from,
            local,
            folder_id,
            name,
        } => {
            let folder_id = *folder_id;
            let operations = rows
                .filter(|row| {
                    let message = row.message(&listed.folder, "");
                    !move_picker::stays_off_device(&message, *mode, *local, folder_id)
                })
                .map(|row| {
                    let there = (*local, folder_id);
                    let account_id = row.account_id;
                    let operation =
                        move_picker::into_device_folder(state, account_id, *mode, *from, there);
                    (row, operation)
                })
                .collect();
            let question = Question {
                action: match mode {
                    PickerMode::Move => "move",
                    PickerMode::Copy => "copy",
                },
                destination: name.clone(),
            };
            (question, operations)
        }
        Intent::Label(key) => {
            let rows = rows.map(|row| (row, row.labeled()));
            let pressed = label_keys::press(&state.labels, rows, *key);
            if pressed.changes.is_empty() && !pressed.refused {
                return Ok(None);
            }
            let mut labels = Vec::new();
            let operations = pressed.changes.into_iter().map(|(row, label)| {
                if labels.last() != Some(&label) {
                    labels.push(label);
                }
                (row, mail_work::Operation::Label(label, pressed.add))
            });
            let operations = operations.collect::<Vec<_>>();
            let question = labeled(*key == 0, pressed.add, &labels, names);
            if operations.is_empty() {
                return Ok(Some(Planned {
                    question,
                    operations: Vec::new(),
                    allowed: 0,
                }));
            }
            (question, operations)
        }
        Intent::Drop {
            scope,
            account_id,
            folder_id,
            filed,
        } => {
            // A copy goes where none of it may leave its folder.
            let copies = !rows
                .clone()
                .any(|row| row.rights.remove || row.rights.unsent);
            let operations = moving(
                state.listed_in(),
                filed,
                *scope,
                *account_id,
                *folder_id,
                copies,
            )?;
            let mut question = dropped(*scope, names(*scope));
            if operations
                .iter()
                .any(|(_, operation)| matches!(operation, mail_work::Operation::Copy { .. }))
            {
                question.action = "copy";
            }
            (question, operations)
        }
    };
    if operations.is_empty() {
        // Nothing here to archive: the key does nothing.
        if question.action == "archive" {
            return Ok(None);
        }
        return Err("no message is selected".to_owned());
    }
    Ok(Some(Planned {
        question,
        allowed: operations
            .iter()
            .filter(|(row, operation)| may_go(state, row.account_id, row.rights, operation))
            // Mail that loses several labels is there for each of them.
            .map(|(row, _)| row.id)
            .collect::<HashSet<_>>()
            .len(),
        operations: operations
            .into_iter()
            .map(|(row, operation)| (row.id, row.target, operation))
            .collect(),
    }))
}

/// What the bulk toolbar's `action` does to `rows`, with `local` the account
/// of the mail kept here, or `None` for an action that takes loaded mail
/// only, such as a forward.
fn acting<'a>(
    rows: Vec<&'a ListedRow>,
    action: &str,
    local: Option<i64>,
) -> Option<(Question, Vec<(&'a ListedRow, mail_work::Operation)>)> {
    let changes = |row: &ListedRow| mail_limits::allows(row.rights, action);
    let action = match action {
        "archive" => "archive",
        "spam" => "spam",
        // The rest of the list can hold mail that isn't in Trash where the
        // loaded rows, which the button goes by, are.
        "trash" | "delete_permanently" if rows.iter().all(|row| row.deletes_for_good) => {
            "delete_permanently"
        }
        "trash" | "delete_permanently" => "trash",
        "mark_read" => "mark_read",
        "mark_unread" => "mark_unread",
        "star" => "star",
        "unstar" => "unstar",
        // The keys that toggle give all of it the state any of it lacks, as
        // they do to checked rows. Mail that has to stay so doesn't count.
        "toggle_read" if rows.iter().any(|row| row.unread && changes(row)) => "mark_read",
        "toggle_read" => "mark_unread",
        "toggle_star" if rows.iter().any(|row| !row.starred && changes(row)) => "star",
        "toggle_star" => "unstar",
        _ => return None,
    };
    // Local mail has no archive or spam, so a selection that includes some
    // moves only the rest. Nor do drafts have them, or does Trash take what is
    // there already.
    let needs_roles = matches!(action, "archive" | "spam");
    let operations = rows
        .into_iter()
        .filter(|row| !(needs_roles && (row.rights.unsent || Some(row.account_id) == local)))
        .filter(|row| !(action == "trash" && row.in_trash == InTrash::All))
        // And Archive takes only what it has something to do with.
        .filter_map(|row| {
            let operation = match action {
                "archive" => mail_work::Operation::Archive(row.archives?),
                action => mail_work::Operation::Action(action.to_owned()),
            };
            Some((row, operation))
        })
        .collect();
    let question = Question {
        action,
        destination: String::new(),
    };
    Some((question, operations))
}

/// What a move to the mailbox `scope`, named `name`, does: it stars mail,
/// moves it to Trash or Spam, labels it or files it there.
fn dropped(scope: Scope, name: String) -> Question {
    let mailbox = match scope {
        Scope::Unified(mailbox) | Scope::Account { mailbox, .. } => Some(mailbox),
        _ => None,
    };
    let action = match (scope, mailbox) {
        (Scope::Label { .. }, _) => "label",
        (_, Some(StandardMailbox::Starred)) => "star",
        (_, Some(StandardMailbox::Trash)) => "trash",
        (_, Some(StandardMailbox::Spam)) => "spam",
        _ => "move",
    };
    Question {
        action,
        destination: if matches!(action, "label" | "move") {
            name
        } else {
            String::new()
        },
    }
}

/// The most labels the question names.
const MAX_LABELS: usize = 4;

/// What a key does that puts `labels` on mail (`add`) or takes them off it,
/// or `all` it has. Each name is there once: two accounts can both have a
/// label of that name.
fn labeled(all: bool, add: bool, labels: &[i64], names: &dyn Fn(Scope) -> String) -> Question {
    let mut named: Vec<String> = Vec::new();
    for id in labels {
        let kind = mail_scope::LabelKind::Account;
        let name = names(Scope::Label { kind, id: *id });
        if !named.contains(&name) {
            named.push(name);
        }
    }
    let action = match (add, named.len()) {
        _ if all => "unlabel_all",
        (true, 0 | 1) => "label",
        (true, _) => "labels",
        (false, 0 | 1) => "unlabel",
        (false, _) => "unlabels",
    };
    let mut destination = named[..named.len().min(MAX_LABELS)].join(", ");
    if named.len() > MAX_LABELS {
        destination.push('…');
    }
    Question {
        action,
        destination,
    }
}

/// The user said yes: the selection ends, and once the list is read again
/// the action goes to the selected mail still in it.
fn confirm(app: &AppWindow, state: &Rc<RefCell<InboxState>>, runtime: &tokio::runtime::Handle) {
    let (asked, core, shown) = {
        let mut state = state.borrow_mut();
        let Some(asked) = state.whole_list.asking.take() else {
            return;
        };
        let Some(core) = state.core.clone() else {
            return;
        };
        // The loaded rows checked now are in the list, as the open
        // conversation is when the filter no longer keeps it.
        let shown = state.checked_ids.clone();
        state.clear_checks();
        (asked, core, shown)
    };
    crate::undo::working();
    refresh_rows_only(app, state, runtime);
    let Asked { list, operations } = asked;
    let task = runtime.spawn({
        let core = core.clone();
        async move { read(&core, &list).await }
    });
    let abort = task.abort_handle();
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let spawned = slint::spawn_local(async move {
        let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
        let Some(app) = weak.upgrade() else {
            return;
        };
        let operations = result.map(|listed| still_listed(operations, &listed.ids, &shown));
        let result = operations.and_then(|operations| mail_work::enqueue(&state, core, operations));
        if let Err(error) = result {
            crate::undo::worked();
            failed(&app, &error);
        }
    });
    if spawned.is_err() {
        abort.abort();
    }
}

/// The operations on mail that a second read of the list, `listed`, still
/// finds there, or that shows checked in it.
fn still_listed(
    operations: Vec<(i32, MailTarget, mail_work::Operation)>,
    listed: &HashSet<i32>,
    shown: &HashSet<i32>,
) -> Vec<(i32, MailTarget, mail_work::Operation)> {
    operations
        .into_iter()
        .filter(|(id, _, _)| listed.contains(id) || shown.contains(id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i32) -> MailMessage {
        MailMessage {
            id,
            thread_id: Some(i64::from(id) * 10),
            account_id: 1,
            account: "Work".into(),
            folder: "Inbox".into(),
            ..MailMessage::default()
        }
    }

    fn inbox(filter: &str) -> ListKey {
        ListKey {
            scope: Scope::UNIFIED_INBOX,
            profile_folders: Vec::new(),
            query: String::new(),
            filter: filter.into(),
        }
    }

    fn selected(rows: &[MailMessage]) -> WholeList {
        let mut listed = Listed::default();
        listed.take(rows, &inbox("All mail"));
        WholeList {
            list: Some(inbox("All mail")),
            listed: Some(listed),
            ..WholeList::default()
        }
    }

    fn ids(operations: &[(i32, MailTarget, mail_work::Operation)]) -> Vec<i32> {
        operations.iter().map(|(id, _, _)| *id).collect()
    }

    #[test]
    fn a_read_keeps_what_the_filter_keeps_once_each_in_list_order() {
        let mut unread = row(3);
        unread.unread = true;
        let mut listed = Listed::default();
        let list = inbox("Unread");
        listed.take(&[row(1), unread.clone()], &list);
        // A row that moved past its page comes again.
        listed.take(&[unread, row(2)], &list);
        assert_eq!(
            listed.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(listed.folder, "Inbox");
        assert!(list.narrowed());

        let mut listed = Listed::default();
        listed.take(&[row(5), row(4)], &inbox("All mail"));
        listed.take(&[row(4), row(1)], &inbox("All mail"));
        assert_eq!(
            listed.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [5, 4, 1]
        );
        assert!(!inbox("All mail").narrowed());
    }

    #[test]
    fn a_row_with_its_message_alone_acts_on_that_message() {
        let mut message = row(7);
        message.message_id = Some(71);
        let listed = ListedRow::of(&message).unwrap();
        assert_eq!(
            listed.target,
            MailTarget::Message {
                id: 71,
                thread_id: 70
            }
        );
        let back = listed.message("Inbox", "Work");
        assert_eq!(back.thread_id, Some(70));
        assert_eq!(back.message_id, Some(71));
        assert_eq!(
            (back.folder.as_str(), back.account.as_str()),
            ("Inbox", "Work")
        );
        // Nor does a row in Drafts act on more than its drafts.
        let mut draft = row(7);
        draft.label = "DRAFT".into();
        draft.rights = RowRights::ALL.for_drafts(false);
        let listed = ListedRow::of(&draft).unwrap();
        assert_eq!(listed.target, MailTarget::Drafts(70));
        let back = listed.message("Drafts", "Work");
        assert_eq!(MailTarget::of(&back), Some(MailTarget::Drafts(70)));
        assert!(back.rights.unsent);
        let acts_on = |action| acting(vec![&listed], action, None).unwrap().1.len();
        assert_eq!(["archive", "spam", "trash"].map(acts_on), [0, 0, 1]);
        // Nor does one in Scheduled on more than what waits there.
        let mut scheduled = row(7);
        scheduled.in_scheduled = true;
        scheduled.rights = RowRights::ALL.for_drafts(false);
        let listed = ListedRow::of(&scheduled).unwrap();
        assert_eq!(listed.target, MailTarget::Scheduled(70));
        let back = listed.message("Scheduled", "Work");
        assert_eq!(MailTarget::of(&back), Some(MailTarget::Scheduled(70)));
        let acts_on = |action| acting(vec![&listed], action, None).unwrap().1.len();
        assert_eq!(["archive", "spam", "trash"].map(acts_on), [0, 0, 1]);
        // A row the core doesn't list can't be acted on.
        let mut fixture = row(8);
        fixture.thread_id = None;
        assert!(ListedRow::of(&fixture).is_none());
    }

    #[test]
    fn all_of_the_list_leaves_out_rows_unchecked_and_mail_that_arrived_since() {
        let mut whole = selected(&[row(1), row(2), row(3)]);
        // Mail 9 and 10 arrived since, and 9 was checked by hand.
        let checked = HashSet::from([9]);
        let visible = HashSet::from([1, 2, 9, 10]);
        assert_eq!(
            whole.checked_rows(&checked, &visible),
            HashSet::from([1, 2, 9])
        );
        assert_eq!(whole.count(&checked), 4);

        whole.except.insert(2);
        assert_eq!(
            whole.checked_rows(&checked, &visible),
            HashSet::from([1, 9])
        );
        assert_eq!(whole.count(&checked), 3);
        assert_eq!(whole.rows().map(|row| row.id).collect::<Vec<_>>(), [1, 3]);

        // Mail an action moved out of the list goes from the selection.
        whole.left(&[3, 8]);
        assert_eq!(whole.count(&checked), 2);
        assert_eq!(whole.rows().map(|row| row.id).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn a_changed_profile_folder_ends_the_selection_even_when_the_anchor_stays() {
        use crate::mail_drop_tests::{inbox, mailbox};
        let ((_dir, _runtime, app), mut state) = inbox();
        let mut other = mailbox(Scope::Folder(6), 6, "Work");
        other.account_id = 2;
        let first = mailbox(Scope::Folder(5), 5, "Work");
        state.profile_accounts = Some(vec![1, 2]);
        state.set_mailboxes(vec![other.clone(), first.clone()]);
        state.scope = Scope::ProfileFolder(5);
        let list = ListKey::of(&state);
        let mut item = row(2);
        item.account_id = 2;
        item.archive_list = mail::ArchiveList::Folder(6);
        assert!(list.keeps_sources(std::slice::from_ref(&item)));
        state.whole_list = selected(&[row(1), item.clone()]);
        state.whole_list.list = Some(list.clone());
        item.archive_list = mail::ArchiveList::Folder(7);
        assert!(!list.keeps_sources(&[item]));
        state.set_mailboxes(vec![first.clone(), other.clone()]);
        let state = Rc::new(RefCell::new(state));
        show(&app, &state, 1);
        assert!(state.borrow().whole_list.listed.is_some());
        other.label = "Personal".into();
        state.borrow_mut().set_mailboxes(vec![first, other]);
        show(&app, &state, 1);
        assert!(state.borrow().whole_list.listed.is_none());
    }

    #[test]
    fn selecting_all_again_reads_again_and_another_list_starts_over() {
        let mut whole = selected(&[row(1), row(2)]);
        whole.except.insert(2);
        let generation = whole.generation;
        // What the last read found stays until the next one lands.
        let read = whole.select(inbox("All mail")).unwrap();
        assert_ne!(read, generation);
        assert_eq!(whole.count(&HashSet::new()), 2);

        whole.select(inbox("Unread")).unwrap();
        assert!(whole.listed.is_none());
        // Until it is read, the loaded rows checked count.
        assert_eq!(whole.count(&HashSet::from([1, 2, 3])), 3);

        whole.end();
        assert!(whole.list.is_none());
        assert_ne!(whole.generation, read);
    }

    #[test]
    fn actions_go_to_all_of_it_and_the_toggles_to_what_any_lacks() {
        let mut unread = row(2);
        unread.unread = true;
        unread.starred = true;
        let whole = selected(&[row(1), unread]);
        let rows = whole.rows().collect::<Vec<_>>();
        let act = |action| acting(rows.clone(), action, None);
        let (question, operations) = act("toggle_read").unwrap();
        assert_eq!(question.action, "mark_read");
        assert_eq!(
            operations
                .iter()
                .map(|(row, _)| (row.id, row.target))
                .collect::<Vec<_>>(),
            [(1, MailTarget::Thread(10)), (2, MailTarget::Thread(20))]
        );
        assert_eq!(act("toggle_star").unwrap().0.action, "star");
        assert_eq!(act("archive").unwrap().0.action, "archive");
        // A forward and saved files take loaded mail only.
        assert!(act("forward_attachment").is_none());
        assert!(act("save_eml").is_none());

        // Local mail has no archive or spam, but goes to Trash.
        let (_, archive) = acting(rows.clone(), "archive", Some(1)).unwrap();
        assert!(archive.is_empty());
        let (_, trash) = acting(rows, "trash", Some(1)).unwrap();
        assert_eq!(
            trash.iter().map(|(row, _)| row.id).collect::<Vec<_>>(),
            [1, 2]
        );

        // Unread mail that has to stay so doesn't count.
        let mut kept = row(3);
        kept.unread = true;
        kept.rights.mark_read = false;
        let whole = selected(&[row(1), kept]);
        let (question, _) = acting(whole.rows().collect(), "toggle_read", None).unwrap();
        assert_eq!(question.action, "mark_unread");
    }

    #[test]
    fn a_selection_is_archived_where_any_of_it_can_be() {
        use crate::mail::ArchiveList;
        let sent = |id| MailMessage {
            archive_list: ArchiveList::InboxPart,
            ..row(id)
        };
        let mut kept = row(4);
        kept.rights.archive = false;
        let on_device = MailMessage {
            archive_list: ArchiveList::Folder(7),
            archivable: flectar_mail_core::models::Archivable::Never,
            ..row(5)
        };
        let rows = [sent(1), row(2), sent(3), kept, on_device];
        let checked = |ids: &[i32]| ids.iter().copied().collect::<HashSet<_>>();
        let by_hand = WholeList::default();
        let archives = |ids: &[i32]| by_hand.archives(&rows, &checked(ids));
        assert_eq!(archives(&[1, 3, 5]), (false, false));
        assert_eq!(archives(&[1, 2]), (true, true));
        // Something is there to archive, but its folder keeps it.
        assert_eq!(archives(&[1, 4]), (true, false));

        // The same once the whole list is read, and the rest is left alone.
        let whole = selected(&rows);
        assert_eq!(whole.archives(&[], &HashSet::new()), (true, true));
        let whole_sent = selected(&rows[..1]);
        assert_eq!(whole_sent.archives(&[], &HashSet::new()), (false, false));
        let (_, operations) = acting(whole.rows().collect(), "archive", None).unwrap();
        let ids = operations.iter().map(|(row, _)| row.id);
        assert_eq!(ids.collect::<Vec<_>>(), [2, 4]);
    }

    #[test]
    fn a_selection_is_deleted_for_good_once_all_of_it_is_in_trash() {
        let thrown_away = |id| MailMessage {
            in_trash: InTrash::All,
            ..row(id)
        };
        let rows = [thrown_away(1), row(2), thrown_away(3)];
        let checked = |ids: &[i32]| ids.iter().copied().collect::<HashSet<_>>();
        let by_hand = WholeList::default();
        assert!(by_hand.deletes_for_good(&rows, &checked(&[1, 3])));
        assert!(!by_hand.deletes_for_good(&rows, &checked(&[1, 2])));
        assert!(!by_hand.deletes_for_good(&rows, &checked(&[])));

        // Row 1 is the only one loaded, so the button deletes for good until
        // the rest is read. Then what isn't in Trash goes there.
        let mut whole = selected(&rows);
        let acts = |whole: &WholeList, action| {
            let (question, operations) = acting(whole.rows().collect(), action, None).unwrap();
            let rows = operations.iter().map(|(row, _)| row.id);
            (question.action, rows.collect::<Vec<_>>())
        };
        assert!(!whole.deletes_for_good(&rows[..1], &checked(&[1])));
        assert_eq!(acts(&whole, "delete_permanently"), ("trash", vec![2]));
        assert_eq!(acts(&whole, "trash"), ("trash", vec![2]));
        whole.except.insert(2);
        assert!(whole.deletes_for_good(&rows[..1], &checked(&[1])));
        assert_eq!(acts(&whole, "trash"), ("delete_permanently", vec![1, 3]));
    }

    /// Mail that its folder keeps.
    const KEPT: RowRights = RowRights {
        archive: false,
        spam: false,
        trash: false,
        remove: false,
        ..RowRights::ALL
    };

    #[test]
    fn a_selection_allows_what_any_of_it_does_past_the_loaded_rows_too() {
        let mut kept = row(1);
        kept.rights = KEPT;
        let rows = [kept, row(2)];
        let loaded = &rows[..1];
        let checked = HashSet::from([1]);
        assert_eq!(WholeList::default().rights(loaded, &checked), KEPT);

        // Row 2 isn't loaded, but in the list.
        let mut whole = selected(&rows);
        assert_eq!(whole.rights(loaded, &checked), RowRights::ALL);
        whole.except.insert(2);
        assert_eq!(whole.rights(loaded, &checked), KEPT);
        // Nobody knows until the list is read.
        whole.listed = None;
        assert_eq!(whole.rights(loaded, &checked), RowRights::ALL);
    }

    #[test]
    fn the_question_counts_only_mail_that_may_go() {
        let (_alive, mut state) = crate::mail_drop_tests::inbox();
        let mut kept = state.messages[0].clone();
        kept.rights = KEPT;
        let mut free = kept.clone();
        free.id += 1;
        free.thread_id = Some(78);
        free.rights = RowRights::ALL;
        let archive = || Intent::Action("archive".into());
        let drop = |scope, folder_id| Intent::Drop {
            scope,
            account_id: 1,
            folder_id,
            filed: Rc::default(),
        };
        let trash = Scope::Account {
            account_id: 1,
            mailbox: StandardMailbox::Trash,
        };
        let asks = |state: &InboxState, intent: Intent| {
            let named = |_| "Named".to_owned();
            let planned = operations(state, &intent, &named)
                .unwrap()
                .expect("it takes more than loaded mail");
            let count = planned.operations.len();
            (planned.question.action, count, planned.allowed)
        };

        state.whole_list = selected(&[kept.clone(), free.clone()]);
        assert_eq!(asks(&state, archive()), ("archive", 2, 1));
        assert_eq!(asks(&state, drop(Scope::Folder(12), 12)), ("move", 2, 1));
        assert_eq!(asks(&state, drop(trash, 11)), ("trash", 2, 1));

        // Drafts stay in their account as the rest goes to another.
        let mut elsewhere = state.mailboxes[3].clone();
        elsewhere.account_id = 2;
        elsewhere.folder_id = 20;
        elsewhere.scope = Some(Scope::Folder(20));
        state.mailboxes.push(elsewhere);
        let to_other_account = || Intent::Drop {
            scope: Scope::Folder(20),
            account_id: 2,
            folder_id: 20,
            filed: Rc::default(),
        };
        let mut draft = free.clone();
        draft.id += 1;
        draft.thread_id = Some(79);
        draft.rights = RowRights::ALL.for_drafts(false);
        state.whole_list = selected(&[draft.clone(), free]);
        assert_eq!(asks(&state, to_other_account()), ("move", 1, 1));
        let to_new_folder = Intent::DeviceFolder {
            mode: PickerMode::Move,
            from: None,
            local: None,
            folder_id: 40,
            name: "New".into(),
        };
        assert_eq!(asks(&state, to_new_folder).1, 1);
        state.whole_list = selected(&[draft]);
        let named = |_| "Named".to_owned();
        assert!(operations(&state, &to_other_account(), &named).is_err());

        // Where none of it may go, a drop on a folder copies it there.
        state.whole_list = selected(&[kept]);
        assert_eq!(asks(&state, archive()), ("archive", 1, 0));
        assert_eq!(asks(&state, drop(Scope::Folder(12), 12)), ("copy", 1, 1));
        assert_eq!(asks(&state, drop(trash, 11)), ("trash", 1, 0));
    }

    /// A search finds mail in every folder. What is in the Inbox already
    /// stays, and the question doesn't count it.
    #[test]
    fn a_move_from_a_search_leaves_what_is_there_already() {
        let (_alive, mut state) = crate::mail_drop_tests::inbox();
        state.query = "plans".into();
        state.whole_list = selected(&[row(1), row(2)]);
        let filed = Filed::of(
            [
                (MailTarget::Thread(10), vec![10]),
                (MailTarget::Thread(20), vec![12]),
            ]
            .into_iter(),
        );
        let intent = Intent::Drop {
            scope: Scope::Account {
                account_id: 1,
                mailbox: StandardMailbox::Inbox,
            },
            account_id: 1,
            folder_id: 10,
            filed: Rc::new(filed),
        };
        let named = |_| "Inbox".to_owned();
        let planned = operations(&state, &intent, &named).unwrap().unwrap();
        assert_eq!((ids(&planned.operations), planned.allowed), (vec![2], 1));
    }

    /// To a folder just made on this device, mail kept there goes out of the
    /// folder whose list is open, as to any other.
    #[test]
    fn a_new_folder_takes_local_mail_out_of_the_open_one() {
        let (_alive, mut state) = crate::mail_drop_tests::inbox();
        state.whole_list = selected(&[row(1)]);
        let open = Scope::Folder(7);
        for (from, local, goes) in [
            (Some(open), Some(1), Some(Some(7))),
            (None, Some(1), Some(None)),
            (Some(open), None, None),
        ] {
            let intent = Intent::DeviceFolder {
                mode: PickerMode::Move,
                from,
                local,
                folder_id: 40,
                name: "New".into(),
            };
            let named = |_| "New".to_owned();
            let planned = operations(&state, &intent, &named).unwrap().unwrap();
            let to = match goes {
                Some(from) => MailDropDestination::Folder { id: 40, from },
                None => MailDropDestination::Transfer(40),
            };
            let operations = planned.operations.into_iter().map(|(_, _, does)| does);
            let operations = operations.collect::<Vec<_>>();
            assert_eq!(operations, [mail_work::Operation::Drop(to)], "{from:?}");
        }
    }

    #[test]
    fn a_move_names_what_it_does_to_the_mail() {
        let label = Scope::Label {
            kind: mail_scope::LabelKind::Global,
            id: 4,
        };
        assert_eq!(
            dropped(label, "Receipts".into()),
            Question {
                action: "label",
                destination: "Receipts".into()
            }
        );
        let starred = Scope::Unified(StandardMailbox::Starred);
        assert_eq!(dropped(starred, "Starred".into()).action, "star");
        let trash = Scope::Account {
            account_id: 1,
            mailbox: StandardMailbox::Trash,
        };
        assert_eq!(
            dropped(trash, "Trash".into()),
            Question {
                action: "trash",
                destination: String::new()
            }
        );
        assert_eq!(dropped(Scope::Folder(5), "Work".into()).action, "move");
    }

    /// The keys of labels take the whole list too, and the question names
    /// what they do.
    #[test]
    fn a_label_key_goes_to_all_of_the_list() {
        let (_alive, mut state) = crate::mail_drop_tests::inbox();
        let label = |id: i64, owner_account_id| flectar_mail_core::models::Label {
            id,
            name: id.to_string(),
            color: String::new(),
            keyword: id.to_string(),
            position: id,
            owner_account_id,
            is_auto: false,
            list_visibility: Default::default(),
        };
        state.labels = vec![label(4, Some(1)), label(5, Some(1)), label(6, Some(2))];
        let mail = |id, account_id, labels: &[i64]| MailMessage {
            account_id,
            labels: labels.to_vec(),
            ..row(id)
        };
        let asks = |state: &InboxState, key| {
            let named = |scope| match scope {
                Scope::Label { id, .. } => format!("Named {id}"),
                _ => unreachable!(),
            };
            let planned = operations(state, &Intent::Label(key), &named).unwrap()?;
            let changes = planned.operations.iter().map(|(id, _, operation)| {
                let mail_work::Operation::Label(label, add) = operation else {
                    panic!("{operation:?}");
                };
                (*id, *label, *add)
            });
            let changes = changes.collect::<Vec<_>>();
            let Question {
                action,
                destination,
            } = planned.question;
            Some((action, destination, planned.allowed, changes))
        };

        state.whole_list = selected(&[mail(1, 1, &[4]), mail(2, 1, &[]), mail(3, 1, &[4, 5])]);
        let adds = ("label", "Named 4".to_owned(), 1, vec![(2, 4, true)]);
        assert_eq!(asks(&state, 1), Some(adds));
        // Mail that loses two labels counts once.
        let taken = vec![(1, 4, false), (3, 4, false), (3, 5, false)];
        let all = ("unlabel_all", "Named 4, Named 5".to_owned(), 2, taken);
        assert_eq!(asks(&state, 0), Some(all));
        // No label is at that place.
        assert_eq!(asks(&state, 3), None);

        // One key, and a label of each account.
        state.whole_list = selected(&[mail(1, 1, &[]), mail(2, 2, &[])]);
        let both = vec![(1, 4, true), (2, 6, true)];
        let both = ("labels", "Named 4, Named 6".to_owned(), 2, both);
        assert_eq!(asks(&state, 1), Some(both));

        // Mail whose labels can't be changed says so.
        let mut kept = mail(1, 1, &[4]);
        kept.rights.set_keywords = false;
        state.whole_list = selected(&[kept]);
        let (_, _, allowed, changes) = asks(&state, 1).unwrap();
        assert_eq!((allowed, changes), (0, vec![]));
    }

    #[test]
    fn a_confirmed_action_skips_mail_that_left_the_list() {
        let operation = |id: i32| {
            (
                id,
                MailTarget::Thread(i64::from(id)),
                mail_work::Operation::Action("archive".into()),
            )
        };
        let kept = still_listed(
            vec![operation(1), operation(2), operation(3)],
            &HashSet::from([1]),
            &HashSet::from([3]),
        );
        assert_eq!(ids(&kept), [1, 3]);
    }
}
