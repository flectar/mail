//! The window a reader shows the open message in (#254). Each window has its
//! own reader globals, so the reader's rendering and input reach them through
//! its host rather than through the main window, and the same code drives
//! the main window's reader and a conversation's window of its own.

use super::*;

/// Which reader: the main window's, or a conversation window's. What a
/// module keeps for a reader, it keeps under this key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ReaderKey {
    Main,
    #[cfg(desktop)]
    Window(u64),
}

impl ReaderKey {
    /// The reader's window, while it is open.
    pub(crate) fn host(self, app: &slint::Weak<AppWindow>) -> Option<ReaderHost> {
        match self {
            Self::Main => Some(ReaderHost::Main(app.clone())),
            #[cfg(desktop)]
            Self::Window(id) => crate::reader_window::host(id),
        }
    }
}

/// The conversation a reader shows, to change what it keeps of a message, as
/// a card read again. `None` once the reader's window is gone.
pub(crate) fn with_messages<R>(
    state: &RefCell<InboxState>,
    key: ReaderKey,
    f: impl FnOnce(&mut Vec<MailMessage>) -> R,
) -> Option<R> {
    match key {
        ReaderKey::Main => Some(f(&mut state.borrow_mut().conversation_messages)),
        #[cfg(desktop)]
        ReaderKey::Window(id) => crate::reader_window::with_messages(id, f),
    }
}

/// What the core changed of the mail that readers show.
pub(crate) struct ChangedMail<'a> {
    pub(crate) threads: &'a HashSet<i64>,
    pub(crate) all: bool,
    /// A send was tried, so a draft that waits to go out may tell more.
    pub(crate) send_tried: bool,
}

impl ChangedMail<'_> {
    /// Whether it reaches the conversation of `row`, of which a reader has
    /// loaded `messages`.
    pub(crate) fn reaches(&self, row: &MailMessage, messages: &[MailMessage]) -> bool {
        let waits = |message: &MailMessage| {
            message.send_at.is_some()
                || message.send_uncertain
                || message.send_waiting
                || message.being_sent
        };
        self.all
            || row
                .thread_id
                .is_some_and(|thread| self.threads.contains(&thread))
            || (self.send_tried && (waits(row) || messages.iter().any(waits)))
    }
}

/// The core changed mail: conversation windows it reaches read theirs again,
/// whichever view the main window shows. Returns the thread of the main
/// window's open conversation, and whether that is to be read again too.
pub(crate) fn mail_changed(
    state: &RefCell<InboxState>,
    changed: &ChangedMail<'_>,
) -> (Option<i64>, bool) {
    #[cfg(desktop)]
    crate::reader_window::mail_changed(changed);
    let Some(row) = row(state, ReaderKey::Main) else {
        return (None, changed.all);
    };
    let state = state.borrow();
    let messages = if state.conversation_owner_id == Some(row.id) {
        state.conversation_messages.as_slice()
    } else {
        &[]
    };
    (row.thread_id, changed.reaches(&row, messages))
}

/// The list row of the conversation a reader shows, which names the thread
/// or message that actions act on.
pub(crate) fn row(state: &RefCell<InboxState>, key: ReaderKey) -> Option<MailMessage> {
    match key {
        ReaderKey::Main => {
            let state = state.borrow();
            state
                .selected_id
                .and_then(|id| state.messages.iter().find(|message| message.id == id))
                .cloned()
        }
        #[cfg(desktop)]
        ReaderKey::Window(id) => crate::reader_window::row(id),
    }
}

/// The mailbox a reader's conversation is in, as moving it counts it: the
/// list's, or the one a window's conversation was opened from. A search that
/// looks in every folder says of none.
pub(crate) fn listed_in(state: &RefCell<InboxState>, key: ReaderKey) -> Option<Scope> {
    match key {
        ReaderKey::Main => state.borrow().listed_in(),
        #[cfg(desktop)]
        ReaderKey::Window(id) => {
            crate::reader_window::listed_in(id).unwrap_or_else(|| state.borrow().listed_in())
        }
    }
}

