//! Conversations in windows of their own on the desktop (#254). A
//! double-click, Shift+Enter or "Open in new window" opens a conversation of
//! the list in a window that shows what the main window's reader shows: the
//! conversation's messages, its files, cards and bars, and the same actions.
//! Each window has its own renderer and reader globals (`ReaderRef::Window`),
//! so it stays on its conversation while the main window shows others.
//!
//! Opening a conversation that has a window brings that window forward, as
//! Evolution and Mailspring do. A window closes once its conversation is
//! archived, deleted or moved from it, as Apple Mail's and KMail's do, and
//! once the conversation is gone from the mail. Replies start in windows of
//! their own.

use super::*;
use crate::mail::{MailConversation, WindowReads};
use crate::reader_host::ChangedMail;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use std::sync::atomic::{AtomicBool, Ordering};

/// A conversation's window.
struct WindowReader {
    id: u64,
    window: ReaderWindow,
    /// The list row it was opened from, which names its thread or message.
    row: RefCell<MailMessage>,
    /// The mailbox the list showed the conversation in, if it was no search of
    /// every folder.
    listed_in: Option<Scope>,
    /// The conversation's messages, once loaded, and the one shown.
    messages: RefCell<Vec<MailMessage>>,
    selected: Cell<usize>,
    renderer: Rc<RefCell<GpuEmailRenderer>>,
    thread_rows: Rc<VecModel<ThreadMessageRow>>,
    /// What the label picker searches for, which a change of the list leaves
    /// it.
    label_search: RefCell<String>,
    /// Only the open message may use a one-time grant.
    images_for: Cell<Option<i32>>,
    /// Counts loads, so that only the latest one shows.
    loads: Cell<u64>,
    /// The message whose body a load is reading, so asking again waits.
    loading: Cell<Option<i32>>,
    /// A repaint for decoded images and fonts is on its way.
    resources_pending: Cell<bool>,
    /// The wait before the conversation counts as read.
    read_wait: Timer,
    /// A link opened it, so only the messages opened here count as read.
    linked: Cell<bool>,
}

impl WindowReader {
    fn reader(&self, app: &AppWindow) -> ReaderRef {
        ReaderRef::Window {
            window: self.window.clone_strong(),
            app: app.clone_strong(),
            id: self.id,
        }
    }

    /// The message the window shows: one of its conversation's, or its row
    /// while the conversation loads.
    fn shown(&self) -> MailMessage {
        self.messages
            .borrow()
            .get(self.selected.get())
            .cloned()
            .unwrap_or_else(|| self.row.borrow().clone())
    }

    /// Whether `row` is the conversation this window shows.
    fn shows(&self, row: &MailMessage) -> bool {
        let own = self.row.borrow();
        (own.account_id, own.thread_id, own.message_id)
            == (row.account_id, row.thread_id, row.message_id)
    }
}

struct Windows {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
    opener: ExternalUrlOpener,
    next_id: Cell<u64>,
    open: RefCell<Vec<Rc<WindowReader>>>,
}

thread_local! {
    static WINDOWS: RefCell<Option<Rc<Windows>>> = const { RefCell::new(None) };
}

fn registry() -> Option<Rc<Windows>> {
    WINDOWS.with_borrow(Clone::clone)
}

fn find(id: u64) -> Option<Rc<WindowReader>> {
    registry()?
        .open
        .borrow()
        .iter()
        .find(|reader| reader.id == id)
        .cloned()
}

fn all() -> Vec<Rc<WindowReader>> {
    registry()
        .map(|windows| windows.open.borrow().clone())
        .unwrap_or_default()
}

/// Let the main window open conversations in windows of their own.
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
    opener: ExternalUrlOpener,
) {
    WINDOWS.set(Some(Rc::new(Windows {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        documents,
        opener,
        next_id: Cell::new(0),
        open: RefCell::default(),
    })));
    let ui = app.global::<ReaderWindows>();
    ui.set_available(true);
    ui.on_open(open);
}

/// The conversations that have a window of their own.
pub(super) fn open_threads() -> Vec<i64> {
    all()
        .iter()
        .filter_map(|reader| reader.row.borrow().thread_id)
        .collect()
}

/// How many conversation windows are open.
pub(super) fn open_windows() -> usize {
    registry().map_or(0, |windows| windows.open.borrow().len())
}

// ---- What the reader host asks of a window ---------------------------------

pub(crate) fn host(id: u64) -> Option<ReaderHost> {
    let windows = registry()?;
    let reader = find(id)?;
    Some(ReaderHost::Window {
        window: reader.window.as_weak(),
        app: windows.app.clone(),
        id,
    })
}

pub(crate) fn with_messages<R>(id: u64, f: impl FnOnce(&mut Vec<MailMessage>) -> R) -> Option<R> {
    let reader = find(id)?;
    let mut messages = reader.messages.borrow_mut();
    Some(f(&mut messages))
}

pub(crate) fn kept_message(id: u64, message_id: i32) -> Option<MailMessage> {
    find(id)?
        .messages
        .borrow()
        .iter()
        .find(|message| message.id == message_id)
        .cloned()
}

pub(crate) fn row(id: u64) -> Option<MailMessage> {
    Some(find(id)?.row.borrow().clone())
}

pub(crate) fn shown_message(id: u64) -> Option<MailMessage> {
    Some(find(id)?.shown())
}

/// What lays out the window's message.
pub(crate) fn renderer(id: u64) -> Option<Rc<RefCell<GpuEmailRenderer>>> {
    Some(Rc::clone(&find(id)?.renderer))
}

/// The message of the conversation the window shows, once the
/// conversation is here.
pub(crate) fn shown_conversation_message(id: u64) -> Option<i64> {
    let reader = find(id)?;
    let messages = reader.messages.borrow();
    messages
        .get(reader.selected.get())
        .map(|message| i64::from(message.id))
}