/// The message a reader shows: one of its conversation's, or the list row
/// while the conversation loads.
pub(crate) fn shown_message(state: &RefCell<InboxState>, key: ReaderKey) -> Option<MailMessage> {
    with_shown_message(state, key, MailMessage::clone)
}

/// Calls `then` with all of `page`, its pictures in it: at once when none of
/// them is in a file, and otherwise once they are read.
pub(crate) fn with_whole_page(
    state: &RefCell<InboxState>,
    runtime: &tokio::runtime::Handle,
    page: MessagePage,
    then: impl FnOnce(Result<Arc<str>, String>) + 'static,
) {
    if page.files().is_empty() {
        return then(Ok(Arc::clone(page.short())));
    }
    let core = state.borrow().core.as_ref().map(CoreMailSource::file_core);
    let Some(core) = core else {
        return then(Err("the mail isn't open".to_owned()));
    };
    let whole = runtime.spawn(async move { core.whole_page(&page).await });
    let waits = slint::spawn_local(async move {
        then(match whole.await {
            Ok(whole) => whole.map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        });
    });
    if let Err(error) = waits {
        tracing::warn!(%error, "nothing waits for the message's pictures");
    }
}

/// The HTML source of the message a reader shows, while its pictures aren't in
/// files. [`with_html_source`] has it for each message.
pub(crate) fn html_source(
    state: &RefCell<InboxState>,
    key: ReaderKey,
) -> Option<slint::SharedString> {
    let page = with_shown_message(state, key, mail_render_projection::html_source);
    page.map_or_else(
        || Some(Default::default()),
        |page| {
            page.files()
                .is_empty()
                .then(|| page.short().as_ref().into())
        },
    )
}

/// Calls `then` with the HTML source of the message a reader shows. A picture
/// that can't be had is named there as in the message.
pub(crate) fn with_html_source(
    state: &RefCell<InboxState>,
    runtime: &tokio::runtime::Handle,
    key: ReaderKey,
    then: impl FnOnce(slint::SharedString) + 'static,
) {
    let Some(page) = with_shown_message(state, key, mail_render_projection::html_source) else {
        return then(Default::default());
    };
    let named = page.clone();
    with_whole_page(state, runtime, page, move |whole| {
        then(match whole {
            Ok(whole) => whole.as_ref().into(),
            Err(error) => {
                tracing::warn!(%error, "the source shows without its pictures");
                named.without_pictures().into()
            }
        });
    });
}

/// The source for the view of it, or nothing yet, and then it shows once it's
/// there. `asked` counts how often it was asked for.
fn source_to_show(
    host: &ReaderHost,
    state: &RefCell<InboxState>,
    runtime: &tokio::runtime::Handle,
    key: ReaderKey,
    asked: &Rc<Cell<u64>>,
) -> slint::SharedString {
    let this = asked.get().wrapping_add(1);
    asked.set(this);
    if let Some(source) = html_source(state, key) {
        return source;
    }
    let shown = with_shown_message(state, key, |message| message.id);
    let (host, asked) = (host.clone(), Rc::clone(asked));
    with_html_source(state, runtime, key, move |source| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let ui = reader.ui();
        let same = shown == Some(reader.email().get_message_id());
        if same && asked.get() == this && ui.get_source_mode() {
            ui.set_selected_source(source);
        }
    });
    Default::default()
}

/// The text of the message a reader shows.
fn plain_text(state: &RefCell<InboxState>, key: ReaderKey) -> slint::SharedString {
    let laid_out = renderer(state, key).and_then(|renderer| {
        let renderer = renderer.borrow();
        renderer.has_document().then(|| renderer.plain_text())
    });
    laid_out
        .or_else(|| {
            with_shown_message(state, key, |message| {
                crate::email_document::fallback(crate::kept_messages::shown_html(message).short())
            })
        })
        .unwrap_or_default()
        .into()
}