/// The draft that Continue editing opens beside the message the window shows.
pub(crate) fn draft_beside(id: u64) -> Option<i64> {
    let reader = find(id)?;
    let messages = reader.messages.borrow();
    crate::reader_host::newest_draft_beside(&messages, reader.selected.get())
}

/// The mailbox the window's conversation was opened from, which is `None` for a
/// search that looks in every folder.
pub(crate) fn listed_in(id: u64) -> Option<Option<Scope>> {
    Some(find(id)?.listed_in)
}

/// Show the window's message again, as after it was translated.
pub(crate) fn show_again(id: u64) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    reader.renderer.borrow_mut().loaded_key = None;
    render(&windows, &reader);
}

pub(crate) fn for_each(f: &impl Fn(&ReaderRef)) {
    let Some(app) = registry().and_then(|windows| windows.app.upgrade()) else {
        return;
    };
    for reader in all() {
        f(&reader.reader(&app));
    }
}

pub(crate) fn each_kept_message(f: &mut impl FnMut(&mut MailMessage)) {
    for reader in all() {
        reader.messages.borrow_mut().iter_mut().for_each(&mut *f);
    }
}

/// The conversation of window `id` left where it was: it was archived,
/// deleted, moved or snoozed from the window.
pub(crate) fn conversation_left(id: u64) {
    close(id);
}

/// Close every conversation's window, as the mail database starts over
/// (#948): a window names its conversation by the numbers of rows that are
/// other rows' in the new database.
pub(super) fn close_all() {
    for reader in all() {
        close(reader.id);
    }
}

// ---- Opening and closing ----------------------------------------------------

/// Open the list's conversation with row id `row_id` in a window of its own,
/// or bring forward the window that shows it. An opened message's row opens
/// its conversation at that message.
fn open(row_id: i32) {
    let Some(windows) = registry() else {
        return;
    };
    // Before the launch has the mail open, the list shows the rows the last
    // run left, and nothing can load their conversations. By the time
    // something can, their numbers may name other conversations: the
    // database may have started over (#948).
    if windows.state.borrow().core.is_none() {
        return;
    }
    let (row, message, listed_in) = {
        let state = windows.state.borrow();
        let Some(row) = state.conversation_row(row_id).cloned() else {
            return;
        };
        let message = state.opened_threads.place(row_id);
        let message = message.map(|(_, message)| i64::from(message));
        (row, message, state.listed_in())
    };
    open_row(&windows, row, listed_in, message, false, None);
}

/// A notification can name mail outside the list. Use its account's Inbox
/// for the window's actions, leaving the main window's scope alone.
pub(crate) fn open_notified(
    row: MailMessage,
    message_id: i64,
    activation_token: Option<String>,
) -> bool {
    let Some(windows) = registry() else {
        return false;
    };
    let scope = Scope::Account {
        account_id: row.account_id,
        mailbox: StandardMailbox::Inbox,
    };
    open_row(
        &windows,
        row,
        Some(scope),
        Some(message_id),
        false,
        activation_token,
    )
}

/// Opens the message that a link names. The others of its conversation stay
/// unread, unlike those before a message that a notification tells of.
pub(crate) fn open_linked(row: MailMessage, message_id: i64) -> bool {
    let Some(windows) = registry() else {
        return false;
    };
    let scope = Scope::Account {
        account_id: row.account_id,
        mailbox: StandardMailbox::Inbox,
    };
    open_row(&windows, row, Some(scope), Some(message_id), true, None)
}

/// A second click on a conversation preserves the reader's selection. An opened
/// message in the list and a notification select theirs, including a reply the
/// reader hasn't loaded yet.
fn open_row(
    windows: &Rc<Windows>,
    row: MailMessage,
    listed_in: Option<Scope>,
    message_id: Option<i64>,
    linked: bool,
    activation_token: Option<String>,
) -> bool {
    let Some(app) = windows.app.upgrade() else {
        return false;
    };
    if MailTarget::of(&row).is_none() {
        return false;
    }
    let open = windows
        .open
        .borrow()
        .iter()
        .find(|reader| reader.shows(&row))
        .cloned();
    if let Some(open) = open {
        let native = open.window.window();
        if native.is_minimized() {
            native.set_minimized(false);
        }
        crate::window_controller::window_opened();
        if open.window.show().is_err() {
            return false;
        }
        crate::window_chrome::focus(&open.window, activation_token);
        if let Some(message_id) = message_id {
            *open.row.borrow_mut() = row;
            open.read_wait.stop();
            open.linked.set(linked);
            let index = open
                .messages
                .borrow()
                .iter()
                .position(|message| i64::from(message.id) == message_id);
            if let Some(index) = index {
                select_message(windows, &open, index);
            } else {
                reset_message_view(&open.reader(&app));
                load(windows, &open, Some(message_id));
            }
            mark_read(windows, &open, linked.then_some(message_id));
        }
        return true;
    }
    let window = match crate::window_chrome::secondary_window(ReaderWindow::new) {
        Ok(window) => window,
        Err(error) => {
            app.set_render_status(UiMessage::detail(
                "Could not open the conversation's window: {}",
                error,
            ));
            return false;
        }
    };
    let id = windows.next_id.get() + 1;
    windows.next_id.set(id);
    copy_appearance(&app, &window);
    crate::form_focus::connect(&window);
    #[cfg(system_symbols)]
    {
        crate::look::apple::show(&window);
        crate::look::apple::serve(&window);
    }
    window
        .global::<Shortcuts>()
        .set_single_keys(app.global::<Shortcuts>().get_single_keys());
    window
        .global::<QuickReply>()
        .set_offered(app.global::<QuickReply>().get_offered());
    crate::shortcuts::show_in(&window.global::<Shortcuts>());
    window
        .global::<crate::PopupMenuSpace>()
        .on_popup_place(crate::popup_place::on_top(&window));
    crate::date_fields_ui::install(&window, crate::date_format::current);
    crate::date_fields_ui::set_today(&window, chrono::Local::now().date_naive());
    let renderer = new_renderer(windows, &window, id);
    let reader = Rc::new(WindowReader {
        id,
        window,
        row: RefCell::new(row),
        listed_in,
        messages: RefCell::default(),
        selected: Cell::new(0),
        renderer,
        thread_rows: Rc::new(VecModel::default()),
        label_search: RefCell::default(),
        images_for: Cell::new(None),
        loads: Cell::new(0),
        loading: Cell::new(None),
        resources_pending: Cell::new(false),
        read_wait: Timer::default(),
        linked: Cell::new(linked),
    });
    windows.open.borrow_mut().push(Rc::clone(&reader));
    connect(windows, &app, &reader);
    // The row shows while the conversation loads, as in the main window.
    render(windows, &reader);
    crate::window_places::restore(crate::window_places::Kind::Reader, &reader.window);
    crate::window_controller::window_opened();
    if let Err(error) = reader.window.show() {
        close(id);
        app.set_render_status(UiMessage::detail(
            "Could not open the conversation's window: {}",
            error,
        ));
        return false;
    }
    crate::window_places::shown(crate::window_places::Kind::Reader, &reader.window);
    // On a Mac no token comes along, and a window that a notification opens
    // could stay behind the app in front.
    if cfg!(target_os = "macos") || activation_token.is_some() {
        crate::window_chrome::focus(&reader.window, activation_token);
    }
    let opened = reader.row.borrow().thread_id;
    if let (Some(core), Some(thread)) = (&windows.state.borrow().core, opened) {
        let colors = crate::message_appearance::EmailAppearance::of_setting(&app);
        core.repeated_ends.show_in_window(thread, colors);
    }
    load(windows, &reader, message_id);
    mark_read(windows, &reader, message_id.filter(|_| linked));
    true
}

/// The reader's own renderer, which paints on the CPU like the composer's
/// quotes: the window shares no GPU surface with the main window.
fn new_renderer(
    windows: &Windows,
    window: &ReaderWindow,
    id: u64,
) -> Rc<RefCell<GpuEmailRenderer>> {
    let mut renderer = GpuEmailRenderer::default();
    renderer.set_appearance(crate::message_appearance::EmailAppearance::of(
        &window.global::<MessageColors>(),
    ));
    // Decoded images and fonts arrive on worker threads: one repaint
    // follows a burst of them, as in the main window.
    let posting = Arc::new(AtomicBool::new(false));
    renderer.set_resource_notifier(Arc::new(move || {
        if posting.swap(true, Ordering::AcqRel) {
            return;
        }
        let delivered = Arc::clone(&posting);
        let posted = slint::invoke_from_event_loop(move || {
            delivered.store(false, Ordering::Release);
            if let Some(reader) = find(id)
                && !reader.resources_pending.replace(true)
            {
                Timer::single_shot(Duration::from_millis(50), move || resources_ready(id));
            }
        });
        if posted.is_err() {
            posting.store(false, Ordering::Release);
        }
    }));
    let remote = windows.state.borrow().remote_images_enabled;
    if let Err(error) = renderer.configure_resources(windows.runtime.clone(), remote) {
        tracing::warn!(%error, "message images unavailable in a conversation window");
    }
    Rc::new(RefCell::new(renderer))
}

/// Images or fonts of the window's message were decoded.
fn resources_ready(id: u64) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    reader.resources_pending.set(false);
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    if !reader.renderer.borrow_mut().poll_resources() {
        return;
    }
    let host = reader.reader(&app);
    if !reader.window.get_render_suspended()
        && let Err(error) = paint_reader(&host, &reader.renderer)
    {
        show_as_text(&host, &reader.renderer, error);
    }
    sync_reader_metadata(&host, &reader.renderer);
    host.window().request_redraw();
}

/// Whether window `id` waits to mark its conversation read.
#[cfg(test)]
pub(crate) fn waits_to_mark_read(id: u64) -> bool {
    find(id).is_some_and(|reader| reader.read_wait.running())
}

/// Close window `id` and let its conversation go.
fn close(id: u64) {
    let Some(windows) = registry() else {
        return;
    };
    if let (Some(app), Some(reader)) = (windows.app.upgrade(), find(id)) {
        crate::quick_reply::window_closes(&reader.reader(&app));
    }
    let reader = {
        let mut open = windows.open.borrow_mut();
        let Some(index) = open.iter().position(|reader| reader.id == id) else {
            return;
        };
        open.remove(index)
    };
    let key = ReaderKey::Window(id);
    reader.read_wait.stop();
    let _ = reader.window.hide();
    crate::invitation::forget(key);
    crate::read_receipts::forget(key);
    crate::sender_contact::forget(key);
    crate::translation::forget(key);
    crate::ai_features::forget(key);
    crate::unsubscribe::forget(key);
    crate::message_source::forget(key);
    crate::account_mail_preferences::forget(key);
    if let Some(app) = windows.app.upgrade() {
        crate::quick_reply::clear(&reader.reader(&app));
    }
    // The window goes once the event that closed it is handled, as the
    // callback that asked may still be running.
    Timer::single_shot(Duration::ZERO, move || {
        reader.renderer.borrow_mut().clear();
        drop(reader);
        Timer::single_shot(
            crate::window_controller::TRIM_DELAY,
            crate::memory::release_free_heap_when_idle,
        );
    });
    // A main window closed meanwhile may now end the app.
    crate::window_controller::window_closed();
}