/// What the plain text view shows: the text the sender wrote, if there is one.
fn text_view(state: &RefCell<InboxState>, key: ReaderKey) -> slint::SharedString {
    with_shown_message(state, key, |message| {
        let text = message.text.as_deref().filter(|text| !text.is_empty());
        text.map(slint::SharedString::from)
    })
    .flatten()
    .unwrap_or_else(|| plain_text(state, key))
}

/// The reader takes the source and the text of its message when something asks
/// for them, and doesn't keep them. They can be megabytes long.
pub(crate) fn offer_texts(
    host: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let (ui, key) = (host.ui(), host.key());
    let shown = Rc::clone(state);
    let (reader, asked) = (host.host(), Rc::new(Cell::new(0)));
    let handle = runtime.clone();
    ui.on_html_source(move || source_to_show(&reader, &shown, &handle, key, &asked));
    let (shown, reader) = (Rc::clone(state), host.host());
    let handle = runtime.clone();
    ui.on_copy_html_source(move || {
        let reader = reader.clone();
        with_html_source(&shown, &handle, key, move |source| {
            if let Some(reader) = reader.upgrade() {
                renderer_input_controller::copy_text(&reader, source.into());
                reader.ui().invoke_copy_email_status("Copied HTML source".into());
            }
        });
    });
    let shown = Rc::clone(state);
    ui.on_plain_text(move |_| plain_text(&shown, key));
    let shown = Rc::clone(state);
    ui.on_text_view(move |_| text_view(&shown, key));
}

fn with_shown_message<R>(
    state: &RefCell<InboxState>,
    key: ReaderKey,
    f: impl FnOnce(&MailMessage) -> R,
) -> Option<R> {
    match key {
        ReaderKey::Main => {
            let state = state.borrow();
            let row = state
                .selected_id
                .and_then(|id| state.messages.iter().find(|message| message.id == id))?;
            let shown = if state.conversation_owner_id == Some(row.id) {
                state
                    .conversation_messages
                    .get(state.conversation_selected_index)
                    .unwrap_or(row)
            } else {
                row
            };
            Some(f(shown))
        }
        #[cfg(desktop)]
        ReaderKey::Window(id) => crate::reader_window::with_shown_message(id, f),
    }
}

/// What lays out the message a reader shows.
pub(crate) fn renderer(
    state: &RefCell<InboxState>,
    key: ReaderKey,
) -> Option<Rc<RefCell<crate::renderer::GpuEmailRenderer>>> {
    match key {
        ReaderKey::Main => Some(Rc::clone(&state.borrow().email_renderer)),
        #[cfg(desktop)]
        ReaderKey::Window(id) => crate::reader_window::renderer(id),
    }
}

/// The message of the conversation a reader shows, once the conversation is
/// here: not the list's row, which stands in for it while it loads.
pub(crate) fn shown_conversation_message(
    state: &RefCell<InboxState>,
    key: ReaderKey,
) -> Option<i64> {
    match key {
        ReaderKey::Main => {
            let state = state.borrow();
            let row = state.selected_id?;
            if state.conversation_owner_id != Some(row) {
                return None;
            }
            state
                .conversation_messages
                .get(state.conversation_selected_index)
                .map(|message| i64::from(message.id))
        }
        #[cfg(desktop)]
        ReaderKey::Window(id) => crate::reader_window::shown_conversation_message(id),
    }
}

/// The draft a reader shows, as a row that names it alone, so that what the
/// user does with it reaches it and no other draft of its conversation. While
/// the conversation loads, that is the list's row.
pub(crate) fn shown_draft(state: &RefCell<InboxState>, key: ReaderKey) -> Option<MailMessage> {
    let mut draft = shown_message(state, key)?;
    if let Some(id) = shown_conversation_message(state, key) {
        draft.message_id = Some(id);
    }
    Some(draft)
}

/// The newest draft among a conversation's `messages` that Continue editing
/// opens beside the one shown. None while that is a draft itself.
pub(crate) fn newest_draft_beside(messages: &[MailMessage], shown: usize) -> Option<i64> {
    messages
        .get(shown)
        .filter(|shown| !shown.opens_as_draft())?;
    messages
        .iter()
        .rfind(|message| message.goes_on_from_beside())
        .map(|draft| i64::from(draft.id))
}