// ---- What the window shows ---------------------------------------------------

/// Read the conversation again, and show the message `selected` of it, else
/// the one shown, else the one it opens on.
fn load(windows: &Rc<Windows>, reader: &Rc<WindowReader>, selected: Option<i64>) {
    load_with(windows, reader, selected, &Arc::default());
}

/// `load`, with what the windows loading at once share.
fn load_with(
    windows: &Rc<Windows>,
    reader: &Rc<WindowReader>,
    selected: Option<i64>,
    reads: &Arc<WindowReads>,
) {
    let Some(core) = windows.state.borrow().core.clone() else {
        return;
    };
    let row = reader.row.borrow().clone();
    // A mail update can restart the load before the requested message arrives.
    let shown = selected
        .or_else(|| reader.loading.get().map(i64::from))
        .or_else(|| shown_conversation_message(reader.id));
    let load = reader.loads.get() + 1;
    reader.loads.set(load);
    reader
        .loading
        .set(shown.and_then(|id| i32::try_from(id).ok()));
    let id = reader.id;
    let reads = Arc::clone(reads);
    let task = windows
        .runtime
        .spawn(async move { core.load_window(&row, shown, &reads).await });
    let spawned = slint::spawn_local(async move {
        let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
        let (Some(windows), Some(reader)) = (registry(), find(id)) else {
            return;
        };
        if reader.loads.get() != load {
            return;
        }
        reader.loading.set(None);
        match result {
            Ok((row, conversation)) if !conversation.messages.is_empty() => {
                show_loaded(&windows, &reader, row, conversation, shown);
            }
            // The conversation is gone from the mail.
            Ok(_) => close(id),
            Err(error) if error.starts_with("not found") => close(id),
            Err(error) => {
                if let Some(app) = windows.app.upgrade() {
                    let host = reader.reader(&app);
                    host.email().set_notice(translated(
                        &app,
                        &UiMessage::detail("Could not load the message: {}", error),
                    ));
                }
            }
        }
    });
    if spawned.is_err() {
        reader.loading.set(None);
    }
}

/// Show the conversation a load read, and the message `shown` of it, else the
/// one it opens on. Its row is newer than the list's, which is read later, or only once
/// the main window shows mail again.
fn show_loaded(
    windows: &Rc<Windows>,
    reader: &Rc<WindowReader>,
    row: MailMessage,
    conversation: MailConversation,
    shown: Option<i64>,
) {
    let opening_index = conversation.opening_index();
    let messages = conversation.messages;
    // As in the main window, the next draft follows one that is sent.
    let next = reader
        .messages
        .borrow()
        .get(reader.selected.get())
        .filter(|_| row.in_drafts)
        .and_then(|before| crate::mail_view_model::next_draft(before, &messages))
        .map(i64::from);
    let index = next
        .or(shown)
        .and_then(|shown| {
            messages
                .iter()
                .position(|message| i64::from(message.id) == shown)
        })
        .unwrap_or(opening_index);
    *reader.row.borrow_mut() = row;
    *reader.messages.borrow_mut() = messages;
    reader.selected.set(index);
    render(windows, reader);
    // Only the message asked for came with its body.
    if next.is_some() {
        load(windows, reader, next);
    }
}

/// Load window `id`'s conversation again and wait for it, as no event loop
/// runs in a test. `runtime` itself runs the loads begun before, which this
/// one may wait for.
#[cfg(test)]
pub(crate) fn load_now(id: u64, runtime: &tokio::runtime::Runtime) {
    let (windows, reader) = (registry().unwrap(), find(id).unwrap());
    let core = windows.state.borrow().core.clone().unwrap();
    let row = reader.row.borrow().clone();
    let shown = shown_conversation_message(id);
    let (row, conversation) = runtime
        .block_on(core.load_window(&row, shown, &WindowReads::default()))
        .unwrap();
    show_loaded(&windows, &reader, row, conversation, shown);
}

/// Show what the window's reader shows, as the main window's does for its
/// selection.
fn render(windows: &Windows, reader: &WindowReader) {
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    let host = reader.reader(&app);
    let row = reader.row.borrow().clone();
    let (shown, sent_here, allow_remote) = {
        let state = windows.state.borrow();
        let messages = reader.messages.borrow();
        let loaded = !messages.is_empty();
        let index = reader.selected.get().min(messages.len().saturating_sub(1));
        reader.selected.set(index);
        let mut shown = messages.get(index).cloned().unwrap_or_else(|| row.clone());
        if loaded {
            // A conversation goes by its own subject, as the list shows it.
            shown.subject = row.subject.clone();
            reconcile_model_rows_by(
                &reader.thread_rows,
                crate::mail_view_model::make_thread_rows(
                    &messages,
                    index,
                    &state.favicon_icons,
                    &[],
                ),
                |row| row.index,
                PartialEq::eq,
            );
        } else {
            reader.thread_rows.set_vec(Vec::new());
        }
        // A reply reminder waits on mail the user sent in the conversation.
        let sent_here = if loaded {
            messages.iter().any(|message| message.is_outgoing)
        } else {
            row.is_outgoing || row.has_replied
        };
        let ui = host.ui();
        ui.set_selected_thread_index(i32::try_from(index).unwrap_or(i32::MAX));
        ui.set_draft_beside(crate::reader_host::newest_draft_beside(&messages, index).is_some());
        ui.set_selected_account_uses_labels(state.connected_accounts.iter().any(|account| {
            account.id == row.account_id && account.mail_protocol == MailProtocol::Gmail
        }));
        copy_local_mail(&app, &host);
        host.global::<LocalMailUi>()
            .set_selected(state.local_mail.map(|local| local.account_id) == Some(row.account_id));
        crate::mail_view_model::apply_label_rows(
            &host,
            &state.labels,
            Some(&row),
            &reader.label_search.borrow(),
        );
        crate::mail_limits::show_selected(&host, Some(&row));
        crate::mail_view_model::apply_selected_favicon(
            &host,
            state.favicon_icons.get(&shown.domain),
        );
        if reader.images_for.get() != Some(shown.id) {
            reader.images_for.set(None);
        }
        let allow_remote = state.allow_remote_images(&shown, reader.images_for.get().is_some());
        (shown, sent_here, allow_remote)
    };
    let reminder = host.reminder();
    reminder.set_open_remind_time(
        shown
            .reply_reminder_at
            .map(|at| crate::mail_view_model::upcoming_time(at, &Local::now()))
            .unwrap_or_default()
            .into(),
    );
    reminder.set_open_due(shown.reply_reminder_due);
    reminder.set_can_remind(sent_here);
    let id = i64::from(shown.id);
    crate::ignored_mail::show_selected(&host, &windows.state);
    if let Err(error) = apply_email(&host, shown, &reader.renderer, false, allow_remote) {
        app.set_render_status(UiMessage::detail("Could not show the message: {}", error));
    } else if let Some(core) = &windows.state.borrow().core {
        let end = &reader.renderer.borrow().repeated_end;
        core.repeated_ends.shown(id, end.as_ref());
    }
    crate::reader_host::shown_again(&windows.state, &host);
}

/// The window's row as the list has it now: labels and flags change there.
fn refresh_row(windows: &Windows, reader: &WindowReader) {
    let state = windows.state.borrow();
    let current = state
        .messages
        .iter()
        .find(|row| row.id == reader.row.borrow().id && reader.shows(row));
    if let Some(current) = current {
        let mut row = reader.row.borrow_mut();
        // The window stays with what it was opened from.
        let (from_trash, listed, archive_list) = (row.from_trash, row.listed, row.archive_list);
        row.update_from(current);
        row.from_trash = from_trash;
        row.listed = listed;
        row.archive_list = archive_list;
    }
}

/// The list changed: a window whose row's labels changed there, or what the
/// user may do with its mail, shows them.
pub(super) fn list_changed() {
    let Some(windows) = registry() else {
        return;
    };
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    for reader in all() {
        let (labels, rights, in_trash, archives) = {
            let row = reader.row.borrow();
            (row.labels.clone(), row.rights, row.in_trash, row.archives())
        };
        refresh_row(&windows, &reader);
        let row = reader.row.borrow().clone();
        if row.rights != rights || row.in_trash != in_trash || row.archives() != archives {
            crate::mail_limits::show_selected(&reader.reader(&app), Some(&row));
        }
        // The rights say which labels the picker lists.
        if row.labels != labels || row.rights != rights {
            let state = windows.state.borrow();
            crate::mail_view_model::apply_label_rows(
                &reader.reader(&app),
                &state.labels,
                Some(&row),
                &reader.label_search.borrow(),
            );
        }
    }
}

/// Mail changed: windows whose conversation did read it again, and close
/// when it is gone.
pub(super) fn mail_changed(changed: &ChangedMail<'_>) {
    let Some(windows) = registry() else {
        return;
    };
    let reads = Arc::default();
    for reader in all() {
        let reached = changed.reaches(&reader.row.borrow(), &reader.messages.borrow());
        if reached {
            load_with(&windows, &reader, None, &reads);
        }
    }
}

/// Mark the window's conversation read, or only `message` of it, as Settings
/// says: as it opens, or once it has stayed open a while.
fn mark_read(windows: &Windows, reader: &WindowReader, message: Option<i64>) {
    let (delay, core) = {
        let state = windows.state.borrow();
        if !state.using_core {
            return;
        }
        (state.mark_read.delay(), state.core.clone())
    };
    let row = reader.row.borrow().clone();
    let target = match (message, row.thread_id) {
        (Some(id), Some(thread_id)) => Some(MailTarget::Message { id, thread_id }),
        _ => MailTarget::of(&row),
    };
    let (Some(delay), Some(core), Some(target)) = (delay, core, target) else {
        return;
    };
    if !row.unread || !row.rights.mark_read {
        return;
    }
    let runtime = windows.runtime.clone();
    let app = windows.app.clone();
    let mark = move || {
        runtime.spawn(async move {
            if let Err(error) = core.mark_opened(target).await {
                let _ = app.upgrade_in_event_loop(move |app| {
                    app.set_render_status(UiMessage::detail(
                        "Could not mark message as read: {}",
                        error,
                    ));
                });
            }
        });
    };
    if delay.is_zero() {
        mark();
    } else {
        // The window owns the wait: closing it first leaves the mail unread.
        let mut mark = Some(mark);
        reader
            .read_wait
            .start(slint::TimerMode::SingleShot, delay, move || {
                if let Some(mark) = mark.take() {
                    mark();
                }
            });
    }
}

// ---- The window's look and settings ------------------------------------------

/// The main window's look: its theme, colors, icon and text size, how much
/// it moves, and how messages are colored.
fn copy_appearance(app: &AppWindow, window: &ReaderWindow) {
    crate::theme::copy_look(app, window);
    #[cfg(system_material)]
    crate::look::windows::settings::copy(app, window);
    #[cfg(appkit_look)]
    crate::look::apple::settings::copy(window);
    #[cfg(target_os = "windows")]
    crate::window_chrome::follow_theme(window.window());
    window.set_theme(app.get_theme_mode());
    window.set_interface_text_size(app.get_interface_text_size());
    let hidden = app.global::<ScreenSharing>().get_hidden();
    window.global::<ScreenSharing>().set_hidden(hidden);
    window
        .global::<crate::ToolbarNames>()
        .set_shown(app.global::<crate::ToolbarNames>().get_shown());
    window.set_print_supported(app.get_print_supported());
    window.set_browser_supported(app.get_browser_supported());
    let preference = app.global::<MessageColors>().get_preference();
    let colors = window.global::<MessageColors>();
    if colors.get_preference() != preference {
        colors.set_preference(preference);
    }
}