impl InboxState {
    /// [`newest_draft_beside`] of the conversation the main window shows.
    pub(super) fn draft_beside(&self) -> Option<i64> {
        self.selected_id
            .filter(|selected| self.conversation_owner_id == Some(*selected))?;
        newest_draft_beside(
            &self.conversation_messages,
            self.conversation_selected_index,
        )
    }
}

/// [`newest_draft_beside`] of the conversation a reader shows, once that is
/// here.
pub(crate) fn draft_beside(state: &RefCell<InboxState>, key: ReaderKey) -> Option<i64> {
    match key {
        ReaderKey::Main => state.borrow().draft_beside(),
        #[cfg(desktop)]
        ReaderKey::Window(id) => crate::reader_window::draft_beside(id),
    }
}

/// What an action on one message of a reader acts on: the message shown, or
/// while its conversation loads, the whole row.
pub(crate) fn shown_target(state: &RefCell<InboxState>, key: ReaderKey) -> Option<MailTarget> {
    let row = MailTarget::of(&row(state, key)?)?;
    Some(match shown_conversation_message(state, key) {
        Some(id) => MailTarget::Message {
            id,
            thread_id: row.thread_id(),
        },
        None => row,
    })
}

/// `reader` shows its message anew. What was asked for while its conversation
/// loaded was of the newest message, and goes when another one opened.
pub(crate) fn shown_again(state: &RefCell<InboxState>, reader: &ReaderRef) {
    if let Some(id) = shown_conversation_message(state, reader.key()) {
        crate::message_source::opened(reader, id);
        crate::account_mail_preferences::opened(reader, id);
    }
}

/// Every message of the conversations the readers keep, to change what they
/// keep of it, as whether its sender is blocked.
pub(crate) fn each_kept_message(state: &RefCell<InboxState>, f: &mut impl FnMut(&mut MailMessage)) {
    state
        .borrow_mut()
        .conversation_messages
        .iter_mut()
        .for_each(&mut *f);
    #[cfg(desktop)]
    crate::reader_window::each_kept_message(f);
}

/// The conversation `key` shows left the mailbox it was in, as moving or
/// snoozing it from the reader does: a conversation's window closes.
pub(crate) fn conversation_left(key: ReaderKey) {
    match key {
        ReaderKey::Main => {}
        #[cfg(desktop)]
        ReaderKey::Window(id) => crate::reader_window::conversation_left(id),
    }
}

/// Every reader: the main window's, then each conversation window's.
pub(crate) fn for_each_reader(app: &AppWindow, f: impl Fn(&ReaderRef)) {
    f(&ReaderRef::main(app));
    #[cfg(desktop)]
    crate::reader_window::for_each(&f);
}

/// Show the reader's message again, as after it was translated.
pub(crate) fn show_again(
    reader: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    match reader {
        ReaderRef::Main(app) => {
            state.borrow().email_renderer.borrow_mut().loaded_key = None;
            if let Err(error) = render_current(app, state, runtime) {
                app.set_render_status(UiMessage::detail("Could not show the message: {}", error));
            }
        }
        #[cfg(desktop)]
        ReaderRef::Window { id, .. } => crate::reader_window::show_again(*id),
    }
}

/// The message `id` of the conversation a reader shows, as it keeps it.
pub(crate) fn kept_message(
    state: &RefCell<InboxState>,
    key: ReaderKey,
    id: i32,
) -> Option<MailMessage> {
    match key {
        ReaderKey::Main => state
            .borrow()
            .conversation_messages
            .iter()
            .find(|message| message.id == id)
            .cloned(),
        #[cfg(desktop)]
        ReaderKey::Window(window) => crate::reader_window::kept_message(window, id),
    }
}

/// A reader's window, as callbacks and timers that may outlive it hold it.
#[derive(Clone)]
pub(crate) enum ReaderHost {
    Main(slint::Weak<AppWindow>),
    #[cfg(desktop)]
    Window {
        window: slint::Weak<ReaderWindow>,
        app: slint::Weak<AppWindow>,
        id: u64,
    },
}