/// The main window's look changed: the windows follow it.
pub(super) fn appearance_changed(app: &AppWindow) {
    for reader in all() {
        copy_appearance(app, &reader.window);
    }
}

/// Keys that type a character were turned on or off in Settings: the
/// windows follow.
pub(super) fn single_keys_changed(enabled: bool) {
    for reader in all() {
        reader.window.global::<Shortcuts>().set_single_keys(enabled);
    }
}

/// The reply under a message was turned on or off in Settings: the windows
/// follow.
pub(super) fn quick_reply_offered(enabled: bool) {
    for reader in all() {
        reader.window.global::<QuickReply>().set_offered(enabled);
    }
}

/// Replies being written show at another zoom: the windows follow.
pub(super) fn compose_zoom_changed(factor: f32) {
    for reader in all() {
        reader.window.global::<ComposeZoom>().set_factor(factor);
    }
}

/// The place for a message's files changed: the windows follow.
pub(super) fn attachments_placed(above: bool) {
    for reader in all() {
        let attachments = reader.window.global::<crate::MailAttachments>();
        attachments.set_above(above);
    }
}

/// Actions got other keys in Settings, or from another device: the windows
/// follow.
pub(super) fn shortcuts_changed() {
    for reader in all() {
        crate::shortcuts::show_in(&reader.window.global::<Shortcuts>());
    }
}

/// The day or the date formats changed: the date and time fields of the
/// windows follow, as the main window's do.
pub(super) fn date_fields_changed(today: chrono::NaiveDate, formats: bool) {
    for reader in all() {
        crate::date_fields_ui::set_today(&reader.window, today);
        if formats {
            crate::date_fields_ui::formats_changed(&reader.window, &*crate::date_format::current());
        }
    }
}

/// What the reader's menus offer for local mail.
fn copy_local_mail(app: &AppWindow, host: &ReaderRef) {
    let (from, to) = (app.global::<LocalMailUi>(), host.global::<LocalMailUi>());
    to.set_account_id(from.get_account_id());
    to.set_can_send(from.get_can_send());
    to.set_messages(from.get_messages());
    to.set_size(from.get_size());
}

/// The allowed remote-image senders changed in Settings, by sync or in a
/// conversation window. Every window shows the new choice at once.
pub(super) fn remote_image_senders_changed() {
    let Some(windows) = registry() else {
        return;
    };
    for reader in all() {
        render(&windows, &reader);
    }
}

/// Remote images were allowed or blocked in Settings.
pub(super) fn remote_images_changed(enabled: bool) {
    let Some(windows) = registry() else {
        return;
    };
    for reader in all() {
        reader.images_for.set(None);
        let configured = reader
            .renderer
            .borrow_mut()
            .configure_resources(windows.runtime.clone(), enabled);
        if let Err(error) = configured {
            tracing::warn!(%error, "message images unavailable in a conversation window");
        }
        reader.renderer.borrow_mut().loaded_key = None;
        render(&windows, &reader);
    }
}

// ---- What the window does ---------------------------------------------------

/// Connect the window to the app: its reader's input and features, what is
/// done to its conversation, and the window's own life.
fn connect(windows: &Rc<Windows>, app: &AppWindow, reader: &Rc<WindowReader>) {
    let host = reader.reader(app);
    let id = reader.id;
    let window = &reader.window;
    host.ui()
        .set_thread_messages(ModelRc::from(reader.thread_rows.clone()));
    host.global::<KeyboardKeys>()
        .on_chord(crate::keyboard_keys::chord);
    crate::theme::register_theme_utilities(&host.global::<ThemeUtilities>());
    host.global::<ZoomApi>()
        .on_resolve(|action, current, minimum, maximum| {
            crate::preview_controls::zoom_or_invalid(&action, current, minimum, maximum)
        });
    let email = host.email();
    email.on_mailbox_text(|name, address| mailbox_text(&name, &address).into());
    email.on_email_within(|address, room| email_within(&address, room).into());
    email.on_ensure_body(move |message_id| ensure_body(id, message_id));
    email.on_retry_images(move || show_again(id));
    email.on_show_again(move || show_again(id));
    email.on_retry_body(move |message_id| {
        let (Some(windows), Some(reader)) = (registry(), find(id)) else {
            return;
        };
        let Some(app) = windows.app.upgrade() else {
            return;
        };
        let core = windows.state.borrow().core.clone();
        retry_body(&reader.reader(&app), core, &windows.runtime, message_id);
    });

    register_renderer_input_callbacks(&host, &reader.renderer, false, windows.opener.clone());
    crate::invitation::attach(&host);
    crate::read_receipts::attach(&host);
    crate::translation::attach(&host);
    crate::ai_features::attach(&host);
    crate::unsubscribe::attach(&host);
    crate::block_sender::attach(&host);
    crate::sender_contact::attach(&host);
    crate::sender_search::attach(&host);
    crate::ignored_mail::attach(&host);
    crate::label_keys::attach(&host, &windows.state);
    crate::text_encoding::attach(&host);
    crate::quick_reply::attach(&host);
    crate::remote_images::attach(&host, &windows.state, &windows.runtime);
    crate::message_source::attach(&host);
    crate::message_files::attach(&host);
    crate::mail_rules::attach(&host);
    crate::event_from_message::attach(&host);
    crate::message_link::attach(&host);
    crate::composer::attach_template_from_message(&host);
    crate::attachment_controller::register(
        &host,
        &windows.state,
        &windows.runtime,
        windows.documents.clone(),
    );
    host.global::<crate::MailAttachments>()
        .set_above(app.global::<crate::MailAttachments>().get_above());
    crate::move_picker::attach(&host, &windows.state, &windows.runtime);
    crate::when_picker::attach_reader(&host, &windows.state, &windows.runtime);
    crate::account_mail_preferences::attach_reader(&host, &windows.state, &windows.runtime);
    host.global::<AiSummary>().on_reply_with(move |text| {
        compose(id, "reply", Some(text.to_string()));
    });

    window.on_message_action(move |action| act(id, &action));
    window.on_compose_message_action(move |action| compose(id, &action, None));
    window.on_toggle_mail_label(move |label_id, applied| toggle_label(id, label_id, applied));
    window.on_save_mail_label(move |label_id, name, color, global| {
        save_label(id, label_id, name.to_string(), color, global);
    });
    window.on_search_mail_labels(move |query| search_labels(id, &query));
    window.on_select_thread_message(move |index| select_thread_message(id, index));
    window.on_print_message(move || print(id));
    window.on_open_message_in_browser(move || open_in_browser(id));
    window.on_report_rendering_issue(move || {
        if let Some(windows) = registry()
            && let Some(app) = windows.app.upgrade()
            && let Some(reader) = find(id)
        {
            crate::rendering_report::report(&reader.reader(&app));
        }
    });
    window.on_load_remote_images_for_message(move || load_remote_images(id));
    window.on_request_close(move || close(id));
    window.window().on_close_requested(move || {
        close(id);
        slint::CloseRequestResponse::HideWindow
    });
    watch(window, id);
}

/// The window's own events: it returns the memory input leaves behind
/// once it goes still, keeps no pixels while minimized, hands its help to
/// the keyboard on a key press, takes back what the main window's notice
/// tells of for Undo's key, and quits the app for Control+Q, as the main
/// window does.
fn watch(window: &ReaderWindow, id: u64) {
    let help = window.as_weak();
    let modifiers = Cell::new(winit::keyboard::ModifiersState::empty());
    window.window().on_winit_window_event(move |native, event| {
        use winit::event::WindowEvent;
        if !matches!(event, WindowEvent::RedrawRequested) {
            crate::memory::window_used();
        }
        if let WindowEvent::KeyboardInput { event, .. } = event
            && event.state.is_pressed()
            && let Some(window) = help.upgrade()
        {
            crate::label_keys::note_key(event, modifiers.get());
            window.global::<ActionTooltip>().set_keyboard(true);
        }
        match event {
            WindowEvent::ModifiersChanged(state) => modifiers.set(state.state()),
            WindowEvent::KeyboardInput { event, .. } => {
                if let Some(app) = registry().and_then(|windows| windows.app.upgrade()) {
                    #[cfg(linux_desktop)]
                    if crate::window_chrome::quit_key(&app, event, modifiers.get()) {
                        return EventResult::PreventDefault;
                    }
                    if let Some(window) = help.upgrade()
                        && !window.get_dialog_open()
                        && crate::window_chrome::undo_key(
                            &app,
                            window.window(),
                            event,
                            modifiers.get(),
                        )
                    {
                        return EventResult::PreventDefault;
                    }
                }
            }
            _ => {}
        }
        if matches!(
            event,
            WindowEvent::Resized(_) | WindowEvent::Focused(_) | WindowEvent::Occluded(_)
        ) {
            let minimized = native
                .with_winit_window(|window| window.is_minimized())
                .flatten()
                .unwrap_or(false);
            minimized_changed(id, minimized);
        }
        if let WindowEvent::Focused(focused) = event
            && let Some(window) = help.upgrade()
        {
            window.global::<crate::WindowChrome>().set_active(*focused);
            #[cfg(appkit_look)]
            crate::look::apple::settings::set_in_front(&window, *focused);
        }
        #[cfg(system_material)]
        if let WindowEvent::CursorMoved { .. } = event
            && let Some(window) = help.upgrade()
        {
            crate::look::windows::settings::pointer_moved(&window);
        }
        if matches!(event, WindowEvent::Resized(_))
            && let Some(window) = help.upgrade()
        {
            crate::window_places::changed(crate::window_places::Kind::Reader, &window);
        }
        EventResult::Propagate
    });
}

/// The window was minimized, or shown again: it keeps no pixels meanwhile.
fn minimized_changed(id: u64, minimized: bool) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    if reader.window.get_render_suspended() == minimized {
        return;
    }
    reader.window.set_render_suspended(minimized);
    reader.renderer.borrow_mut().set_suspended(minimized);
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    reader_suspended(&reader.reader(&app), &reader.renderer, minimized, false);
}

/// The reader asks for a message of the conversation again, as "Reload
/// message" does.
fn ensure_body(id: u64, message_id: i32) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    if message_id < 0 || reader.loading.get() == Some(message_id) {
        return;
    }
    let known = reader
        .messages
        .borrow()
        .iter()
        .any(|message| message.id == message_id);
    load(&windows, &reader, known.then_some(i64::from(message_id)));
}

/// Another message of the conversation opens in the window.
fn select_thread_message(id: u64, index: i32) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    select_message(&windows, &reader, index);
    let unread = reader.messages.borrow().get(index).cloned();
    if reader.linked.get()
        && let Some(message) = unread.filter(|message| message.unread)
    {
        mark_read(&windows, &reader, Some(message.id.into()));
    }
}