impl ReaderHost {
    pub(crate) fn upgrade(&self) -> Option<ReaderRef> {
        match self {
            Self::Main(app) => app.upgrade().map(ReaderRef::Main),
            #[cfg(desktop)]
            Self::Window { window, app, id } => Some(ReaderRef::Window {
                window: window.upgrade()?,
                app: app.upgrade()?,
                id: *id,
            }),
        }
    }

    pub(crate) fn key(&self) -> ReaderKey {
        match self {
            Self::Main(_) => ReaderKey::Main,
            #[cfg(desktop)]
            Self::Window { id, .. } => ReaderKey::Window(*id),
        }
    }

    /// Run `f` with the reader on the UI thread, from any thread, while its
    /// window is open.
    pub(crate) fn in_event_loop(self, f: impl FnOnce(ReaderRef) + Send + 'static) {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(reader) = self.upgrade() {
                f(reader);
            }
        });
    }
}

/// A reader's window while it is in use.
pub(crate) enum ReaderRef {
    Main(AppWindow),
    #[cfg(desktop)]
    Window {
        window: ReaderWindow,
        app: AppWindow,
        id: u64,
    },
}

impl ReaderRef {
    /// The main window's reader.
    pub(crate) fn main(app: &AppWindow) -> Self {
        Self::Main(app.clone_strong())
    }

    pub(crate) fn host(&self) -> ReaderHost {
        match self {
            Self::Main(app) => ReaderHost::Main(app.as_weak()),
            #[cfg(desktop)]
            Self::Window { window, app, id } => ReaderHost::Window {
                window: window.as_weak(),
                app: app.as_weak(),
                id: *id,
            },
        }
    }

    pub(crate) fn key(&self) -> ReaderKey {
        match self {
            Self::Main(_) => ReaderKey::Main,
            #[cfg(desktop)]
            Self::Window { id, .. } => ReaderKey::Window(*id),
        }
    }

    /// The main window, which shows what is outside the reader, such as the
    /// notices of what was done to the message.
    pub(crate) fn app(&self) -> &AppWindow {
        match self {
            Self::Main(app) => app,
            #[cfg(desktop)]
            Self::Window { app, .. } => app,
        }
    }

    pub(crate) fn window(&self) -> &slint::Window {
        match self {
            Self::Main(app) => app.window(),
            #[cfg(desktop)]
            Self::Window { window, .. } => window.window(),
        }
    }

    /// The room a page of a PDF has in the preview of an attachment.
    pub(crate) fn attachment_page_room(&self) -> crate::PageRoom {
        match self {
            Self::Main(app) => app.get_attachment_page_room(),
            #[cfg(desktop)]
            Self::Window { window, .. } => window.get_attachment_page_room(),
        }
    }

    /// Open a link of the message, as clicking it does.
    pub(crate) fn open_link(&self, url: slint::SharedString) {
        match self {
            Self::Main(app) => app.invoke_open_email_link(url),
            #[cfg(desktop)]
            Self::Window { window, .. } => window.invoke_open_email_link(url),
        }
    }

    /// What clicking a link of the message does in this reader.
    pub(crate) fn on_open_link(&self, open: impl Fn(slint::SharedString) + 'static) {
        match self {
            Self::Main(app) => app.on_open_email_link(open),
            #[cfg(desktop)]
            Self::Window { window, .. } => window.on_open_email_link(open),
        }
    }

    /// Reply to, forward or edit the message the reader shows, as its menu
    /// does.
    pub(crate) fn compose_message_action(&self, action: slint::SharedString) {
        match self {
            Self::Main(app) => app.invoke_compose_message_action(action),
            #[cfg(desktop)]
            Self::Window { window, .. } => window.invoke_compose_message_action(action),
        }
    }

    /// Bring the main window forward, for what a conversation's window
    /// shows there, such as the calendar or Settings.
    pub(crate) fn raise_main(&self) {
        match self {
            Self::Main(_) => {}
            #[cfg(desktop)]
            Self::Window { app, .. } => crate::window_controller::activate(app, None),
        }
    }

    /// One of the reader's window's globals.
    pub(crate) fn global<'a, T>(&'a self) -> T
    where
        T: slint::Global<'a, AppWindow> + slint::Global<'a, ReaderWindow>,
    {
        match self {
            Self::Main(app) => app.global::<T>(),
            #[cfg(desktop)]
            Self::Window { window, .. } => window.global::<T>(),
        }
    }

    pub(crate) fn ui(&self) -> ReaderUi<'_> {
        self.global()
    }

    pub(crate) fn email(&self) -> EmailReader<'_> {
        self.global()
    }

    pub(crate) fn colors(&self) -> MessageColors<'_> {
        self.global()
    }

    pub(crate) fn send_later(&self) -> SendLaterUi<'_> {
        self.global()
    }

    pub(crate) fn reminder(&self) -> ReminderUi<'_> {
        self.global()
    }

    pub(crate) fn unsubscribe(&self) -> Unsubscribe<'_> {
        self.global()
    }

    pub(crate) fn block_sender(&self) -> BlockSender<'_> {
        self.global()
    }

    pub(crate) fn remote_images(&self) -> RemoteImages<'_> {
        self.global()
    }

    /// The OpenPGP message the reader shows over itself.
    pub(crate) fn preferences(&self) -> AccountMailPreferences<'_> {
        self.global()
    }
}

/// What a module keeps for each reader, such as the message whose card a
/// reader shows. A window's entry goes when the window closes.
pub(crate) struct PerReader<T> {
    entries: RefCell<Vec<(ReaderKey, T)>>,
}

impl<T> PerReader<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn set(&self, key: ReaderKey, value: T) {
        let mut entries = self.entries.borrow_mut();
        match entries.iter_mut().find(|(entry, _)| *entry == key) {
            Some((_, slot)) => *slot = value,
            None => entries.push((key, value)),
        }
    }

    pub(crate) fn remove(&self, key: ReaderKey) -> Option<T> {
        let mut entries = self.entries.borrow_mut();
        let index = entries.iter().position(|(entry, _)| *entry == key)?;
        Some(entries.swap_remove(index).1)
    }

    pub(crate) fn with<R>(&self, key: ReaderKey, f: impl FnOnce(Option<&mut T>) -> R) -> R {
        let mut entries = self.entries.borrow_mut();
        f(entries
            .iter_mut()
            .find(|(entry, _)| *entry == key)
            .map(|(_, value)| value))
    }

    /// The readers that have an entry.
    pub(crate) fn keys(&self) -> Vec<ReaderKey> {
        self.entries.borrow().iter().map(|(key, _)| *key).collect()
    }
}

impl<T: Clone> PerReader<T> {
    pub(crate) fn get(&self, key: ReaderKey) -> Option<T> {
        self.with(key, |value| value.cloned())
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;

    #[test]
    fn each_reader_keeps_its_own_state_until_its_window_goes() {
        let open = PerReader::new();
        open.set(ReaderKey::Main, 1);
        open.set(ReaderKey::Window(7), 2);
        // A reader's new value takes the place of its old one.
        open.set(ReaderKey::Window(7), 3);
        assert_eq!(open.get(ReaderKey::Main), Some(1));
        assert_eq!(open.get(ReaderKey::Window(7)), Some(3));
        assert_eq!(open.get(ReaderKey::Window(8)), None);
        assert_eq!(open.keys().len(), 2);
        open.with(ReaderKey::Main, |value| {
            if let Some(value) = value {
                *value += 10;
            }
        });
        assert_eq!(open.get(ReaderKey::Main), Some(11));
        assert_eq!(open.remove(ReaderKey::Window(7)), Some(3));
        assert_eq!(open.remove(ReaderKey::Window(7)), None);
        assert_eq!(open.keys(), [ReaderKey::Main]);
    }
}