fn select_message(windows: &Rc<Windows>, reader: &Rc<WindowReader>, index: usize) {
    let message = reader.messages.borrow().get(index).cloned();
    let Some(message) = message else {
        return;
    };
    if index == reader.selected.get() && reader.loading.get().is_none_or(|id| id == message.id) {
        return;
    }
    // A pending load mustn't move the selection back after a manual choice.
    if reader.loading.take().is_some() {
        reader.loads.set(reader.loads.get() + 1);
    }
    reader.selected.set(index);
    if let Some(app) = windows.app.upgrade() {
        reset_message_view(&reader.reader(&app));
    }
    render(windows, reader);
    if message.body_pending || message.html.is_none() {
        load(windows, reader, Some(i64::from(message.id)));
    }
}

fn reset_message_view(host: &ReaderRef) {
    let ui = host.ui();
    ui.set_text_mode(false);
    ui.set_source_mode(false);
    crate::message_source::hide(host);
    ui.set_rendering_info_open(false);
}

/// Archive, delete, star, mark or report the window's conversation. What
/// takes it from where it was closes the window.
fn act(id: u64, action: &str) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    let row = reader.row.borrow().clone();
    // Nothing here to archive: the key does nothing.
    let Some(operation) = mail_work::Operation::on_row(action, &row) else {
        return;
    };
    // The buttons for it are hidden, but its keys work still.
    if row.drafts_lack(action) {
        return;
    }
    if !crate::mail_limits::allows(row.rights, action) {
        crate::undo::not_allowed(&app);
        return;
    }
    // Marking by hand settles the read state, as in the main window: the
    // window's wait mustn't change it afterwards.
    if operation.sets_read_state() {
        reader.read_wait.stop();
    }
    let result = (|| {
        let core = windows
            .state
            .borrow()
            .core
            .clone()
            .filter(|_| windows.state.borrow().using_core)
            .ok_or_else(|| "mail account is not ready".to_owned())?;
        let target = MailTarget::of(&row).ok_or_else(|| "no message is selected".to_owned())?;
        mail_work::enqueue(&windows.state, core, vec![(row.id, target, operation)])
    })();
    match result {
        Ok(()) if matches!(action, "archive" | "trash" | "delete_permanently" | "spam") => {
            close(id);
        }
        Ok(()) => {}
        Err(error) => {
            app.set_render_status(UiMessage::detail("Message action failed: {}", error));
        }
    }
}

/// Reply, forward or edit from the window: the message opens in a composer
/// window of its own, with `reply` written in it when there is one.
fn compose(id: u64, action: &str, reply: Option<String>) {
    let Some(windows) = registry() else {
        return;
    };
    let (Some(app), Some(reader)) = (windows.app.upgrade(), find(id)) else {
        return;
    };
    crate::composer::compose_from_reader(&app, &reader.reader(&app), action, reply);
}

fn toggle_label(id: u64, label_id: i32, applied: bool) {
    let Some(reader) = find(id) else {
        return;
    };
    let row = reader.row.borrow().clone();
    if let Ok(operations) = crate::label_operations(Some(&row), label_id, applied) {
        change_labels(id, operations);
    }
}

/// Changes the labels of the message in the window.
pub(crate) fn change_labels(id: u64, operations: crate::label_keys::LabelOperations) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    let result = crate::label_keys::enqueue(&windows.state, operations.clone());
    if result.is_err() {
        return crate::label_keys::show(&app, result);
    }
    // The chips change at once; the list's row follows later.
    let mut row = reader.row.borrow_mut();
    for (_, _, operation) in operations {
        if let mail_work::Operation::Label(label, applied) = operation {
            row.labels.retain(|applied| *applied != label);
            if applied {
                row.labels.push(label);
            }
        }
    }
    drop(row);
    let state = windows.state.borrow();
    crate::mail_view_model::apply_label_rows(
        &reader.reader(&app),
        &state.labels,
        Some(&reader.row.borrow()),
        &reader.label_search.borrow(),
    );
}

fn save_label(id: u64, label_id: i32, name: String, color: slint::Color, global: bool) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    let row = reader.row.borrow().clone();
    crate::save_mail_label(
        &app,
        &windows.state,
        &windows.runtime,
        Some(&row),
        crate::LabelEdit {
            label_id,
            owner_account_id: -1,
            name,
            color,
            global,
            parent_label_id: -1,
        },
    );
    load(&windows, &reader, None);
}

fn search_labels(id: u64, query: &str) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    reader.label_search.replace(query.to_owned());
    let state = windows.state.borrow();
    let rows =
        crate::mail_view_model::make_label_rows(&state.labels, Some(&reader.row.borrow()), query);
    reader
        .reader(&app)
        .ui()
        .set_mail_label_results(ModelRc::new(VecModel::from(rows)));
}

fn print(id: u64) {
    let Some(windows) = registry() else {
        return;
    };
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    match crate::account_controller::print_shown_message(
        &app,
        &windows.state,
        ReaderKey::Window(id),
    ) {
        Ok(()) => app.set_render_status(UiMessage::plain("Opened the system print view.")),
        Err(error) => crate::undo::tell(&app, error),
    }
}

fn open_in_browser(id: u64) {
    let Some(windows) = registry() else {
        return;
    };
    let Some(app) = windows.app.upgrade() else {
        return;
    };
    crate::account_controller::open_in_browser(&app, &windows.state, ReaderKey::Window(id));
}

/// Load once in the window showing this message.
fn load_remote_images(id: u64) {
    let (Some(windows), Some(reader)) = (registry(), find(id)) else {
        return;
    };
    if !cfg!(feature = "remote-content") {
        if let Some(app) = windows.app.upgrade() {
            app.set_render_status(UiMessage::plain("Remote-image loading is disabled."));
        }
        return;
    }
    let message = reader.window.global::<EmailReader>().get_message_id();
    if shown_conversation_message(id) != Some(i64::from(message)) {
        return;
    }
    reader.images_for.set(Some(message));
    render(&windows, &reader);
}
