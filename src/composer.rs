//! Messages being written. Each composer is a session that owns its
//! document, attachments and send state. A message opens inside the main
//! window; on the desktop it can move into a window of its own, leaving the
//! main window free to read mail or start another message.

use super::*;
use crate::mail::{DraftRefused, NotQueued, NotSent};
use crate::rich_compose::{EditMark, EditState, Markdown, PastedLayout};
use flectar_mail_core::missing_files::WhyMissing;
use flectar_mail_core::models::{
    Address, AttachmentMeta, AutomaticCopies, CancelledSend, Importance, SaveDraftArgs,
    SenderIdentity, Settings, Signature,
};
use slint::SharedString;
#[cfg(desktop)]
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use std::rc::Weak;

mod answered;
#[cfg(all(test, desktop))]
mod answered_tests;
#[cfg(all(test, desktop))]
mod as_you_type_tests;
#[cfg(all(test, desktop))]
mod cursor_reopened_tests;
#[cfg(all(test, desktop))]
mod cursor_tests;
mod draft_text;
mod external_editor;
mod find;
#[cfg(all(test, desktop))]
mod foreign_draft_tests;
mod forward;
mod kept;
#[cfg(all(test, desktop))]
mod kept_drafts_tests;
mod link_block;
mod links;
mod message_spelling;
mod original_text;
#[cfg(all(test, desktop))]
mod original_text_tests;
mod originals;
mod photos;
mod placeholders;
mod plain_text;
mod reader_reply;
#[cfg(all(test, desktop))]
mod reader_reply_tests;
#[cfg(all(test, desktop))]
mod send_key_tests;
#[cfg(all(test, desktop))]
mod send_question_tests;
mod signature_search;
mod suggestions;
mod template_from_message;
mod text_field;
mod zoom;
#[cfg(all(test, desktop))]
mod zoom_tests;
pub(crate) use answered::{
    Archived, answer_keys, is_offered, not_archived, offer as offer_archive, open_answer_archives,
    sent, takes,
};
pub(crate) use external_editor::{
    apply as apply_external_editor, take_what_is_left as take_what_editors_left,
};
pub(crate) use kept::{OwnSave, tell_what_came_back};
#[cfg(mobile)]
pub(crate) use kept::{app_came_back, app_left_the_front, app_was_hidden};
pub(crate) use message_spelling::spelling_changed;
use message_spelling::{MessageSpelling, apply_spelling_state};
use photos::MessagePhotos;
use plain_text::PlainEdit;
pub(crate) use reader_reply::*;
use signature_search::SignatureSearch;
#[cfg(desktop)]
pub(crate) use template_from_message::attach as attach_template_from_message;

thread_local! {
    static COMPOSERS: RefCell<Option<Rc<Composers>>> = const { RefCell::new(None) };
}

/// How long a message's own window may take to appear. Winit drops a window
/// it could not create and reports that only when the app ends.
#[cfg(desktop)]
const WINDOW_OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// How long the window waits for a draft that is all on this device.
const OPENS_AT_ONCE: Duration = Duration::from_secs(1);

/// How far, in logical pixels, a finger may wander from where it pressed
/// before it drags, as after the reader's long press.
const TOUCH_SLOP: f32 = 8.0;

/// What every composer shares: the main window, the mail state and the
/// user's templates.
pub(super) struct Composers {
    /// Messages can move into windows of their own, as on the desktop.
    pop_out: bool,
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
    /// Where shrunk copies of attached photos are kept while their messages are open.
    temp_dir: PathBuf,
    templates: RefCell<Vec<Snippet>>,
    send_updates: UiSender<ComposeSendUpdate>,
    sessions: RefCell<Vec<Rc<ComposeSession>>>,
    /// Counts the drafts asked for, as only the last one opens.
    drafts_asked: Cell<u64>,
    /// The next composer opens in a window of its own, beside a message being written.
    #[cfg(desktop)]
    opens_beside: Cell<bool>,
    /// The draft sent or scheduled last, and its text up to the cursor, which goes back there
    /// when the message opens again.
    left_at: RefCell<Option<(i64, String)>>,
    /// What archives with the messages on their way, and with the drafts that open now, by
    /// draft.
    answered: RefCell<HashMap<i64, answered::Answered>>,
    /// Wakes the composers when a quoted message's image finished loading.
    quote_wake: UiWake,
    quote_poll_pending: Cell<bool>,
    /// Files dropped on the main window with no message open there, for the
    /// new one they start. They arrive one at a time.
    dropped: RefCell<Vec<documents::ImportedDocument>>,
}

/// An original moved into the message's text by Edit.
struct EditedQuote {
    quote: ComposeQuote,
    expanded: bool,
    mark: EditMark,
}

type WaitingChange = Box<dyn FnOnce(&Rc<ComposeSession>)>;

/// A send the user asked for that hasn't gone out yet: it waits, or something is asked first.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AskedSend {
    /// The time picked for the message, or `None` to send it now.
    send_at: Option<i64>,
    /// Whom the message said it goes to.
    to: SharedString,
    cc: SharedString,
}

impl AskedSend {
    fn of(ui: &ComposerUi<'_>, send_at: Option<i64>) -> Self {
        Self {
            send_at,
            to: ui.get_to(),
            cc: ui.get_cc(),
        }
    }
}

/// What sending asks before the message goes, and what it was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SendQuestion {
    /// "files" for those that aren't here, "original" for its text, or "subject" or
    /// "attachment", as [`ComposeSession::send_check`] says.
    check: &'static str,
    send: AskedSend,
}

/// One message being written.
pub(super) struct ComposeSession {
    /// The session itself, for timers and tasks that finish after a callback returns.
    this: Weak<ComposeSession>,
    composers: Weak<Composers>,
    host: RefCell<Host>,
    /// Bumped when the message moves to another window, so the callbacks
    /// left on the one it moved from no longer reach it.
    host_id: Cell<u64>,
    files: RefCell<Vec<ComposeFile>>,
    /// Downloads of a forward's files still on their way, and uploads of files sent by link,
    /// which sending waits for.
    attaching: Cell<u32>,
    /// How many of those a draft saved now would lose: copies of shared files and uploads by
    /// link. A forward's files aren't among them, as its draft remembers what it lacks.
    own_files: Cell<u32>,
    /// Stops copying files another app shared once the message is gone, as
    /// these are dropped.
    copying_shared: RefCell<Vec<tokio::sync::oneshot::Sender<()>>>,
    /// Files the message sends by link, and the timer that shows how far along their uploads
    /// are.
    links: RefCell<Vec<links::LinkedFile>>,
    next_link: Cell<u64>,
    /// Files of the forwarded message that aren't here yet, which sending waits for.
    originals: RefCell<Vec<originals::Original>>,
    /// The network came back while some of them were on their way, or before the user answered
    /// what sending asks.
    network_came_back: Cell<bool>,
    link_timer: Timer,
    /// Bumped when the message is cleared, so a file picker or a download of
    /// the original's files that finishes later attaches to nothing.
    generation: Cell<u64>,
    pub(super) document: RefCell<RichComposeDocument>,
    pub(super) editor: Rc<RefCell<LazyComposeEditor>>,
    /// Where a finger pressed in the editor, while it's down.
    touch_down: Cell<Option<(f32, f32)>>,
    /// Whether the system's magnifier shows the text under a finger.
    magnifying: Cell<bool>,
    contacts: RefCell<Vec<Address>>,
    contact_lookup: company_directory::Lookup,
    /// The translation the Translate dialog waits for.
    translation: RefCell<Option<tokio::task::AbortHandle>>,
    /// Google Translate makes that translation.
    google_translates: Cell<bool>,
    /// What Google Translate wrote for this message. Its badge shows while one of them stands
    /// in the message as it came.
    google_translations: RefCell<Vec<String>>,
    pub(super) intent: RefCell<ComposeIntent>,
    /// What can be archived with the message, and whether it was sent to do so last.
    answered: RefCell<Option<answered::Answered>>,
    archives: Cell<bool>,
    /// Keeps the saved draft this composer edits open, so that the files it
    /// opened stay for its own save when an agent replaces them (#1023).
    draft_hold: RefCell<Option<flectar_mail_core::DraftHold>>,
    /// The message as it's kept while it's written.
    kept: kept::Kept,
    /// The original a reply or forward carries below the editor.
    quote: RefCell<Option<ComposeQuote>>,
    /// Draws the original read-only while it is shown, as the reader does.
    quote_renderer: RefCell<Option<GpuEmailRenderer>>,
    /// The zoom the original was last painted at.
    quote_zoom: Cell<f32>,
    /// The zoom changed while the window was out of sight.
    zoomed_away: Cell<bool>,
    /// The original could not be drawn, even as text; it is not tried again
    /// until it changes.
    quote_unavailable: Cell<bool>,
    /// An original the user left out, which they can still put back.
    left_out_quote: RefCell<Option<ComposeQuote>>,
    /// An original moved into the text, while undoing that brings it back.
    edited_quote: RefCell<Option<EditedQuote>>,
    send_action: Cell<Option<i64>>,
    picking: Cell<bool>,
    /// Changes from outside the text field, such as a picture that was picked, which wait
    /// while an input method is still at a word there.
    waiting_changes: RefCell<Vec<WaitingChange>>,
    /// Whether they are being made.
    making_waiting: Cell<bool>,
    /// When a translation or an improvement that waited took the place of the text.
    replaced_late: Cell<Option<Instant>>,
    /// A change is being made at another place than the text field's cursor.
    changing_elsewhere: Cell<bool>,
    /// The text field has yet to hear where its cursor went.
    field_behind: Cell<bool>,
    /// The draft another app wrote that this composer opened.
    foreign_draft: RefCell<Option<std::sync::Arc<draft_text::ForeignDraft>>>,
    /// It opened with a draft as its IMAP server has it, never saved here.
    servers_draft: Cell<bool>,
    /// Files dropped on the message, which go in together once the drop ends.
    dropped: RefCell<Vec<documents::ImportedDocument>>,
    /// The signature block this composer inserted, while the user has not
    /// edited it, and the signatures of its sending account.
    signature: RefCell<Option<String>>,
    signatures: RefCell<Vec<Signature>>,
    /// Whether the sending account puts signatures under a `-- ` line.
    signature_separator: Cell<bool>,
    /// Whether the signature a draft came with was looked for.
    signature_search: Cell<SignatureSearch>,
    /// Where the cursor of a saved reply went as it opened, until its signature is looked for.
    reopened_at: Cell<Option<usize>>,
    /// The signature this composer writes, in place of a message.
    signature_target: RefCell<Option<SignatureTarget>>,
    /// The pictures of the layout block whose HTML is being edited by hand, which the HTML
    /// refers to as `cid:pictureN` (#549).
    layout_pictures: RefCell<Vec<String>>,
    /// Bumped for each sending-account change; older results are dropped.
    preferences_generation: Cell<u64>,
    /// The account's settings are being read.
    preferences_loading: Cell<bool>,
    /// The copies mail from each of the sending account's identities starts
    /// with, by the identity's address in lowercase (#252).
    copies: RefCell<HashMap<String, AutomaticCopies>>,
    /// The copies this composer added to the message, which choosing another
    /// sender takes away.
    added_copies: RefCell<automatic_copies::Added>,
    /// A sender has been chosen for the message since it opened.
    sender_chosen: Cell<bool>,
    spelling: MessageSpelling,
    photos: MessagePhotos,
    /// The message goes out as plain text only.
    plain_text: Cell<bool>,
    /// The edit that took the message's formatting out, while undo can take it back.
    plain_edit: RefCell<Option<PlainEdit>>,
    /// An email template went into the message, whose placeholders sending checks for.
    templated: Cell<bool>,
    /// The placeholders the message was last sent with, which sending warned about.
    placeholder_warning: RefCell<Vec<String>>,
    /// The user said to send without a subject, or without the file the
    /// message mentions (#236), while sending goes on.
    subject_confirmed: Cell<bool>,
    attachment_confirmed: Cell<bool>,
    /// The subject a reply or forward started with, which mentions files of
    /// the original rather than the user's.
    opened_subject: RefCell<String>,
    /// Snapshot of a reply or forward as it opened, so quitting leaves
    /// untouched replies and forwards unsaved (#1450).
    opened_draft: RefCell<Option<OpenedDraft>>,
    /// Until the sending account's preference chooses how the message starts: whether it
    /// answers or forwards a plain-text message.
    format_pending: Cell<Option<bool>>,
    /// The message is plain text only because the one it answers is.
    plain_as_original: Cell<bool>,
    /// An external editor process open for this message, while it runs.
    #[cfg(desktop)]
    external_editor: RefCell<Option<external_editor::Active>>,
    /// It opens once the account's preferences are here.
    external_editor_waits: Cell<bool>,
    /// A save of the external editor goes into the text right now.
    #[cfg(desktop)]
    takes_external_save: Cell<bool>,
    /// Closed, and waiting for the event loop to let its window go.
    disposed: Cell<bool>,
    /// What sending asks, while its question is open.
    send_question: RefCell<Option<SendQuestion>>,
    /// The files the user said it may go out without.
    sent_without: RefCell<Vec<String>>,
    /// When the message reminds the user unless someone replies.
    remind_at: Cell<Option<i64>>,
    /// What to do with a reply from the reader once the account's settings
    /// are here.
    reply_step: Cell<Option<ReplyStep>>,
    /// The reply is written in the field under the message it answers, and the
    /// window it is in isn't shown.
    under: RefCell<Option<UnderMessage>>,
    /// The original with its whole text and its images, while they are fetched
    /// for a reply written there.
    original_coming: RefCell<Option<tokio::sync::oneshot::Receiver<original_text::Fetched>>>,
    /// Ends the wait for it of a reply that is to leave, after which it goes
    /// without.
    original_limit: slint::Timer,
    original_waited: Cell<bool>,
    /// The original's text, while it isn't here.
    late_text: RefCell<Option<original_text::LateText>>,
    /// Whether the account answers below the original, once its settings are known.
    answers_below: Cell<Option<bool>>,
    /// The original came later than the reply opened, and may have to go above it still.
    quote_unplaced: Cell<bool>,
    /// A send that waits for the original.
    waiting_send: RefCell<Option<AskedSend>>,
    /// The time picked for a message that wasn't sent, as it goes to others than it said.
    held_time: Cell<Option<i64>>,
    /// The user said to send without the original's text.
    text_confirmed: Cell<bool>,
    /// Where the user's own text starts: after the original, in a reply below it.
    own_text_at: Cell<usize>,
    /// The picker of the message's window of its own, which asks there.
    #[cfg(desktop)]
    window_picker: RefCell<Option<when_picker::PickerState>>,
    /// The draft an AI agent asked to send, which this composer shows the
    /// user to check (#237).
    #[cfg(desktop)]
    reviewing: Cell<Option<i64>>,
}

/// What a composer asks the picker: when its message goes out, or when it
/// reminds the user unless someone replies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TimeFor {
    Send,
    Remind,
}

/// A composer's question to the picker, answered in the window it asked in.
pub(super) struct Asking {
    session: SessionRef,
    what: TimeFor,
    /// Whom the message says it goes to.
    to: SharedString,
    cc: SharedString,
}

impl Asking {
    pub(super) fn reminds(&self) -> bool {
        self.what == TimeFor::Remind
    }

    /// Whether it asks when the message of `session` goes out.
    pub(super) fn schedules(&self, session: &ComposeSession) -> bool {
        self.what == TimeFor::Send
            && self
                .session
                .upgrade()
                .is_some_and(|asks| std::ptr::eq(&*asks, session))
    }
}

/// The picker closed without an answer to `asking`.
pub(super) fn dismissed(asking: &Asking) {
    if let Some(session) = asking.session.upgrade() {
        session.heed_network_back();
    }
}

/// The picker's answer to `asking`: a time, or "Don't remind me" as `None`.
pub(super) fn answered(asking: Asking, at: Option<chrono::DateTime<chrono::Local>>) {
    if let Some(session) = asking.session.upgrade() {
        session.time_picked(asking, at);
    }
}

enum Host {
    /// The composer inside the main window.
    Main(slint::Weak<AppWindow>),
    #[cfg(desktop)]
    Window(ComposerWindow),
}

/// A session, as a window's callbacks reach it while it is shown there.
struct SessionRef {
    session: Weak<ComposeSession>,
    host_id: u64,
}

impl SessionRef {
    fn upgrade(&self) -> Option<Rc<ComposeSession>> {
        self.session
            .upgrade()
            .filter(|session| session.host_id.get() == self.host_id)
    }
}

/// A composer's window, held for the duration of one update.
pub(super) enum HostRef {
    Main(AppWindow),
    #[cfg(desktop)]
    Window(ComposerWindow),
}

impl Host {
    fn get(&self) -> Option<HostRef> {
        match self {
            Host::Main(app) => app.upgrade().map(HostRef::Main),
            #[cfg(desktop)]
            Host::Window(window) => Some(HostRef::Window(window.clone_strong())),
        }
    }
}

impl HostRef {
    /// One of the globals of the composer's window.
    pub(super) fn global<'a, T>(&'a self) -> T
    where
        T: slint::Global<'a, AppWindow> + slint::Global<'a, ComposerWindow>,
    {
        match self {
            HostRef::Main(app) => app.global::<T>(),
            #[cfg(desktop)]
            HostRef::Window(window) => window.global::<T>(),
        }
    }

    pub(super) fn ui(&self) -> ComposerUi<'_> {
        self.global()
    }

    pub(super) fn preferences(&self) -> AccountMailPreferences<'_> {
        self.global()
    }

    pub(super) fn recipient_chips(&self) -> RecipientChips<'_> {
        self.global()
    }

    pub(super) fn window(&self) -> &slint::Window {
        match self {
            HostRef::Main(app) => app.window(),
            #[cfg(desktop)]
            HostRef::Window(window) => window.window(),
        }
    }

    pub(super) fn view(&self) -> ComposeView<'_> {
        ComposeView {
            ui: self.ui(),
            window: self.window(),
            suspended: match self {
                HostRef::Main(app) => app.get_render_suspended(),
                #[cfg(desktop)]
                HostRef::Window(window) => window.get_render_suspended(),
            },
        }
    }
}

/// Connect composing to the main window. `pop_out` lets messages move into
/// windows of their own, as on the desktop. Mail links and the window
/// lifecycle reach the composers through [`with_composers`].
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
    temp_dir: PathBuf,
    pop_out: bool,
) -> Rc<Composers> {
    let (send_tx, send_rx) = bounded_ui_channel::<ComposeSendUpdate>();
    let composers = Rc::new(Composers {
        pop_out,
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        documents,
        temp_dir,
        templates: RefCell::default(),
        send_updates: UiSender::new(
            send_tx,
            UiWake::new(app.as_weak(), |app| app.invoke_drain_compose_send_updates()),
        ),
        sessions: RefCell::default(),
        drafts_asked: Cell::default(),
        #[cfg(desktop)]
        opens_beside: Cell::default(),
        left_at: RefCell::default(),
        answered: RefCell::default(),
        quote_wake: UiWake::new(app.as_weak(), |app| app.invoke_refresh_composer_quotes()),
        quote_poll_pending: Cell::new(false),
        dropped: RefCell::default(),
    });
    COMPOSERS.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&composers)));
    answered::install(app, state, runtime);
    external_editor::install(app, state, runtime);
    #[cfg(desktop)]
    crate::agents::on_send_review(|draft_id, agent| {
        let posted = slint::invoke_from_event_loop(move || {
            let opened = with_composers(|composers| composers.review_send(draft_id, &agent));
            if opened != Some(true) {
                crate::agents::review_ended(draft_id);
            }
        });
        if posted.is_err() {
            crate::agents::review_ended(draft_id);
        }
    });

    template_from_message::install(app);
    let weak = Rc::downgrade(&composers);
    app.on_open_compose(move |to| {
        if let Some(composers) = weak.upgrade()
            && let Some(app) = composers.app.upgrade()
        {
            composers.open_new(&app, to.as_str());
        }
    });
    let weak = Rc::downgrade(&composers);
    app.on_compose_message_action(move |action| {
        if let Some(composers) = weak.upgrade()
            && let Some(app) = composers.app.upgrade()
        {
            composers.compose_from(&app, ReaderKey::Main, action.as_str(), None);
        }
    });
    // The AI summary's reply, or a suggested one, goes into a reply to the
    // shown message, for the user to edit and send or not (#241).
    let weak = Rc::downgrade(&composers);
    app.global::<AiSummary>().on_reply_with(move |text| {
        if let Some(composers) = weak.upgrade()
            && let Some(app) = composers.app.upgrade()
        {
            composers.compose_from(&app, ReaderKey::Main, "reply", Some(text.as_str()));
        }
    });
    let weak = Rc::downgrade(&composers);
    app.on_refresh_composer_quotes(move || {
        let Some(composers) = weak.upgrade() else {
            return;
        };
        if composers.quote_poll_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(&composers);
        // Coalesce a burst of decoded images into one repaint.
        Timer::single_shot(Duration::from_millis(50), move || {
            let Some(composers) = weak.upgrade() else {
                return;
            };
            composers.quote_poll_pending.set(false);
            let sessions = composers.sessions.borrow().clone();
            for session in sessions {
                session.poll_quote();
            }
        });
    });
    let weak = Rc::downgrade(&composers);
    let send_rx = RefCell::new(send_rx);
    app.on_drain_compose_send_updates(move || {
        let Some(composers) = weak.upgrade() else {
            return;
        };
        while let Ok(update) = send_rx.borrow_mut().try_recv() {
            composers.send_finished(update);
        }
    });
    composers
}

/// The main window's look changed: composer windows follow it.
#[cfg(desktop)]
pub(super) fn appearance_changed(app: &AppWindow) {
    with_composers(|composers| {
        for session in composers.sessions.borrow().iter() {
            if let Host::Window(window) = &*session.host.borrow() {
                copy_appearance(app, window);
            }
        }
    });
}

/// Messages being written show at another zoom, which the main window has already.
pub(super) fn zoom_changed() {
    let sessions = with_composers(|composers| composers.sessions.borrow().clone());
    for session in sessions.unwrap_or_default() {
        #[cfg(desktop)]
        if let Host::Window(window) = &*session.host.borrow() {
            let factor = crate::compose_zoom::factor();
            window.global::<ComposeZoom>().set_factor(factor);
        }
        session.zoomed();
    }
}

/// The day or the date formats changed: the date and time fields of the
/// composer windows follow, as the main window's do.
#[cfg(desktop)]
pub(super) fn date_fields_changed(today: chrono::NaiveDate, formats: bool) {
    with_composers(|composers| {
        for session in composers.sessions.borrow().iter() {
            if let Host::Window(window) = &*session.host.borrow() {
                crate::date_fields_ui::set_today(window, today);
                if formats {
                    crate::date_fields_ui::formats_changed(window, &*crate::date_format::current());
                }
            }
        }
    });
}

/// Reply to, forward or edit the message `reader` shows, as its menus and
/// its AI summary's reply ask. From a conversation's window, the message
/// opens in a window of its own (#254).
#[cfg(desktop)]
pub(super) fn compose_from_reader(
    app: &AppWindow,
    reader: &ReaderRef,
    action: &str,
    reply: Option<String>,
) {
    with_composers(|composers| {
        composers.compose_from(app, reader.key(), action, reply.as_deref());
    });
}

/// The composers, once installed.
/// Opens a signature, or a new one when `signature` is `None`, in a composer to write.
pub(super) fn edit_signature(app: &AppWindow, account_id: i64, signature: Option<Signature>) {
    with_composers(|composers| composers.edit_signature(app, account_id, signature));
}

/// Files dragged over the main window, for its open message to show where
/// they'll go, or the window when they'd start a new one.
pub(super) fn files_hovered(hovering: bool) {
    with_composers(|composers| match composers.in_app() {
        Some(session) => {
            // A minimized message comes back up to show where they'll go.
            if hovering {
                session.restore();
            }
            session.files_hovered(hovering)
        }
        None => composers.new_message_hint(hovering),
    });
}

/// A file dropped on the main window goes into its open message, or starts a
/// new one.
#[cfg(desktop)]
pub(super) fn file_dropped(path: PathBuf) {
    dropped(documents::ImportedDocument::source(path));
}

fn dropped(file: documents::ImportedDocument) {
    with_composers(|composers| match composers.in_app() {
        Some(session) => session.file_dropped(file),
        None => composers.dropped_for_new_message(file),
    });
}

/// Files another app drags over the window, or away from it, as a host
/// reports them from its own thread.
pub fn drag_files_hovered(hovering: bool) {
    let _ = slint::invoke_from_event_loop(move || files_hovered(hovering));
}

/// Files another app dropped on the window, which the host copied for the app
/// first, from the host's thread. They go where a desktop's dropped files go,
/// and each copy is released when the message no longer needs it.
pub fn files_dropped(files: Vec<documents::ImportedDocument>) {
    let _ = slint::invoke_from_event_loop(move || {
        for file in files {
            dropped(file);
        }
    });
}

/// Files another app dropped that the host couldn't copy, and why, from the
/// host's thread.
pub fn files_drop_failed(error: String) {
    let _ = slint::invoke_from_event_loop(move || {
        with_composers(|composers| composers.drop_failed(error));
    });
}

pub(super) fn with_composers<R>(f: impl FnOnce(&Rc<Composers>) -> R) -> Option<R> {
    COMPOSERS.with(|slot| slot.borrow().as_ref().map(f))
}

/// Start a new message in a window of its own, as from the menu bar while
/// another window than the main one is in front.
#[cfg(any(target_os = "macos", all(test, desktop)))]
pub(super) fn open_new_window(app: &AppWindow) {
    with_composers(|composers| {
        if let Some(session) = composers.open_new_window(app) {
            session.show_window();
        }
    });
}

/// The windows messages are written in on their own.
#[cfg(target_os = "macos")]
pub(super) fn message_windows() -> Vec<ComposerWindow> {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow();
        let open = sessions
            .iter()
            .filter(|session| !session.disposed.get() && !session.is_under_message());
        open.filter_map(|session| match session.host()? {
            HostRef::Window(window) => Some(window),
            HostRef::Main(_) => None,
        })
        .collect()
    })
    .unwrap_or_default()
}

/// Whether the keyboard is in a message that has a window of its own.
#[cfg(desktop)]
pub(super) fn own_window_has_focus() -> bool {
    with_composers(|composers| {
        composers.sessions.borrow().iter().any(|session| {
            matches!(session.host(), Some(HostRef::Window(window))
                if !session.disposed.get()
                    && i_slint_core::window::WindowInner::from_pub(window.window()).active())
        })
    })
    .unwrap_or_default()
}

/// Composer windows still open on the desktop.
pub(super) fn open_windows() -> usize {
    with_composers(|composers| {
        composers
            .sessions
            .borrow()
            .iter()
            .filter(|session| {
                !session.disposed.get() && !session.is_in_app() && !session.is_under_message()
            })
            .count()
    })
    .unwrap_or_default()
}

/// Composers list the accounts the main window lists that send mail. A
/// message whose account was removed, or stopped sending, moves to the one
/// new mail starts from.
pub(super) fn accounts_changed(app: &AppWindow) {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            let Some(host) = session.host() else {
                continue;
            };
            let ui = host.ui();
            let accounts = account_controller::sending_accounts(app);
            let kept = (0..accounts.row_count())
                .filter_map(|index| accounts.row_data(index))
                .any(|account| account.id == ui.get_account_id());
            let id = ui.get_account_id();
            if !kept
                || (suggestions::enabled(&ui.get_accounts(), id)
                    && !suggestions::enabled(&accounts, id))
            {
                session.clear_contacts(&ui);
            }
            ui.set_accounts(accounts);
            if kept || session.disposed.get() {
                continue;
            }
            let account_id = app.get_compose_account_id();
            ui.set_account_id(account_id);
            ui.set_from_label(app.get_compose_from_label());
            // The address went with its account.
            host.preferences().set_composer_sender_email("".into());
            if account_id > 0 {
                host.preferences()
                    .invoke_composer_account_changed(account_id);
            } else {
                // The signature stays known, for the next account's to take its place.
                let known = (session.signature.take(), session.signature_search.get());
                session.reset_preferences();
                *session.signature.borrow_mut() = known.0;
                session.signature_search.set(known.1);
            }
        }
    });
    // The field under a message says where its reply comes from.
    crate::quick_reply::accounts_changed();
}

/// The composers that wait for one of the sends `action_ids` close, and the
/// main window follows the messages instead. Returns each send and its draft.
pub(super) fn hand_over_sends(action_ids: &[i64]) -> Vec<(i64, i64)> {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        sessions
            .iter()
            .filter_map(|session| {
                let action_id = session.send_action.get()?;
                let draft_id = session.intent.borrow().draft_id?;
                action_ids.contains(&action_id).then(|| {
                    session.send_action.set(None);
                    if let Some(host) = session.host() {
                        host.ui().set_sending(false);
                    }
                    session.dispose();
                    (action_id, draft_id)
                })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Open the draft `draft_id` again, as when its sending was taken back. False
/// when it can't be opened, which the notice then says.
pub(super) fn reopen_draft(draft_id: i64) -> bool {
    with_composers(|composers| {
        let (Some(app), Some(core)) = (composers.app.upgrade(), composers.core()) else {
            return false;
        };
        // The hold lasts until the composer holds the draft itself.
        match composers.runtime.block_on(core.draft_to_edit(draft_id)) {
            Ok((draft, _opening)) => composers
                .show_written_in(&app, draft, "draft", None)
                .is_some(),
            Err(error) => {
                crate::undo::tell(&app, UiMessage::detail("Could not open draft: {}", error));
                false
            }
        }
    })
    .unwrap_or_default()
}

/// Open message `message_id` as a new one, to those alone whom the server
/// refused. Why it doesn't open is said, and then this is false.
pub(super) fn edit_refused(message_id: i64) -> bool {
    with_composers(|composers| {
        let (Some(app), Some(core)) = (composers.app.upgrade(), composers.core()) else {
            return false;
        };
        match composers.open_refused(&app, &core, message_id) {
            Ok(opened) => opened,
            Err(error) => {
                crate::undo::tell(
                    &app,
                    UiMessage::detail("Could not open composer: {}", error),
                );
                false
            }
        }
    })
    .unwrap_or_default()
}

/// Open the draft `draft_id` again, whose sending the user took back.
/// Discarding it takes back `own`, as it would have before it was sent.
pub(super) fn reopen_unsent(draft_id: i64, own: Option<OwnSave>) {
    let holding = || with_composers(|composers| composers.holding_draft(draft_id)).flatten();
    let open = holding().is_some();
    reopen_draft(draft_id);
    // One that was opened from Drafts meanwhile stays as it is.
    if !open
        && let Some(own) = own
        && let Some(session) = holding()
    {
        session.not_sent(own);
    }
}

/// Open a new message already written, for the user to look over and send,
/// such as an emailed unsubscribe request (RFC 2369 appendix B.2.4).
pub(super) fn compose_written(message: SaveDraftArgs) {
    with_composers(|composers| {
        if let Some(app) = composers.app.upgrade() {
            composers.show_written(&app, message, "new");
        }
    });
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct OpenedDraft {
    to: String,
    cc: String,
    bcc: String,
    subject: String,
    files: Vec<(String, u64)>,
    has_links: bool,
    has_quote: bool,
    body: String,
}

impl OpenedDraft {
    fn normalized(mut self, signature: Option<&str>) -> Self {
        let body = account_mail_preferences::remove_managed_signature(&self.body, signature)
            .unwrap_or_else(|_| self.body.clone());
        self.to = self.to.trim().to_owned();
        self.cc = self.cc.trim().to_owned();
        self.bcc = self.bcc.trim().to_owned();
        self.subject = self.subject.trim().to_owned();
        self.body = body.trim().to_owned();
        self
    }

    fn has_content(&self) -> bool {
        !self.to.is_empty()
            || !self.cc.is_empty()
            || !self.bcc.is_empty()
            || !self.subject.is_empty()
            || !self.files.is_empty()
            || self.has_links
            || !self.body.is_empty()
    }
}

/// Why a message doesn't open to be edited.
fn tell_refused(app: &AppWindow, refused: DraftRefused) {
    crate::undo::tell(
        app,
        match refused {
            DraftRefused::NotAllowed => return crate::undo::not_allowed(app),
            DraftRefused::SignIn => {
                UiMessage::plain("Sign in again on this device to keep getting mail.")
            }
            DraftRefused::Unreachable => UiMessage::plain(
                "This message couldn't be downloaded. Check the connection and try again.",
            ),
            DraftRefused::NotDownloaded => UiMessage::plain("This message couldn't be downloaded."),
            DraftRefused::Failed(error) => UiMessage::detail("Could not open draft: {}", error),
        },
    );
}

fn should_save_on_quit(current: &OpenedDraft, opened: Option<&OpenedDraft>) -> bool {
    match opened {
        Some(baseline) => current != baseline,
        None => current.has_content(),
    }
}

/// The application is ending. A message someone was writing, in the main
/// window or one of its own, goes to Drafts: nothing else would keep it. What
/// replies quote may take `limit` to come.
pub(super) fn save_open_messages(limit: std::time::Duration) {
    crate::quick_reply::finish_words();
    // Replies whose originals are on their way wait for them together.
    let originals_until = std::time::Instant::now() + limit.min(mail::COMPOSE_IMAGES_WAIT);
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            // A signature being written isn't a message, and has no draft.
            if session.disposed.get()
                || session.send_action.get().is_some()
                || session.signature_target.borrow().is_some()
            {
                continue;
            }
            let Some(host) = session.host() else {
                continue;
            };
            crate::input_method::finish_word(host.window());
            // What an external editor saved a moment ago goes along.
            session.finish_external_editor();
            session.leave_file_to_next_start();
            session.make_waiting_changes();
            session.take_original_until(originals_until);
            // A reply that waited in Send goes out, as every other send does.
            if session.sends_waiting_reply() || session.sends_waiting_message() {
                continue;
            }
            let ui = host.ui();
            let body = ui.get_body();
            if !session.should_save_on_quit(&ui, &body) {
                // Nothing is left of what was written.
                session.settle_kept();
                session.take_back();
                continue;
            }
            session.save(
                ui.get_account_id(),
                &ui.get_to(),
                &ui.get_cc(),
                &ui.get_bcc(),
                &ui.get_subject(),
                &body,
                false,
            );
            // One that couldn't be saved is at the next start.
            if !session.disposed.get() {
                session.keep_now(kept::Upload::No);
                session.settle_kept();
            }
        }
    });
}

/// Before the app ends: ask about the first template or signature with
/// unsaved changes in the main window's composer, and with `windows` in the
/// composers' own windows too. Messages have Drafts and aren't asked about.
pub(super) fn ask_about_unsaved_form(app: &AppWindow, windows: bool) -> Option<UnsavedForm> {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        sessions
            .into_iter()
            .filter(|session| !session.disposed.get() && (windows || session.is_in_app()))
            .find_map(|session| session.ask_about_unsaved_form(app))
    })
    .flatten()
}

/// The message colors changed, with the theme or the reader's choice: an
/// original already drawn below a composer takes them on too, as do layout
/// blocks in the text.
pub(super) fn message_colors_changed(app: &AppWindow) {
    let colors = crate::message_appearance::EmailAppearance::from_app(app);
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            let changed = session
                .quote_renderer
                .borrow_mut()
                .as_mut()
                .is_some_and(|renderer| renderer.set_appearance(colors));
            let Some(host) = session.host() else {
                continue;
            };
            if changed {
                session.render_quote(&host);
            }
            let document = session.document.borrow();
            if document.layouts().next().is_some() {
                apply_compose_editor_surface(
                    &host.view(),
                    &document,
                    document.selection(),
                    &mut session.editor.borrow_mut(),
                );
            }
        }
    });
}

/// The colors messages show in, as the main window has them: layout blocks in the text are
/// drawn in them, as the original below a reply is.
pub(super) fn message_colors() -> crate::message_appearance::EmailAppearance {
    with_composers(|composers| composers.app.upgrade())
        .flatten()
        .map(|app| crate::message_appearance::EmailAppearance::from_app(&app))
        .unwrap_or_default()
}

/// The main window stops or resumes painting. Its own composer lets go of
/// its pixels and fonts while hidden.
pub(super) fn main_window_suspended(suspended: bool) {
    with_composers(|composers| {
        for session in composers.sessions.borrow().iter() {
            if !session.is_in_app() {
                continue;
            }
            let Some(host) = session.host() else {
                continue;
            };
            if suspended {
                release_tiles(&host.ui().get_editor_tiles());
                session.editor.borrow_mut().release();
                // A hidden window keeps no quoted pixels either.
                session.render_quote(&host);
            } else if host.ui().get_open() {
                session.apply_document(&host);
                session.back_in_sight(&host);
            }
        }
    });
}

/// Give back the tiles of a composer that stops showing them. The model is
/// emptied in place: a hidden or minimized window lays nothing out, and until
/// its next layout Slint keeps the rows of a model that was only replaced,
/// and with them the pixels of their images.
fn release_tiles(tiles: &ModelRc<ComposeEditorTile>) {
    if let Some(rows) = tiles.as_any().downcast_ref::<VecModel<ComposeEditorTile>>() {
        rows.clear();
    }
}

#[cfg(desktop)]
fn new_window(app: &AppWindow) -> Option<Host> {
    let window = match crate::window_chrome::secondary_window(ComposerWindow::new) {
        Ok(window) => window,
        Err(error) => {
            app.set_render_status(UiMessage::detail("Could not open composer: {}", error));
            return None;
        }
    };
    copy_appearance(app, &window);
    crate::motion::blink_as_the_system_does(&window);
    crate::form_focus::connect(&window);
    // Menus show their keys as this platform names them.
    window
        .global::<crate::KeyboardKeys>()
        .on_chord(crate::keyboard_keys::chord);
    #[cfg(system_symbols)]
    {
        crate::look::apple::show(&window);
        crate::look::apple::serve(&window);
    }
    window
        .global::<crate::PopupMenuSpace>()
        .on_popup_place(crate::popup_place::on_top(&window));
    crate::date_fields_ui::install(&window, crate::date_format::current);
    crate::date_fields_ui::set_today(&window, chrono::Local::now().date_naive());
    crate::installed_fonts::connect(&window);
    // The toolbar's More tools names keys as the platform does.
    window
        .global::<KeyboardKeys>()
        .on_chord(crate::keyboard_keys::chord);
    crate::label_keys::find_number_keys(&window.global::<crate::NumberKeys>());
    // At the size the last message's window had (#254).
    crate::window_places::restore(crate::window_places::Kind::Composer, &window);
    window.set_attachment_picker_supported(app.get_document_apis_supported());
    crate::window_controller::follow_answers(&window.global::<UnsavedChanges>(), app.as_weak());
    let weak = window.as_weak();
    window.window().on_close_requested(move || {
        if let Some(window) = weak.upgrade() {
            window.invoke_request_close();
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    Some(Host::Window(window))
}

/// Phones keep every message in the main window: Slint's mobile backends
/// have one window.
#[cfg(not(desktop))]
fn new_window(_app: &AppWindow) -> Option<Host> {
    None
}

/// Where the message's own text is in `text`: above the `signature` block the composer put
/// in, or above the `-- ` line of one it didn't, which stays as it is when the AI server
/// improves the message.
fn own_text(text: &str, signature: Option<&str>) -> std::ops::Range<usize> {
    let end = signature
        .and_then(|block| account_mail_preferences::managed_signature(text, block))
        .or_else(|| text.rfind("\n-- \n"))
        .filter(|at| !text[..*at].trim().is_empty())
        .unwrap_or(text.len());
    0..end
}

/// What a new template takes from the message in `document`: its text without the signature, as
/// plain text writes its links, pictures and tables. That is without the `signature` block
/// the composer put in, or one it doesn't know, such as an edited one, from its `-- ` line. An
/// original in the text stays, with the signature that a forwarded message has.
fn template_text(document: &RichComposeDocument, signature: Option<&str>) -> String {
    let text = document.text();
    match find::signature_in(text, signature) {
        Some(range) => {
            let above = document.plain_text_in(0..range.start);
            let below = document.plain_text_in(range.end..text.len());
            match above.trim_end() {
                "" => below.trim_start_matches('\n').to_owned(),
                above => [above, &below].concat(),
            }
        }
        None => document.plain_text_in(0..text.len()),
    }
}

/// Translation's or the AI server's settings changed: composers offer to
/// translate the message once a service is set up (#240), and to improve it,
/// with the user's prompts, once an AI server is (#241).
pub(super) fn services_changed() {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            if let Some(host) = session.host() {
                let ui = host.ui();
                ui.set_improve_shown(crate::ai_features::ready());
                ui.set_ai_prompts(crate::ai_features::prompt_names());
                ui.set_translate_shown(crate::translation::ready());
                ui.set_translate_with_google(crate::translation::with_google());
            }
        }
    });
}

/// Opens the message `ui` holds, which focuses where it is written and lays
/// the editor out. Putting a minimized message away and opening another in
/// one go leaves `open` true throughout, so the count of openings is what
/// the composer goes by. The page behind it in the main window has the focus
/// again once it closes.
fn open_composer(host: &HostRef) {
    if matches!(host, HostRef::Main(_)) {
        host.global::<crate::FormFocus>().invoke_composer_opens();
    }
    let ui = host.ui();
    ui.set_openings(ui.get_openings().wrapping_add(1));
    ui.set_open(true);
}

/// A file's name on one line, cut in its middle when it's long, so that its extension stays.
fn short_name(name: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    const START: usize = 18;
    const END: usize = 9;
    let name = name.replace(char::is_control, " ");
    let letters: Vec<_> = name.graphemes(true).collect();
    if letters.len() <= START + 1 + END {
        return name;
    }
    let start = letters[..START].concat();
    let end = letters[letters.len() - END..].concat();
    format!("{}…{}", start.trim_end(), end.trim_start())
}

/// What the question before sending says of the files `names`: how many, the first three, and
/// whether one of them may still come.
fn send_check_files(names: &[String], retry: bool) -> SendCheckFiles {
    let count = |number: usize| i32::try_from(number).unwrap_or(i32::MAX);
    let shown: Vec<_> = names.iter().take(3).map(|name| short_name(name)).collect();
    SendCheckFiles {
        count: count(names.len()),
        more: count(names.len() - shown.len()),
        names: shown.join("\n").into(),
        retry,
    }
}

/// Everything a composer shows, for a message moving to another window.
fn copy_composer(from: &ComposerUi<'_>, to: &ComposerUi<'_>) {
    to.set_mode(from.get_mode());
    to.set_to(from.get_to());
    to.set_cc(from.get_cc());
    to.set_bcc(from.get_bcc());
    to.set_subject(from.get_subject());
    to.set_body(from.get_body());
    to.set_sending(from.get_sending());
    to.set_accounts(from.get_accounts());
    to.set_account_id(from.get_account_id());
    to.set_from_label(from.get_from_label());
    to.set_attachments(from.get_attachments());
    to.set_attachment_count(from.get_attachment_count());
    to.set_attachment_size(from.get_attachment_size());
    to.set_attaching_files(from.get_attaching_files());
    to.set_links(from.get_links());
    to.set_missing(from.get_missing());
    to.set_link_sharing(from.get_link_sharing());
    to.set_plain_text(from.get_plain_text());
    to.set_translate_shown(from.get_translate_shown());
    to.set_translate_with_google(from.get_translate_with_google());
    to.set_google_translations(from.get_google_translations());
    to.set_translate_choices(from.get_translate_choices());
    to.set_translate_index(from.get_translate_index());
    to.set_improve_shown(from.get_improve_shown());
    to.set_ai_prompts(from.get_ai_prompts());
    to.set_improving(from.get_improving());
    to.set_request_receipt(from.get_request_receipt());
    to.set_importance(from.get_importance());
    to.set_templates(from.get_templates());
    to.set_message(from.get_message());
    to.set_notice_is_error(from.get_notice_is_error());
    to.set_selection_start(from.get_selection_start());
    to.set_selection_end(from.get_selection_end());
    to.set_bold_active(from.get_bold_active());
    to.set_italic_active(from.get_italic_active());
    to.set_underline_active(from.get_underline_active());
    to.set_strike_active(from.get_strike_active());
    to.set_code_active(from.get_code_active());
    to.set_active_link_url(from.get_active_link_url());
    to.set_active_color(from.get_active_color());
    to.set_active_highlight(from.get_active_highlight());
    to.set_active_size(from.get_active_size());
    to.set_active_family(from.get_active_family());
    to.set_active_align(from.get_active_align());
    to.set_active_direction(from.get_active_direction());
    to.set_auto_align_right(from.get_auto_align_right());
    to.set_active_list(from.get_active_list());
    to.set_active_indent(from.get_active_indent());
    to.set_active_heading(from.get_active_heading());
    to.set_active_image_size(from.get_active_image_size());
    to.set_active_image_alt(from.get_active_image_alt());
    to.set_active_image_width(from.get_active_image_width());
    to.set_active_layout(from.get_active_layout());
    to.set_quote(from.get_quote());
    to.set_quote_left_out(from.get_quote_left_out());
    to.set_quote_text(from.get_quote_text());
    to.set_quote_expanded(from.get_quote_expanded());
    to.set_quote_height(from.get_quote_height());
    to.set_remind_time(from.get_remind_time());
    to.set_offers_archive(from.get_offers_archive());
    to.set_external_editor_open(from.get_external_editor_open());
    to.set_external_editor_unreadable(from.get_external_editor_unreadable());
}

/// The sender and signature a message chose, for it moving to another window.
fn copy_preferences(from: &AccountMailPreferences<'_>, to: &AccountMailPreferences<'_>) {
    to.set_composer_sender_identities(from.get_composer_sender_identities());
    to.set_composer_sender_names(from.get_composer_sender_names());
    to.set_composer_sender_index(from.get_composer_sender_index());
    to.set_composer_sender_email(from.get_composer_sender_email());
    to.set_composer_signature_names(from.get_composer_signature_names());
    to.set_composer_signature_index(from.get_composer_signature_index());
    to.set_composer_security(from.get_composer_security());
    to.set_composer_preferences_ready(from.get_composer_preferences_ready());
}

#[cfg(desktop)]
fn copy_appearance(app: &AppWindow, window: &ComposerWindow) {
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
}

impl Composers {
    fn core(&self) -> Option<CoreMailSource> {
        self.state.borrow().core.clone()
    }

    /// The message the main window's composer shows.
    pub(super) fn in_app(&self) -> Option<Rc<ComposeSession>> {
        self.sessions
            .borrow()
            .iter()
            .find(|session| !session.disposed.get() && session.is_in_app())
            .cloned()
    }

    /// Whether an open composer edits the saved draft `draft_id`.
    #[cfg(all(test, desktop))]
    pub(super) fn edits_draft(&self, draft_id: i64) -> bool {
        self.holding_draft(draft_id).is_some()
    }

    /// The open composer editing the saved draft `draft_id`.
    fn holding_draft(&self, draft_id: i64) -> Option<Rc<ComposeSession>> {
        for session in self.sessions.borrow().iter() {
            session.take_note_of_saves();
        }
        self.sessions
            .borrow()
            .iter()
            .find(|session| {
                !session.disposed.get() && session.intent.borrow().draft_id == Some(draft_id)
            })
            .cloned()
    }

    /// The account a draft from `account_id` is kept in: a draft can wait in any until its
    /// sender is chosen.
    fn draft_account(&self, account_id: i32) -> i32 {
        if account_id > 0 {
            return account_id;
        }
        self.state
            .borrow()
            .connected_accounts
            .first()
            .and_then(|account| i32::try_from(account.id).ok())
            .unwrap_or(account_id)
    }

    /// Whether any account can send a message.
    pub(super) fn can_send(&self) -> bool {
        !self.state.borrow().connected_accounts.is_empty()
    }

    /// The stored message a reply link answers, by its Message-ID.
    pub(super) fn message_by_header_id(&self, account_id: i64, header_id: &str) -> Option<i64> {
        let core = self.core()?;
        self.runtime
            .block_on(core.message_by_header_id(account_id, header_id))
            .ok()
            .flatten()
    }

    /// A blank composer in the main window, which replaces whatever the
    /// main window's composer held.
    fn open(self: &Rc<Self>, app: &AppWindow) -> Option<Rc<ComposeSession>> {
        if let Some(previous) = self.in_app() {
            // A message being sent keeps its composer until the send ends, so
            // the result still reaches it.
            if previous.send_action.get().is_some() || previous.waiting_send.borrow().is_some() {
                app.set_render_status(UiMessage::plain("Sending message…"));
                return None;
            }
            // Its banner says why it stays: the editor goes on saving into it.
            if previous.is_edited_outside() {
                previous.bring_forward();
                return None;
            }
            // A minimized message waited while the user went on with the
            // app. It goes to Drafts rather than away.
            if previous.is_minimized() && !previous.is_blank() {
                previous.save_to_drafts();
                if !previous.disposed.get() {
                    // Saving said why it couldn't, such as a missing
                    // account, in the message itself.
                    previous.restore();
                    return None;
                }
            }
            previous.dispose();
        }
        self.start_session(app, Host::Main(app.as_weak()))
    }

    /// Whether messages are written in windows of their own, as Settings can
    /// choose on the desktop (#254).
    fn writes_in_windows(&self, app: &AppWindow) -> bool {
        self.pop_out && app.get_compose_in_window()
    }

    /// A new composer for what `reader` asks: a window of its own for a
    /// conversation's window, else where Settings says messages are written.
    fn start_for(
        self: &Rc<Self>,
        app: &AppWindow,
        reader: ReaderKey,
    ) -> Option<Rc<ComposeSession>> {
        match reader {
            #[cfg(desktop)]
            _ if self.opens_beside.get() => {
                let host = new_window(app)?;
                self.start_session(app, host)
            }
            ReaderKey::Main => self.start(app),
            #[cfg(desktop)]
            ReaderKey::Window(_) => {
                let host = new_window(app)?;
                self.start_session(app, host)
            }
        }
    }

    /// A new composer where messages are written: a window of its own when
    /// Settings says so, else the main window's.
    fn start(self: &Rc<Self>, app: &AppWindow) -> Option<Rc<ComposeSession>> {
        if self.writes_in_windows(app) {
            let host = new_window(app)?;
            return self.start_session(app, host);
        }
        self.open(app)
    }

    /// A new, empty composer in `host`.
    fn start_session(self: &Rc<Self>, app: &AppWindow, host: Host) -> Option<Rc<ComposeSession>> {
        let session = Rc::new_cyclic(|this| ComposeSession {
            this: this.clone(),
            composers: Rc::downgrade(self),
            host: RefCell::new(host),
            host_id: Cell::new(0),
            files: RefCell::default(),
            attaching: Cell::new(0),
            own_files: Cell::new(0),
            copying_shared: RefCell::default(),
            links: RefCell::default(),
            next_link: Cell::new(0),
            originals: RefCell::default(),
            network_came_back: Cell::new(false),
            link_timer: Timer::default(),
            generation: Cell::new(0),
            document: RefCell::default(),
            editor: Rc::default(),
            touch_down: Cell::new(None),
            magnifying: Cell::new(false),
            contacts: RefCell::default(),
            contact_lookup: company_directory::Lookup::default(),
            translation: RefCell::default(),
            google_translates: Cell::new(false),
            google_translations: RefCell::default(),
            intent: RefCell::default(),
            answered: RefCell::default(),
            archives: Cell::new(false),
            draft_hold: RefCell::default(),
            kept: kept::Kept::default(),
            quote: RefCell::default(),
            quote_renderer: RefCell::default(),
            quote_zoom: Cell::new(1.0),
            zoomed_away: Cell::new(false),
            quote_unavailable: Cell::new(false),
            left_out_quote: RefCell::default(),
            edited_quote: RefCell::default(),
            send_action: Cell::new(None),
            picking: Cell::new(false),
            waiting_changes: RefCell::default(),
            making_waiting: Cell::default(),
            replaced_late: Cell::default(),
            changing_elsewhere: Cell::new(false),
            field_behind: Cell::new(false),
            foreign_draft: RefCell::default(),
            servers_draft: Cell::default(),
            dropped: RefCell::default(),
            signature: RefCell::default(),
            signatures: RefCell::default(),
            signature_separator: Cell::new(true),
            signature_search: Cell::default(),
            reopened_at: Cell::default(),
            signature_target: RefCell::default(),
            layout_pictures: RefCell::default(),
            preferences_generation: Cell::new(0),
            preferences_loading: Cell::new(false),
            copies: RefCell::default(),
            added_copies: RefCell::default(),
            sender_chosen: Cell::new(false),
            spelling: MessageSpelling::default(),
            photos: MessagePhotos::default(),
            plain_text: Cell::new(false),
            plain_edit: RefCell::default(),
            templated: Cell::new(false),
            placeholder_warning: RefCell::default(),
            subject_confirmed: Cell::new(false),
            attachment_confirmed: Cell::new(false),
            opened_subject: RefCell::default(),
            opened_draft: RefCell::default(),
            format_pending: Cell::new(Some(false)),
            plain_as_original: Cell::new(false),
            #[cfg(desktop)]
            external_editor: RefCell::default(),
            external_editor_waits: Cell::default(),
            #[cfg(desktop)]
            takes_external_save: Cell::new(false),
            disposed: Cell::new(false),
            send_question: RefCell::default(),
            sent_without: RefCell::default(),
            remind_at: Cell::new(None),
            reply_step: Cell::new(None),
            under: RefCell::default(),
            original_coming: RefCell::default(),
            original_limit: slint::Timer::default(),
            original_waited: Cell::new(false),
            late_text: RefCell::default(),
            answers_below: Cell::new(None),
            quote_unplaced: Cell::new(false),
            waiting_send: RefCell::default(),
            held_time: Cell::new(None),
            text_confirmed: Cell::new(false),
            own_text_at: Cell::new(0),
            #[cfg(desktop)]
            window_picker: RefCell::default(),
            #[cfg(desktop)]
            reviewing: Cell::new(None),
        });
        session.connect();
        // What's written starts in the default text style from Settings.
        session.document.borrow_mut().set_base_style(
            crate::rich_compose::FontFamily::from_name(&app.get_compose_font()).unwrap_or_default(),
            crate::rich_compose::TextSize::from_name(&app.get_compose_text_size())
                .unwrap_or_default(),
        );
        let host = session.host()?;
        let ui = host.ui();
        ui.set_can_pop_out(self.pop_out && matches!(host, HostRef::Main(_)));
        ui.set_accounts(account_controller::sending_accounts(app));
        ui.set_account_id(app.get_compose_account_id());
        ui.set_from_label(app.get_compose_from_label());
        apply_email_templates(&ui, &self.templates.borrow());
        session.clear_fields(&host);
        session.start_keeping();
        self.sessions.borrow_mut().push(Rc::clone(&session));
        Some(session)
    }

    /// Opens a signature to write in a composer of its own: on the desktop in a window beside
    /// Settings and any message being written, and on phones in place of Settings.
    fn edit_signature(
        self: &Rc<Self>,
        app: &AppWindow,
        account_id: i64,
        signature: Option<Signature>,
    ) {
        let session = if self.pop_out {
            let Some(host) = new_window(app) else {
                return;
            };
            self.start_session(app, host)
        } else {
            // Phones show one composer, which a message being written keeps.
            if self.in_app().is_some() {
                app.global::<AccountMailPreferences>()
                    .set_status("Close the message you're writing to edit a signature.".into());
                return;
            }
            app.invoke_close_settings();
            self.open(app)
        };
        if let Some(session) = session {
            session.start_signature(account_id, signature, !self.pop_out);
        }
    }

    /// Directory recipients belong to the selected organization. Never
    /// replace an existing draft or silently use a different From address.
    pub(super) fn open_directory_message(
        self: &Rc<Self>,
        app: &AppWindow,
        id: i32,
        email: &str,
    ) -> bool {
        if !self.writes_in_windows(app) && self.in_app().is_some() {
            return false;
        }
        let Some(account) = account_controller::sending_accounts(app)
            .iter()
            .find(|a| a.id == id && a.directory_enabled)
        else {
            return false;
        };
        let Some(session) = self.start(app) else {
            return false;
        };
        let Some(host) = session.host() else {
            return false;
        };
        let ui = host.ui();
        ui.set_account_id(id);
        ui.set_from_label(if account.name == account.email {
            account.email
        } else {
            format!("{}  <{}>", account.name, account.email).into()
        });
        ui.set_to(email.into());
        session.show("new", None);
        #[cfg(desktop)]
        session.show_window();
        true
    }

    /// A new message to `to`, which may be empty. A message the main window
    /// already shows stays.
    pub(super) fn open_new(
        self: &Rc<Self>,
        app: &AppWindow,
        to: &str,
    ) -> Option<Rc<ComposeSession>> {
        // Each new message gets a window of its own when messages are
        // written in windows.
        if !self.writes_in_windows(app)
            && let Some(open) = self.in_app()
        {
            open.restore();
            return Some(open);
        }
        // Only local mail is here: nothing could send it.
        if self.state.borrow().connected_accounts.is_empty() {
            app.set_render_status(UiMessage::plain("Add an account to send mail."));
            return None;
        }
        let session = self.start(app)?;
        if let Some(host) = session.host() {
            host.ui().set_to(to.into());
        }
        session.show("new", None);
        #[cfg(desktop)]
        session.show_window();
        Some(session)
    }

    /// A new message in a window of its own, for a link clicked in a
    /// conversation's window.
    #[cfg(desktop)]
    pub(super) fn open_new_window(self: &Rc<Self>, app: &AppWindow) -> Option<Rc<ComposeSession>> {
        if self.state.borrow().connected_accounts.is_empty() {
            app.set_render_status(UiMessage::plain("Add an account to send mail."));
            return None;
        }
        let host = new_window(app)?;
        let session = self.start_session(app, host)?;
        session.show("new", None);
        Some(session)
    }

    /// Shows over the main window that files dropped there start a new
    /// message, while one could.
    fn new_message_hint(&self, hovering: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let can_start = !self.state.borrow().connected_accounts.is_empty();
        app.set_drop_starts_message(hovering && can_start);
    }

    /// A file dropped on the main window with no message open there. The
    /// others of the same drop follow at once, and they start one new
    /// message together.
    fn dropped_for_new_message(self: &Rc<Self>, file: documents::ImportedDocument) {
        let mut dropped = self.dropped.borrow_mut();
        dropped.push(file);
        if dropped.len() > 1 {
            return;
        }
        let composers = Rc::downgrade(self);
        Timer::single_shot(Duration::from_millis(30), move || {
            if let Some(composers) = composers.upgrade() {
                composers.start_with_dropped();
            }
        });
    }

    fn start_with_dropped(self: &Rc<Self>) {
        let files = std::mem::take(&mut *self.dropped.borrow_mut());
        let Some(app) = self.app.upgrade() else {
            return;
        };
        // No event ends the hover once files are dropped.
        app.set_drop_starts_message(false);
        if files.is_empty() {
            return;
        }
        if let Some(session) = self.open_new(&app, "") {
            session.after_unfinished_word(move |session| session.place_files(files));
        }
    }

    /// Says why files another app dropped didn't arrive: in the open message,
    /// as the file picker does, or at the foot of the window.
    fn drop_failed(&self, error: String) {
        let message = UiMessage::detail("Could not add attachments: {}", error);
        if let Some(host) = self.in_app().and_then(|session| session.host()) {
            host.ui().set_notice(message, true);
        } else if let Some(app) = self.app.upgrade() {
            crate::undo::warn(&app, message);
        }
    }

    /// Reply, forward or edit the message `reader` shows, with `reply`
    /// written in a reply. Returns the composer that answers or forwards it.
    fn compose_from(
        self: &Rc<Self>,
        app: &AppWindow,
        reader: ReaderKey,
        action: &str,
        reply: Option<&str>,
    ) -> Option<Rc<ComposeSession>> {
        if action == "forward_attachment" {
            self.forward_shown_as_attachment(app, reader);
            return None;
        }
        // What was written under the message goes on, rather than a second reply.
        let written = matches!(action, "reply" | "reply_all")
            .then(|| self.goes_on(reader, action == "reply_all"))
            .flatten();
        let session = match written {
            Some(session) => session,
            None => self.open_from_message(app, reader, action, None)?,
        };
        if let Some(text) = reply {
            session.edit_outside_field(|document| {
                document.update_selection(0, 0);
                document.insert_text(&format!("{}\n", text.trim()))
            });
        }
        Some(session)
    }

    /// Reply, reply all, forward, edit as new, or edit the selected draft.
    /// Opens the composer to answer, forward or edit the message `reader`
    /// shows, and returns its session. A reply written under the message takes it
    /// as it is stored, `under`, and its window isn't shown.
    fn open_from_message(
        self: &Rc<Self>,
        app: &AppWindow,
        reader: ReaderKey,
        action: &str,
        under: Option<mail::StoredSource>,
    ) -> Option<Rc<ComposeSession>> {
        let (row, conversation_message_id) = self.shown_message(reader);
        let core = self.core();
        let Some(core) = core else {
            app.set_render_status(UiMessage::plain(
                "Connect an account before replying or forwarding.",
            ));
            return None;
        };
        // One written under a message answers that one, whatever is chosen.
        if row.is_none() && under.is_none() {
            app.set_render_status(UiMessage::plain("Choose a message first."));
            return None;
        }

        if action == "edit_draft" {
            if let Some(newest) = crate::reader_host::draft_beside(&self.state, reader) {
                self.go_on_beside(&core, reader, newest);
            } else if let Some(draft) = crate::reader_host::shown_draft(&self.state, reader) {
                self.open_draft(app, &core, &draft, reader);
            }
            return None;
        }

        // Local mail is answered from an account.
        if self.state.borrow().connected_accounts.is_empty() {
            crate::undo::tell(app, UiMessage::plain("Add an account to send mail."));
            return None;
        }
        let is_under = under.is_some();
        let loaded = match under {
            Some(stored) => Ok(stored),
            None => self
                .runtime
                .block_on(core.load_compose_source(row.as_ref()?, conversation_message_id)),
        };
        let stored = match loaded {
            Ok(stored) => stored,
            Err(error) => {
                crate::undo::tell(app, UiMessage::detail("Could not open composer: {}", error));
                return None;
            }
        };
        // The text of a message to edit is the original's, so it opens with that.
        if action == "edit_as_new" && !stored.read {
            self.edit_once_here(app, &core, reader, stored.source.message_id);
            return None;
        }
        self.open_loaded(
            app,
            &core,
            reader,
            action,
            stored,
            is_under,
            conversation_message_id,
        )
    }

    /// Opens the composer for `stored`, as [`Self::open_from_message`] loaded it.
    #[allow(clippy::too_many_arguments)]
    fn open_loaded(
        self: &Rc<Self>,
        app: &AppWindow,
        core: &CoreMailSource,
        reader: ReaderKey,
        action: &str,
        stored: mail::StoredSource,
        is_under: bool,
        conversation_message_id: Option<i64>,
    ) -> Option<Rc<ComposeSession>> {
        // What of it is on this device so far.
        let here = original_text::Here {
            text: stored.read,
            images: !stored.lacks_images,
        };
        let source = stored.source;
        // What the reader shows of the message, which a reply quotes. Plain
        // text shows its quotes as bars without their quote marks, so a reply
        // quotes the text as it was written instead, marks and all (#544),
        // as it does when the reader shows messages it carries below that
        // (#257). Until a newly selected message shows, the reader has the
        // text of the one before it, or just a preview.
        let answered = conversation_message_id.filter(|id| *id == source.message_id);
        // Of a text that came just now, too, so its HTML is read then.
        let shown_text = reader
            .host(&self.app)
            .and_then(|host| host.upgrade())
            .filter(|_| here.text)
            .filter(|host| answered == Some(i64::from(host.email().get_message_id())))
            .filter(|host| {
                let as_written =
                    host.email().get_plain_text() && !source.text_body.trim().is_empty();
                host.email().get_body_pending() || !as_written
            })
            .filter(|_| !source.shows_messages)
            .map(|host| {
                if host.email().get_body_pending() {
                    return original_text::quoted_as_shown(&host, &source);
                }
                if crate::translation::shown_html(source.message_id).is_none() {
                    return host.ui().get_selected_plain_text().to_string();
                }
                // A translation isn't what the sender wrote, so their HTML
                // is read as the reader would show it.
                source
                    .html_body
                    .as_deref()
                    .filter(|_| host.email().get_html_part())
                    .and_then(|html| text_shown(&host, html))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let prepared =
            match prepare_message_compose(&source, action, shown_text.as_str(), |message| {
                translated(app, &message).into()
            }) {
                Ok(prepared) => prepared,
                Err(error) => {
                    crate::undo::tell(app, UiMessage::detail("Could not open composer: {}", error));
                    return None;
                }
            };
        let written = (source, prepared);
        self.open_prepared(app, core, reader, action, written, here, is_under)
    }

    /// Message `message_id` as a new one to those the server refused, each in
    /// the field they were in. False when no composer opened.
    fn open_refused(
        self: &Rc<Self>,
        app: &AppWindow,
        core: &CoreMailSource,
        message_id: i64,
    ) -> Result<bool, String> {
        let (source, refused) = self.runtime.block_on(async {
            let source = core.sent_compose_source(message_id).await?;
            let refused = core.refused_as_addressed(message_id).await?;
            Ok::<_, String>((source, refused))
        })?;
        let action = "edit_as_new";
        let mut prepared = prepare_message_compose(&source, action, "", |message| {
            translated(app, &message).into()
        })?;
        prepared.to = compose_addresses(&refused.to);
        prepared.cc = compose_addresses(&refused.cc);
        prepared.bcc = compose_addresses(&refused.bcc);
        let written = (source, prepared);
        let here = original_text::Here {
            text: true,
            images: true,
        };
        Ok(self
            .open_prepared(app, core, ReaderKey::Main, action, written, here, false)
            .is_some())
    }

    /// Opens the composer with what `action` made of a message.
    #[allow(clippy::too_many_arguments)]
    fn open_prepared(
        self: &Rc<Self>,
        app: &AppWindow,
        core: &CoreMailSource,
        reader: ReaderKey,
        action: &str,
        (source, prepared): (ComposeSource, PreparedMessageCompose),
        here: original_text::Here,
        is_under: bool,
    ) -> Option<Rc<ComposeSession>> {
        let account_name = self
            .state
            .borrow()
            .connected_accounts
            .iter()
            .find(|account| account.id == source.account_id)
            .map(|account| {
                account
                    .display_name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| account.email.clone())
            });
        let Ok(account_id) = i32::try_from(prepared.account_id) else {
            app.set_render_status(UiMessage::plain(
                "Could not open composer: invalid account identifier",
            ));
            return None;
        };

        let session = if is_under {
            self.start_under(app, reader, source.message_id)
        } else {
            self.start_for(app, reader)
        }?;
        let host = session.host()?;
        let ui = host.ui();
        ui.set_account_id(account_id);
        let display_name = account_name.unwrap_or_else(|| source.account_email.clone());
        ui.set_from_label(if display_name == source.account_email {
            source.account_email.clone().into()
        } else {
            format!("{display_name}  <{}>", source.account_email).into()
        });
        ui.set_to(prepared.to.into());
        ui.set_cc(prepared.cc.into());
        ui.set_bcc(prepared.bcc.into());
        *session.opened_subject.borrow_mut() = prepared.subject.clone();
        ui.set_subject(prepared.subject.into());
        let quote = {
            let mut document = session.document.borrow_mut();
            // A message edited as new keeps the formatting, and the original
            // a reply quoted, that it was sent with.
            let saved = prepared.saved.as_ref();
            let split = saved.and_then(|saved| {
                ComposeQuote::split_saved(&saved.html, &saved.text, |own| {
                    if own.trim().is_empty() {
                        document.load("", 0, 0);
                        return Some(0);
                    }
                    document.load_html_start(own, &saved.text)
                })
            });
            // HTML another app wrote opens with the formatting and images pasting keeps.
            if split.is_none()
                && saved
                    .and_then(|saved| {
                        document
                            .load_html(&saved.html, &saved.text)
                            .or_else(|| document.load_foreign_html(&saved.html))
                    })
                    .is_none()
            {
                document.load(&prepared.body, 0, 0);
            }
            split
        };
        let left_out = if action == "edit_as_new" {
            self.runtime.block_on(originals::pictures_left_out(
                core,
                &source.pictures,
                source.html_body.as_deref().unwrap_or_default(),
                &session.document.borrow(),
                quote.as_ref(),
            ))
        } else {
            Vec::new()
        };
        session.set_quote(&ui, prepared.quote.or(quote));
        // A message edited as new keeps the original's format; replies and forwards start as
        // the account's preference says once it's loaded, which may follow the original's.
        if action == "edit_as_new" {
            session.start_format(prepared.plain_original);
        } else {
            session.format_pending.set(Some(prepared.plain_original));
        }
        *session.intent.borrow_mut() = prepared.intent;
        let mode = if action == "reply_list" {
            "reply"
        } else {
            action
        };
        let quotes = matches!(mode, "reply" | "reply_all" | "forward");
        if quotes && !here.text {
            session.opened_without_text(&source, reader);
        }
        session.show(mode, Some(prepared.sender_email));
        if quotes {
            session.record_opened(&ui);
            session.answers_in(reader, source.message_id);
        }
        if is_under {
            session.keep_original(core, source, &here);
            return Some(session);
        }
        #[cfg(desktop)]
        session.show_window();
        let images = session.photos.image_bytes(&session.document.borrow());
        if action == "edit_as_new" && images > MAX_COMPOSE_ATTACHMENT_BYTES {
            ui.set_notice(
                UiMessage::plain("Images and attachments can take up to 25 MB in all."),
                true,
            );
        }
        // A forward, and a message edited as new, carry the original's files.
        if matches!(action, "forward" | "edit_as_new") {
            session.attach_originals(
                core,
                originals::files_of(
                    source.message_id,
                    source.attachments.into_iter().chain(left_out),
                ),
            );
        }
        if quotes {
            session.fetch_whole(core, source.message_id, &here);
        }
        // Until something in it changes, a message edited as new is the one it came from.
        if action == "edit_as_new" {
            session.opened_whole(&host);
        }
        Some(session)
    }

    /// The message open in the main window goes to Drafts. False when it can't, and says why.
    /// A signature being written isn't a message, and stays.
    #[cfg(any(test, not(desktop)))]
    fn put_open_away(&self) -> bool {
        let Some(open) = self.in_app() else {
            return true;
        };
        if open.writes_signature() {
            return false;
        }
        if open.is_blank() {
            return true;
        }
        open.save_to_drafts();
        if open.disposed.get() {
            return true;
        }
        open.restore();
        false
    }

    /// Edits message `message`, which `reader` shows, as new once its text is here, unless
    /// something else was opened since.
    fn edit_once_here(
        self: &Rc<Self>,
        app: &AppWindow,
        core: &CoreMailSource,
        reader: ReaderKey,
        message: i64,
    ) {
        let asked = self.drafts_asked.get().wrapping_add(1);
        self.drafts_asked.set(asked);
        crate::undo::loading(app);
        core.file_core().ask_for_credentials_again();
        let request: documents::DocumentFuture<_> = {
            let core = core.clone();
            let missing = flectar_mail_core::models::MissingFile::text_of(message, Vec::new());
            Box::pin(async move { Ok(core.whole_compose_source(&missing, true).await) })
        };
        let composers = Rc::downgrade(self);
        let core = core.clone();
        documents::run_request(&self.runtime, request, move |fetched| {
            let Some(composers) = composers.upgrade() else {
                return;
            };
            let Some(app) = composers.app.upgrade() else {
                return;
            };
            if composers.drafts_asked.get() != asked {
                return;
            }
            crate::undo::loaded();
            let source = match fetched.unwrap_or(Err(WhyMissing::Failed)) {
                Ok(source) => source,
                Err(why) => {
                    let refused = match why {
                        WhyMissing::SignIn => DraftRefused::SignIn,
                        WhyMissing::Unreachable => DraftRefused::Unreachable,
                        WhyMissing::Failed | WhyMissing::Gone => DraftRefused::NotDownloaded,
                    };
                    tell_refused(&app, refused);
                    return;
                }
            };
            // A message the user started meanwhile stays where it is. A phone has one window,
            // where it goes to Drafts, as a minimized one does.
            #[cfg(desktop)]
            let beside = composers.in_app().is_some_and(|open| !open.is_blank());
            #[cfg(desktop)]
            composers.opens_beside.set(beside);
            #[cfg(not(desktop))]
            if !composers.put_open_away() {
                return;
            }
            let stored = mail::StoredSource {
                source,
                read: true,
                lacks_images: false,
            };
            composers.open_loaded(
                &app,
                &core,
                reader,
                "edit_as_new",
                stored,
                false,
                Some(message),
            );
            #[cfg(desktop)]
            composers.opens_beside.set(false);
        });
    }

    fn open_draft(
        self: &Rc<Self>,
        app: &AppWindow,
        core: &CoreMailSource,
        row: &MailMessage,
        reader: ReaderKey,
    ) {
        if !row.opens_as_draft() {
            crate::undo::tell(
                app,
                UiMessage::plain("Only drafts can be reopened for editing."),
            );
            return;
        }
        if row.send_at.is_none() {
            self.goes_on_from(reader, row);
            self.load_draft(app, core, row, reader);
            return;
        }
        // Editing a scheduled draft cancels its send first, as in Gmail. The
        // mail server may be holding it, so the window keeps going while the
        // server lets go, and the draft opens after.
        if !self.state.borrow_mut().start_send_change() {
            return;
        }
        let cancel: documents::DocumentFuture<(CancelledSend, MailMessage)> = {
            let (core, mut row) = (core.clone(), row.clone());
            Box::pin(async move {
                // While a conversation loads, its row stands for the soonest
                // send. The draft that opens is the one that send was for.
                if let Some(send) = core.scheduled_send_of(&row).await? {
                    row.message_id = Some(send.draft_id);
                }
                Ok((core.cancel_scheduled_row(&row).await?, row))
            })
        };
        let composers = Rc::downgrade(self);
        let state = Rc::clone(&self.state);
        let core = core.clone();
        documents::run_request(&self.runtime, cancel, move |cancelled| {
            state.borrow_mut().changing_send = false;
            let Some(composers) = composers.upgrade() else {
                return;
            };
            let Some(app) = composers.app.upgrade() else {
                return;
            };
            let row = match cancelled {
                Ok((CancelledSend::Cancelled, row)) => {
                    crate::undo::tell(
                        &app,
                        UiMessage::plain("Send cancelled. The message is a draft again."),
                    );
                    row
                }
                // Another device holds the send, or can't hear of the cancel
                // in time: the warning stays until the user closes it.
                Ok((CancelledSend::MayStillGoOut, row)) => {
                    crate::undo::warn(
                        &app,
                        UiMessage::plain(
                            "Send cancelled here, but another of your devices may still send it.",
                        ),
                    );
                    row
                }
                // It went out, or is going out, meanwhile.
                Ok((CancelledSend::NotScheduled, _)) => {
                    crate::undo::tell(
                        &app,
                        UiMessage::plain("This message is no longer scheduled."),
                    );
                    return;
                }
                Err(error) => {
                    crate::undo::tell(
                        &app,
                        UiMessage::detail("Could not cancel the send: {}", error),
                    );
                    return;
                }
            };
            // A message the user started meanwhile stays in the composer. A
            // conversation's window opens the draft in a window of its own.
            if reader != ReaderKey::Main || composers.in_app().is_none_or(|open| open.is_blank()) {
                composers.goes_on_from(reader, &row);
                composers.load_draft(&app, &core, &row, reader);
            }
        });
    }

    /// Open the draft in a composer, as `reader` asked.
    fn load_draft(
        self: &Rc<Self>,
        app: &AppWindow,
        core: &CoreMailSource,
        row: &MailMessage,
        reader: ReaderKey,
    ) {
        let asked = self.drafts_asked.get().wrapping_add(1);
        self.drafts_asked.set(asked);
        crate::undo::loaded();
        let (core, row) = (core.clone(), row.clone());
        let mut loading = self
            .runtime
            .spawn(async move { core.load_draft(&row).await });
        let soon = self
            .runtime
            .block_on(async { tokio::time::timeout(OPENS_AT_ONCE, &mut loading).await });
        if let Ok(loaded) = soon {
            let failed = |error: tokio::task::JoinError| DraftRefused::Failed(error.to_string());
            self.show_loaded_draft(
                app,
                loaded.map_err(failed).flatten(),
                reader != ReaderKey::Main,
            );
            return;
        }
        // The server still has some of it, so the window keeps going.
        crate::undo::loading(app);
        let composers = Rc::downgrade(self);
        let loading = Box::pin(async move { loading.await.map_err(|error| error.to_string()) });
        documents::run_request(&self.runtime, loading, move |loaded| {
            let Some(composers) = composers.upgrade() else {
                return;
            };
            let Some(app) = composers.app.upgrade() else {
                return;
            };
            let loaded = loaded.map_err(DraftRefused::Failed).flatten();
            composers.draft_arrived(&app, asked, loaded, reader);
        });
    }

    /// Opens a draft that took long, unless another one was asked for since.
    /// Why one doesn't open is told either way.
    fn draft_arrived(
        self: &Rc<Self>,
        app: &AppWindow,
        asked: u64,
        loaded: Result<(SaveDraftArgs, flectar_mail_core::DraftHold), DraftRefused>,
        reader: ReaderKey,
    ) {
        let is_last = self.drafts_asked.get() == asked;
        if is_last {
            crate::undo::loaded();
        }
        if is_last || loaded.is_err() {
            // A message the user started meanwhile stays where it is.
            let beside = self.in_app().is_some_and(|open| !open.is_blank());
            self.show_loaded_draft(app, loaded, beside || reader != ReaderKey::Main);
        }
    }

    /// Opens a draft that `load_draft` had loaded, in the main window or in
    /// one of its own. A phone has one window, so there it waits in Drafts.
    fn show_loaded_draft(
        self: &Rc<Self>,
        app: &AppWindow,
        loaded: Result<(SaveDraftArgs, flectar_mail_core::DraftHold), DraftRefused>,
        in_own_window: bool,
    ) {
        let refused = match loaded {
            // The hold lasts until the composer holds the draft itself.
            Ok((draft, _opening)) => {
                if !in_own_window {
                    self.show_draft(app, draft);
                } else if let Some(window) = new_window(app) {
                    self.show_written_in(app, draft, "draft", Some(window));
                }
                return;
            }
            Err(refused) => refused,
        };
        tell_refused(app, refused);
    }

    /// Opens draft `draft_id`, which the AI agent `agent` asked to send, for
    /// the user to check and send themselves (#237). False when it couldn't
    /// open.
    #[cfg(desktop)]
    fn review_send(self: &Rc<Self>, draft_id: i64, agent: &str) -> bool {
        if let Some(open) = self.holding_draft(draft_id) {
            open.bring_forward();
            return self.mark_review(&open, draft_id, agent);
        }
        let Some(core) = self.core() else {
            return false;
        };
        // The hold lasts until the composer holds the draft itself.
        let Ok((draft, _opening)) = self.runtime.block_on(core.draft_to_edit(draft_id)) else {
            return false;
        };
        self.show_review(draft, agent)
    }

    /// Opens `draft`, which an AI agent asked to send, in a window of its
    /// own, so a message the main window holds stays as it is.
    #[cfg(desktop)]
    fn show_review(self: &Rc<Self>, draft: SaveDraftArgs, agent: &str) -> bool {
        let (Some(app), Some(draft_id)) = (self.app.upgrade(), draft.draft_id) else {
            return false;
        };
        if let Some(open) = self.holding_draft(draft_id) {
            open.bring_forward();
            return self.mark_review(&open, draft_id, agent);
        }
        let Some(window) = new_window(&app) else {
            return false;
        };
        match self.show_written_in(&app, draft, "draft", Some(window)) {
            Some(session) => self.mark_review(&session, draft_id, agent),
            None => false,
        }
    }

    /// Notes over `session` that `agent` asked to send it.
    #[cfg(desktop)]
    fn mark_review(&self, session: &ComposeSession, draft_id: i64, agent: &str) -> bool {
        let (Some(app), Some(host)) = (self.app.upgrade(), session.host()) else {
            return false;
        };
        session.reviewing.set(Some(draft_id));
        host.ui().set_review_note(translated(
            &app,
            &UiMessage::detail(
                "{} asked to send this message. Check it, and send it only if it's right.",
                agent,
            ),
        ));
        true
    }

    /// Open a saved draft in a composer.
    fn show_draft(self: &Rc<Self>, app: &AppWindow, draft: SaveDraftArgs) {
        self.show_written(app, draft, "draft");
    }

    /// Open a written message in a composer: a saved draft (`mode` "draft"),
    /// or a new message the user has yet to look over ("new").
    fn show_written(self: &Rc<Self>, app: &AppWindow, draft: SaveDraftArgs, mode: &str) {
        self.show_written_in(app, draft, mode, None);
    }

    /// Puts the cursor of a draft that opens where it was when the message was sent, or in a
    /// reply after what the person wrote. Other drafts open with it at the end.
    fn place_reopened_cursor(
        &self,
        session: &ComposeSession,
        draft_id: Option<i64>,
        account_id: i64,
        answers: bool,
    ) {
        let mut document = session.document.borrow_mut();
        let left = self
            .left_at
            .borrow_mut()
            .take_if(|(id, _)| Some(*id) == draft_id)
            .filter(|(_, above)| document.text().starts_with(above));
        let end = document.text().len();
        let only_the_original =
            left.is_none() && answers && draft_text::has_only_the_original(document.text());
        let below = only_the_original && self.answers_below(account_id);
        let at = if let Some((_, above)) = left {
            above.len()
        } else if !answers {
            return;
        } else if only_the_original && !(below && document.text().ends_with('\n')) {
            // Room to write beside it, as every other reply has.
            let (place, at) = if below { (end, end + 2) } else { (0, 0) };
            document.replace_unformatted(place..place, "\n\n", at);
            document.forget_history();
            document.mark_saved();
            at
        } else {
            let at = draft_text::end_of_own_text(document.text());
            session.reopened_at.set(Some(at));
            at
        };
        let at = i32::try_from(at).unwrap_or(i32::MAX);
        document.update_selection(at, at);
    }

    /// Remembers where the cursor is in the message that goes out from `draft_id`.
    fn keep_cursor(&self, session: &ComposeSession, draft_id: i64) {
        session.take_field_selection();
        let document = session.document.borrow();
        let place = usize::try_from(document.selection().end)
            .ok()
            .and_then(|at| document.text().split_at_checked(at))
            .filter(|_| !document.text().trim().is_empty());
        *self.left_at.borrow_mut() = place.map(|(above, below)| {
            // Line breaks at the end give way to the original below them.
            let ends = session.quote.borrow().is_some() && below.trim_matches('\n').is_empty();
            let above = if ends {
                above.trim_end_matches('\n')
            } else {
                above
            };
            (draft_id, above.to_owned())
        });
    }

    /// Whether replies from the account start below the original.
    fn answers_below(&self, account_id: i64) -> bool {
        self.core().is_some_and(|core| {
            self.runtime
                .block_on(core.file_core().list_account_configs())
                .inspect_err(|error| tracing::warn!(%error, "where an account answers"))
                .unwrap_or_default()
                .iter()
                .any(|config| config.id == account_id && config.settings.reply_below_quote)
        })
    }

    /// Open a written message in a composer in `window`, or in the main
    /// window's, and give the composer that shows it.
    fn show_written_in(
        self: &Rc<Self>,
        app: &AppWindow,
        draft: SaveDraftArgs,
        mode: &str,
        window: Option<Host>,
    ) -> Option<Rc<ComposeSession>> {
        // A draft already open in a composer comes forward instead of opening
        // twice, where each copy's saves would overwrite the other's.
        if let Some(open) = draft.draft_id.and_then(|id| self.holding_draft(id)) {
            open.bring_forward();
            return Some(open);
        }
        let Ok(account_id) = i32::try_from(draft.account_id) else {
            crate::undo::tell(
                app,
                UiMessage::plain("Could not open draft: invalid account identifier"),
            );
            return None;
        };
        let account_label = self
            .state
            .borrow()
            .connected_accounts
            .iter()
            .find(|account| account.id == draft.account_id)
            .map(|account| {
                let name = account
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty());
                match name {
                    Some(name) if name != account.email => {
                        format!("{name}  <{}>", account.email)
                    }
                    _ => account.email.clone(),
                }
            })
            .unwrap_or_else(|| translated(app, &UiMessage::plain("Connected account")).to_string());
        let draft_sender_email = draft
            .from
            .as_ref()
            .map(|address| address.email.clone())
            .unwrap_or_default();

        let session = match window {
            Some(window) => self.start_session(app, window),
            None => self.start(app),
        }?;
        let host = session.host()?;
        let ui = host.ui();
        ui.set_account_id(account_id);
        ui.set_from_label(account_label.into());
        let unfinished = draft
            .draft_id
            .zip(self.core())
            .and_then(|(draft_id, core)| {
                self.runtime
                    .block_on(core.unfinished_recipients(draft_id))
                    .inspect_err(|error| tracing::warn!(%error, "unfinished recipients"))
                    .ok()
            })
            .unwrap_or_default();
        let missing_files = draft
            .draft_id
            .zip(self.core())
            .and_then(|(draft_id, core)| {
                self.runtime
                    .block_on(core.missing_files(draft_id))
                    .inspect_err(|error| tracing::warn!(%error, "missing files"))
                    .ok()
            })
            .unwrap_or_default();
        ui.set_to(reopened_recipients(&draft.to, &unfinished.to).into());
        ui.set_cc(reopened_recipients(&draft.cc, &unfinished.cc).into());
        ui.set_bcc(reopened_recipients(&draft.bcc, &unfinished.bcc).into());
        ui.set_subject(draft.subject.clone().into());
        ui.set_request_receipt(draft.request_read_receipt);
        ui.set_importance(i32::try_from(draft.importance.as_i64()).unwrap_or_default());
        session.opened_subject.borrow_mut().clear();

        *session.files.borrow_mut() = draft
            .attachments
            .iter()
            .map(|attachment| {
                let path = PathBuf::from(&attachment.file_path);
                let size = std::fs::metadata(&path)
                    .map(|metadata| metadata.len())
                    .unwrap_or_default();
                ComposeFile {
                    shrinkable: crate::photo_shrink::can_shrink_file(&path),
                    path,
                    filename: attachment.filename.clone(),
                    size,
                    _import: None,
                    _held: None,
                    original: None,
                }
            })
            .collect();
        apply_compose_files(&ui, &session.files.borrow());
        // Files the draft sends by link come back as such.
        let html = session.restore_links(draft.body_html.as_deref().unwrap_or_default());
        let opened = draft_text::open(&mut session.document.borrow_mut(), &html, &draft.body_text);
        *session.foreign_draft.borrow_mut() = opened.foreign.map(std::sync::Arc::new);
        session.set_quote(&ui, opened.quote);
        session.start_format(opened.plain);
        if mode == "draft" {
            let answers = matches!(draft.mode.as_str(), "reply" | "reply_all")
                && session.foreign_draft.borrow().is_none();
            self.place_reopened_cursor(&session, draft.draft_id, draft.account_id, answers);
        }
        *session.intent.borrow_mut() = ComposeIntent {
            mode: draft.mode,
            in_reply_to_message_id: draft.in_reply_to_message_id,
            in_reply_to_header: draft.in_reply_to_header,
            draft_id: draft.draft_id,
        };
        *session.draft_hold.borrow_mut() = draft
            .draft_id
            .zip(self.core())
            .map(|(draft_id, core)| core.file_core().hold_draft(draft_id));
        let answered = (draft.draft_id).and_then(|id| self.answered.borrow_mut().remove(&id));
        session.show(mode, Some(draft_sender_email));
        session.goes_on_as(answered);
        let servers = draft
            .draft_id
            .zip(self.core())
            .is_some_and(|(draft_id, core)| {
                self.runtime
                    .block_on(core.file_core().draft_is_the_servers(draft_id))
                    .inspect_err(|error| tracing::warn!(%error, "whose text a draft has"))
                    .unwrap_or_default()
            });
        session.servers_draft.set(servers);
        let may_be_out = draft
            .draft_id
            .zip(self.core())
            .is_some_and(|(draft_id, core)| {
                self.runtime
                    .block_on(core.file_core().draft_may_be_out(draft_id))
                    .inspect_err(|error| tracing::warn!(%error, "whether a draft may be out"))
                    .unwrap_or_default()
            });
        if may_be_out {
            ui.set_notice(crate::mail::NotSent::MayBeOut.message(), true);
        }
        #[cfg(desktop)]
        session.show_window();
        // A forward saved before all of its original's files were here gets them now.
        if let Some(core) = self.core() {
            let (texts, files): (Vec<_>, Vec<_>) =
                missing_files.into_iter().partition(|file| file.is_text());
            session.attach_originals(&core, files);
            if let Some(text) = texts.into_iter().next() {
                session.go_on_without_text(&core, text);
            }
        }
        if session.intent.borrow().draft_id.is_some()
            && let Some(host) = session.host()
        {
            session.opened_whole(&host);
        }
        Some(session)
    }

    /// A send reached its end: a sent message closes its composer, a failed
    /// one stays open with its draft for another try.
    fn send_finished(&self, update: ComposeSendUpdate) {
        let Some(session) = self
            .sessions
            .borrow()
            .iter()
            .find(|session| session.send_action.get() == Some(update.action_id))
            .cloned()
        else {
            // A permission request may have transferred this composer to
            // the main window. Reuse its original delivery monitor.
            crate::undo::handed_over_finished(update.action_id, update.result);
            return;
        };
        let Some(app) = self.app.upgrade() else {
            return;
        };
        session.send_action.set(None);
        if let Some(host) = session.host() {
            host.ui().set_sending(false);
        }
        if update.result.is_err() {
            session.show_whole(None);
        }
        match update.result {
            Ok(()) => {
                let answered = session.answered.borrow().clone();
                let draft_id = session.intent.borrow().draft_id;
                session.dispose();
                if let Some(draft_id) = draft_id {
                    self.answered.borrow_mut().remove(&draft_id);
                }
                app.set_sync_status(UiMessage::plain("Message sent."));
                let archived =
                    answered.and_then(|answered| self.archived(&answered, update.action_id));
                match archived {
                    Some(archived) => crate::undo::archived(&app, archived),
                    None => {
                        let _ = refresh_from_source(&app, &self.state, &self.runtime, true, &[]);
                        if let Some(why) = self.not_archived(update.action_id) {
                            crate::undo::stayed(&app, why);
                        }
                    }
                }
                mailto_links::open_pending_soon(&app);
            }
            Err(error) => {
                let may_be_out = error == crate::mail::NotSent::MayBeOut;
                let message = error.message();
                if let Some(host) = session.host() {
                    host.ui().set_notice(message.clone(), true);
                    if may_be_out {
                        crate::undo::told_of_uncertain(update.action_id);
                    }
                }
                session.heed_network_back();
                app.set_sync_status(message);
            }
        }
    }

    /// Show the user's templates in every composer.
    fn apply_templates(&self) {
        let templates = self.templates.borrow();
        for session in self.sessions.borrow().iter() {
            if let Some(host) = session.host() {
                apply_email_templates(&host.ui(), &templates);
            }
        }
    }

    /// Keep the template a user wrote, a new one when `id` is negative, and
    /// show it in every composer. The error says why it can't be kept.
    fn save_template(
        &self,
        id: i32,
        name: &str,
        shortcut: &str,
        subject: &str,
        body: &str,
    ) -> Result<(), UiMessage> {
        let name = name.trim();
        let subject = subject.trim();
        if name.is_empty() {
            return Err(UiMessage::plain("Enter a template name."));
        }
        if subject.is_empty() && body.trim().is_empty() {
            return Err(UiMessage::plain(
                "Add a subject or message to the template.",
            ));
        }
        let core = self.core().ok_or_else(|| {
            UiMessage::plain("Connect an account before managing email templates.")
        })?;
        let shortcut = shortcut.trim().trim_start_matches('/').trim();
        let saved = self
            .runtime
            .block_on(core.save_email_template(
                (id >= 0).then_some(i64::from(id)),
                name.to_owned(),
                (!shortcut.is_empty()).then(|| shortcut.to_owned()),
                (!subject.is_empty()).then(|| subject.to_owned()),
                body.to_owned(),
            ))
            .map_err(|error| UiMessage::detail("Could not save email template: {}", error))?;
        {
            let mut templates = self.templates.borrow_mut();
            if let Some(existing) = templates.iter_mut().find(|item| item.id == saved.id) {
                *existing = saved;
            } else {
                templates.push(saved);
            }
        }
        self.sort_templates();
        self.apply_templates();
        Ok(())
    }

    fn sort_templates(&self) {
        self.templates.borrow_mut().sort_by(|left, right| {
            right
                .usage_count
                .cmp(&left.usage_count)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
    }
}

impl ComposeSession {
    pub(super) fn host(&self) -> Option<HostRef> {
        self.host.borrow().get()
    }

    /// Whether a signature is written here, not a message.
    pub(super) fn writes_signature(&self) -> bool {
        self.signature_target.borrow().is_some()
    }

    /// Whether a template is written over the message.
    pub(super) fn writes_template(&self) -> bool {
        self.host().is_some_and(|host| {
            let template = host.global::<TemplateForm>();
            // One made from a message is written over the whole window.
            host.ui().get_open() && template.get_editing() && !template.get_from_message()
        })
    }

    fn ask_about_unsaved_form(&self, app: &AppWindow) -> Option<UnsavedForm> {
        let host = self.host()?;
        let ui = host.ui();
        let template = host.global::<TemplateForm>();
        let writes_template = self.writes_template();
        let writes_signature = self.writes_signature();
        if !writes_template && !writes_signature {
            return None;
        }
        crate::input_method::finish_word(host.window());
        let form = if writes_template && template.invoke_unsaved() {
            UnsavedForm::Template
        } else if writes_signature
            && (ui.get_signature_edited() || ui.get_subject() != ui.get_signature_saved_name())
        {
            UnsavedForm::Signature
        } else {
            return None;
        };
        if self.is_in_app() {
            crate::window_controller::activate(app, None);
        }
        self.bring_forward();
        if form == UnsavedForm::Template {
            template.invoke_ask(TemplateExit::Editor);
        } else {
            ui.set_discard_asks(ui.get_discard_asks().wrapping_add(1));
        }
        Some(form)
    }

    fn is_in_app(&self) -> bool {
        matches!(*self.host.borrow(), Host::Main(_))
    }

    /// Whether this message waits minimized at the bottom of the main window.
    fn is_minimized(&self) -> bool {
        matches!(self.host(), Some(host @ HostRef::Main(_)) if host.ui().get_minimized())
    }

    /// A message minimized in the main window comes back up as it was.
    fn restore(&self) {
        if let Some(host @ HostRef::Main(_)) = self.host() {
            host.ui().set_minimized(false);
        }
    }

    /// Keep the message in Drafts, which closes it once saved.
    fn save_to_drafts(self: &Rc<Self>) {
        // What an external editor saved a moment ago goes along. One that
        // can't be read keeps the message open and says so.
        self.finish_external_editor();
        if self.is_edited_outside() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        self.save(
            ui.get_account_id(),
            &ui.get_to(),
            &ui.get_cc(),
            &ui.get_bcc(),
            &ui.get_subject(),
            &ui.get_body(),
            false,
        );
    }

    /// Put this message in front: its own window raised and focused. The
    /// main window's composer is a dialog in front of the mail, brought back
    /// up when minimized.
    fn bring_forward(&self) {
        if let Some(session) = self.this.upgrade() {
            session.show_whole(None);
        }
        self.restore();
        #[cfg(desktop)]
        if let Some(HostRef::Window(window)) = self.host() {
            let native = window.window();
            if native.is_minimized() {
                native.set_minimized(false);
            }
            let weak = window.as_weak();
            let _ = slint::spawn_local(async move {
                if let Some(window) = weak.upgrade()
                    && let Ok(native) = window.window().winit_window().await
                {
                    native.focus_window();
                }
            });
        }
    }

    /// How a window's callbacks reach this session while it is shown there.
    fn reference(self: &Rc<Self>) -> SessionRef {
        SessionRef {
            session: Rc::downgrade(self),
            host_id: self.host_id.get(),
        }
    }

    fn composers(&self) -> Option<Rc<Composers>> {
        self.composers.upgrade()
    }

    /// Fill the editor and the formatting state from the document.
    fn apply_document(&self, host: &HostRef) {
        {
            let document = self.document.borrow();
            let mut editor = self.editor.borrow_mut();
            self.underline_found(&document, &mut editor);
            apply_rich_compose(&host.view(), &document, document.selection(), &mut editor);
        }
        self.render_quote(host);
        self.check_spelling_soon();
        self.refresh_photos();
    }

    /// Draw the visible part of the original below the editor, while it is
    /// shown. A collapsed or removed original keeps no layout or pixels.
    fn render_quote(&self, host: &HostRef) {
        let view = host.view();
        let ui = &view.ui;
        let quote = self.quote.borrow();
        let Some(quote) = quote
            .as_ref()
            .filter(|_| ui.get_quote_expanded() && !view.suspended)
        else {
            if self.quote_renderer.borrow_mut().take().is_some() {
                release_tiles(&ui.get_quote_tiles());
            }
            return;
        };
        // A window that hasn't laid its composer out yet would have the quote
        // laid out at a pixel's width, only to do it again.
        if self.quote_unavailable.get()
            || ui.get_editor_width() <= 1.0
            || ui.get_editor_viewport_height() <= 1.0
        {
            return;
        }
        let Some(composers) = self.composers() else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        // Laid out in less room and painted larger, as the text above it is.
        let zoom = crate::compose_zoom::factor();
        let shown_width = ui.get_editor_width();
        let width = shown_width / zoom;
        let viewport = ui.get_editor_viewport_height() / zoom;
        let scale = view.window.scale_factor() * zoom;
        let mut slot = self.quote_renderer.borrow_mut();
        if slot.is_none() {
            let mut renderer = GpuEmailRenderer::default();
            renderer.set_appearance(crate::message_appearance::EmailAppearance::from_app(&app));
            let wake = composers.quote_wake.clone();
            renderer.set_resource_notifier(Arc::new(move || wake.wake()));
            // Remote images stay off: embedded ones are part of the quote.
            if let Err(error) = renderer.configure_resources(composers.runtime.clone(), false) {
                tracing::warn!(%error, "quoted message images unavailable");
            }
            renderer.prepare_for(width, viewport, scale);
            // Line the quote up with the reply above it, and give unstyled
            // text such as the attribution line the reply's size rather than
            // the reader's 16px default. A plain-text message shows the
            // original as the text that goes out.
            let html = if self.plain_text.get() {
                plain_text::plain_quote_html(&quote.plain)
            } else {
                format!(
                    "<body style=\"margin:8px 0;font-size:{}px\">{}</body>",
                    crate::compose_editor::FONT_SIZE_LOGICAL,
                    quote.html
                )
            };
            // An original the renderer can't lay out shows as its text, as
            // the reader shows such a message; what is sent stays the same.
            let prepared = renderer.prepare_email_html(&html, false).or_else(|error| {
                tracing::warn!(%error, "quoted message shown as text");
                renderer.prepare_email_html(&plain_text::plain_quote_html(&quote.plain), false)
            });
            match prepared {
                Ok(prepared) => {
                    renderer.set_auto_fit(true);
                    renderer.set_email(prepared);
                }
                Err(error) => {
                    self.quote_unavailable.set(true);
                    ui.set_notice(
                        UiMessage::detail("Could not show the quoted message: {}", error),
                        true,
                    );
                    return;
                }
            }
            *slot = Some(renderer);
        }
        let Some(renderer) = slot.as_mut() else {
            return;
        };
        // With less room to lay it out in, it may be made smaller by as much.
        renderer.set_least_fit(crate::renderer::MIN_EMAIL_ZOOM / zoom);
        self.quote_zoom.set(zoom);
        // Content laid out wider, even zoomed out, is scaled down to the
        // editor's width whole rather than squeezed sideways.
        let top = (ui.get_editor_scroll_y() - ui.get_quote_top()) / zoom;
        match renderer.render_scaled_to_width(top, width, viewport, scale) {
            Ok(Some(rendered)) => {
                // Tiles come normalized to the laid-out width.
                let tiles = rendered
                    .tiles
                    .into_iter()
                    .map(|tile| ComposeEditorTile {
                        image: tile.image,
                        y: tile.y * shown_width,
                        height: tile.height * shown_width,
                    })
                    .collect::<Vec<_>>();
                show_tiles(ui.get_quote_tiles(), tiles, |model| {
                    ui.set_quote_tiles(model)
                });
                ui.set_quote_height(
                    shown_width * rendered.height as f32 / rendered.width.max(1) as f32,
                );
            }
            Ok(None) => {}
            Err(error) => ui.set_notice(
                UiMessage::detail("Could not show the quoted message: {}", error),
                true,
            ),
        }
    }

    /// Fold in images the quoted message finished loading.
    fn poll_quote(&self) {
        let polled = self
            .quote_renderer
            .borrow_mut()
            .as_mut()
            .is_some_and(GpuEmailRenderer::poll_resources);
        if polled && let Some(host) = self.host() {
            self.render_quote(&host);
        }
    }

    /// Empty fields; the window's account and template list stay.
    fn clear_fields(&self, host: &HostRef) {
        let ui = host.ui();
        host.preferences().invoke_composer_reset();
        self.reset_send_checks();
        self.opened_subject.borrow_mut().clear();
        *self.opened_draft.borrow_mut() = None;
        Self::reset_find(host);
        ui.set_send_check_open(false);
        ui.set_editor_tiles(ModelRc::default());
        apply_compose_files(&ui, &[]);
        ui.set_links(ModelRc::default());
        ui.set_missing(ComposeMissing::default());
        ui.set_files_added(0);
        ui.set_attaching_files(false);
        photos::apply_photos(&ui, &photos::PhotoSummary::default());
        ui.set_plain_text(false);
        ui.set_translate_shown(crate::translation::ready());
        ui.set_translate_with_google(crate::translation::with_google());
        ui.set_translate_open(false);
        self.end_translation();
        ui.set_translating(false);
        self.google_translations.borrow_mut().clear();
        ui.set_google_translations(0);
        ui.set_improve_shown(crate::ai_features::ready());
        ui.set_ai_prompts(crate::ai_features::prompt_names());
        ui.set_improving(false);
        self.clear_contacts(&ui);
        ui.set_sending(false);
        ui.set_mode("new".into());
        ui.set_importance(0);
        ui.set_to("".into());
        ui.set_cc("".into());
        ui.set_bcc("".into());
        ui.set_subject("".into());
        ui.set_body("".into());
        ui.set_quote("".into());
        ui.set_quote_left_out("".into());
        ui.set_quote_text("".into());
        ui.set_quote_expanded(false);
        ui.set_quote_tiles(ModelRc::default());
        ui.set_quote_height(0.0);
        ui.set_remind_time("".into());
        ui.set_offers_archive(false);
        ui.set_external_editor_open(false);
        ui.set_external_editor_unreadable(false);
        ui.set_notice(UiMessage::EMPTY, false);
        ui.set_review_note("".into());
        apply_rich_compose_state(&ui, &self.document.borrow(), ComposeSelection::default());
    }

    /// Open the prepared message, choosing its sender once the account's
    /// identities are loaded.
    fn show(&self, mode: &str, sender_email: Option<String>) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        ui.set_mode(mode.into());
        ui.set_link_sharing(self.can_share_by_link());
        // A signature has no sender, and no signature of its own to insert.
        if mode != "signature" {
            let preferences = host.preferences();
            preferences.invoke_composer_reset();
            if let Some(sender_email) = sender_email {
                preferences.set_composer_sender_email(sender_email.into());
            }
            preferences.invoke_composer_account_changed(ui.get_account_id());
        }
        self.editor.borrow_mut().reset();
        {
            let document = self.document.borrow();
            ui.set_body(document.text().into());
            apply_rich_compose_state(&ui, &document, document.selection());
        }
        // Every message starts in full view at its usual size. Set here, not
        // when the last one closed: closing and opening in one go never
        // reaches a change callback.
        ui.set_minimized(false);
        ui.set_maximized(false);
        // Opening last focuses the first field and lays the editor out.
        open_composer(&host);
        self.apply_document(&host);
        // A message that opens in place of another has its text field, with the cursor of that
        // one, which the field would report as the user's.
        ui.set_view_stays(false);
        self.place_field_cursor();
        crate::quick_reply::replies_changed();
    }

    /// Move this message from the main window into a window of its own.
    /// It keeps everything it holds, its chosen sender and signature
    /// included, and the main window's composer is free for another.
    fn pop_out(self: &Rc<Self>) {
        let Some(composers) = self.composers() else {
            return;
        };
        if !composers.pop_out || !self.is_in_app() || self.send_action.get().is_some() {
            return;
        }
        let (Some(app), Some(main)) = (composers.app.upgrade(), self.host()) else {
            return;
        };
        let Some(window_host) = new_window(&app) else {
            return;
        };
        let Some(window) = window_host.get() else {
            return;
        };
        copy_composer(&main.ui(), &window.ui());
        copy_preferences(&main.preferences(), &window.preferences());
        window.ui().set_can_pop_out(false);
        self.host_id.set(self.host_id.get().wrapping_add(1));
        *self.host.borrow_mut() = window_host;
        self.connect();
        let opened_draft = self.opened_draft.borrow_mut().take();
        let google_translations = self.google_translations.take();
        self.clear_fields(&main);
        *self.opened_draft.borrow_mut() = opened_draft;
        *self.google_translations.borrow_mut() = google_translations;
        main.ui().set_open(false);
        #[cfg(desktop)]
        self.show_window();
        #[cfg(desktop)]
        self.expect_window(&app);
        // The surfaces draw again at the new window's scale factor.
        self.editor.borrow_mut().reset();
        *self.quote_renderer.borrow_mut() = None;
        open_composer(&window);
        self.apply_document(&window);
    }

    /// A window that never appears would keep the message out of reach.
    #[cfg(desktop)]
    fn expect_window(self: &Rc<Self>, app: &AppWindow) {
        if app.window().has_winit_window() {
            let session = self.reference();
            Timer::single_shot(WINDOW_OPEN_TIMEOUT, move || {
                if let Some(session) = session.upgrade() {
                    session.window_never_opened();
                }
            });
        }
    }

    /// The message's own window never appeared. The message comes back to
    /// the main window, or goes to Drafts while another message is open there.
    #[cfg(desktop)]
    fn window_never_opened(self: &Rc<Self>) {
        let Some(composers) = self.composers() else {
            return;
        };
        let (Some(app), Some(HostRef::Window(handle))) = (composers.app.upgrade(), self.host())
        else {
            return;
        };
        if self.disposed.get() || handle.window().has_winit_window() {
            return;
        }
        // One that is only late stays closed rather than opening empty.
        let _ = handle.hide();
        if composers.in_app().is_some() {
            let window = HostRef::Window(handle);
            let ui = window.ui();
            self.save(
                ui.get_account_id(),
                &ui.get_to(),
                &ui.get_cc(),
                &ui.get_bcc(),
                &ui.get_subject(),
                &ui.get_body(),
                false,
            );
            app.set_sync_status(if self.disposed.get() {
                UiMessage::plain(
                    "Could not open the message in its own window, so it was saved to Drafts.",
                )
            } else {
                UiMessage::plain("Could not open the message in its own window.")
            });
            return;
        }
        self.move_to_main(&app, &HostRef::Window(handle));
        app.global::<ComposerUi>().set_notice(
            UiMessage::plain("Could not open the message in its own window."),
            true,
        );
        // A main window closed meanwhile may now end the app, which saves
        // the message to Drafts.
        window_controller::window_closed();
    }

    /// Moves the message from its own `window` into the main window, which has
    /// room for it.
    #[cfg(desktop)]
    fn move_to_main(self: &Rc<Self>, app: &AppWindow, window: &HostRef) {
        let main = HostRef::Main(app.clone_strong());
        copy_composer(&window.ui(), &main.ui());
        copy_preferences(&window.preferences(), &main.preferences());
        // The Translate dialog doesn't move along.
        self.end_translation();
        let (from, to) = (window.ui(), main.ui());
        to.set_send_check(from.get_send_check());
        to.set_send_check_keyword(from.get_send_check_keyword());
        to.set_send_check_files(from.get_send_check_files());
        to.set_send_check_open(from.get_send_check_open());
        to.set_minimized(false);
        to.set_maximized(false);
        self.host_id.set(self.host_id.get().wrapping_add(1));
        *self.host.borrow_mut() = Host::Main(app.as_weak());
        self.connect();
        self.editor.borrow_mut().reset();
        *self.quote_renderer.borrow_mut() = None;
        open_composer(&main);
        self.apply_document(&main);
    }

    /// Show the window this message is in and look after it, as each window
    /// a message opens in needs.
    #[cfg(desktop)]
    fn show_window(self: &Rc<Self>) {
        let Some(host) = self.host() else {
            return;
        };
        let HostRef::Window(handle) = &host else {
            return;
        };
        if handle.window().is_visible() {
            return;
        }
        self.watch_window(handle);
        window_controller::window_opened();
        match handle.show() {
            Ok(()) => crate::window_places::shown(crate::window_places::Kind::Composer, handle),
            Err(error) => host.ui().set_notice(
                UiMessage::detail("Could not open composer: {}", error),
                true,
            ),
        }
    }

    /// A message's own window returns the memory input leaves behind once
    /// it goes still, as the main window does, keeps no pixels while it is
    /// minimized, hands its help to the keyboard on a key press as the main
    /// window does, and quits the app for Control+Q as the main window does.
    #[cfg(desktop)]
    fn watch_window(self: &Rc<Self>, window: &ComposerWindow) {
        let session = self.reference();
        let help = window.as_weak();
        #[cfg(linux_desktop)]
        let modifiers = std::cell::Cell::new(winit::keyboard::ModifiersState::empty());
        window.window().on_winit_window_event(move |native, event| {
            use winit::event::WindowEvent;
            if !matches!(event, WindowEvent::RedrawRequested) {
                crate::memory::window_used();
            }
            if let WindowEvent::KeyboardInput { event, .. } = event
                && event.state.is_pressed()
                && let Some(window) = help.upgrade()
            {
                crate::label_keys::note_digit(event);
                window.global::<crate::ActionTooltip>().set_keyboard(true);
            }
            #[cfg(linux_desktop)]
            match event {
                WindowEvent::ModifiersChanged(state) => modifiers.set(state.state()),
                WindowEvent::KeyboardInput { event, .. } => {
                    let app = session
                        .upgrade()
                        .and_then(|session| session.composers())
                        .and_then(|composers| composers.app.upgrade());
                    if let Some(app) = app
                        && crate::window_chrome::quit_key(&app, event, modifiers.get())
                    {
                        return EventResult::PreventDefault;
                    }
                }
                _ => {}
            }
            match event {
                WindowEvent::HoveredFile(_) | WindowEvent::HoveredFileCancelled => {
                    if let Some(session) = session.upgrade() {
                        session.files_hovered(matches!(event, WindowEvent::HoveredFile(_)));
                    }
                }
                WindowEvent::DroppedFile(path) => {
                    if let Some(session) = session.upgrade() {
                        session.file_dropped(documents::ImportedDocument::source(path.clone()));
                    }
                }
                _ => {}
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
                crate::window_places::changed(crate::window_places::Kind::Composer, &window);
            }
            if matches!(
                event,
                WindowEvent::Resized(_) | WindowEvent::Focused(_) | WindowEvent::Occluded(_)
            ) && let Some(session) = session.upgrade()
            {
                let minimized = native
                    .with_winit_window(|window| window.is_minimized())
                    .flatten()
                    .unwrap_or(false);
                session.window_minimized(minimized);
            }
            EventResult::Propagate
        });
    }

    /// The message's own window was minimized, or shown again.
    #[cfg(desktop)]
    fn window_minimized(&self, minimized: bool) {
        let Some(host) = self.host() else {
            return;
        };
        let HostRef::Window(window) = &host else {
            return;
        };
        if window.get_render_suspended() == minimized {
            return;
        }
        window.set_render_suspended(minimized);
        if minimized {
            release_tiles(&host.ui().get_editor_tiles());
            self.editor.borrow_mut().release();
            self.render_quote(&host);
        } else if host.ui().get_open() {
            self.apply_document(&host);
            self.back_in_sight(&host);
        }
    }

    /// Clear the message and let its window go. A message being sent stays
    /// until the send finishes.
    pub(super) fn dispose(self: &Rc<Self>) {
        if self.disposed.replace(true) {
            return;
        }
        #[cfg(desktop)]
        if let Some(draft_id) = self.reviewing.take() {
            crate::agents::review_ended(draft_id);
        }
        self.stop_keeping();
        #[cfg(desktop)]
        self.external_editor.borrow_mut().take();
        self.end_translation();
        self.waiting_changes.borrow_mut().clear();
        *self.foreign_draft.borrow_mut() = None;
        self.files.borrow_mut().clear();
        self.attaching.set(0);
        self.own_files.set(0);
        self.copying_shared.borrow_mut().clear();
        // Files already shared stay so: a sent message links to them.
        self.links.borrow_mut().clear();
        self.originals.borrow_mut().clear();
        self.network_came_back.set(false);
        self.link_timer.stop();
        self.templated.set(false);
        self.placeholder_warning.borrow_mut().clear();
        self.photos.clear();
        // A picker still open for this composer must not attach to another.
        self.generation.set(self.generation.get().wrapping_add(1));
        self.preferences_generation
            .set(self.preferences_generation.get().wrapping_add(1));
        self.clear_spelling();
        self.document.borrow_mut().reset();
        self.editor.borrow_mut().release();
        self.contact_lookup.cancel();
        self.contacts.borrow_mut().clear();
        *self.intent.borrow_mut() = ComposeIntent::default();
        self.answered.take();
        *self.draft_hold.borrow_mut() = None;
        *self.quote.borrow_mut() = None;
        self.forget_original();
        *self.quote_renderer.borrow_mut() = None;
        *self.left_out_quote.borrow_mut() = None;
        *self.edited_quote.borrow_mut() = None;
        *self.signature.borrow_mut() = None;
        *self.signature_target.borrow_mut() = None;
        if let Some(host) = self.host() {
            match &host {
                HostRef::Main(_) => {
                    self.clear_fields(&host);
                    host.ui().set_open(false);
                }
                #[cfg(desktop)]
                HostRef::Window(window) => {
                    host.ui().set_open(false);
                    let _ = window.hide();
                }
            }
        }
        // What the composer held is freed; return it once the app goes
        // still, even when nothing is touched in the main window.
        crate::memory::release_free_heap_when_idle();
        let Some(composers) = self.composers() else {
            return;
        };
        // The window is dropped on the next turn of the event loop, outside
        // the callback that closed it.
        let session = Rc::clone(self);
        Timer::single_shot(Duration::ZERO, move || {
            composers
                .sessions
                .borrow_mut()
                .retain(|open| !Rc::ptr_eq(open, &session));
            drop(session);
            crate::quick_reply::replies_changed();
            window_controller::window_closed();
        });
    }

    /// Nothing the user wrote: empty fields, no attachments, and at most the
    /// signature the composer inserted. What an external editor holds may be
    /// more than is here.
    pub(super) fn is_blank(&self) -> bool {
        if self.is_edited_outside() {
            return false;
        }
        let Some(host) = self.host() else {
            return true;
        };
        let ui = host.ui();
        [ui.get_to(), ui.get_cc(), ui.get_bcc(), ui.get_subject()]
            .iter()
            .all(|text| text.trim().is_empty())
            && self.attached_files().is_empty()
            && !self.is_attaching()
            && self.quote.borrow().is_none()
            && self.only_inserted_signature(&ui.get_body())
    }

    fn only_inserted_signature(&self, body: &str) -> bool {
        account_mail_preferences::remove_managed_signature(body, self.signature.borrow().as_deref())
            .is_ok_and(|rest| rest.trim().is_empty())
    }

    fn current_draft_snapshot(&self, ui: &ComposerUi<'_>, body: &str) -> OpenedDraft {
        OpenedDraft {
            body: body.to_owned(),
            ..self.fields_now(ui)
        }
        .normalized(self.signature.borrow().as_deref())
    }

    /// The message's fields and files, without its text.
    fn fields_now(&self, ui: &ComposerUi<'_>) -> OpenedDraft {
        let files = self
            .files
            .borrow()
            .iter()
            .map(|file| (file.filename.clone(), file.size))
            .collect();
        let (cc, bcc) = automatic_copies::without_added(
            &ui.get_cc(),
            &ui.get_bcc(),
            &self.added_copies.borrow(),
        );
        OpenedDraft {
            to: ui.get_to().to_string(),
            cc,
            bcc,
            subject: ui.get_subject().to_string(),
            files,
            has_links: !self.links.borrow().is_empty(),
            has_quote: self.quote.borrow().is_some(),
            body: String::new(),
        }
    }

    fn record_opened(&self, ui: &ComposerUi<'_>) {
        // Keep the initial body empty so a suggested reply filled before the
        // user types isn't treated as part of the untouched baseline.
        *self.opened_draft.borrow_mut() = Some(self.current_draft_snapshot(ui, ""));
    }

    fn should_save_on_quit(&self, ui: &ComposerUi<'_>, body: &str) -> bool {
        // A saved draft is one already, and a message edited as new leaves nothing behind
        // until something in it changes, its formatting too.
        if ui.get_mode() == "edit_as_new"
            && self.document.borrow().text() == body
            && let Some(as_opened) = self.host().and_then(|host| self.is_as_opened(&host))
        {
            return !as_opened;
        }
        let current = self.current_draft_snapshot(ui, body);
        let opened = self.opened_draft.borrow();
        should_save_on_quit(&current, opened.as_ref())
    }

    /// Ask when the message goes out, or when it reminds the user, in the
    /// window that shows it.
    fn ask_time(self: &Rc<Self>, what: TimeFor) {
        self.ask_time_saying(what, "");
    }

    /// As [`Self::ask_time`], with what was wrong with the time picked before.
    fn ask_time_saying(self: &Rc<Self>, what: TimeFor, error: &str) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        if composers.app.upgrade().is_none() || self.send_action.get().is_some() {
            return;
        }
        let asking = self.asking(&host.ui(), what);
        // "Don't remind me" ends a reminder already set.
        let droppable = what == TimeFor::Remind && self.remind_at.get().is_some();
        self.with_picker(&host, |ui, picker| {
            when_picker::ask(ui, picker, asking, droppable);
            ui.set_error(error.into());
        });
    }

    fn asking(self: &Rc<Self>, ui: &ComposerUi<'_>, what: TimeFor) -> Asking {
        Asking {
            session: self.reference(),
            what,
            to: ui.get_to(),
            cc: ui.get_cc(),
        }
    }

    /// What `act` does with the picker of the window that shows the message.
    fn with_picker<R>(
        &self,
        host: &HostRef,
        act: impl FnOnce(&WhenUi<'_>, &when_picker::PickerState) -> R,
    ) -> Option<R> {
        match host {
            HostRef::Main(main) => {
                let picker = when_picker::main_picker()?;
                Some(act(&main.global::<WhenUi>(), &picker))
            }
            #[cfg(desktop)]
            HostRef::Window(window) => {
                let picker = self.window_picker.borrow();
                Some(act(&window.global::<WhenUi>(), picker.as_ref()?))
            }
        }
    }

    /// Whether the user is asked something the message goes out with: the question of sending,
    /// or its time.
    fn asks_to_send(&self) -> bool {
        self.send_question.borrow().is_some()
            || self.waiting_send.borrow().is_some()
            || self.host().is_some_and(|host| {
                self.with_picker(&host, |ui, picker| when_picker::schedules(ui, picker, self))
                    .unwrap_or_default()
            })
    }

    /// The picker's answer for this message.
    fn time_picked(self: &Rc<Self>, asking: Asking, at: Option<chrono::DateTime<chrono::Local>>) {
        if self.disposed.get() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        match (asking.what, at) {
            // The message reminds the user once it went out.
            (TimeFor::Remind, Some(at)) => {
                self.remind_at.set(Some(at.timestamp_millis()));
                ui.set_remind_time(when_picker::when_label(at, chrono::Local::now()).into());
            }
            (TimeFor::Remind, None) => {
                self.remind_at.set(None);
                ui.set_remind_time("".into());
            }
            // The message goes out at that time.
            (TimeFor::Send, Some(at)) => {
                // A reminder at or before then would come as it goes out.
                if self
                    .remind_at
                    .get()
                    .is_some_and(|remind_at| remind_at <= at.timestamp_millis())
                {
                    ui.set_notice(
                        UiMessage::plain("Choose a reminder after the time the message goes out."),
                        true,
                    );
                    self.heed_network_back();
                    return;
                }
                let asked = AskedSend {
                    send_at: Some(at.timestamp_millis()),
                    to: asking.to,
                    cc: asking.cc,
                };
                self.go_on_with(&ui, asked);
            }
            (TimeFor::Send, None) => {}
        }
        self.heed_network_back();
    }

    /// Connect this composer's window to the session.
    fn connect(self: &Rc<Self>) {
        let Some(host) = self.host() else {
            return;
        };
        self.connect_find(&host);
        let ui = host.ui();
        let weak = self.reference();
        ui.on_changed(move || {
            if let Some(session) = weak.upgrade() {
                session.message_changed();
            }
        });
        let weak = self.reference();
        ui.on_pop_out(move || {
            if let Some(session) = weak.upgrade() {
                session.pop_out();
            }
        });
        let weak = self.reference();
        ui.on_close(move || {
            if let Some(session) = weak.upgrade() {
                session.close();
            }
        });
        let weak = self.reference();
        ui.on_save_signature(move || {
            if let Some(session) = weak.upgrade() {
                session.save_signature();
            }
        });
        let weak = self.reference();
        ui.on_save(move |account_id, to, cc, bcc, subject, body, send| {
            if let Some(session) = weak.upgrade() {
                session.archives.set(false);
                session.save(account_id, &to, &cc, &bcc, &subject, &body, send);
            }
        });
        let weak = self.reference();
        ui.on_send_and_archive(move || {
            if let Some(session) = weak.upgrade()
                && let Some(host) = session.host()
            {
                session.archives.set(true);
                session.send_shown(&host.ui(), None);
            }
        });
        if let Some(composers) = self.composers() {
            answer_keys(&host.global(), &composers.app);
            external_editor::answer_keys(&host.global(), &composers.app);
        }
        crate::compose_zoom::attach(&host.global());
        let weak = self.reference();
        ui.on_open_external_editor(move || {
            if let Some(session) = weak.upgrade() {
                session.open_external_editor();
            }
        });
        let weak = self.reference();
        ui.on_finish_external_editor(move || {
            if let Some(session) = weak.upgrade() {
                session.finish_external_editor();
            }
        });
        let weak = self.reference();
        ui.on_close_external_editor(move || {
            weak.upgrade()
                .is_some_and(|session| session.close_external_editor())
        });
        let weak = self.reference();
        ui.on_leave_external_editor(move || {
            if let Some(session) = weak.upgrade() {
                session.leave_external_editor();
            }
        });
        let weak = self.reference();
        ui.on_schedule_send(move || {
            if let Some(session) = weak.upgrade() {
                session.ask_time(TimeFor::Send);
            }
        });
        let weak = self.reference();
        ui.on_remind(move || {
            if let Some(session) = weak.upgrade() {
                session.ask_time(TimeFor::Remind);
            }
        });
        // A message in a window of its own asks there.
        #[cfg(desktop)]
        if let HostRef::Window(window) = &host {
            *self.window_picker.borrow_mut() = Some(when_picker::attach(window));
        }
        let weak = self.reference();
        ui.on_retry_files(move || {
            if let Some(session) = weak.upgrade() {
                session.retry_originals();
            }
        });
        let weak = self.reference();
        ui.on_answer_send_check(move |answer| {
            if let Some(session) = weak.upgrade() {
                session.answer_send_check(&answer);
            }
        });
        let weak = self.reference();
        ui.on_pick_attachments(move || {
            if let Some(session) = weak.upgrade() {
                session.pick_attachments();
            }
        });
        let weak = self.reference();
        ui.on_insert_images(move || {
            if let Some(session) = weak.upgrade() {
                session.pick_images();
            }
        });
        let weak = self.reference();
        ui.on_translate_opened(move || {
            if let Some(session) = weak.upgrade() {
                session.translate_opened();
            }
        });
        let weak = self.reference();
        ui.on_translate(move |index, body, anchor, cursor| {
            if let Some(session) = weak.upgrade() {
                session.translate(index, &body, anchor, cursor);
            }
        });
        let weak = self.reference();
        ui.on_google_translation_stands(move |body| {
            weak.upgrade()
                .is_some_and(|session| session.google_translation_stands(&body))
        });
        let weak = self.reference();
        ui.on_translate_cancelled(move || {
            if let Some(session) = weak.upgrade() {
                session.end_translation();
            }
        });
        let weak = self.reference();
        ui.on_improve(move |index, body, anchor, cursor| {
            if let Some(session) = weak.upgrade() {
                session.improve(index, &body, anchor, cursor);
            }
        });
        let weak = self.reference();
        ui.on_edit_prompts(move || {
            if let Some(app) = weak
                .upgrade()
                .and_then(|session| session.composers())
                .and_then(|composers| composers.app.upgrade())
            {
                crate::ai_features::open_settings(&app);
            }
        });
        let weak = self.reference();
        ui.on_remove_attachment(move |index| {
            if let Some(session) = weak.upgrade() {
                session.remove_attachment(index);
            }
        });
        let weak = self.reference();
        ui.on_shrink_photos_toggled(move |on| {
            if let Some(session) = weak.upgrade() {
                session.set_shrink_photos(on);
            }
        });
        let weak = self.reference();
        ui.on_edit_body(move |body, anchor, cursor, key_text| {
            if let Some(session) = weak.upgrade() {
                let typed = !session.plain_text.get()
                    && session.host().is_some_and(|host| !host.ui().get_pasting());
                let markdown = session
                    .composers()
                    .and_then(|composers| composers.app.upgrade())
                    .filter(|app| app.get_compose_markdown())
                    .map_or(Markdown::Off, |_| Markdown::Message);
                session.edit(|document| {
                    if typed {
                        document.type_text(&body, anchor, cursor, &key_text, markdown)
                    } else {
                        document.synchronize_key_edit(&body, anchor, cursor, &key_text)
                    }
                });
            }
        });
        let weak = self.reference();
        ui.on_update_selection(move |body, anchor, cursor| {
            if let Some(session) = weak.upgrade() {
                session.update_selection(&body, anchor, cursor);
            }
        });
        let weak = self.reference();
        ui.on_format(move |kind, body, anchor, cursor| {
            // Plain text has no formatting to apply, also from the keyboard.
            if let Some(session) = weak.upgrade()
                && !session.plain_text.get()
            {
                match kind.strip_prefix("layout-html:") {
                    Some(html) => session.save_layout_html(&body, anchor, cursor, html),
                    None => session.edit(|document| document.format(&kind, &body, anchor, cursor)),
                }
            }
        });
        let weak = self.reference();
        ui.on_layout_html(move || {
            weak.upgrade()
                .map(|session| session.layout_html_to_edit())
                .unwrap_or_default()
                .into()
        });
        let weak = self.reference();
        ui.on_plain_text_chosen(move |plain| {
            if let Some(session) = weak.upgrade() {
                session.set_plain_text(plain);
            }
        });
        let weak = self.reference();
        ui.on_paste_formatted(move |body, anchor, cursor| {
            weak.upgrade()
                .is_some_and(|session| session.paste_formatted(&body, anchor, cursor))
        });
        let weak = self.reference();
        ui.on_copy_formatted(move |cut, body, anchor, cursor| {
            weak.upgrade()
                .is_some_and(|session| session.copy_formatted(cut, &body, anchor, cursor))
        });
        let weak = self.reference();
        ui.on_link(move |url, body, anchor, cursor| {
            if let Some(session) = weak.upgrade() {
                session.edit(|document| document.set_link(&url, &body, anchor, cursor));
            }
        });
        let weak = self.reference();
        ui.on_history(move |direction| {
            if let Some(session) = weak.upgrade() {
                session.history(&direction);
            }
        });
        let weak = self.reference();
        ui.on_editor_pointer_event(
            move |x, y, kind, _control, shift, _alt, _meta, touch, window_x, window_y| {
                if let Some(session) = weak.upgrade() {
                    session.pointer(x, y, &kind, shift, touch, (window_x, window_y));
                }
            },
        );
        let weak = self.reference();
        ui.on_editor_key_event(move |key, control, shift, alt, meta| {
            weak.upgrade()
                .is_some_and(|session| session.editor_key(&key, control, shift, alt, meta))
        });
        let weak = self.reference();
        ui.on_editor_layout_changed(move || {
            if let Some(session) = weak.upgrade() {
                session.layout_changed();
            }
        });
        let weak = self.reference();
        ui.on_search_contacts(move |recipients, account_id, typed| {
            if let Some(session) = weak.upgrade() {
                session.search_contacts(&recipients, account_id, typed);
            }
        });
        let weak = self.reference();
        ui.on_select_contact(move |index, recipients| match weak.upgrade() {
            Some(session) => session.select_contact(index, recipients),
            None => recipients,
        });
        crate::recipient_chips::install(&host.recipient_chips());
        let weak = self.reference();
        ui.on_refresh_templates(move || {
            if let Some(session) = weak.upgrade() {
                session.refresh_templates();
            }
        });
        let weak = self.reference();
        ui.on_save_template(move |id, name, shortcut, subject, body| {
            weak.upgrade()
                .is_some_and(|session| session.save_template(id, &name, &shortcut, &subject, &body))
        });
        let weak = self.reference();
        ui.on_use_template(move |id| {
            weak.upgrade()
                .is_some_and(|session| session.use_template(id))
        });
        let weak = self.reference();
        host.global::<TemplateForm>().on_ended(move || {
            let composers = weak.upgrade().and_then(|session| session.composers());
            if let Some(app) = composers.and_then(|composers| composers.app.upgrade()) {
                mailto_links::open_pending_soon(&app);
            }
        });
        let weak = self.reference();
        ui.on_template_body(move || {
            let Some(session) = weak.upgrade() else {
                return SharedString::default();
            };
            let signature = session.signature.borrow();
            template_text(&session.document.borrow(), signature.as_deref()).into()
        });
        ui.on_splice_text(|text, start, end, insert| {
            placeholders::splice(&text, start, end, &insert).into()
        });
        let weak = self.reference();
        ui.on_remove_link(move |index| {
            if let Some(session) = weak.upgrade() {
                session.remove_link(index);
            }
        });
        let weak = self.reference();
        ui.on_share_by_link(move || {
            if let Some(session) = weak.upgrade() {
                session.pick_link_files();
            }
        });
        let weak = self.reference();
        ui.on_edit_quote(move || {
            if let Some(session) = weak.upgrade() {
                session.edit_quote();
            }
        });
        let weak = self.reference();
        ui.on_remove_quote(move || {
            if let Some(session) = weak.upgrade() {
                session.remove_quote();
            }
        });
        let weak = self.reference();
        ui.on_restore_quote(move || {
            if let Some(session) = weak.upgrade() {
                session.restore_quote();
            }
        });
        let weak = self.reference();
        ui.on_delete_template(move |id| {
            weak.upgrade()
                .is_some_and(|session| session.delete_template(id))
        });
        apply_spelling_state(&ui);
        let weak = self.reference();
        ui.on_editor_menu_requested(move |x, y| {
            if let Some(session) = weak.upgrade() {
                session.open_editor_menu(Some((x, y)), false);
            }
        });
        let weak = self.reference();
        ui.on_editor_caret_menu_requested(move || {
            if let Some(session) = weak.upgrade() {
                session.open_editor_menu(None, false);
            }
        });
        let weak = self.reference();
        ui.on_editor_tapped(move |x, y| {
            if let Some(session) = weak.upgrade() {
                session.word_tapped(x, y);
            }
        });
        let weak = self.reference();
        ui.on_spelling_correct(move |index| {
            if let Some(session) = weak.upgrade() {
                session.correct_spelling(index);
            }
        });
        let weak = self.reference();
        ui.on_spelling_ignore(move || {
            if let Some(session) = weak.upgrade() {
                session.ignore_spelling();
            }
        });
        let weak = self.reference();
        ui.on_spelling_learn(move || {
            if let Some(session) = weak.upgrade() {
                session.learn_spelling();
            }
        });
        let weak = self.reference();
        ui.on_spelling_toggle(move || {
            if let Some(session) = weak.upgrade()
                && let Some(spelling) = crate::spelling::service()
            {
                session.save_spelling(!spelling.enabled(), spelling.chosen_languages());
            }
        });
        let weak = self.reference();
        ui.on_spelling_toggle_language(move |index| {
            if let Some(session) = weak.upgrade()
                && let Some(spelling) = crate::spelling::service()
                && let Some(languages) = session.toggled_spelling_language(index)
            {
                session.save_spelling(spelling.enabled(), Some(languages));
            }
        });

        let preferences = host.preferences();
        let weak = self.reference();
        preferences.on_composer_reset(move || {
            if let Some(session) = weak.upgrade() {
                session.reset_preferences();
            }
        });
        let weak = self.reference();
        preferences.on_composer_account_changed(move |account_id| {
            if let Some(session) = weak.upgrade() {
                session.account_chosen(account_id);
            }
        });
        let weak = self.reference();
        preferences.on_composer_sender(move |index| {
            if let Some(session) = weak.upgrade() {
                session.choose_sender(index);
            }
        });
        let weak = self.reference();
        preferences.on_composer_sender_search(move |query| {
            if let Some(session) = weak.upgrade() {
                session.search_senders(&query);
            }
        });
        let weak = self.reference();
        preferences.on_composer_signature(move |index| {
            if let Some(session) = weak.upgrade() {
                session.choose_signature(index);
            }
        });
    }

    fn close(self: &Rc<Self>) {
        if self.send_action.get().is_some() {
            return;
        }
        let back_to_settings = self
            .signature_target
            .borrow()
            .as_ref()
            .is_some_and(|target| target.return_to_settings);
        self.dispose();
        if back_to_settings
            && let Some(app) = self
                .composers()
                .and_then(|composers| composers.app.upgrade())
        {
            app.invoke_open_settings();
        }
        if let Some(app) = self
            .composers()
            .and_then(|composers| composers.app.upgrade())
        {
            mailto_links::open_pending_soon(&app);
        }
    }

    /// The original this reply or forward carries, if any.
    fn set_quote(&self, ui: &ComposerUi<'_>, quote: Option<ComposeQuote>) {
        ui.set_quote(match &quote {
            Some(quote) if quote.forward => "forward".into(),
            Some(_) => "reply".into(),
            None => "".into(),
        });
        ui.set_quote_text(
            quote
                .as_ref()
                .map_or_else(SharedString::new, |quote| quote.plain.as_str().into()),
        );
        // A reply's original stays out of the way; a forward is what the
        // message is about, so it starts open.
        ui.set_quote_expanded(quote.as_ref().is_some_and(|quote| quote.forward));
        ui.set_quote_tiles(ModelRc::default());
        ui.set_quote_height(0.0);
        ui.set_quote_left_out("".into());
        *self.quote_renderer.borrow_mut() = None;
        self.quote_unavailable.set(false);
        *self.left_out_quote.borrow_mut() = None;
        *self.quote.borrow_mut() = quote;
        self.quote_changed();
    }

    /// Move the original into the editor as text, a reply's in a quote
    /// block, which the user can then edit like the rest of the message.
    fn edit_quote(&self) {
        // What isn't here yet could no longer go in.
        if self.lacks_text() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let Some(quote) = self.quote.borrow().clone() else {
            return;
        };
        let expanded = ui.get_quote_expanded();
        let quoted = self.quote_for_editor(&quote);
        self.set_quote(&ui, None);
        let mut mark = None;
        self.edit_outside_field(|document| {
            let text = document.text();
            let written = text.trim_end_matches('\n').len();
            let end = text.len();
            let selection =
                document.replace_unformatted(written..end, &format!("\n\n{quoted}"), written);
            mark = document.mark_last_edit();
            selection
        });
        *self.edited_quote.borrow_mut() = mark.map(|mark| EditedQuote {
            quote,
            expanded,
            mark,
        });
    }

    /// The original as the editor holds it: in plain text with the quote
    /// marks plain text writes, and otherwise a reply's in a quote block.
    fn quote_for_editor(&self, quote: &ComposeQuote) -> String {
        if self.plain_text.get() {
            quote.plain.clone()
        } else {
            quote.editable_text()
        }
    }

    /// Start a reply below the original it quotes, for an account that answers there: the
    /// original goes into the editor as text to answer between its lines, and the caret
    /// below it, above the signature (#544). False when there's no original to move.
    fn start_below_quote(&self) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        let ui = host.ui();
        let Some(quote) = self.quote.borrow().clone().filter(|quote| !quote.forward) else {
            return false;
        };
        let quoted = self.quote_for_editor(&quote);
        self.set_quote(&ui, None);
        {
            let mut document = self.document.borrow_mut();
            let inserted = format!("{quoted}\n\n");
            let caret = inserted.len();
            document.replace_unformatted(0..0, &inserted, caret);
            self.own_text_at.set(caret);
        }
        self.apply_document(&host);
        self.place_field_cursor();
        if let Some(opened) = self.opened_draft.borrow_mut().as_mut() {
            // Only the original inserted here counts as the start, not any
            // suggested reply already in the editor.
            opened.has_quote = false;
            opened.body = quoted.trim().to_owned();
        }
        true
    }

    /// Leave the original out of this message, until the user puts it back.
    fn remove_quote(&self) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let quote = self.quote.borrow_mut().take();
        self.set_quote(&ui, None);
        if let Some(quote) = quote {
            ui.set_quote_left_out(if quote.forward { "forward" } else { "reply" }.into());
            *self.left_out_quote.borrow_mut() = Some(quote);
        }
        self.refresh_links();
    }

    /// Put a left-out original back below the message.
    fn restore_quote(&self) {
        let Some(host) = self.host() else {
            return;
        };
        let Some(quote) = self.left_out_quote.borrow_mut().take() else {
            return;
        };
        self.set_quote(&host.ui(), Some(quote));
        self.render_quote(&host);
        self.refresh_links();
    }

    /// Start the message with `text`, as a mail link's body.
    pub(super) fn load_text(&self, text: &str) {
        self.edit_outside_field(|document| document.load(text, 0, 0));
    }

    /// Apply an edit to the document and show the result. While an external
    /// editor has the text, its next save would replace the edit.
    fn edit(&self, change: impl FnOnce(&mut RichComposeDocument) -> ComposeSelection) {
        if !self.is_edited_outside() {
            self.edit_now(change);
        }
    }

    fn edit_now(&self, change: impl FnOnce(&mut RichComposeDocument) -> ComposeSelection) {
        let Some(host) = self.host() else {
            return;
        };
        host.ui().set_view_stays(false);
        {
            let mut document = self.document.borrow_mut();
            let selection = change(&mut document);
            apply_rich_compose(
                &host.view(),
                &document,
                selection,
                &mut self.editor.borrow_mut(),
            );
        }
        self.check_spelling_soon();
        self.refresh_photos();
    }

    /// Applies an edit that doesn't come from the text field, such as a picture that was picked.
    /// It starts from the field's own selection, which the document may not have heard of, and
    /// the field's cursor then goes where the document has it (#1473).
    fn edit_outside_field(
        &self,
        change: impl FnOnce(&mut RichComposeDocument) -> ComposeSelection,
    ) {
        self.take_field_selection();
        self.edit(change);
        self.place_field_cursor();
    }

    /// The document takes the selection of the text field while that has the focus.
    fn take_field_selection(&self) {
        let Some(host) = self.host() else {
            return;
        };
        if self.changing_elsewhere.get() || self.field_behind.get() {
            return;
        }
        let mut document = self.document.borrow_mut();
        let Some(field) = text_field::field_with(host.window(), document.text()) else {
            return;
        };
        let known = document.selection();
        if field.selection != (known.start, known.end) {
            document.update_selection(field.selection.0, field.selection.1);
        }
    }

    /// The text field's cursor goes where the document has it: at once in the field with the
    /// focus, whose place the next change starts from.
    fn place_field_cursor(&self) {
        let Some(host) = self.host().filter(|_| !self.changing_elsewhere.get()) else {
            return;
        };
        let (field, selection) = {
            let document = self.document.borrow();
            (
                text_field::field_with(host.window(), document.text()),
                document.selection(),
            )
        };
        if let Some(field) = field {
            field.select(host.window(), (selection.start, selection.end));
        }
        self.field_behind.set(false);
        let ui = host.ui();
        ui.set_cursor_moves(ui.get_cursor_moves().wrapping_add(1));
    }

    /// Makes a change that comes once a server answered, to `range` of the text as it is now.
    /// The cursor goes with it when all of `range` is still selected. Otherwise it stays where
    /// the person has moved it meanwhile, or goes to the end of the change when it was in
    /// `range`, and the view stays: the cursor can be out of it until the next key.
    fn change_elsewhere(&self, range: std::ops::Range<usize>, change: impl FnOnce()) {
        let Some(host) = self.host() else {
            return;
        };
        self.take_field_selection();
        let ui = host.ui();
        let caret_y = ui.get_editor_caret_y();
        let (revision, selection) = {
            let document = self.document.borrow();
            (document.revision(), document.selection())
        };
        let (Ok(anchor), Ok(cursor)) = (
            usize::try_from(selection.start),
            usize::try_from(selection.end),
        ) else {
            return;
        };
        self.changing_elsewhere.set(true);
        change();
        self.changing_elsewhere.set(false);
        if (anchor.min(cursor)..anchor.max(cursor)) == range {
            self.place_field_cursor();
            return;
        }
        {
            let mut document = self.document.borrow_mut();
            let place = |offset: usize| match document.follow(revision, offset..offset) {
                crate::rich_compose::Followed::Kept(at)
                | crate::rich_compose::Followed::Bordered(at) => i32::try_from(at.start).ok(),
                crate::rich_compose::Followed::Lost => None,
            };
            if let (Some(anchor), Some(cursor)) = (place(anchor), place(cursor)) {
                document.update_selection(anchor, cursor);
            }
            let selection = document.selection();
            let view = host.view();
            apply_rich_compose_state(&view.ui, &document, selection);
            apply_compose_editor_surface(
                &view,
                &document,
                selection,
                &mut self.editor.borrow_mut(),
            );
        }
        ui.set_view_keeps("".into());
        ui.set_view_stays_at(ui.get_editor_caret_y());
        ui.set_view_shift(ui.get_editor_caret_y() - caret_y);
        ui.set_view_stays(true);
        // Only by the field's handler, which keeps the view: a field scrolls to its cursor when
        // that is set.
        let has_focus =
            text_field::field_with(host.window(), self.document.borrow().text()).is_some();
        self.field_behind.set(has_focus);
        ui.set_cursor_moves(ui.get_cursor_moves().wrapping_add(1));
    }

    /// Makes `change` now, or once the word an input method is still at in the text is done:
    /// a change of the text around it could end it or put it elsewhere.
    fn after_unfinished_word(self: &Rc<Self>, change: impl FnOnce(&Rc<Self>) + 'static) {
        if self.has_unfinished_word() {
            self.waiting_changes.borrow_mut().push(Box::new(change));
        } else {
            change(self);
        }
    }

    fn has_unfinished_word(&self) -> bool {
        self.host().is_some_and(|host| {
            text_field::field_with(host.window(), self.document.borrow().text())
                .is_some_and(|field| field.unfinished)
        })
    }

    /// Makes the changes that waited for a word to be finished.
    fn make_waiting_changes(self: &Rc<Self>) {
        self.making_waiting.set(true);
        for change in self.waiting_changes.take() {
            change(self);
        }
        self.making_waiting.set(false);
    }

    /// A translation or an improvement took the place of the text.
    fn text_replaced(&self) {
        if self.making_waiting.get() {
            self.replaced_late.set(Some(Instant::now()));
        }
    }

    /// Whether the text just became another one, which the person hasn't read.
    fn has_unread_text(&self) -> bool {
        self.replaced_late
            .take()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }

    /// Pastes the HTML on the clipboard over the selection, with the formatting the composer
    /// keeps, or else a picture on it. False when the clipboard holds neither, for the plain
    /// text to go in.
    fn paste_formatted(&self, body: &str, anchor: i32, cursor: i32) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        {
            let mut document = self.document.borrow_mut();
            if document.text() != body {
                document.synchronize(body, anchor, cursor);
            } else {
                document.update_selection(anchor, cursor);
            }
        }
        // Plain text takes what's pasted as text.
        if self.plain_text.get() {
            return false;
        }
        if let Some(html) = crate::reader_clipboard::html()
            && self.paste_html(&host, &html)
        {
            return true;
        }
        // A picture copied on its own, such as a screenshot, goes in as an image.
        let image = crate::reader_clipboard::image_png()
            .and_then(|png| crate::rich_compose::InlineImage::from_file_bytes(png, ""));
        match image {
            Some(image) => {
                self.insert_image(image);
                true
            }
            None => false,
        }
    }

    /// Pastes `html` over the selection, unless it holds no text, or images that would take the
    /// message's images and attachments past what a message carries. A signature keeps a layout
    /// its text's lines can't hold, such as a table with a logo beside the text (#549), and a
    /// message takes the text in its own formatting. Returns whether it went in.
    fn paste_html(&self, host: &HostRef, html: &str) -> bool {
        let layout = if self.signature_target.borrow().is_some() {
            PastedLayout::Keep
        } else {
            PastedLayout::Merge
        };
        // A signature keeps the pictures it links from the web, which go in once they're
        // downloaded.
        #[cfg(feature = "remote-content")]
        if layout == PastedLayout::Keep && self.download_pictures_then(html, Self::paste_kept) {
            return true;
        }
        self.paste_html_now(host, html, layout)
    }

    /// Pastes `html` over the selection of a signature, keeping a layout of its own.
    #[cfg(feature = "remote-content")]
    fn paste_kept(&self, host: &HostRef, html: &str) {
        self.paste_html_now(host, html, PastedLayout::Keep);
    }

    /// Downloads the pictures `html` links from the web for a signature, then puts it in with
    /// `apply` over the selection, wherever that has moved by then (#549). False, doing
    /// nothing, when it links none.
    #[cfg(feature = "remote-content")]
    fn download_pictures_then(&self, html: &str, apply: fn(&Self, &HostRef, &str)) -> bool {
        if crate::compose_paste::linked_pictures(html).is_empty() {
            return false;
        }
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return false;
        };
        let (revision, range) = {
            let document = self.document.borrow();
            let selection = document.selection();
            let start = usize::try_from(selection.start.min(selection.end)).unwrap_or_default();
            let end = usize::try_from(selection.start.max(selection.end)).unwrap_or_default();
            (document.revision(), start..end)
        };
        host.ui().set_notice(
            UiMessage::plain("Downloading the signature's pictures…"),
            false,
        );
        let download =
            crate::signature_pictures::embed(html.to_owned(), crate::remote::load_picture);
        let task = composers.runtime.spawn(download);
        let weak = self.this.clone();
        let abort = task.abort_handle();
        let spawned = slint::spawn_local(async move {
            let Ok(embedded) = task.await else {
                return;
            };
            let Some(session) = weak.upgrade() else {
                return;
            };
            session.after_unfinished_word(move |session| {
                session.pictures_downloaded(revision, range, &embedded, apply);
            });
        });
        if spawned.is_err() {
            abort.abort();
            return false;
        }
        true
    }

    /// Puts HTML whose pictures were downloaded over `range` of the text as it was at
    /// `revision`, with `apply`.
    #[cfg(feature = "remote-content")]
    fn pictures_downloaded(
        &self,
        revision: u64,
        range: std::ops::Range<usize>,
        embedded: &crate::signature_pictures::Embedded,
        apply: fn(&Self, &HostRef, &str),
    ) {
        let Some(host) = self.host() else {
            return;
        };
        let followed = self.document.borrow().follow(revision, range);
        let (crate::rich_compose::Followed::Kept(range)
        | crate::rich_compose::Followed::Bordered(range)) = followed
        else {
            host.ui().set_notice(
                    UiMessage::plain(
                        "The signature changed while its pictures were downloading, so nothing was added.",
                    ),
                    true,
                );
            return;
        };
        self.change_elsewhere(range.clone(), || {
            self.document.borrow_mut().update_selection(
                i32::try_from(range.start).unwrap_or(i32::MAX),
                i32::try_from(range.end).unwrap_or(i32::MAX),
            );
            apply(self, &host, &embedded.html);
        });
        if embedded.missing > 0 {
            host.ui().set_notice(
                UiMessage::detail(
                    "Couldn't download {} pictures for the signature.",
                    embedded.missing,
                ),
                true,
            );
        } else {
            host.ui().set_notice(UiMessage::EMPTY, false);
        }
    }

    /// The HTML of the selected layout block, to edit by hand: its pictures, which the session
    /// keeps until it's saved, as `cid:pictureN` references (#549).
    fn layout_html_to_edit(&self) -> String {
        let document = self.document.borrow();
        let Some(block) = document.selected_layout() else {
            return String::new();
        };
        let (html, pictures) = block.html_to_edit();
        *self.layout_pictures.borrow_mut() = pictures;
        html
    }

    /// Puts what was written by hand for the selected layout block in its place, with its
    /// pictures back in it and those it links from the web downloaded first (#549).
    fn save_layout_html(&self, body: &str, anchor: i32, cursor: i32, html: &str) {
        let Some(host) = self.host() else {
            return;
        };
        {
            let mut document = self.document.borrow_mut();
            if document.text() != body {
                document.synchronize(body, anchor, cursor);
            } else {
                document.update_selection(anchor, cursor);
            }
        }
        let pictures = std::mem::take(&mut *self.layout_pictures.borrow_mut());
        let html = crate::rich_compose::with_pictures_restored(html, &pictures);
        #[cfg(feature = "remote-content")]
        if self.download_pictures_then(&html, Self::replace_layout) {
            return;
        }
        self.replace_layout(&host, &html);
    }

    /// Puts the layout `html` lays out in place of the selected layout block.
    fn replace_layout(&self, host: &HostRef, html: &str) {
        let mut replaced = false;
        self.edit_outside_field(|document| match document.replace_selected_layout(html) {
            Some(selection) => {
                replaced = true;
                selection
            }
            None => document.selection(),
        });
        if !replaced {
            host.ui()
                .set_notice(UiMessage::plain("Nothing in that HTML shows."), true);
        }
    }

    /// Pastes `html` over the selection now, unless it holds no text, or images that would take
    /// the message's images and attachments past what a message carries. Returns whether it
    /// went in.
    fn paste_html_now(&self, host: &HostRef, html: &str, layout: PastedLayout) -> bool {
        if self.is_edited_outside() {
            return false;
        }
        {
            let files = self
                .files
                .borrow()
                .iter()
                .map(|file| file.size)
                .sum::<u64>();
            let mut document = self.document.borrow_mut();
            let carried = |document: &RichComposeDocument| -> u64 {
                files.saturating_add(self.photos.image_bytes(document))
            };
            let before = carried(&document);
            let Some(mut selection) = document.paste_html(html, layout) else {
                return false;
            };
            if carried(&document) > before.max(MAX_COMPOSE_ATTACHMENT_BYTES) {
                if let Some(undone) = document.history("undo") {
                    selection = undone;
                }
                host.ui().set_notice(
                    UiMessage::plain("Images and attachments can take up to 25 MB in all."),
                    true,
                );
            }
            apply_rich_compose(
                &host.view(),
                &document,
                selection,
                &mut self.editor.borrow_mut(),
            );
        }
        self.check_spelling_soon();
        self.refresh_photos();
        true
    }

    /// Fills the Translate dialog (#240) with the service's languages, the one the last message
    /// was translated into chosen, else the language of the message a reply answers.
    fn translate_opened(&self) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let ui = host.ui();
        ui.set_translate_failure("".into());
        ui.set_translate_detail("".into());
        let Some(core) = composers.core().map(|core| core.file_core()) else {
            return;
        };
        let answered = self.intent.borrow().in_reply_to_message_id;
        let task = composers.runtime.spawn(async move {
            let settings = core.translation_settings().await?;
            let targets = core.translation_targets().await?;
            let language = match answered {
                Some(id) => core
                    .translation_offer(id, Default::default())
                    .await
                    .ok()
                    .and_then(|offer| offer.language),
                None => None,
            };
            Ok::<_, flectar_mail_core::error::CoreError>((
                settings.compose_target,
                targets
                    .into_iter()
                    .map(|target| (target.code, target.name))
                    .collect::<Vec<_>>(),
                language,
            ))
        });
        let weak = self.this.clone();
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await;
            let Some(session) = weak.upgrade() else {
                return;
            };
            let Some(host) = session.host() else {
                return;
            };
            let ui = host.ui();
            match result {
                Ok(Ok((last, targets, language))) => {
                    let (names, index) =
                        crate::translation::draft_choices(targets, &last, language.as_deref());
                    ui.set_translate_choices(ModelRc::new(VecModel::from(names)));
                    ui.set_translate_index(index);
                }
                Ok(Err(error)) => {
                    let (kind, detail) = crate::translation::failure(&error);
                    ui.set_translate_failure(kind.into());
                    ui.set_translate_detail(detail.into());
                }
                Err(_) => {}
            }
        })
        .is_err()
        {
            abort.abort();
        }
    }

    /// Translates the selection of `body`, or the whole message when nothing is selected, into
    /// the dialog's choice `index` (#240). The translation takes the place of what was
    /// translated, as one step undo takes back. Text edited while the service works stays as
    /// it is.
    fn translate(&self, index: i32, body: &str, anchor: i32, cursor: i32) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let Some(target) = crate::translation::draft_target(index) else {
            return;
        };
        let Some(core) = composers.core().map(|core| core.file_core()) else {
            return;
        };
        let plain = self.plain_text.get();
        let (revision, range, html, text) = {
            let mut document = self.document.borrow_mut();
            if document.text() != body {
                document.synchronize(body, anchor, cursor);
            } else {
                document.update_selection(anchor, cursor);
            }
            let selection = document.selection();
            let (mut start, mut end) = (
                selection.start.min(selection.end),
                selection.start.max(selection.end),
            );
            if start == end {
                start = 0;
                end = i32::try_from(document.text().len()).unwrap_or(i32::MAX);
                document.update_selection(start, end);
            }
            let Some((html, text)) = document.selection_html() else {
                return;
            };
            let (Ok(start), Ok(end)) = (usize::try_from(start), usize::try_from(end)) else {
                return;
            };
            (document.revision(), start..end, html, text)
        };
        self.end_translation();
        let ui = host.ui();
        ui.set_translating(true);
        ui.set_translate_failure("".into());
        ui.set_translate_detail("".into());
        crate::translation::remember_draft_target(&target);
        self.google_translates
            .set(crate::translation::with_google());
        let html = crate::rich_compose::without_copied_mark(&html).to_owned();
        let task = composers.runtime.spawn(async move {
            if plain {
                core.translate_draft_text(text, target).await
            } else {
                core.translate_draft_html(html, target).await
            }
        });
        let weak = self.this.clone();
        let id = task.id();
        self.translation.replace(Some(task.abort_handle()));
        if slint::spawn_local(async move {
            let result = task.await;
            if let Some(session) = weak.upgrade() {
                session.after_unfinished_word(move |session| {
                    session.translated(id, revision, range, plain, result);
                });
            }
        })
        .is_err()
        {
            self.end_translation();
        }
    }

    /// Remembers what Google wrote, all but the first `before` and the last `after` bytes.
    fn keep_google_translation(&self, ui: &ComposerUi<'_>, before: usize, after: usize) {
        let written = {
            let document = self.document.borrow();
            let text = document.text();
            text.get(before..text.len().saturating_sub(after))
                .map(|written| written.trim().to_owned())
        };
        let Some(written) = written.filter(|written| !written.is_empty()) else {
            return;
        };
        let count = {
            let mut translations = self.google_translations.borrow_mut();
            translations.push(written);
            translations.len()
        };
        ui.set_google_translations(i32::try_from(count).unwrap_or(i32::MAX));
    }

    fn google_translation_stands(&self, body: &str) -> bool {
        self.google_translations
            .borrow()
            .iter()
            .any(|written| body.contains(written.as_str()))
    }

    /// The Translate dialog closed. A result that is already on its way
    /// changes nothing any more.
    fn end_translation(&self) {
        if let Some(task) = self.translation.take() {
            task.abort();
            if let Some(host) = self.host() {
                host.ui().set_translating(false);
            }
        }
    }

    fn translated(
        &self,
        id: tokio::task::Id,
        revision: u64,
        range: std::ops::Range<usize>,
        plain: bool,
        result: Result<Result<String, flectar_mail_core::error::CoreError>, tokio::task::JoinError>,
    ) {
        let Some(host) = self.host() else {
            return;
        };
        let waits = |task: &mut tokio::task::AbortHandle| task.id() == id;
        if self.translation.borrow_mut().take_if(waits).is_none() {
            return;
        }
        let ui = host.ui();
        ui.set_translating(false);
        let translation = match result {
            Ok(Ok(translation)) => translation,
            Ok(Err(error)) => {
                let (kind, detail) = crate::translation::failure(&error);
                ui.set_translate_failure(kind.into());
                ui.set_translate_detail(detail.into());
                return;
            }
            Err(error) => {
                ui.set_translate_failure("service".into());
                ui.set_translate_detail(error.to_string().into());
                return;
            }
        };
        let followed = if self.is_edited_outside() {
            crate::rich_compose::Followed::Lost
        } else {
            self.document.borrow().follow(revision, range)
        };
        let range = match followed {
            crate::rich_compose::Followed::Kept(range)
            | crate::rich_compose::Followed::Bordered(range) => range,
            crate::rich_compose::Followed::Lost => {
                ui.set_translate_failure("changed".into());
                return;
            }
        };
        let (Ok(start), Ok(end)) = (i32::try_from(range.start), i32::try_from(range.end)) else {
            return;
        };
        let mut went_in = true;
        let (before, after) = {
            let document = self.document.borrow();
            (range.start, document.text().len().saturating_sub(range.end))
        };
        self.change_elsewhere(range, || {
            self.document.borrow_mut().update_selection(start, end);
            if plain {
                self.edit(|document| document.insert_text(&translation));
            } else {
                let html = crate::rich_compose::marked_as_copied(&translation);
                went_in = self.paste_html(&host, &html);
            }
        });
        if !went_in {
            ui.set_translate_failure("service".into());
            return;
        }
        ui.set_translate_open(false);
        if self.google_translates.get() {
            self.keep_google_translation(&ui, before, after);
        }
        self.text_replaced();
        if self.making_waiting.get() {
            ui.set_notice(
                UiMessage::detail(
                    "Translated into {}. Check it before you send it. Undo restores your text.",
                    crate::translation::draft_target_name(),
                ),
                false,
            );
        }
    }

    /// Runs Proofread, -1, or the user's prompt `index` on the selection of `body`, or on the
    /// message above its signature when nothing is selected (#241). What the AI server writes
    /// takes the place of the words it changes, as one step undo takes back, and words it keeps
    /// keep their formatting. Text edited while the server works stays as it is.
    fn improve(&self, index: i32, body: &str, anchor: i32, cursor: i32) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let Some(instruction) = crate::ai_features::instruction(index) else {
            return;
        };
        let Some(core) = composers.core().map(|core| core.file_core()) else {
            return;
        };
        let ui = host.ui();
        let (revision, range, text, selected) = {
            let mut document = self.document.borrow_mut();
            if document.text() != body {
                document.synchronize(body, anchor, cursor);
            } else {
                document.update_selection(anchor, cursor);
            }
            let selection = document.selection();
            let (Ok(start), Ok(end)) = (
                usize::try_from(selection.start.min(selection.end)),
                usize::try_from(selection.start.max(selection.end)),
            ) else {
                return;
            };
            let selected = start != end;
            let range = if selected {
                start..end
            } else {
                own_text(document.text(), self.signature.borrow().as_deref())
            };
            // White space around the text stays as it is.
            let text = &document.text()[range.clone()];
            let lead = text.len() - text.trim_start().len();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                ui.set_notice(UiMessage::plain("Write something to improve first."), false);
                return;
            }
            let range = range.start + lead..range.start + lead + trimmed.len();
            (document.revision(), range, trimmed.to_owned(), selected)
        };
        ui.set_improving(true);
        ui.set_notice(UiMessage::plain("Asking the AI server…"), false);
        let task = composers
            .runtime
            .spawn(async move { core.ai_rewrite(text, instruction).await });
        let weak = self.this.clone();
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await;
            if let Some(session) = weak.upgrade() {
                session.after_unfinished_word(move |session| {
                    session.improved(revision, range, selected, result);
                });
            }
        })
        .is_err()
        {
            abort.abort();
            ui.set_improving(false);
            ui.set_notice(UiMessage::EMPTY, false);
        }
    }

    fn improved(
        &self,
        revision: u64,
        range: std::ops::Range<usize>,
        selected: bool,
        result: Result<Result<String, flectar_mail_core::error::CoreError>, tokio::task::JoinError>,
    ) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        ui.set_improving(false);
        let revised = match result {
            Ok(Ok(revised)) if !revised.trim().is_empty() => revised,
            Ok(Ok(_)) => {
                ui.set_notice(
                    UiMessage::plain(
                        "The AI server sent back no text, so the message stays as it is.",
                    ),
                    true,
                );
                return;
            }
            Ok(Err(error)) => {
                ui.set_notice(crate::ai_features::failure_notice(&error), true);
                return;
            }
            Err(error) => {
                ui.set_notice(
                    UiMessage::detail(
                        "The AI server didn't answer as expected. It said: {}",
                        error,
                    ),
                    true,
                );
                return;
            }
        };
        let followed = if self.is_edited_outside() {
            crate::rich_compose::Followed::Lost
        } else {
            self.document.borrow().follow(revision, range)
        };
        let range = match followed {
            crate::rich_compose::Followed::Kept(range)
            | crate::rich_compose::Followed::Bordered(range) => range,
            crate::rich_compose::Followed::Lost => {
                ui.set_notice(
                    UiMessage::plain(
                        "The text changed while the AI server worked, so it stays as it is.",
                    ),
                    true,
                );
                return;
            }
        };
        let mut changed = false;
        self.change_elsewhere(range.clone(), || {
            self.edit(
                |document| match document.revise(range, &revised, selected) {
                    Some(selection) => {
                        changed = true;
                        selection
                    }
                    None => document.selection(),
                },
            );
        });
        if changed {
            self.text_replaced();
        }
        ui.set_notice(
            if changed {
                UiMessage::plain(
                    "Changed by AI. Check it before you send it. Undo restores your text.",
                )
            } else {
                UiMessage::plain("The AI server found nothing to change.")
            },
            false,
        );
    }

    /// Puts the selection on the clipboard as HTML and plain text, so that it pastes back with
    /// its formatting, and for a cut takes it out. False when the plain text is left to copy.
    fn copy_formatted(&self, cut: bool, body: &str, anchor: i32, cursor: i32) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        {
            let mut document = self.document.borrow_mut();
            if document.text() != body {
                document.synchronize(body, anchor, cursor);
            } else {
                document.update_selection(anchor, cursor);
            }
            // Plain text copies as text.
            if self.plain_text.get() {
                return false;
            }
            let Some((html, text)) = document.selection_html() else {
                return false;
            };
            if !crate::reader_clipboard::set_html(&html, &text) {
                return false;
            }
            if !cut {
                return true;
            }
            let selection = document.insert_text("");
            apply_rich_compose(
                &host.view(),
                &document,
                selection,
                &mut self.editor.borrow_mut(),
            );
        }
        self.check_spelling_soon();
        self.refresh_photos();
        true
    }

    fn update_selection(&self, body: &str, anchor: i32, cursor: i32) {
        let Some(host) = self.host() else {
            return;
        };
        self.field_behind.set(false);
        let mut document = self.document.borrow_mut();
        // Slint emits the new caret position before `edited`. The document
        // still has the old text at that point, so wait for the edit callback
        // to update both text and selection together.
        if body != document.text() {
            return;
        }
        let known = document.selection();
        let selection = document.update_selection(anchor, cursor);
        let view = host.view();
        if (selection.start, selection.end) != (known.start, known.end) {
            view.ui.set_view_stays(false);
        }
        apply_rich_compose_state(&view.ui, &document, selection);
        apply_compose_editor_surface(&view, &document, selection, &mut self.editor.borrow_mut());
        crate::input_method::shows_in_field(
            host.window(),
            LazyComposeEditor::drawn_text(&self.editor),
        );
    }

    fn history(&self, direction: &str) {
        if self.is_edited_outside() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        host.ui().set_view_stays(false);
        let edit = {
            let mut document = self.document.borrow_mut();
            let Some(selection) = document.history(direction) else {
                return;
            };
            apply_rich_compose(
                &host.view(),
                &document,
                selection,
                &mut self.editor.borrow_mut(),
            );
            self.edited_quote
                .borrow()
                .as_ref()
                .map(|edited| document.edit_state(edited.mark))
        };
        self.follow_plain_edit(&self.document.borrow());
        self.check_spelling_soon();
        self.refresh_photos();
        // Undoing Edit puts the drawn original back, and redoing it moves the
        // original into the text again.
        let ui = host.ui();
        let shown = self.quote.borrow().is_some() || self.left_out_quote.borrow().is_some();
        match edit {
            Some(EditState::Undone) if !shown => {
                let Some((quote, expanded)) = self
                    .edited_quote
                    .borrow()
                    .as_ref()
                    .map(|edited| (edited.quote.clone(), edited.expanded))
                else {
                    return;
                };
                self.set_quote(&ui, Some(quote));
                ui.set_quote_expanded(expanded);
                self.render_quote(&host);
            }
            Some(EditState::Applied) if shown => self.set_quote(&ui, None),
            Some(EditState::Gone) => *self.edited_quote.borrow_mut() = None,
            _ => {}
        }
    }

    /// Move the caret or selection from the surface's own hit testing or
    /// keyboard navigation.
    fn select_from_surface(
        &self,
        host: &HostRef,
        find: impl FnOnce(
            &mut LazyComposeEditor,
            &RichComposeDocument,
            f32,
            f32,
            ComposeEditorStyle,
            &str,
        ) -> Option<ComposeSelection>,
    ) -> bool {
        let ui = host.ui();
        let width = ui.get_editor_width().max(1.0);
        let scale_factor = host.window().scale_factor();
        let style = compose_editor_style(&ui);
        let preedit_text = ui.get_editor_preedit_text();
        let next = {
            let document = self.document.borrow();
            find(
                &mut self.editor.borrow_mut(),
                &document,
                width,
                scale_factor,
                style,
                preedit_text.as_str(),
            )
        };
        let Some(next) = next else {
            return false;
        };
        let mut document = self.document.borrow_mut();
        let selection = document.update_selection(next.start, next.end);
        let view = host.view();
        view.ui.set_view_stays(false);
        apply_rich_compose_state(&view.ui, &document, selection);
        apply_compose_editor_surface(&view, &document, selection, &mut self.editor.borrow_mut());
        true
    }

    /// A press, move or release in the editor at `x`, `y`, which is at
    /// `window` in the window, by a finger when `touch`.
    fn pointer(&self, x: f32, y: f32, kind: &str, shift: bool, touch: bool, window: (f32, f32)) {
        if matches!(kind, "down" | "cancel") {
            self.editor_pressed();
        }
        let Some(host) = self.host() else {
            return;
        };
        let dragged =
            self.select_from_surface(&host, |editor, document, width, scale, style, preedit| {
                editor.handle_pointer(
                    document,
                    document.selection(),
                    width,
                    scale,
                    style,
                    preedit,
                    x,
                    y,
                    kind,
                    shift,
                    touch,
                )
            });
        self.magnify(&host, kind, touch, dragged, (x, y), window);
        #[cfg(mobile)]
        match kind {
            "down" => crate::input_method::text_pressed(host.window()),
            "up" => crate::input_method::show_keyboard_again(host.window()),
            _ => {}
        }
    }

    /// Shows the system's magnifier while a finger drags the selection, as
    /// text fields do for touch: once the finger has left where it pressed,
    /// at its x on the line it selects, until it lifts. Past the end of that
    /// line it keeps to the last letter. A mouse or touchpad drag gets none.
    fn magnify(
        &self,
        host: &HostRef,
        kind: &str,
        touch: bool,
        dragged: bool,
        (x, y): (f32, f32),
        (window_x, window_y): (f32, f32),
    ) {
        match kind {
            "down" => {
                self.touch_down.set(touch.then_some((x, y)));
                self.dismiss_magnifier();
            }
            "move" if dragged => {
                let Some((down_x, down_y)) = self.touch_down.get() else {
                    return;
                };
                if !self.magnifying.get()
                    && (x - down_x).abs() <= TOUCH_SLOP
                    && (y - down_y).abs() <= TOUCH_SLOP
                {
                    return;
                }
                // The caret is the end the finger drags, so its line is the one
                // the finger selects.
                let Some((left, right)) = self.editor.borrow().line_ends() else {
                    return;
                };
                self.magnifying.set(true);
                let ui = host.ui();
                let line_middle =
                    window_y - y + ui.get_editor_caret_y() + ui.get_editor_caret_height() / 2.0;
                let scale = host.window().scale_factor();
                crate::platform::show_magnifier(
                    (window_x - x + x.clamp(left, right)) * scale,
                    line_middle * scale,
                );
            }
            "up" | "cancel" => {
                self.touch_down.set(None);
                self.dismiss_magnifier();
            }
            _ => {}
        }
    }

    fn dismiss_magnifier(&self) {
        if self.magnifying.replace(false) {
            crate::platform::dismiss_magnifier();
        }
    }

    fn editor_key(&self, key: &str, control: bool, shift: bool, alt: bool, meta: bool) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        if !host.ui().get_editor_preedit_text().is_empty() {
            return false;
        }
        if let Some(backward) = crate::compose_editor::delete_key(key, control, shift, alt, meta) {
            self.edit(|document| document.delete_beside_caret(backward));
            return true;
        }
        self.select_from_surface(&host, |editor, document, width, scale, style, preedit| {
            editor.handle_navigation(
                document,
                document.selection(),
                width,
                scale,
                style,
                preedit,
                key,
                control,
                shift,
                alt,
                meta,
            )
        })
    }

    fn layout_changed(&self) {
        let Some(host) = self.host() else {
            return;
        };
        let view = host.view();
        if !view.ui.get_open() || view.suspended {
            return;
        }
        // The word may be done. Its text still goes into the message as this is called, so the
        // changes that waited for it come right after.
        if !self.waiting_changes.borrow().is_empty() && !self.has_unfinished_word() {
            let session = self.this.clone();
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(session) = session.upgrade()
                    && !session.has_unfinished_word()
                {
                    session.make_waiting_changes();
                }
            });
        }
        let Ok(document) = self.document.try_borrow() else {
            return;
        };
        let Ok(mut editor) = self.editor.try_borrow_mut() else {
            return;
        };
        apply_compose_editor_surface(&view, &document, document.selection(), &mut editor);
        drop((document, editor));
        self.render_quote(&host);
    }

    /// What sending asks first, if anything: whether to send without a
    /// subject, then without the file the message mentions, as the first
    /// keyword it mentions. Only what the user wrote counts.
    fn send_check(
        &self,
        app: &AppWindow,
        subject: &str,
        body: &str,
    ) -> Option<(&'static str, String)> {
        if !self.subject_confirmed.get() && subject.trim().is_empty() {
            return Some(("subject", String::new()));
        }
        let carries_files = !self.files.borrow().is_empty()
            || !self.links.borrow().is_empty()
            || !self.sent_without.borrow().is_empty()
            || self.document.borrow().images().next().is_some();
        if self.attachment_confirmed.get() || carries_files {
            return None;
        }
        let own_subject =
            (subject.trim() != self.opened_subject.borrow().trim()).then_some(subject);
        let text =
            attachment_reminder::own_text(own_subject, body, self.signature.borrow().as_deref());
        let keywords = attachment_reminder::keywords();
        let local = translated(app, &keywords);
        attachment_reminder::mentioned(&text, &[keywords.key(), local.as_str()])
            .map(|keyword| ("attachment", keyword))
    }

    /// Sends the message as `ui` shows it, now or at `send_at`.
    fn send_shown(self: &Rc<Self>, ui: &ComposerUi<'_>, send_at: Option<i64>) {
        self.save_or_send(
            ui.get_account_id(),
            &ui.get_to(),
            &ui.get_cc(),
            &ui.get_bcc(),
            &ui.get_subject(),
            &ui.get_body(),
            true,
            send_at,
        );
    }

    /// Sends on, attaches files, or goes back to the message, as the user
    /// answered what sending asked.
    fn answer_send_check(self: &Rc<Self>, answer: &str) {
        let Some(host) = self.host() else {
            return;
        };
        let Some(question) = self.send_question.take() else {
            return;
        };
        match answer {
            "send" => {
                match question.check {
                    "original" => self.text_confirmed.set(true),
                    "files" => *self.sent_without.borrow_mut() = self.absent_files(),
                    "subject" => self.subject_confirmed.set(true),
                    _ => self.attachment_confirmed.set(true),
                }
                self.go_on_with(&host.ui(), question.send);
            }
            "attach" => {
                self.reset_send_checks();
                self.pick_attachments();
            }
            "retry" => {
                self.reset_send_checks();
                // It asks for them all.
                self.network_came_back.set(false);
                self.retry_originals();
                self.retry_links();
                // The message still goes once the original is here.
                if question.check == "original" {
                    self.wait_longer(&host.ui(), question.send);
                }
            }
            _ => self.reset_send_checks(),
        }
        self.heed_network_back();
    }

    fn reset_send_checks(&self) {
        self.subject_confirmed.set(false);
        self.attachment_confirmed.set(false);
        self.text_confirmed.set(false);
        *self.send_question.borrow_mut() = None;
        self.sent_without.borrow_mut().clear();
    }

    fn pick_attachments(self: &Rc<Self>) {
        let Some(composers) = self.composers() else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        if self.picking.replace(true) {
            return;
        }
        let dialog = documents::DocumentDialog::titled(translated(
            &app,
            &UiMessage::plain("Attach files to this email"),
        ));
        let request = composers
            .documents
            .import_many(MAX_COMPOSE_ATTACHMENT_FILES, dialog);
        let weak = Rc::downgrade(self);
        let picked_in = self.generation.get();
        documents::run_request(&composers.runtime, request, move |imported| {
            let Some(session) = weak.upgrade() else {
                return;
            };
            session.picking.set(false);
            // The message was sent, discarded or replaced while the picker
            // was open; dropping the documents releases their copies.
            if session.generation.get() != picked_in {
                return;
            }
            let Some(host) = session.host() else {
                return;
            };
            let ui = host.ui();
            let documents = match imported {
                Ok(documents) => documents,
                Err(error) => {
                    tracing::warn!(%error, "compose attachment picker failed");
                    ui.set_notice(not_attached_notice(&error), true);
                    return;
                }
            };
            session.attach(
                documents
                    .into_iter()
                    .map(|document| NewAttachment {
                        path: document.path().to_path_buf(),
                        filename: document.name(),
                        import: Some(document),
                    })
                    .collect(),
            );
        });
    }

    /// Attaches `new`, leaving out files already attached, ones that can't be read, and any
    /// that would take the message's images and attachments past what it carries, which go
    /// by link instead when a storage service is connected, and says what went in.
    fn attach(self: &Rc<Self>, new: Vec<NewAttachment>) {
        self.attach_some(new, 0);
    }

    /// As [`Self::attach`], when `unread` more files couldn't be read at all.
    fn attach_some(self: &Rc<Self>, new: Vec<NewAttachment>, unread: usize) {
        if new.is_empty() && unread == 0 {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        if self.signature_target.borrow().is_some() {
            ui.set_notice(
                UiMessage::plain("A signature can hold pictures, but not attachments."),
                true,
            );
            return;
        }
        let mut files = self.files.borrow_mut();
        let mut total_size = files
            .iter()
            .map(|file| file.size)
            .sum::<u64>()
            .saturating_add(self.photos.image_bytes(&self.document.borrow()));
        let mut added = 0usize;
        let mut skipped = unread;
        let mut shrinking = Vec::new();
        let mut by_link = Vec::new();
        let mut linking = None;
        for document in new {
            let path = std::fs::canonicalize(&document.path).unwrap_or(document.path);
            if files.iter().any(|file| file.holds(&path)) || self.photos.waiting_for(&path) {
                skipped += 1;
                continue;
            }
            let Ok(metadata) = std::fs::metadata(&path) else {
                skipped += 1;
                continue;
            };
            let Some(filename) = document.filename.filter(|_| metadata.is_file()) else {
                skipped += 1;
                continue;
            };
            let shrinkable = crate::photo_shrink::can_shrink_file(&path);
            // A file the message can't carry goes by link, where a storage service is
            // connected.
            if !(shrinkable && self.photos.on())
                && total_size.saturating_add(metadata.len()) > MAX_COMPOSE_ATTACHMENT_BYTES
            {
                if *linking.get_or_insert_with(|| self.can_share_by_link()) {
                    by_link.push(NewAttachment {
                        path,
                        filename: Some(filename),
                        import: document.import,
                    });
                } else {
                    skipped += 1;
                }
                continue;
            }
            let file = ComposeFile {
                shrinkable,
                path,
                filename,
                size: metadata.len(),
                _import: document.import.map(Rc::new),
                _held: None,
                original: None,
            };
            // A photo going out shrunk goes in at the size it'll have.
            if file.shrinkable && self.photos.on() {
                shrinking.push(file);
                continue;
            }
            total_size += file.size;
            files.push(file);
            added += 1;
        }
        apply_compose_files(&ui, &files);
        drop(files);
        if !by_link.is_empty() {
            ui.set_notice(
                UiMessage::plain("Files over the 25 MB limit go as links."),
                false,
            );
            self.share_by_link(by_link);
        } else if shrinking.is_empty() || added + skipped > 0 {
            say_attached(&ui, added, skipped);
        }
        self.photos.attach_when_shrunk(shrinking);
        self.refresh_photos();
    }

    /// Copies the files another app shared and attaches them, as picked files are. Sending
    /// waits for them.
    pub(super) fn attach_shared(self: &Rc<Self>, files: Vec<String>) {
        let Some(composers) = self.composers().filter(|_| !files.is_empty()) else {
            return;
        };
        let Some(host) = self.host() else {
            return;
        };
        let count = files.len();
        if count > MAX_COMPOSE_ATTACHMENT_FILES {
            host.ui().set_notice(too_many_files_notice(), true);
            return;
        }
        let copies = composers
            .documents
            .copy_shared(files, MAX_COMPOSE_ATTACHMENT_FILES);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        self.copying_shared.borrow_mut().push(stop);
        // That another message went to Drafts is said again once the files are in.
        let saved_previous = host.ui().notice_is(&mailto_links::saved_previous_notice());
        host.ui().set_notice(attaching_shared_notice(), false);
        let request: documents::DocumentFuture<_> = Box::pin(async move {
            tokio::select! {
                copies = copies => copies,
                _ = stopped => Ok(Vec::new()),
            }
        });
        self.count_own_files(true);
        let weak = Rc::downgrade(self);
        let started_in = self.generation.get();
        documents::run_request(&composers.runtime, request, move |copied| {
            let Some(session) = weak.upgrade() else {
                return;
            };
            // Copies that reach no message are removed as they're dropped.
            if session.generation.get() != started_in {
                return;
            }
            if saved_previous
                && let Some(host) = session.host()
                && host.ui().notice_is(&attaching_shared_notice())
            {
                host.ui()
                    .set_notice(mailto_links::saved_previous_notice(), false);
            }
            session.shared_copied(count, copied);
            session.count_own_files(false);
        });
    }

    /// Attaches the copies of `count` shared files, less those that couldn't be read.
    fn shared_copied(
        self: &Rc<Self>,
        count: usize,
        copied: Result<Vec<documents::ImportedDocument>, String>,
    ) {
        match copied {
            Ok(documents) => {
                let unread = count.saturating_sub(documents.len());
                let new = documents
                    .into_iter()
                    .map(|document| NewAttachment {
                        path: document.path().to_path_buf(),
                        filename: document.name(),
                        import: Some(document),
                    })
                    .collect();
                self.attach_some(new, unread);
            }
            Err(error) => {
                tracing::warn!(%error, "shared files could not be copied");
                if let Some(host) = self.host() {
                    host.ui().set_notice(not_attached_notice(&error), true);
                }
            }
        }
    }

    /// Whether files are still on their way into the message.
    fn is_attaching(&self) -> bool {
        self.attaching.get() > 0
    }

    /// Whether files are on their way that a draft saved now would lose.
    pub(super) fn awaits_own_files(&self) -> bool {
        self.own_files.get() > 0
    }

    /// The storage service the message's files go by link from, as its account says: the
    /// account's own Google Drive or OneDrive, else the Nextcloud or ownCloud server.
    pub(super) fn link_service(&self) -> Option<flectar_mail_core::links::LinkService> {
        let (composers, host) = (self.composers()?, self.host()?);
        let core = composers.core()?;
        let account_id = i64::from(host.ui().get_account_id());
        composers
            .runtime
            .block_on(core.link_service_for_account(account_id))
            .ok()
            .flatten()
    }

    /// Whether the message's files can go by link.
    fn can_share_by_link(&self) -> bool {
        self.link_service().is_some()
    }

    /// Files dragged over the message's window show where they'll go, until they're dropped
    /// or taken away.
    fn files_hovered(&self, hovering: bool) {
        if let Some(host) = self.host() {
            let ui = host.ui();
            ui.set_drop_hint(hovering && !ui.get_sending());
        }
    }

    /// A file dropped on the message. Several come one after another, and go in together.
    fn file_dropped(self: &Rc<Self>, file: documents::ImportedDocument) {
        let mut dropped = self.dropped.borrow_mut();
        dropped.push(file);
        if dropped.len() > 1 {
            return;
        }
        let weak = Rc::downgrade(self);
        Timer::single_shot(Duration::from_millis(30), move || {
            if let Some(session) = weak.upgrade() {
                session.place_dropped_files();
            }
        });
    }

    fn place_dropped_files(self: &Rc<Self>) {
        let files = std::mem::take(&mut *self.dropped.borrow_mut());
        self.after_unfinished_word(move |session| session.place_files(files));
    }

    /// Puts dropped pictures in the text at the caret, as pasting does, and attaches the
    /// other files.
    fn place_files(self: &Rc<Self>, files: Vec<documents::ImportedDocument>) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        ui.set_drop_hint(false);
        if ui.get_sending() {
            return;
        }
        let mut attachments = Vec::new();
        for file in files {
            // Plain text holds no pictures, so they're attached, as they are
            // while an external editor has the text.
            let takes_pictures = !self.plain_text.get() && !self.is_edited_outside();
            let image = (is_image_name(file.path()) && takes_pictures)
                .then(|| read_image_file(file.path(), self.remaining_image_budget()))
                .flatten()
                .and_then(|bytes| crate::rich_compose::InlineImage::from_file_bytes(bytes, ""));
            match image {
                Some(image) => {
                    if !self.insert_image(image) {
                        break;
                    }
                }
                None => attachments.push(NewAttachment {
                    path: file.path().to_path_buf(),
                    filename: file.name(),
                    import: Some(file),
                }),
            }
        }
        self.attach(attachments);
    }

    /// Opens a picker for images to put in the text at the caret.
    fn pick_images(self: &Rc<Self>) {
        if self.plain_text.get() {
            return;
        }
        let Some(composers) = self.composers() else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        if self.picking.replace(true) {
            return;
        }
        let mut dialog = documents::DocumentDialog::titled(translated(
            &app,
            &UiMessage::plain("Insert images in this email"),
        ));
        dialog.filter = Some((
            translated(&app, &UiMessage::plain("Images")).into(),
            &["png", "jpg", "jpeg", "gif", "webp"],
        ));
        let request = composers
            .documents
            .import_many(MAX_COMPOSE_ATTACHMENT_FILES, dialog);
        let weak = Rc::downgrade(self);
        let picked_in = self.generation.get();
        documents::run_request(&composers.runtime, request, move |imported| {
            let Some(session) = weak.upgrade() else {
                return;
            };
            session.picking.set(false);
            if session.generation.get() != picked_in {
                return;
            }
            session.after_unfinished_word(move |session| session.place_images(imported));
        });
    }

    /// Puts the pictures that were picked in the text at the caret, each after the one before.
    fn place_images(self: &Rc<Self>, imported: Result<Vec<documents::ImportedDocument>, String>) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let documents = match imported {
            Ok(documents) => documents,
            Err(error) => {
                tracing::warn!(%error, "compose image picker failed");
                let notice = if error.starts_with(documents::TOO_MANY_FILES) {
                    too_many_files_notice()
                } else {
                    UiMessage::detail("Could not add images: {}", error)
                };
                ui.set_notice(notice, true);
                return;
            }
        };
        if self.is_edited_outside() {
            return self.place_files(documents);
        }
        for document in documents {
            let name = document.name().unwrap_or_default();
            let image = read_image_file(document.path(), self.remaining_image_budget())
                .map(|bytes| crate::rich_compose::InlineImage::from_file_bytes(bytes, ""));
            match image {
                Some(Some(image)) => {
                    if !self.insert_image(image) {
                        break;
                    }
                }
                Some(None) => ui.set_notice(
                    UiMessage::detail("{} isn't a PNG, JPEG, GIF or WebP image.", name),
                    true,
                ),
                None => {
                    ui.set_notice(
                        UiMessage::plain("Images and attachments can take up to 25 MB in all."),
                        true,
                    );
                    break;
                }
            }
        }
    }

    /// How many more bytes of pictures and attachments the message can carry.
    fn remaining_image_budget(&self) -> u64 {
        let files = self
            .files
            .borrow()
            .iter()
            .map(|file| file.size)
            .sum::<u64>();
        MAX_COMPOSE_ATTACHMENT_BYTES
            .saturating_sub(files.saturating_add(self.photos.image_bytes(&self.document.borrow())))
    }

    /// Puts an image in the text at the caret, unless it would take the message's images and
    /// attachments past what a message carries. Returns whether it went in.
    fn insert_image(&self, image: crate::rich_compose::InlineImage) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        if image.data.len() as u64 > self.remaining_image_budget() {
            host.ui().set_notice(
                UiMessage::plain("Images and attachments can take up to 25 MB in all."),
                true,
            );
            return false;
        }
        self.edit_outside_field(|document| document.insert_image(image));
        true
    }

    fn remove_attachment(&self, index: i32) {
        let Some(host) = self.host() else {
            return;
        };
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let mut files = self.files.borrow_mut();
        if index < files.len() {
            files.remove(index);
            let ui = host.ui();
            apply_compose_files(&ui, &files);
            ui.set_notice(UiMessage::plain("Attachment removed."), false);
            drop(files);
            self.refresh_photos();
        }
    }

    /// Count a download of a forward's files starting or finishing: sending waits while any
    /// is on its way.
    fn count_attaching(&self, started: bool) {
        let count = if started {
            self.attaching.get().saturating_add(1)
        } else {
            self.attaching.get().saturating_sub(1)
        };
        self.attaching.set(count);
        if let Some(host) = self.host() {
            host.ui().set_attaching_files(count > 0);
        }
    }

    /// As [`Self::count_attaching`], for files that a draft saved now would lose.
    fn count_own_files(&self, started: bool) {
        self.count_attaching(started);
        let count = if started {
            self.own_files.get().saturating_add(1)
        } else {
            self.own_files.get().saturating_sub(1)
        };
        self.own_files.set(count);
        // A link that came meanwhile can save the message and open now.
        if count == 0
            && let Some(app) = self
                .composers()
                .and_then(|composers| composers.app.upgrade())
        {
            mailto_links::open_pending_soon(&app);
        }
    }

    fn select_contact(&self, index: i32, current_recipients: SharedString) -> SharedString {
        let Some(host) = self.host() else {
            return current_recipients;
        };
        let Ok(index) = usize::try_from(index) else {
            return current_recipients;
        };
        let Some(contact) = self.contacts.borrow().get(index).cloned() else {
            return current_recipients;
        };
        let recipients = complete_compose_recipient(current_recipients.as_str(), &contact);
        self.clear_contacts(&host.ui());
        recipients.into()
    }

    /// The plain-text and HTML parts the message saves as, from `body`, the editor's text:
    /// as it goes out when `send`, or else as a draft.
    fn saved_parts(&self, body: &str, send: bool) -> (String, Option<String>) {
        // Files sent by link go in a block after what's written, above the signature. A draft
        // keeps the block in its HTML only, with each link's details, to reopen as the files.
        let links = self.link_blocks(!send);
        let mut document = self.document.borrow_mut();
        if document.text() != body {
            document.synchronize(body, body.len() as i32, body.len() as i32);
        }
        let quote = self.quote.borrow();
        let foreign = self.foreign_draft.borrow();
        written_parts(
            &document,
            &Around {
                html: None,
                kept: foreign
                    .as_ref()
                    // Photos that go out shrunk aren't in it.
                    .filter(|_| {
                        document
                            .images()
                            .all(|image| self.photos.shrunk(image).is_none())
                    })
                    .and_then(|foreign| foreign.html_if_unchanged(&document, quote.as_ref())),
                quote: quote.as_ref(),
                links: links.as_ref(),
                signature: self.signature.borrow().as_deref(),
                rich: if send {
                    !self.plain_text.get()
                } else {
                    !self.saved_as_plain_text()
                },
                send,
            },
            // Photos go out shrunk when the message's photos do.
            |image| self.photos.shrunk(image),
        )
    }

    /// The files attached to the message with their names and sizes, those that wait to be
    /// shrunk too.
    fn attached_files(&self) -> Vec<(PathBuf, String, u64)> {
        let waiting = self.photos.waiting_files();
        self.files
            .borrow()
            .iter()
            .map(|file| (file.path.clone(), file.filename.clone(), file.size))
            .chain(waiting)
            .collect()
    }

    fn draft_attachments(&self) -> Vec<DraftAttachmentIn> {
        self.attached_files()
            .into_iter()
            .map(|(path, filename, _)| DraftAttachmentIn {
                file_path: path.to_string_lossy().into_owned(),
                filename,
                mime_type: None,
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn save(
        self: &Rc<Self>,
        account_id: i32,
        to: &str,
        cc: &str,
        bcc: &str,
        subject: &str,
        body: &str,
        send: bool,
    ) {
        self.save_or_send(account_id, to, cc, bcc, subject, body, send, None);
    }

    /// Saves the message, or with `send` sends it: now, or at `send_at`.
    #[allow(clippy::too_many_arguments)]
    fn save_or_send(
        self: &Rc<Self>,
        account_id: i32,
        to: &str,
        cc: &str,
        bcc: &str,
        subject: &str,
        body: &str,
        send: bool,
        send_at: Option<i64>,
    ) {
        // A picture that waited for a word goes along.
        let waited = !self.waiting_changes.borrow().is_empty();
        self.make_waiting_changes();
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        let ui = host.ui();
        let preferences = host.preferences();
        if self.send_action.get().is_some() || ui.get_sending() {
            return;
        }
        // A translation or an improvement that waited shows first. Its notice says what
        // happened, and the message goes once it is sent again.
        if send && self.has_unread_text() {
            return;
        }
        let with_waited = waited.then(|| ui.get_body());
        let body = with_waited.as_deref().unwrap_or(body);
        if send && !preferences.get_composer_preferences_ready() {
            return;
        }
        // Photos going out shrunk are sent once they are, and a forward once its files are here.
        if send && self.files_are_coming() {
            return;
        }
        let mut send_at = send_at;
        if send {
            // The time picked for a message that goes to others than it said stays.
            let held = self.held_time.take();
            if let Some(at) = held.filter(|_| send_at.is_none()) {
                if at <= chrono::Local::now().timestamp_millis() {
                    self.ask_time_saying(TimeFor::Send, "past");
                    return;
                }
                send_at = Some(at);
            }
            if self.waits_to_send(&ui, send_at) {
                return;
            }
        }
        // Files that couldn't go up by link, or be fetched from the forwarded message, stay
        // behind only once the user says so.
        if send {
            let absent = self.absent_files();
            if !absent.is_empty() && *self.sent_without.borrow() != absent {
                let retry = self.files_may_come() || self.can_retry_links();
                ui.set_send_check("files".into());
                ui.set_send_check_files(send_check_files(&absent, retry));
                ui.set_send_check_open(true);
                *self.send_question.borrow_mut() = Some(SendQuestion {
                    check: "files",
                    send: AskedSend::of(&ui, send_at),
                });
                return;
            }
        }
        // A message from a template says which placeholders it still has, and goes as it is
        // when sent again.
        if send && self.templated.get() {
            let left = placeholders::placeholders_in(&format!("{subject}\n{body}"));
            if !left.is_empty() && *self.placeholder_warning.borrow() != left {
                ui.set_notice(
                    UiMessage::detail("Fill in {} or send again.", left.join(", ")),
                    true,
                );
                *self.placeholder_warning.borrow_mut() = left;
                return;
            }
        }
        let account_id = if send {
            account_id
        } else {
            composers.draft_account(account_id)
        };
        if account_id <= 0 {
            ui.set_notice(
                UiMessage::plain("Choose the account this message should be sent from."),
                true,
            );
            return;
        }
        // A message without a subject, or that mentions a file it doesn't
        // carry, goes once the user says so (#236).
        if send && let Some((check, keyword)) = self.send_check(&app, subject, body) {
            ui.set_send_check(check.into());
            ui.set_send_check_keyword(keyword.into());
            ui.set_send_check_open(true);
            *self.send_question.borrow_mut() = Some(SendQuestion {
                check,
                send: AskedSend::of(&ui, send_at),
            });
            return;
        }
        let Some(core) = composers.core() else {
            let message = UiMessage::plain("Connect an account before saving or sending mail.");
            ui.set_notice(message.clone(), true);
            app.set_sync_status(message);
            return;
        };
        // What is being written of it goes first, so that the save takes it over.
        self.settle_kept();
        // A draft of another app in which nothing changed stays as it is on its server.
        // Outside Drafts it is saved, which moves it there.
        let servers = self.servers_draft.get();
        let foreign = servers || self.foreign_draft.borrow().is_some();
        let as_opened = foreign && self.is_as_opened(&host) == Some(true);
        let draft_id = self.intent.borrow().draft_id;
        let in_drafts = |draft_id: &i64| {
            composers
                .runtime
                .block_on(core.file_core().is_in_drafts(*draft_id))
                .inspect_err(|error| tracing::warn!(%error, "whether a draft is in Drafts"))
                .unwrap_or_default()
        };
        if let Some(draft_id) = draft_id.filter(|_| as_opened && !send).filter(in_drafts) {
            self.dispose();
            app.set_sync_status(UiMessage::detail("Draft saved locally (#{}).", draft_id));
            mailto_links::open_pending_soon(&app);
            return;
        }
        let as_opened = as_opened && servers;
        if send && !as_opened {
            // What is saved from now on is a text of its own.
            self.servers_draft.set(false);
        }
        if send {
            self.go_without_text();
        }
        let kept = self.kept_key();
        let kept = kept.as_deref();
        let attachments = self.draft_attachments();
        let (body, body_html) = self.saved_parts(body, send);
        let body = body.as_str();
        let intent = self.intent.borrow().clone();
        let sender_email = preferences.get_composer_sender_email();
        // A draft can do without: the account's default sender is taken.
        if send && sender_email.is_empty() {
            ui.set_notice(
                UiMessage::plain("Choose a verified sender identity for this message."),
                true,
            );
            return;
        }
        let message = ComposeMessage {
            draft_id: intent.draft_id,
            account_id: i64::from(account_id),
            sender_email: Some(sender_email.as_str()).filter(|email| !email.is_empty()),
            to,
            cc,
            bcc,
            subject,
            body,
            body_html: body_html.as_deref(),
            attachments: &attachments,
            mode: intent.mode.as_str(),
            in_reply_to_message_id: intent.in_reply_to_message_id,
            in_reply_to_header: intent.in_reply_to_header.as_deref(),
            request_read_receipt: ui.get_request_receipt(),
            importance: Importance::from_i64(i64::from(ui.get_importance())),
        };
        let remind_at = self.remind_at.get();
        // Discarding the message once its sending is undone gives this back.
        let mut before = send.then(|| self.draft_before(&core)).flatten();
        if let Some(send_at) = send_at {
            match composers
                .runtime
                .block_on(core.schedule_new_message(message, send_at, remind_at, kept, as_opened))
            {
                Ok(queued) => {
                    self.kept_as_draft();
                    composers.keep_cursor(self, queued.draft_id);
                    self.dispose();
                    crate::undo::sends_changed();
                    app.set_sync_status(UiMessage::detail(
                        "Scheduled to send {}",
                        mail_view_model::upcoming_time(send_at, &chrono::Local::now()),
                    ));
                    let _ =
                        refresh_from_source(&app, &composers.state, &composers.runtime, true, &[]);
                    mailto_links::open_pending_soon(&app);
                }
                Err(NotQueued { error, draft_id }) => {
                    if let Some(draft_id) = draft_id {
                        self.not_queued(&core, draft_id, before);
                    }
                    let message = error.not_queued(|error| {
                        UiMessage::detail("Could not schedule the message: {}", error)
                    });
                    ui.set_notice(message.clone(), true);
                    app.set_sync_status(message);
                }
            }
            return;
        }
        if send {
            let answered = self.to_archive();
            let archive = answered.as_ref().map(answered::Answered::archive);
            let queued = composers
                .runtime
                .block_on(core.send_new_message(message, remind_at, kept, as_opened, archive))
                .and_then(|queued| {
                    let held = crate::undo::holds(&queued);
                    // Without an undo delay the message leaves now, and the
                    // composer waits for it below.
                    if !held {
                        composers
                            .runtime
                            .block_on(core.send_now(queued.action_id))
                            .map_err(|error| NotQueued {
                                error: NotSent::Failed(error),
                                draft_id: Some(queued.draft_id),
                            })?;
                    }
                    Ok((queued, held))
                });
            let mut own = None;
            if let Ok((queued, _)) = &queued {
                own = self.own_save(queued.draft_id, before.take());
                self.kept_as_draft();
                if let Some(answered) = self.answered.borrow().clone() {
                    composers
                        .answered
                        .borrow_mut()
                        .insert(queued.draft_id, answered);
                }
            }
            match queued {
                // With one, the composer closes at once, and a notice in the
                // main window can take the message back until it leaves.
                Ok((queued, true)) => {
                    // The files of the draft as it was stay until Undo holds them.
                    let _files = core.file_core().hold_draft_files(queued.draft_id);
                    composers.keep_cursor(self, queued.draft_id);
                    self.dispose();
                    let archived = answered.and_then(|answered| {
                        composers.archived_at_once(&answered, queued.draft_id, queued.action_id)
                    });
                    crate::undo::sending(&app, queued, own, archived);
                    mailto_links::open_pending_soon(&app);
                }
                Ok((queued, false)) => {
                    // Keep the exact saved draft attached to this composer so
                    // a failed submission can be edited and retried in place.
                    self.intent.borrow_mut().draft_id = Some(queued.draft_id);
                    *self.draft_hold.borrow_mut() =
                        Some(core.file_core().hold_draft(queued.draft_id));
                    self.send_action.set(Some(queued.action_id));
                    crate::undo::sends_changed();
                    ui.set_sending(true);
                    ui.set_notice(UiMessage::plain("Sending message…"), false);
                    app.set_sync_status(UiMessage::plain("Sending message…"));

                    let monitor = core.clone();
                    let updates = composers.send_updates.clone();
                    let action_id = queued.action_id;
                    composers.runtime.spawn(async move {
                        let result = monitor.wait_for_send(action_id).await;
                        let _ = updates.send(ComposeSendUpdate { action_id, result }).await;
                    });
                }
                Err(NotQueued { error, draft_id }) => {
                    if let Some(draft_id) = draft_id {
                        self.not_queued(&core, draft_id, before);
                    }
                    let message =
                        error.not_queued(|error| UiMessage::detail("Compose failed: {}", error));
                    ui.set_notice(message.clone(), true);
                    app.set_sync_status(message);
                }
            }
            return;
        }

        match composers
            .runtime
            .block_on(core.save_new_draft(message, self.missing_files(), kept))
        {
            Ok(draft_id) => {
                self.kept_as_draft();
                self.dispose();
                app.set_sync_status(UiMessage::detail("Draft saved locally (#{}).", draft_id));
                let _ = refresh_from_source(&app, &composers.state, &composers.runtime, true, &[]);
                mailto_links::open_pending_soon(&app);
            }
            Err(error) => {
                let message = UiMessage::detail("Compose failed: {}", error);
                ui.set_notice(message.clone(), true);
                app.set_sync_status(message);
            }
        }
    }

    fn refresh_templates(&self) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let ui = host.ui();
        let Some(core) = composers.core() else {
            ui.set_notice(
                UiMessage::plain("Connect an account before managing email templates."),
                true,
            );
            return;
        };
        match composers.runtime.block_on(core.list_email_templates()) {
            Ok(templates) => {
                *composers.templates.borrow_mut() = templates;
                composers.apply_templates();
                ui.set_notice(UiMessage::EMPTY, false);
            }
            Err(error) => {
                ui.set_notice(
                    UiMessage::detail("Could not load email templates: {}", error),
                    true,
                );
            }
        }
    }

    fn save_template(
        &self,
        id: i32,
        name: &str,
        shortcut: &str,
        subject: &str,
        body: &str,
    ) -> bool {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return false;
        };
        let ui = host.ui();
        match composers.save_template(id, name, shortcut, subject, body) {
            Ok(()) => {
                ui.set_notice(UiMessage::plain("Email template saved."), false);
                true
            }
            Err(reason) => {
                ui.set_notice(reason, true);
                false
            }
        }
    }

    fn delete_template(&self, id: i32) -> bool {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return false;
        };
        let ui = host.ui();
        let Some(core) = composers.core() else {
            ui.set_notice(
                UiMessage::plain("Connect an account before managing email templates."),
                true,
            );
            return false;
        };
        match composers
            .runtime
            .block_on(core.delete_email_template(i64::from(id)))
        {
            Ok(()) => {
                composers
                    .templates
                    .borrow_mut()
                    .retain(|template| template.id != i64::from(id));
                composers.apply_templates();
                ui.set_notice(UiMessage::plain("Email template deleted."), false);
                true
            }
            Err(error) => {
                ui.set_notice(
                    UiMessage::detail("Could not delete email template: {}", error),
                    true,
                );
                false
            }
        }
    }

    fn use_template(&self, id: i32) -> bool {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return false;
        };
        let ui = host.ui();
        let Some(template) = composers
            .templates
            .borrow()
            .iter()
            .find(|template| template.id == i64::from(id))
            .cloned()
        else {
            ui.set_notice(
                UiMessage::plain("Email template is no longer available."),
                true,
            );
            return false;
        };

        // Its placeholders take the message's first recipient, its sender and today's date,
        // and those it can't fill stay for the writer.
        let values = self.placeholder_values(&composers, &host);
        let mut left = Vec::new();
        if ui.get_subject().trim().is_empty()
            && let Some(subject) = template.subject.as_deref()
            && !subject.trim().is_empty()
        {
            let subject = placeholders::fill(subject, &values);
            left = placeholders::placeholders_in(&subject);
            ui.set_subject(subject.into());
        }
        let body = placeholders::fill(&template.body_text, &values);
        for placeholder in placeholders::placeholders_in(&body) {
            if !left.contains(&placeholder) {
                left.push(placeholder);
            }
        }
        self.edit_outside_field(|document| document.insert_text(&body));
        self.templated.set(true);
        let inserted = if left.is_empty() {
            UiMessage::plain("Email template inserted.")
        } else {
            UiMessage::detail("Fill in {} before sending.", left.join(", "))
        };

        let usage = composers.core().map(|core| {
            composers
                .runtime
                .block_on(core.use_email_template(template.id))
        });
        match usage {
            Some(Ok(())) => {
                if let Some(used) = composers
                    .templates
                    .borrow_mut()
                    .iter_mut()
                    .find(|item| item.id == template.id)
                {
                    used.usage_count = used.usage_count.saturating_add(1);
                }
                composers.sort_templates();
                composers.apply_templates();
                ui.set_notice(inserted, false);
            }
            Some(Err(error)) => ui.set_notice(
                UiMessage::detail(
                    "Email template inserted, but its usage could not be saved: {}",
                    error,
                ),
                true,
            ),
            None => ui.set_notice(inserted, false),
        }
        true
    }

    /// What a template's placeholders take from this message: its first recipient, by the
    /// name the message shows or else its contact's, its sender, and today's date.
    fn placeholder_values(
        &self,
        composers: &Composers,
        host: &HostRef,
    ) -> placeholders::PlaceholderValues {
        let ui = host.ui();
        let core = composers.core();
        let account_id = i64::from(ui.get_account_id());
        let to = ui.get_to();
        let recipient = crate::recipient_field::recipient_entries(&to)
            .find_map(|item| crate::recipient_field::parse_address(item).ok())
            .map_or_else(placeholders::Person::default, |address| {
                let name = address.name.clone().or_else(|| {
                    let contacts = composers
                        .runtime
                        .block_on(core.as_ref()?.list_contacts(
                            address.email.clone(),
                            (account_id > 0).then_some(account_id),
                            6,
                        ))
                        .ok()?;
                    contacts
                        .into_iter()
                        .find(|contact| contact.email.eq_ignore_ascii_case(&address.email))
                        .and_then(|contact| contact.name)
                });
                placeholders::Person::new(name.as_deref(), Some(&address.email))
            });
        let sender_email = host.preferences().get_composer_sender_email().to_string();
        let sender_name = core
            .as_ref()
            .and_then(|core| {
                composers
                    .runtime
                    .block_on(
                        core.account_preferences_core()
                            .list_sender_identities(account_id),
                    )
                    .ok()
            })
            .and_then(|identities| {
                identities
                    .into_iter()
                    .find(|identity| identity.email.eq_ignore_ascii_case(&sender_email))
                    .and_then(|identity| identity.display_name)
            })
            .or_else(|| {
                composers
                    .state
                    .borrow()
                    .connected_accounts
                    .iter()
                    .find(|account| account.email.eq_ignore_ascii_case(&sender_email))
                    .and_then(|account| account.display_name.clone())
            });
        placeholders::PlaceholderValues {
            recipient,
            sender: placeholders::Person::new(sender_name.as_deref(), Some(&sender_email)),
            date: crate::date_format::current().date(
                crate::date_format::DateStyle::Medium,
                chrono::Local::now().date_naive(),
            ),
        }
    }

    fn reset_preferences(&self) {
        self.preferences_generation
            .set(self.preferences_generation.get().wrapping_add(1));
        *self.signature.borrow_mut() = None;
        self.signature_search.set(SignatureSearch::Due);
        self.signatures.borrow_mut().clear();
        self.copies.borrow_mut().clear();
        *self.added_copies.borrow_mut() = automatic_copies::Added::default();
        self.sender_chosen.set(false);
        self.answers_below.set(None);
        let Some(host) = self.host() else {
            return;
        };
        let preferences = host.preferences();
        preferences.set_composer_signature_names(ModelRc::default());
        preferences.set_composer_signature_index(0);
        preferences.set_composer_sender_identities(ModelRc::default());
        preferences.set_composer_sender_names(ModelRc::default());
        preferences.set_composer_sender_index(0);
        preferences.set_composer_sender_email("".into());
        preferences.set_composer_sender_picker_open(false);
        preferences.set_composer_security("".into());
        self.preferences_loading.set(false);
        preferences.set_composer_preferences_ready(false);
    }

    /// The message is sent from `account_id` now. The next new message
    /// starts from it too, as the last account mail was written from.
    fn account_chosen(self: &Rc<Self>, account_id: i32) {
        if let Some(app) = self
            .composers()
            .and_then(|composers| composers.app.upgrade())
        {
            account_controller::remember_compose_account(&app, account_id);
        }
        // Files go by link from the account's own storage, where it has one on.
        if let Some(host) = self.host() {
            host.ui().set_link_sharing(self.can_share_by_link());
        }
        self.load_preferences(account_id);
    }

    /// Load the sending account's identities and signatures, then choose
    /// the sender and insert the default signature.
    fn load_preferences(self: &Rc<Self>, account_id: i32) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let preferences = host.preferences();
        self.preferences_loading.set(false);
        self.answers_below.set(None);
        preferences.set_composer_preferences_ready(false);
        preferences.set_composer_signature_names(ModelRc::default());
        preferences.set_composer_sender_identities(ModelRc::default());
        preferences.set_composer_sender_names(ModelRc::default());
        preferences.set_composer_security("".into());
        let Some(core) = composers
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core)
        else {
            return;
        };
        self.preferences_generation
            .set(self.preferences_generation.get().wrapping_add(1));
        let expected = self.preferences_generation.get();
        self.preferences_loading.set(true);
        let task = composers.runtime.spawn(async move {
            account_mail_preferences::cached_preferences(&core, i64::from(account_id)).await
        });
        let abort = task.abort_handle();
        let weak = Rc::downgrade(self);
        if slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            let Some(session) = weak.upgrade() else {
                return;
            };
            if session.preferences_generation.get() != expected {
                return;
            }
            session.preferences_loading.set(false);
            session.apply_preferences(account_id, result);
            session.open_waiting_external_editor();
            session.take_reply_step();
            if session.is_under_message() {
                crate::quick_reply::replies_changed();
            }
        })
        .is_err()
        {
            self.preferences_loading.set(false);
            abort.abort();
        }
    }

    fn apply_preferences(
        &self,
        account_id: i32,
        result: Result<(Settings, Vec<AccountConfig>, Vec<SenderIdentity>), String>,
    ) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        if ui.get_account_id() != account_id {
            return;
        }
        let preferences = host.preferences();
        let (settings, configs, identities) = match result {
            Ok(loaded) => loaded,
            Err(error) => {
                ui.set_notice(
                    UiMessage::detail("Could not load account preferences: {}", error),
                    true,
                );
                return;
            }
        };
        let Some(config) = configs
            .iter()
            .find(|config| config.id == i64::from(account_id))
        else {
            return;
        };
        // How the message starts, before its signature goes in to match.
        self.choose_starting_format(&config.settings);
        // A draft, and a message edited as new, keep their own request.
        if !matches!(ui.get_mode().as_str(), "draft" | "edit_as_new") {
            ui.set_request_receipt(config.settings.request_read_receipts);
        }
        let requested = preferences.get_composer_sender_email().to_string();
        let identities = account_mail_preferences::selectable_identities(identities, &requested);
        *self.copies.borrow_mut() = identities
            .iter()
            .map(|identity| {
                (
                    identity.email.trim().to_lowercase(),
                    config.settings.copies_for(identity),
                )
            })
            .collect();
        let sender_choices = identities
            .iter()
            .map(|identity| SenderIdentityChoice {
                email: identity.email.clone().into(),
                label: account_mail_preferences::identity_label(identity).into(),
            })
            .collect::<Vec<_>>();
        preferences.set_composer_sender_names(ModelRc::new(VecModel::from(
            sender_choices
                .iter()
                .map(|identity| identity.label.clone())
                .collect::<Vec<_>>(),
        )));
        preferences.set_composer_sender_identities(ModelRc::new(VecModel::from(sender_choices)));
        let sender_index = account_mail_preferences::sender_index(
            &identities,
            &requested,
            config.settings.default_sender_email.as_deref(),
        );
        preferences.set_composer_preferences_ready(true);
        preferences.invoke_composer_sender(i32::try_from(sender_index).unwrap_or(0));
        let signatures = account_mail_preferences::choices(&settings, i64::from(account_id));
        let mut names = vec![SharedString::from("No signature")];
        names.extend(signatures.iter().map(|s| SharedString::from(&s.name)));
        preferences.set_composer_signature_names(ModelRc::new(VecModel::from(names)));
        *self.signatures.borrow_mut() = signatures.clone();
        self.signature_separator
            .set(config.settings.signature_separator);
        preferences.set_composer_security(
            account_mail_preferences::security_state(&config.settings.security).into(),
        );
        self.answers_below
            .set(Some(config.settings.reply_below_quote));
        // A new reply gets its original below, with its signature.
        if ui.get_mode() == "draft" {
            self.place_late_quote();
        } else if !self.lacks_text() {
            self.quote_unplaced.set(false);
        }
        // A draft, and a message edited as new, have whatever signature they had. Only one
        // that is known gives way to that of another account.
        let written = matches!(ui.get_mode().as_str(), "draft" | "edit_as_new");
        if written && self.keeps_opened_signature() {
            return;
        }
        // A cleared composer starts a fresh insertion lifecycle.
        if ui.get_body().is_empty() {
            *self.signature.borrow_mut() = None;
        }
        let defaults = settings
            .signature_defaults
            .get(&account_id.to_string())
            .cloned()
            .unwrap_or_default();
        let answers = if written {
            let intent = self.intent.borrow();
            intent.in_reply_to_message_id.is_some() || intent.in_reply_to_header.is_some()
        } else {
            ui.get_mode() != "new"
        };
        let id = if !answers {
            defaults.new_id
        } else {
            defaults.reply_id
        };
        let index = signatures
            .iter()
            .position(|s| Some(&s.id) == id.as_ref())
            .map_or(0, |i| i as i32 + 1);
        // A reply from an account that answers below the original has it in the text first,
        // for the signature to go in under the reply, where it ends the message.
        let below_quote = config.settings.reply_below_quote
            && matches!(ui.get_mode().as_str(), "reply" | "reply_all")
            && !self.lacks_text()
            && self.start_below_quote();
        preferences.invoke_composer_signature(index);
        if below_quote {
            // The original and the signature are how the reply starts, not edits to undo.
            self.document.borrow_mut().forget_history();
        }
    }

    fn choose_sender(&self, index: i32) {
        if self.is_edited_outside() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let preferences = host.preferences();
        let Some(identity) = usize::try_from(index)
            .ok()
            .and_then(|index| preferences.get_composer_sender_identities().row_data(index))
        else {
            return;
        };
        preferences.set_composer_sender_index(index);
        preferences.set_composer_sender_email(identity.email.clone());
        self.apply_copies(&identity.email);
        if let Some(session) = self.this.upgrade() {
            session.message_changed();
        }
    }

    /// List the sender addresses matching `query` in the From picker, for an
    /// account with more than a list shows (#252).
    fn search_senders(&self, query: &str) {
        let Some(host) = self.host() else {
            return;
        };
        let preferences = host.preferences();
        let choices = preferences
            .get_composer_sender_identities()
            .iter()
            .map(|choice| (choice.label.to_string(), choice.email.to_string()))
            .collect::<Vec<_>>();
        let (rows, total) = sender_picker::rows(&choices, query);
        preferences.set_composer_sender_matches(ModelRc::new(VecModel::from(rows)));
        preferences.set_composer_sender_match_count(i32::try_from(total).unwrap_or(i32::MAX));
    }

    /// Give the message the copies mail from `sender` starts with, in place
    /// of the ones this composer added for the sender before (#252). A draft
    /// keeps the copies it was saved with, and a signature has none.
    fn apply_copies(&self, sender: &str) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let mode = ui.get_mode();
        if mode == "signature" {
            return;
        }
        let copies = self
            .copies
            .borrow()
            .get(&sender.trim().to_lowercase())
            .cloned()
            .unwrap_or_default();
        let (to, cc, bcc) = (ui.get_to(), ui.get_cc(), ui.get_bcc());
        let first = !self.sender_chosen.replace(true);
        if first && mode == "draft" {
            *self.added_copies.borrow_mut() = automatic_copies::adopt(&cc, &bcc, &copies);
            self.opened_with_sender(sender);
            return;
        }
        if first && mode == "edit_as_new" {
            self.opened_with_sender(sender);
            self.opened_with_copies(&copies);
        }
        let (new_cc, new_bcc, added) =
            automatic_copies::apply(&to, &cc, &bcc, &self.added_copies.borrow(), &copies);
        if new_cc != cc.as_str() {
            ui.set_cc(new_cc.into());
        }
        if new_bcc != bcc.as_str() {
            ui.set_bcc(new_bcc.into());
        }
        *self.added_copies.borrow_mut() = added;
    }

    /// Starts writing `signature`, or a new one, for `account_id`: its name where a message
    /// has its subject, and its text in the editor in the formatting it was saved with.
    fn start_signature(
        self: &Rc<Self>,
        account_id: i64,
        signature: Option<Signature>,
        return_to_settings: bool,
    ) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let name = signature
            .as_ref()
            .map(|signature| signature.name.clone())
            .unwrap_or_default();
        *self.signature_target.borrow_mut() = Some(SignatureTarget {
            account_id,
            id: signature
                .as_ref()
                .map(|signature| signature.id.clone())
                .unwrap_or_default(),
            return_to_settings,
        });
        ui.set_account_id(i32::try_from(account_id).unwrap_or_default());
        ui.set_subject(name.as_str().into());
        ui.set_signature_saved_name(name.into());
        {
            let mut document = self.document.borrow_mut();
            // Plain text names no font, so a signature takes each message's own.
            document.set_base_style(
                crate::rich_compose::FontFamily::Default,
                crate::rich_compose::TextSize::Normal,
            );
            match &signature {
                Some(signature) => {
                    document.load_signature_html(&signature.html);
                }
                None => {
                    document.load("", 0, 0);
                    document.mark_saved();
                }
            }
        }
        // A signature keeps its formatting, for formatted messages to show.
        self.start_format(false);
        self.show("signature", None);
        #[cfg(desktop)]
        self.show_window();
    }

    /// Saves the signature being written to Settings, and closes it once saved.
    fn save_signature(self: &Rc<Self>) {
        let Some(target) = self.signature_target.borrow().clone() else {
            return;
        };
        let (Some(host), Some(composers)) = (self.host(), self.composers()) else {
            return;
        };
        let ui = host.ui();
        if ui.get_sending() {
            return;
        }
        let name = ui.get_subject().trim().to_owned();
        if name.is_empty() {
            ui.set_notice(UiMessage::plain("Give the signature a name."), true);
            return;
        }
        let html = {
            let body = ui.get_body();
            let mut document = self.document.borrow_mut();
            if document.text() != body.as_str() {
                let end = i32::try_from(body.len()).unwrap_or(i32::MAX);
                document.synchronize(&body, end, end);
            }
            document.body_html().unwrap_or_default()
        };
        let Some(core) = composers
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core)
        else {
            return;
        };
        let signature = Signature {
            id: target.id,
            account_id: target.account_id,
            name,
            html,
        };
        // Saving holds the composer, as sending does, so it saves once.
        ui.set_sending(true);
        let task = composers.runtime.spawn(async move {
            let saved = core
                .save_signature(signature)
                .await
                .map_err(|error| error.to_string())?;
            let settings = core
                .get_settings()
                .await
                .map_err(|error| error.to_string())?;
            Ok::<_, String>((saved, settings))
        });
        let session = self.reference();
        let spawned = slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            let Some(session) = session.upgrade() else {
                return;
            };
            match result {
                Ok((saved, settings)) => session.signature_saved(&saved, &settings),
                Err(error) => {
                    if let Some(host) = session.host() {
                        let ui = host.ui();
                        ui.set_sending(false);
                        ui.set_notice(
                            UiMessage::detail("Could not save the signature: {}", error),
                            true,
                        );
                    }
                }
            }
        });
        if let Err(error) = spawned {
            ui.set_sending(false);
            ui.set_notice(
                UiMessage::detail("Could not save the signature: {}", error),
                true,
            );
        }
    }

    /// The signature was saved: Settings shows it, and its composer closes.
    fn signature_saved(self: &Rc<Self>, saved: &Signature, settings: &Settings) {
        if let Some(host) = self.host() {
            host.ui().set_sending(false);
        }
        if let Some(app) = self
            .composers()
            .and_then(|composers| composers.app.upgrade())
        {
            account_mail_preferences::signature_saved(&app, saved, settings);
        }
        self.close();
    }

    /// Only replace the exact unedited block this composer inserted. User
    /// edits are never discarded when switching identity or signature.
    fn choose_signature(&self, index: i32) {
        if self.is_edited_outside() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let preferences = host.preferences();
        let is_edited = || {
            ui.set_notice(
                UiMessage::plain(
                    "Your edited signature was preserved. Choose No signature to keep it as message text before inserting another.",
                ),
                true,
            );
        };
        if self.has_edited_signature(index) {
            is_edited();
            return;
        }
        let current = self.document.borrow().text().to_owned();
        let old = self.signature.borrow().clone();
        let body =
            match account_mail_preferences::remove_managed_signature(&current, old.as_deref()) {
                Ok(body) => body,
                Err(()) if index == 0 => {
                    *self.signature.borrow_mut() = None;
                    preferences.set_composer_signature_index(0);
                    return;
                }
                Err(()) => {
                    is_edited();
                    return;
                }
            };
        let signature = usize::try_from(index - 1)
            .ok()
            .and_then(|i| self.signatures.borrow().get(i).cloned());
        // The new signature takes the old one's place, in its formatting and with its
        // pictures, or goes above the quotation.
        let at = flectar_mail_core::signatures::insertion_point(&body);
        let place = old
            .as_deref()
            .and_then(|old| account_mail_preferences::managed_signature(&current, old))
            .unwrap_or(at);
        // The line goes in where the signature ends the message. Above an original, mail
        // apps would take the original for part of the signature, and leave it out when
        // they quote this message.
        let separator = self.signature_separator.get() && !self.original_follows(&body[place..]);
        let mut inserted = None;
        self.edit_outside_field(|document| {
            let (selection, block) = document.replace_signature(
                old.as_deref(),
                at,
                signature.as_ref().map(|signature| signature.html.as_str()),
                self.plain_text.get(),
                separator,
            );
            inserted = block;
            selection
        });
        *self.signature.borrow_mut() = inserted;
        preferences.set_composer_signature_index(index);
    }

    /// Whether an original comes after a signature that `rest` follows: the one a reply or
    /// forward carries below the message, even while it is left out, or a quotation in `rest`.
    fn original_follows(&self, rest: &str) -> bool {
        self.quote.borrow().is_some()
            || self.left_out_quote.borrow().is_some()
            || flectar_mail_core::signatures::insertion_point(rest) < rest.len()
    }
}

/// The signature a composer writes: its account, its id, empty for a new one, and whether
/// Settings comes back when it closes, as on phones, where the composer took its place.
#[derive(Clone, Debug)]
struct SignatureTarget {
    account_id: i64,
    id: String,
    return_to_settings: bool,
}

/// What goes around a message's own text.
struct Around<'a> {
    /// Writes the HTML in place of the document, whose text it has.
    html: Option<&'a RichComposeDocument>,
    /// The HTML of a draft another app wrote, in which nothing changed. It goes out as it is.
    kept: Option<&'a str>,
    quote: Option<&'a ComposeQuote>,
    /// The block of files sent by link, in HTML and in plain text.
    links: Option<&'a (String, String)>,
    signature: Option<&'a str>,
    /// The message has formatting.
    rich: bool,
    /// It goes out, rather than into a draft.
    send: bool,
}

/// The plain-text and HTML parts of a message whose text is `document`'s. A picture `file`
/// gives another file for is written with that one.
fn written_parts(
    document: &RichComposeDocument,
    around: &Around<'_>,
    file: impl Fn(&crate::rich_compose::InlineImage) -> Option<std::sync::Arc<[u8]>>,
) -> (String, Option<String>) {
    let block_at = |text: &str| link_block::block_offset(text, around.signature);
    let html_block = around
        .links
        .filter(|_| around.rich)
        .map(|(html, _)| (block_at(document.text()), html.as_str()));
    // Blank lines at the end give way to the one above the quote, in
    // both parts, so a reopened draft finds where the quote starts.
    let purpose = if around.send {
        crate::rich_compose::HtmlPurpose::Outgoing
    } else {
        crate::rich_compose::HtmlPurpose::Editable
    };
    let body_html = around
        .html
        .unwrap_or(document)
        .body_html_with(purpose, around.quote.is_some(), html_block, file)
        .or_else(|| html_block.map(|(_, html)| html.to_owned()));
    // Mail read as plain text has each link's address and each image's name in
    // its place. So does a draft's, as servers, other mail apps and saved files
    // show it, and its HTML reopens as what was written (load_html). A
    // plain-text draft has no HTML to reopen from, and keeps its text as the
    // editor writes it.
    let body = match around.links {
        Some((_, block)) if around.send => {
            let (above, below) = document.plain_text_around(block_at(document.text()));
            link_block::with_block_text(&above, block, &below)
        }
        Some((_, block)) if !around.rich => {
            let (above, below) = document.text().split_at(block_at(document.text()));
            link_block::with_block_text(above, block, below)
        }
        _ if around.send || around.rich => document.plain_text(),
        _ => document.text().to_owned(),
    };
    // The original goes below what the user wrote, in both parts.
    let (body, body_html) = match around.quote {
        Some(quote) => {
            let (text, html) = quote.below(&body, body_html);
            (text, Some(html))
        }
        None => (body, body_html),
    };
    let body_html = match around.kept.filter(|_| around.links.is_none()) {
        Some(kept) => Some(kept.to_owned()),
        None => body_html,
    };
    // A plain-text message goes out, and saves, without HTML.
    let body_html = body_html.filter(|_| around.rich);
    // Recipients reading plain text see quote blocks as quotes, and so does a
    // draft's plain text. A plain-text draft keeps them as the editor writes
    // them, to reopen as blocks.
    let body = if around.send || around.rich {
        crate::rich_compose::with_plain_text_quotes(&body)
    } else {
        body
    };
    (body, body_html)
}

/// A file to attach: where it is, the name it goes out with, and the copy that keeps it
/// readable, when the host made one.
struct NewAttachment {
    path: PathBuf,
    filename: Option<String>,
    import: Option<documents::ImportedDocument>,
}

/// Reads the picture at `path` into memory only when it is a regular file whose size, and
/// the bytes actually read, fit in the message's remaining `max_bytes`. A pipe or a device
/// does not make the app wait.
fn read_image_file(path: &std::path::Path, max_bytes: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut limited = file.take(max_bytes.saturating_add(1));
    limited.read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max_bytes).then_some(bytes)
}

/// What a message says while the files another app shared are copied.
fn attaching_shared_notice() -> UiMessage {
    UiMessage::plain("Attaching what you shared…")
}

/// Why no file went in.
fn not_attached_notice(error: &str) -> UiMessage {
    if error.starts_with(documents::TOO_MANY_FILES) {
        too_many_files_notice()
    } else {
        UiMessage::detail("Could not add attachments: {}", error)
    }
}

/// What a message says about more files at once than it takes.
fn too_many_files_notice() -> UiMessage {
    UiMessage::detail(
        "Add at most {} files at a time.",
        MAX_COMPOSE_ATTACHMENT_FILES,
    )
}

/// Says what adding files did. That another message went to Drafts stays when
/// all of them went in, which the message shows by itself.
fn say_attached(ui: &ComposerUi<'_>, added: usize, skipped: usize) {
    if skipped == 0 && ui.notice_is(&mailto_links::saved_previous_notice()) {
        return;
    }
    let (notice, error) = attachments_notice(added, skipped);
    ui.set_notice(notice, error);
}

/// What adding files did, and whether that's an error: none of them went in.
fn attachments_notice(added: usize, skipped: usize) -> (UiMessage, bool) {
    if skipped == 0 {
        let notice = if added == 1 {
            UiMessage::plain("Added 1 attachment.")
        } else {
            UiMessage::detail("Added {} attachments.", added)
        };
        return (notice, false);
    }
    (
        UiMessage::arguments(
            "Attachments added: {}. Skipped: {} (duplicate, unreadable, or over the 25 MB total limit).",
            added,
            skipped,
        ),
        added == 0,
    )
}

/// Whether a file's name says it's a picture the text can show.
fn is_image_name(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["png", "jpg", "jpeg", "gif", "webp"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter, WindowEvent};

    thread_local! {
        /// What a paste finds on the clipboard.
        pub(super) static CLIPBOARD: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// A native window for every component, as the desktop backend gives.
    #[derive(Default)]
    struct Windows(Option<std::sync::mpsc::Sender<Event>>);
    impl Platform for Windows {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }

        fn clipboard_text(&self, _: slint::platform::Clipboard) -> Option<String> {
            CLIPBOARD.with_borrow(Clone::clone)
        }

        fn cursor_flash_cycle(&self) -> Duration {
            Duration::from_millis(1200)
        }

        fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
            Some(Box::new(Events(self.0.clone()?)))
        }
    }

    pub(super) type Event = Box<dyn FnOnce() + Send>;
    struct Events(std::sync::mpsc::Sender<Event>);
    impl slint::platform::EventLoopProxy for Events {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            Ok(())
        }
        fn invoke_from_event_loop(&self, event: Event) -> Result<(), slint::EventLoopError> {
            let sent = self.0.send(event);
            sent.map_err(|_| slint::EventLoopError::EventLoopTerminated)
        }
    }

    pub(super) struct Setup {
        pub(super) app: AppWindow,
        pub(super) composers: Rc<Composers>,
        pub(super) _runtime: tokio::runtime::Runtime,
        pub(super) _dir: tempfile::TempDir,
    }

    pub(super) fn setup() -> Setup {
        setup_on(current_thread())
    }

    pub(super) fn current_thread() -> tokio::runtime::Runtime {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        runtime.unwrap()
    }

    pub(super) fn setup_on(runtime: tokio::runtime::Runtime) -> Setup {
        let documents = documents::default_provider();
        setup_with(Windows::default(), documents, runtime)
    }

    /// [`setup`] with an event loop, which nobody runs: what is asked for stays on its way.
    pub(super) fn setup_that_waits() -> (Setup, std::sync::mpsc::Receiver<Event>) {
        let (events, received) = std::sync::mpsc::channel();
        let documents = documents::default_provider();
        let setup = setup_with(Windows(Some(events)), documents, current_thread());
        (setup, received)
    }

    pub(super) fn setup_with(
        platform: impl Platform + 'static,
        documents: Arc<dyn documents::DocumentProvider>,
        runtime: tokio::runtime::Runtime,
    ) -> Setup {
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let app = AppWindow::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        );
        state.connected_accounts = vec![Account {
            id: 1,
            email: "me@example.test".into(),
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
        }];
        let state = Rc::new(RefCell::new(state));
        app.set_compose_account_id(1);
        let composers = install(
            &app,
            &state,
            runtime.handle(),
            documents,
            dir.path().to_path_buf(),
            true,
        );

        Setup {
            app,
            composers,
            _runtime: runtime,
            _dir: dir,
        }
    }

    /// The name shows in the taskbar, which others see on a shared screen.
    #[test]
    fn a_window_hidden_from_screen_sharing_is_not_named_by_its_subject() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.set_compose_in_window(true);
        let sharing = app.global::<ScreenSharing>();
        let name = |number: usize| {
            let host = composers.sessions.borrow()[number].host().unwrap();
            let HostRef::Window(window) = host else {
                panic!("the message is in the main window");
            };
            window.global::<ComposerUi>().set_subject("Plans".into());
            window.get_name()
        };
        app.invoke_open_compose("first@example.com".into());
        assert_eq!(name(0), "Plans");
        sharing.set_hidden(true);
        appearance_changed(&app);
        assert_eq!(name(0), "Flectar Mail");
        app.invoke_open_compose("second@example.com".into());
        assert_eq!(name(1), "Flectar Mail");
        sharing.set_hidden(false);
        appearance_changed(&app);
        assert_eq!([name(0), name(1)], ["Plans", "Plans"]);
    }

    /// With "Write in a new window" on, each new message and each draft
    /// opens in a window of its own, shown at once, and the main window's
    /// composer stays closed. Turned off, messages are written there again.
    #[test]
    fn messages_open_in_windows_of_their_own_when_settings_say_so() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let main = app.global::<ComposerUi>();
        app.set_compose_in_window(true);

        app.invoke_open_compose("first@example.com".into());
        app.invoke_open_compose("second@example.com".into());
        composers.show_draft(
            &app,
            SaveDraftArgs {
                draft_id: Some(7),
                account_id: 1,
                from: None,
                to: vec![Address {
                    name: None,
                    email: "third@example.com".into(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Saved".into(),
                body_text: "Started earlier.".into(),
                body_html: None,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: Vec::new(),
                request_read_receipt: false,
                importance: Default::default(),
            },
        );
        assert!(!main.get_open());
        assert_eq!(open_windows(), 3);
        let sessions = composers.sessions.borrow().clone();
        let recipients = [
            "first@example.com",
            "second@example.com",
            "third@example.com",
        ];
        assert_eq!(sessions.len(), recipients.len());
        for (session, to) in sessions.iter().zip(recipients) {
            let host = session.host().unwrap();
            assert!(matches!(host, HostRef::Window(_)));
            assert!(host.window().is_visible());
            assert!(host.ui().get_open());
            assert_eq!(host.ui().get_to(), to);
        }
        let draft = composers.holding_draft(7).unwrap().host().unwrap();
        assert_eq!(draft.ui().get_subject(), "Saved");

        app.set_compose_in_window(false);
        app.invoke_open_compose("fourth@example.com".into());
        assert!(main.get_open());
        assert_eq!(main.get_to(), "fourth@example.com");
        assert_eq!(open_windows(), 3);
    }

    /// A message taken back with Undo, or one that couldn't be sent, stays in Drafts as it was
    /// sent, its plain-text part as recipients read it. It reopens as it was written, with its
    /// formatting and links rather than that plain text.
    #[test]
    fn a_message_kept_as_it_was_sent_reopens_as_it_was_written() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let text = "See the plan.";
        let mut written = crate::rich_compose::RichComposeDocument::default();
        written.load(text, 0, 0);
        let plan = text.find("plan").unwrap() as i32;
        written.set_link("https://example.org/plan", text, plan, plan + 4);
        written.format("bold", text, 0, 3);
        let sent = crate::rich_compose::with_plain_text_quotes(&written.plain_text());
        assert_eq!(sent, "See the plan <https://example.org/plan>.");
        composers.show_draft(
            &app,
            SaveDraftArgs {
                draft_id: Some(7),
                account_id: 1,
                from: None,
                to: vec![Address {
                    name: None,
                    email: "ana@example.test".into(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Plan".into(),
                body_text: sent,
                body_html: written.body_html(),
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: Vec::new(),
                request_read_receipt: false,
                importance: Default::default(),
            },
        );
        let session = composers.holding_draft(7).unwrap();
        let document = session.document.borrow();
        assert_eq!(document.text(), text);
        assert_eq!(document.body_html(), written.body_html());
    }

    /// The Translate dialog closed, by its Cancel, with the message or as the message moved to a
    /// window: the work ends, and a translation that comes all the same changes nothing. One
    /// for text that changed meanwhile doesn't go over it either.
    #[test]
    fn a_translation_nobody_waits_for_changes_nothing() {
        type Work = tokio::task::JoinHandle<Result<String, flectar_mail_core::error::CoreError>>;
        let setup = setup();
        setup.app.invoke_open_compose("ana@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let text = "Hallo Ana";
        session.edit(|document| document.load(text, 0, 0));
        let main = setup.app.global::<ComposerUi>();
        let translate = || -> (Work, u64) {
            let task: Work = setup._runtime.spawn(std::future::pending());
            session.translation.replace(Some(task.abort_handle()));
            main.set_translate_open(true);
            main.set_translating(true);
            (task, session.document.borrow().revision())
        };
        let comes = |task: &Work, revision| {
            session.translated(task.id(), revision, 0..9, true, Ok(Ok("Hello Ana".into())));
        };
        let ends = |task: Work| {
            // It never ends by itself.
            let ended = setup
                ._runtime
                .block_on(async { tokio::time::timeout(Duration::from_secs(10), task).await });
            assert!(ended.unwrap().unwrap_err().is_cancelled());
        };

        let (task, revision) = translate();
        main.invoke_translate_cancelled();
        assert!(!main.get_translating());
        comes(&task, revision);
        assert_eq!(main.get_body(), text);
        assert_eq!(main.get_translate_failure(), "");
        ends(task);

        // The one asked for next isn't mistaken for it.
        let (old, revision) = translate();
        let (task, _) = translate();
        comes(&old, revision);
        assert!(main.get_translating());
        assert_eq!(main.get_body(), text);

        session.edit(|document| document.replace_word(0..5, "Liebe"));
        comes(&task, revision);
        assert_eq!(main.get_translate_failure(), "changed");
        assert!(main.get_translate_open());
        assert_eq!(main.get_body(), "Liebe Ana");

        let (task, revision) = translate();
        comes(&task, revision);
        assert!(!main.get_translate_open());
        assert_eq!(main.get_body(), "Hello Ana");

        let (task, _) = translate();
        main.invoke_pop_out();
        ends(task);
        let window = session.host().unwrap();
        assert!(matches!(window, HostRef::Window(_)));
        let (task, _) = translate();
        session.dispose();
        ends(task);
    }

    /// Google's badge stands under the text for as long as what Google wrote is in it as it came:
    /// through words before it, undo and redo and a window of its own, and not in the next message.
    #[test]
    fn google_s_badge_stays_while_its_translation_does() {
        let setup = setup();
        setup.app.invoke_open_compose("ana@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let shown = || {
            let host = session.host().unwrap();
            let ui = host.ui();
            ui.get_google_translations() > 0 && ui.invoke_google_translation_stands(ui.get_body())
        };
        let translate = |range, by_google, text: &str| {
            let task: tokio::task::JoinHandle<Result<String, flectar_mail_core::error::CoreError>> =
                setup._runtime.spawn(std::future::pending());
            session.translation.replace(Some(task.abort_handle()));
            session.google_translates.set(by_google);
            let revision = session.document.borrow().revision();
            session.translated(task.id(), revision, range, true, Ok(Ok(text.into())));
        };
        session.edit(|document| document.load("Hallo Ana", 0, 0));

        translate(0..9, false, "Hello Ana");
        assert!(!shown());
        session.edit(|document| document.load("Liebe Ana\nBis bald", 0, 0));
        translate(10..18, true, "See you soon");
        assert_eq!(session.document.borrow().text(), "Liebe Ana\nSee you soon");
        assert!(shown());

        session.edit(|document| document.replace_word(0..5, "Dear"));
        assert!(shown());
        session.edit(|document| document.replace_word(17..21, "later"));
        assert_eq!(session.document.borrow().text(), "Dear Ana\nSee you later");
        assert!(!shown());
        session.edit(|document| document.history("undo").unwrap());
        assert!(shown());

        setup.app.global::<ComposerUi>().invoke_pop_out();
        assert!(matches!(session.host().unwrap(), HostRef::Window(_)));
        assert!(shown());

        session.clear_fields(&session.host().unwrap());
        assert!(!shown());
    }

    #[test]
    fn paragraph_controls_preserve_selection_across_windows_and_respect_plain_text_and_ime() {
        let setup = setup();
        setup.app.invoke_open_compose("ana@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let main = setup.app.global::<ComposerUi>();
        let text = "Ada 👩🏽‍💻\nمَوعد";
        let end = text.find('\n').unwrap() as i32;
        main.invoke_edit_body(text.into(), end, 0, "".into());
        main.invoke_format("direction:rtl".into(), text.into(), end, 0);
        assert_eq!(main.get_active_direction(), "rtl");
        assert_eq!(main.get_active_align(), "auto");
        assert!(main.get_auto_align_right());
        main.invoke_format("align:left".into(), text.into(), end, 0);
        main.invoke_pop_out();
        let window = session.host().unwrap();
        let ui = window.ui();
        assert_eq!(ui.get_active_direction(), "rtl");
        assert_eq!(ui.get_active_align(), "left");
        assert_eq!((ui.get_selection_start(), ui.get_selection_end()), (end, 0));
        ui.invoke_update_selection(text.into(), end + 1, end + 1);
        assert_eq!(ui.get_active_direction(), "auto");
        assert!(ui.get_auto_align_right());
        ui.invoke_update_selection(text.into(), end, end);
        let backspace = || {
            ui.invoke_editor_key_event(
                slint::platform::Key::Backspace.into(),
                false,
                false,
                false,
                false,
            )
        };
        ui.set_editor_preedit_text("ش".into());
        assert!(!backspace());
        assert_eq!(ui.get_body(), text);
        ui.set_editor_preedit_text("".into());
        assert!(backspace());
        assert_eq!(ui.get_body(), "Ada \nمَوعد");
        assert_eq!((ui.get_selection_start(), ui.get_selection_end()), (4, 4));
        ui.invoke_history("undo".into());
        assert_eq!(ui.get_body(), text);
        assert_eq!(ui.get_active_direction(), "rtl");
        ui.invoke_plain_text_chosen(true);
        ui.invoke_format("direction:ltr".into(), text.into(), end, end);
        assert_eq!(ui.get_active_direction(), "auto");
        assert_eq!(ui.get_active_align(), "auto");
        assert_eq!(session.saved_parts(text, true), (text.to_owned(), None));
        ui.invoke_history("undo".into());
        assert!(!ui.get_plain_text());
        assert_eq!(ui.get_active_direction(), "rtl");
        assert_eq!(ui.get_active_align(), "left");
    }

    #[test]
    fn saved_parts_keep_auto_in_drafts_resolve_it_for_mime_and_leave_plain_mail_plain() {
        use crate::rich_compose::ParagraphDirection;
        use flectar_mail_core::mime::{OutgoingMessage, build_message, parse_message};

        let setup = setup();
        setup.app.invoke_open_compose("ana@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let text = "می\u{200c}روم\nשלום 👩\u{200d}💻\nAda موعد";
        let second = text.find("שלום").unwrap() as i32;
        let third = text.find("Ada").unwrap() as i32;
        session.edit(|document| {
            document.load(text, 0, 0);
            document.format("direction:ltr", text, second, second);
            document.format("direction:rtl", text, third, third)
        });
        let (draft, html) = session.saved_parts(text, false);
        assert_eq!(draft, text);
        let html = html.unwrap();
        assert!(html.contains(r#"<div dir="auto">"#));
        let mut reopened = RichComposeDocument::default();
        reopened.load_html(&html, &draft).unwrap();
        assert_eq!(
            reopened.paragraph_style(0).direction,
            ParagraphDirection::Auto
        );
        assert_eq!(
            reopened.paragraph_style(second as usize).direction,
            ParagraphDirection::Ltr
        );
        assert_eq!(
            reopened.paragraph_style(third as usize).direction,
            ParagraphDirection::Rtl
        );

        let (plain, rich) = session.saved_parts(text, true);
        assert_eq!(plain, text);
        let rich = rich.unwrap();
        assert_eq!(rich, html.replace(r#"dir="auto""#, r#"dir="rtl""#));
        let address = |email: &str| Address {
            name: None,
            email: email.to_owned(),
        };
        let (_, raw) = build_message(&OutgoingMessage {
            from: address("me@example.test"),
            reply_to: None,
            to: &[address("ana@example.test")],
            cc: &[],
            bcc: &[],
            subject: "Paragraph direction",
            body_text: &plain,
            body_html: Some(&rich),
            in_reply_to: None,
            references: &[],
            message_id: None,
            message_id_domain: "example.test",
            attachments: vec![],
            receipt_to: &[],
            importance: Default::default(),
        })
        .unwrap();
        let decoded = parse_message(&raw).unwrap();
        assert_eq!(
            decoded
                .text
                .unwrap()
                .replace("\r\n", "\n")
                .trim_end_matches('\n'),
            text
        );
        assert!(decoded.html.unwrap().contains(&rich));

        session.set_plain_text(true);
        for send in [false, true] {
            let (body, html) = session.saved_parts(text, send);
            assert_eq!(body, text);
            assert!(html.is_none());
            let mut plain = RichComposeDocument::default();
            plain.load(&body, 0, 0);
            assert_eq!(
                plain.paragraph_style(third as usize).direction,
                ParagraphDirection::Auto
            );
        }
    }

    /// A draft's plain text reads as mail does, as servers, other mail apps and saved files
    /// show it: no placeholder where a picture is, each link's address written out and quote
    /// blocks as plain-text quotes. The draft still reopens as it was written.
    #[test]
    fn a_draft_saves_its_plain_text_as_mail_reads_it_and_reopens_as_written() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("ana@example.test".into());
        let session = composers.in_app().unwrap();
        let text = "See the plan.\n│ Can we ship Friday?";
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(4, 4)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let written = {
            let mut document = session.document.borrow_mut();
            document.load(text, 0, 0);
            let plan = text.find("plan").unwrap() as i32;
            document.set_link("https://example.org/plan", text, plan, plan + 4);
            let end = "See the plan.".len() as i32;
            document.update_selection(end, end);
            document.insert_image(
                crate::rich_compose::InlineImage::from_file_bytes(png, "Chart").unwrap(),
            );
            document.text().to_owned()
        };
        let written_html = session.document.borrow().body_html();
        let (saved_text, saved_html) = session.saved_parts(&written, false);
        assert_eq!(
            saved_text,
            "See the plan <https://example.org/plan>.[image: Chart]\n> Can we ship Friday?"
        );
        assert_eq!(saved_html, written_html);
        session.dispose();

        composers.show_draft(
            &app,
            SaveDraftArgs {
                draft_id: Some(9),
                account_id: 1,
                from: None,
                to: vec![Address {
                    name: None,
                    email: "ana@example.test".into(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Plan".into(),
                body_text: saved_text,
                body_html: saved_html,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: Vec::new(),
                request_read_receipt: false,
                importance: Default::default(),
            },
        );
        let reopened = composers.holding_draft(9).unwrap();
        let document = reopened.document.borrow();
        assert_eq!(document.text(), written);
        assert_eq!(document.body_html(), written_html);
    }

    /// Files shared by link go in a block after what's written and above the signature, in
    /// both parts of a sent message (#751). A draft keeps the block in its HTML alone and
    /// reopens with the text as written and the files as links. A plain-text draft keeps the
    /// block in its text.
    #[test]
    fn files_shared_by_link_go_above_the_signature() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("ana@example.test".into());
        let session = composers.in_app().unwrap();
        *session.signatures.borrow_mut() = vec![signature("<div>Alex</div>")];
        session.load_text("Hi");
        session.choose_signature(1);
        let written = session.document.borrow().text().to_owned();
        assert_eq!(written, "Hi\n\n-- \nAlex");
        let link = flectar_mail_core::links::SharedLink {
            service_id: 1,
            url: "https://cloud.example.com/s/plan".into(),
            name: "plan.pdf".into(),
            size: 2048,
            expires_on: None,
            password: None,
            share_id: "7".into(),
            folder: "Mail attachments".into(),
        };
        let words = link_block::BlockWords {
            header: "1 files shared by link".into(),
            password: "password protected".into(),
        };
        let kept = link_block::block_html(&[&link], &words, str::to_owned, true);
        assert_eq!(session.restore_links(&kept), "");
        let (block_html, block_text) = session.link_blocks(false).unwrap();
        let block_text = block_text.trim_end();

        let (sent_text, sent_html) = session.saved_parts(&written, true);
        assert_eq!(sent_text, format!("Hi\n\n{block_text}\n\n-- \nAlex"));
        // A reply quoting the message leaves out the signature and keeps the links.
        assert_eq!(
            crate::compose_quote::without_signature(&sent_text),
            format!("Hi\n\n{block_text}")
        );
        let sent_html = sent_html.unwrap();
        let written_html = session.document.borrow().body_html().unwrap();
        assert_eq!(sent_html.replacen(&block_html, "", 1), written_html);
        let (files, line) = (
            sent_html.find(&block_html).unwrap(),
            sent_html.find("--&nbsp;").unwrap(),
        );
        assert!(files < line, "{sent_html}");

        let (draft_text, draft_html) = session.saved_parts(&written, false);
        assert_eq!(draft_text, written);
        let draft_html = draft_html.unwrap();
        let (rest, links) = link_block::take_block(&draft_html);
        assert_eq!((rest, links.len()), (written_html, 1));
        session.dispose();

        composers.show_draft(
            &app,
            SaveDraftArgs {
                draft_id: Some(9),
                account_id: 1,
                from: None,
                to: vec![Address {
                    name: None,
                    email: "ana@example.test".into(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Plan".into(),
                body_text: draft_text,
                body_html: Some(draft_html),
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: Vec::new(),
                request_read_receipt: false,
                importance: Default::default(),
            },
        );
        let reopened = composers.holding_draft(9).unwrap();
        assert_eq!(reopened.document.borrow().text(), written);
        let names = reopened
            .links
            .borrow()
            .iter()
            .map(|file| file.name.clone())
            .collect::<Vec<_>>();
        assert_eq!(names, ["plan.pdf"]);
        reopened.plain_text.set(true);
        assert_eq!(reopened.saved_parts(&written, false), (sent_text, None));
    }

    #[test]
    fn message_windows_follow_the_text_size_motion_and_blinking() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.set_interface_text_size(20.0);
        app.global::<MotionSettings>().set_preference("on".into());
        app.set_compose_in_window(true);
        app.invoke_open_compose("first@example.com".into());
        let session = composers.sessions.borrow()[0].clone();
        let Some(HostRef::Window(window)) = session.host() else {
            panic!("the message has no window of its own");
        };
        assert_eq!(window.get_interface_text_size(), 20.0);
        let motion = window.global::<MotionSettings>();
        assert!(motion.get_reduced());
        assert_eq!(motion.invoke_cursor_blink_time(), 600);

        // What changes in the main window reaches the open window.
        app.set_interface_text_size(24.0);
        app.global::<MotionSettings>().set_preference("off".into());
        appearance_changed(&app);
        assert_eq!(window.get_interface_text_size(), 24.0);
        assert!(!window.global::<MotionSettings>().get_reduced());
    }

    pub(super) fn plain_draft(id: i64, body_text: &str, body_html: Option<&str>) -> SaveDraftArgs {
        SaveDraftArgs {
            draft_id: Some(id),
            account_id: 1,
            from: None,
            to: vec![Address {
                name: None,
                email: "ben@example.test".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Notes".into(),
            body_text: body_text.into(),
            body_html: body_html.map(str::to_owned),
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        }
    }

    /// What `session` saves or sends, by way of the arguments the core gets.
    pub(super) fn saved(session: &ComposeSession, send: bool) -> SaveDraftArgs {
        let body = session.host().unwrap().ui().get_body();
        let (body, body_html) = session.saved_parts(&body, send);
        let message = ComposeMessage {
            draft_id: None,
            account_id: 1,
            sender_email: None,
            to: "ben@example.test",
            cc: "",
            bcc: "",
            subject: "Notes",
            body: &body,
            body_html: body_html.as_deref(),
            attachments: &[],
            mode: "new",
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            request_read_receipt: false,
            importance: Default::default(),
        };
        crate::mail::compose_args(message, true).unwrap()
    }

    const PLAIN_LINES: &str =
        "Dear Ben,\nline two\n# not a heading\nVec<String> x\n*stars*\nRegards,\nAnna";

    #[test]
    fn plain_text_goes_out_as_one_plain_text_part() {
        use flectar_mail_core::mime::{
            OutgoingAttachment, OutgoingMessage, build_message, parse_message,
        };
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.invoke_plain_text_chosen(true);
        let end = PLAIN_LINES.len() as i32;
        ui.invoke_edit_body(PLAIN_LINES.into(), end, end, "".into());

        let sent = saved(&session, true);
        let built = |files: Vec<OutgoingAttachment>| {
            let (_, raw) = build_message(&OutgoingMessage {
                from: Address {
                    name: None,
                    email: "me@example.test".into(),
                },
                reply_to: None,
                to: &sent.to,
                cc: &[],
                bcc: &[],
                subject: &sent.subject,
                body_text: &sent.body_text,
                body_html: sent.body_html.as_deref(),
                in_reply_to: None,
                references: &[],
                message_id: None,
                message_id_domain: "example.test",
                attachments: files,
                receipt_to: &[],
                importance: Default::default(),
            })
            .unwrap();
            let read = parse_message(&raw).unwrap().text.unwrap();
            assert_eq!(read.replace("\r\n", "\n").trim_end(), PLAIN_LINES);
            String::from_utf8(raw).unwrap()
        };
        let raw = built(Vec::new());
        assert_eq!(raw.matches("Content-Type:").count(), 1, "{raw}");
        assert!(raw.contains("Content-Type: text/plain"), "{raw}");
        let raw = built(vec![OutgoingAttachment {
            filename: "a.bin".into(),
            mime_type: "application/octet-stream".into(),
            bytes: vec![1, 2, 3],
        }]);
        assert_eq!(raw.matches("text/plain").count(), 1, "{raw}");
        assert!(!raw.contains("text/html"), "{raw}");
        assert!(!raw.contains("multipart/alternative"), "{raw}");

        // Formatted again, it has HTML with the same lines.
        ui.invoke_plain_text_chosen(false);
        let html = saved(&session, true).body_html.unwrap();
        assert!(html.contains("<div>Vec&lt;String&gt; x</div>"), "{html}");
    }

    #[test]
    fn a_plain_text_draft_opens_as_plain_text_again() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.set_compose_in_window(true);
        // Gmail's sync keeps text-only mail with its text in a <pre> beside it.
        let in_pre = format!(
            "<pre>{}</pre>",
            PLAIN_LINES.replace('<', "&lt;").replace('>', "&gt;")
        );
        for (id, html) in [(7, None), (8, Some(in_pre.as_str()))] {
            composers.show_draft(&app, plain_draft(id, PLAIN_LINES, html));
            let session = composers.holding_draft(id).unwrap();
            assert!(session.plain_text.get(), "{html:?}");
            let draft = saved(&session, false);
            assert_eq!(draft.body_text, PLAIN_LINES, "{html:?}");
            assert_eq!(draft.body_html, None, "{html:?}");
        }
        // Up to 0.1.0-beta.1 it was saved with HTML made from the text as Markdown. That HTML
        // reads differently, so the text opens, and what goes out is made from it.
        let made_up = "<html><body style=\"margin:0;padding:0;font-family:Arial,sans-serif;\
                       font-size:14px;line-height:1.55;color:#202124\"><p>Dear Ben,\nline two</p>\n\
                       <h1>not a heading</h1>\n<p>Vec x\n<em>stars</em>\nRegards,\nAnna</p>\
                       </body></html>";
        composers.show_draft(&app, plain_draft(9, PLAIN_LINES, Some(made_up)));
        let session = composers.holding_draft(9).unwrap();
        assert_eq!(session.document.borrow().text(), PLAIN_LINES);
        let html = saved(&session, true).body_html.unwrap();
        assert!(html.contains("<div># not a heading</div>"), "{html}");
        assert!(html.contains("<div>Vec&lt;String&gt; x</div>"), "{html}");
        // Another app's own HTML opens as it is, whatever its body starts with.
        let theirs = "<html><body style=\"margin:0\"><p>Dear <b>Ben</b></p></body></html>";
        composers.show_draft(&app, plain_draft(10, "Dear Ben", Some(theirs)));
        let session = composers.holding_draft(10).unwrap();
        assert!(!session.plain_text.get());
        let html = session.document.borrow().body_html().unwrap();
        assert!(html.contains("<strong>Ben</strong>"), "{html}");
    }

    /// The item of `window` that `wanted` picks.
    pub(super) fn find_item(
        window: &slint::Window,
        wanted: impl Fn(&i_slint_core::item_tree::ItemRc) -> bool,
    ) -> Option<i_slint_core::item_tree::ItemRc> {
        use i_slint_core::{item_tree::ItemRc, window::WindowInner};
        use std::ops::ControlFlow;
        ItemRc::new_root(WindowInner::from_pub(window).component()).visit_descendants(|item| {
            if wanted(item) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    }

    pub(super) fn press_key(window: &slint::Window, key: impl Into<slint::SharedString>) {
        let text = key.into();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }

    /// Clicks the toolbar button called `label`.
    pub(super) fn click_button(window: &slint::Window, label: &str) {
        use i_slint_core::accessibility::AccessibleStringProperty;
        let button = find_item(window, |item| {
            item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|name| {
                        // Some name their shortcut too.
                        name.split(" · ").next() == Some(label)
                    })
        })
        .unwrap_or_else(|| panic!("no {label} button"));
        let rect = button.geometry();
        let middle = button.map_to_native_window(rect.origin) + rect.size.to_vector() / 2.0;
        let position = slint::LogicalPosition::new(middle.x, middle.y);
        let button = slint::platform::PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        slint::platform::update_timers_and_animations();
    }

    #[test]
    fn typing_goes_on_in_the_line_a_list_or_quote_button_changed() {
        use i_slint_core::{input::FocusReason, items::TextInput, window::WindowInner};
        use slint::platform::Key;
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.set_compose_in_window(true);
        app.invoke_open_compose("first@example.com".into());
        let session = composers.sessions.borrow()[0].clone();
        let host = session.host().unwrap();
        let (window, ui) = (host.window(), host.ui());
        // Wide enough for every button to be in the toolbar itself.
        window.set_size(slint::PhysicalSize::new(1400, 900));
        window.take_snapshot().unwrap();
        ui.invoke_edit_body("Buy milk".into(), 8, 8, "".into());
        let message = find_item(window, |item| {
            item.downcast::<TextInput>()
                .is_some_and(|input| input.as_pin_ref().text() == "Buy milk")
        })
        .expect("the message's text input");
        WindowInner::from_pub(window).set_focus_item(&message, true, FocusReason::PointerClick);

        press_key(window, Key::End);
        click_button(window, "Bulleted list");
        for key in " and eggs".chars() {
            press_key(window, key);
        }
        assert_eq!(ui.get_body(), "• Buy milk and eggs");
        // From one kind to another with the caret within the text.
        for _ in " eggs".chars() {
            press_key(window, Key::LeftArrow);
        }
        click_button(window, "Numbered list");
        press_key(window, '!');
        assert_eq!(ui.get_body(), "1. Buy milk and! eggs");
        // Off again, at the start of the line.
        press_key(window, Key::Home);
        click_button(window, "Numbered list");
        press_key(window, '>');
        assert_eq!(ui.get_body(), ">Buy milk and! eggs");
        // An empty line becomes an item.
        press_key(window, Key::End);
        press_key(window, Key::Return);
        click_button(window, "Quote");
        press_key(window, 'x');
        assert_eq!(ui.get_body(), ">Buy milk and! eggs\n│ x");
        assert_eq!(session.document.borrow().text(), ui.get_body().as_str());

        // A selection stays on its text, in the direction it was made in.
        window.dispatch_event(WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        });
        press_key(window, Key::LeftArrow);
        window.dispatch_event(WindowEvent::KeyReleased {
            text: Key::Shift.into(),
        });
        click_button(window, "Bulleted list");
        let end = ui.get_body().len() as i32;
        assert_eq!(
            (ui.get_selection_start(), ui.get_selection_end()),
            (end, end - 1)
        );
        press_key(window, 'y');
        assert_eq!(ui.get_body(), ">Buy milk and! eggs\n• y");
    }

    /// Every Korean text has one at its end.
    #[test]
    fn quitting_keeps_a_word_the_input_method_is_still_at() {
        use i_slint_core::input::{FocusReason, InternalKeyEvent, KeyEventType};
        use i_slint_core::{items::TextInput, window::WindowInner};
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.set_compose_in_window(true);
        app.invoke_open_compose("first@example.com".into());
        let session = composers.sessions.borrow()[0].clone();
        let host = session.host().unwrap();
        let (window, ui) = (host.window(), host.ui());
        window.set_size(slint::PhysicalSize::new(1400, 900));
        window.take_snapshot().unwrap();
        ui.invoke_edit_body("안".into(), 3, 3, "".into());
        let message = find_item(window, |item| {
            item.downcast::<TextInput>()
                .is_some_and(|input| input.as_pin_ref().text() == "안")
        })
        .expect("the message's text input");
        WindowInner::from_pub(window).set_focus_item(&message, true, FocusReason::PointerClick);
        press_key(window, slint::platform::Key::End);

        window.dispatch_event(WindowEvent::internal(InternalKeyEvent {
            event_type: KeyEventType::UpdateComposition,
            preedit_text: "녕".into(),
            ..InternalKeyEvent::default()
        }));
        assert_eq!(ui.get_body(), "안");
        save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
        assert_eq!(ui.get_body(), "안녕");
        assert_eq!(session.document.borrow().text(), "안녕");
    }

    #[test]
    fn a_draft_an_agent_asks_to_send_opens_in_a_window_of_its_own() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let main = app.global::<ComposerUi>();
        // The user is writing a message of their own.
        app.invoke_open_compose("friend@example.com".into());
        main.set_subject("Mine".into());

        let draft = SaveDraftArgs {
            draft_id: Some(42),
            account_id: 1,
            from: None,
            to: vec![Address {
                name: None,
                email: "priya@example.com".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Plans".into(),
            body_text: "Thursday works.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        };
        assert!(composers.show_review(draft.clone(), "Claude"));
        assert_eq!(open_windows(), 1);
        let review = composers.holding_draft(42).unwrap();
        let host = review.host().unwrap();
        assert!(host.window().is_visible());
        let ui = host.ui();
        assert_eq!(ui.get_subject(), "Plans");
        assert_eq!(ui.get_to(), "priya@example.com");
        assert!(ui.get_review_note().contains("Claude"));
        // Asked again, the same window comes forward.
        assert!(composers.show_review(draft, "Claude"));
        assert_eq!(open_windows(), 1);
        // The user's own message stays as it was, without the note.
        assert!(main.get_open());
        assert_eq!(main.get_subject(), "Mine");
        assert_eq!(main.get_review_note(), "");

        // Closing it ends the review.
        review.dispose();
        assert_eq!(review.reviewing.get(), None);
        assert_eq!(open_windows(), 0);
        assert_eq!(main.get_subject(), "Mine");
    }

    #[test]
    fn inline_images_are_read_only_within_the_remaining_budget() {
        let files = tempfile::tempdir().unwrap();
        let image = files.path().join("image.png");
        std::fs::write(&image, b"data").unwrap();
        assert_eq!(read_image_file(&image, 4), Some(b"data".to_vec()));
        assert_eq!(read_image_file(&image, 3), None);
        assert_eq!(read_image_file(files.path(), 64), None);
        assert_eq!(read_image_file(&files.path().join("missing"), 64), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_named_like_a_picture_is_not_waited_on() {
        use std::os::unix::ffi::OsStrExt;
        let files = tempfile::tempdir().unwrap();
        let pipe = files.path().join("image.png");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path and a mode.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        // Opening a pipe with no writer waits for one, so a regression would
        // hang: fail instead.
        let (sender, outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(read_image_file(&pipe, 64)));
        assert_eq!(
            outcome.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(None)
        );
    }

    #[cfg(desktop)]
    #[test]
    fn files_dropped_with_no_message_open_start_one_with_all_of_them() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let files = tempfile::tempdir().unwrap();
        let notes = files.path().join("notes.txt");
        let plan = files.path().join("plan.pdf");
        std::fs::write(&notes, "notes").unwrap();
        std::fs::write(&plan, "%PDF-1.4").unwrap();
        let wait_for_the_rest = || {
            std::thread::sleep(Duration::from_millis(40));
            slint::platform::update_timers_and_animations();
        };

        // With no message open, the window says the files would start one.
        files_hovered(true);
        assert!(app.get_drop_starts_message());
        files_hovered(false);
        assert!(!app.get_drop_starts_message());

        // A drop's files arrive one at a time and start one message.
        files_hovered(true);
        file_dropped(notes);
        file_dropped(plan.clone());
        assert!(composers.in_app().is_none());
        wait_for_the_rest();
        assert!(
            !app.get_drop_starts_message(),
            "the hint goes with the drop"
        );
        let session = composers.in_app().expect("a new message opened");
        let names = || {
            session
                .files
                .borrow()
                .iter()
                .map(|file| file.filename.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(), ["notes.txt", "plan.pdf"]);

        // Files dropped while it's open go into it, not into another one.
        files_hovered(true);
        assert!(!app.get_drop_starts_message());
        let agenda = files.path().join("agenda.txt");
        std::fs::write(&agenda, "agenda").unwrap();
        file_dropped(agenda);
        wait_for_the_rest();
        assert!(Rc::ptr_eq(&composers.in_app().unwrap(), &session));
        assert_eq!(names(), ["notes.txt", "plan.pdf", "agenda.txt"]);
    }

    #[test]
    fn a_copy_another_app_dropped_keeps_its_name_and_goes_with_the_attachment() {
        let Setup {
            app: _app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let cache = tempfile::tempdir().unwrap();
        let copy = cache.path().join("import-7f3a.pdf");
        std::fs::write(&copy, "%PDF-1.4").unwrap();

        // The host copies a dropped file under a name of its own.
        dropped(
            documents::ImportedDocument::temporary(copy.clone(), |path| {
                let _ = std::fs::remove_file(path);
            })
            .with_name("Quarterly plan.pdf"),
        );
        std::thread::sleep(Duration::from_millis(40));
        slint::platform::update_timers_and_animations();
        let session = composers.in_app().expect("a new message opened");
        let names = session
            .files
            .borrow()
            .iter()
            .map(|file| file.filename.clone())
            .collect::<Vec<_>>();
        assert_eq!(names, ["Quarterly plan.pdf"]);
        assert!(copy.exists(), "the message holds the copy");

        session.remove_attachment(0);
        assert!(!copy.exists(), "the copy goes with its attachment");
    }

    #[test]
    fn a_drop_another_app_could_not_hand_over_says_why_in_the_open_message() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("ana@example.test".into());
        let session = composers.in_app().unwrap();

        composers.drop_failed("There is not enough free space on this device.".into());
        let host = session.host().unwrap();
        let ui = host.ui();
        assert!(ui.get_notice_is_error());
        let message = ui.get_message();
        assert_eq!(message.key, "Could not add attachments: {}");
        assert_eq!(
            message.argument,
            "There is not enough free space on this device."
        );
    }

    #[test]
    fn shared_files_go_in_with_their_names_and_say_what_is_missing() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("ana@example.test".into());
        let session = composers.in_app().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let copy = |stored: &str, name: &str| {
            let path = cache.path().join(stored);
            std::fs::write(&path, stored).unwrap();
            documents::ImportedDocument::temporary(path, |path| {
                let _ = std::fs::remove_file(path);
            })
            .with_name(name)
        };

        session.shared_copied(
            3,
            Ok(vec![copy("1", "Plan.pdf"), copy("2", "../../Notes.txt")]),
        );
        let names = session
            .attached_files()
            .into_iter()
            .map(|(_, name, _)| name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["Plan.pdf", ".._.._Notes.txt"]);
        let host = session.host().unwrap();
        let ui = host.ui();
        assert!(ui.get_message().key.starts_with("Attachments added: {}."));
        assert!(!ui.get_notice_is_error());

        // That another message was saved stays when every file went in.
        ui.set_notice(mailto_links::saved_previous_notice(), false);
        session.shared_copied(1, Ok(vec![copy("3", "Map.pdf")]));
        assert!(ui.notice_is(&mailto_links::saved_previous_notice()));
        assert_eq!(session.attached_files().len(), 3);

        // Nothing could be read, or the copying stopped altogether.
        session.shared_copied(2, Ok(Vec::new()));
        assert!(ui.get_notice_is_error());
        session.shared_copied(1, Err("There is not enough free space.".into()));
        assert_eq!(ui.get_message().key, "Could not add attachments: {}");
        assert_eq!(session.attached_files().len(), 3);

        // The copies go with the message.
        session.dispose();
        assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_message_whose_files_are_on_their_way_is_not_blank() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        assert!(session.is_blank());
        session.count_attaching(true);
        assert!(!session.is_blank());
        session.count_attaching(false);
        assert!(session.is_blank());
    }

    /// The main window as a phone shows it, with mail links and what other apps share.
    fn on_a_phone(app: &AppWindow, composers: &Rc<Composers>) {
        crate::form_focus::connect(app);
        on_screen(app);
        app.window().set_size(slint::PhysicalSize::new(400, 800));
        settle(app.window());
        assert!(app.get_compact_layout());
        mailto_links::install(app, composers.clone());
    }

    /// Another app shares a text with this subject, and these files.
    fn share(app: &AppWindow, subject: &str, files: &[&str]) {
        let shared = mailto_links::Shared {
            extras: flectar_mail_core::mailto::Extras {
                subject: Some(subject.into()),
                ..Default::default()
            },
            files: files.iter().map(|&file| file.into()).collect(),
            ..Default::default()
        };
        mailto_links::open_from_share(app, shared);
        settle(app.window());
    }

    #[test]
    fn a_long_notice_leaves_room_for_the_bar_with_send() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_a_phone(&app, &composers);
        app.invoke_open_compose("".into());
        let ui = app.global::<ComposerUi>();
        let (notice, _) = attachments_notice(1, 1);
        ui.set_notice(notice.clone(), false);
        let notice = translated(&app, &notice);
        let item = |label: &str| labelled(app.window(), label).unwrap();
        // Send is in the middle of its bar.
        let bar_end = |bar_height: f32| {
            let geometry = item("Send").geometry();
            let top = item("Send").map_to_window(geometry.origin).y;
            top + geometry.height() / 2.0 + bar_height / 2.0
        };
        let files = |count: usize| {
            let file = crate::ComposeAttachment {
                name: "Plan.pdf".into(),
                ..Default::default()
            };
            ui.set_attachments(ModelRc::new(VecModel::from(vec![file; count])));
        };

        for (width, height, attached) in [(320, 300, 0), (320, 350, 1), (320, 362, 3)] {
            files(attached);
            app.window()
                .set_size(slint::PhysicalSize::new(width, height));
            settle(app.window());
            assert!(item(&notice).geometry().height() > 30.0);
            assert!(bar_end(54.0) <= height as f32 + 0.5, "{width} × {height}");
        }
        // Held sideways with the keyboard open, a line has to do.
        app.window().set_size(slint::PhysicalSize::new(640, 170));
        settle(app.window());
        assert_eq!(item(&notice).geometry().height(), 24.0);
        assert!(bar_end(44.0) <= 170.5);
    }

    /// Copies of shared files, which the test hands over one request at a time.
    #[derive(Default)]
    struct Shares(std::sync::Mutex<Vec<tokio::sync::oneshot::Sender<Vec<PathBuf>>>>);
    impl documents::DocumentProvider for Shares {
        fn import(&self) -> documents::DocumentFuture<Option<documents::ImportedDocument>> {
            Box::pin(async { Ok(None) })
        }
        fn export(&self, _path: PathBuf, _name: String) -> documents::DocumentFuture<bool> {
            Box::pin(async { Ok(false) })
        }
        fn copy_shared(
            &self,
            _files: Vec<String>,
            _limit: usize,
        ) -> documents::DocumentFuture<Vec<documents::ImportedDocument>> {
            let (arrive, copies) = tokio::sync::oneshot::channel();
            self.0.lock().unwrap().push(arrive);
            Box::pin(async move {
                let copies = copies.await.map_err(|error| error.to_string())?;
                let copies = copies.into_iter();
                Ok(copies.map(documents::ImportedDocument::source).collect())
            })
        }
    }

    #[test]
    fn what_waits_for_a_messages_files_opens_once_they_are_in() {
        let (events, received) = std::sync::mpsc::channel();
        let shares = Arc::new(Shares::default());
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup_with(Windows(Some(events)), shares.clone(), current_thread());
        on_a_phone(&app, &composers);
        let ui = app.global::<ComposerUi>();
        let files = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = files.path().join(name);
            std::fs::write(&path, name).unwrap();
            path
        };
        let names = |session: &Rc<ComposeSession>| {
            let files = session.attached_files().into_iter();
            files.map(|(_, name, _)| name).collect::<Vec<_>>()
        };
        // Hands over the copies of the oldest request, and runs what follows.
        let arrive = |path: PathBuf| {
            let request = shares.0.lock().unwrap().remove(0);
            request.send(vec![path]).unwrap();
            for _ in 0..20 {
                _runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
                received.try_iter().for_each(|event| event());
                settle(app.window());
            }
        };

        share(&app, "First", &["content://example/1"]);
        let first = composers.in_app().unwrap();
        assert_eq!(ui.get_message().key, "Attaching what you shared…");
        assert!(ui.get_attaching_files());
        assert_eq!(
            labelled(app.window(), "Attaching what you shared…")
                .unwrap()
                .geometry()
                .height(),
            24.0
        );
        app.global::<AccountMailPreferences>()
            .set_composer_sender_email("me@example.test".into());
        // What a draft gets, and it closes as one that was saved.
        let saved = Rc::new(RefCell::new(Vec::new()));
        ui.on_save({
            let (saved, first) = (Rc::clone(&saved), Rc::clone(&first));
            move |_, _, _, _, subject, _, _| {
                saved.borrow_mut().push((subject, names(&first)));
                first.dispose();
            }
        });

        share(&app, "Second", &["content://example/2"]);
        assert_eq!(ui.get_subject(), "First");
        assert_eq!(
            ui.get_message().key,
            "What you shared will open once this message's files are in."
        );

        // Too long for one line of a narrow phone, it takes two.
        app.window().set_size(slint::PhysicalSize::new(320, 800));
        settle(app.window());
        let height = |text: &str| labelled(app.window(), text).unwrap().geometry().height();
        assert!(height("What you shared will open once this message's files are in.") > 30.0);
        app.window().set_size(slint::PhysicalSize::new(400, 800));
        settle(app.window());

        arrive(file("Plan.pdf"));
        assert_eq!(
            *saved.borrow(),
            [(SharedString::from("First"), vec!["Plan.pdf".to_owned()])]
        );
        assert_eq!(ui.get_subject(), "Second");
        let second = composers.in_app().unwrap();
        assert!(second.attached_files().is_empty());
        assert_eq!(ui.get_message().key, "Attaching what you shared…");

        // Once its own file is in, it says again where the first one is.
        arrive(file("Map.pdf"));
        assert_eq!(names(&second), ["Map.pdf"]);
        assert!(ui.notice_is(&mailto_links::saved_previous_notice()));
        assert!(!ui.get_attaching_files());
    }

    /// A phone shows no notice of the main window while a message is open.
    #[test]
    fn a_forwards_files_hold_up_nothing_but_a_phones_message_says_what_waits() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_a_phone(&app, &composers);
        app.invoke_open_compose("ana@example.test".into());
        settle(app.window());
        let session = composers.in_app().unwrap();
        app.global::<AccountMailPreferences>()
            .set_composer_sender_email("me@example.test".into());
        let ui = app.global::<ComposerUi>();
        let saves = Rc::new(Cell::new(0));
        ui.on_save({
            let saves = Rc::clone(&saves);
            move |_, _, _, _, _, _, _| saves.set(saves.get() + 1)
        });

        // Its draft remembers these, so it is saved. Here that fails.
        session.count_attaching(true);
        share(&app, "Lunch", &[]);
        assert_eq!(saves.get(), 1);
        assert_eq!(ui.get_to(), "ana@example.test");
        assert_eq!(
            ui.get_message().key,
            "What you shared will open when you close this."
        );

        session.close();
        settle(app.window());
        assert_eq!(ui.get_subject(), "Lunch");
    }

    #[test]
    fn what_was_shared_waits_for_a_signature_or_a_template() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_a_phone(&app, &composers);
        let ui = app.global::<ComposerUi>();
        let waits = || {
            assert_eq!(
                ui.get_message().key,
                "What you shared will open when you close this."
            );
        };

        // A new signature is as blank as a new message.
        let signature = composers.open(&app).unwrap();
        signature.start_signature(1, None, false);
        settle(app.window());
        share(&app, "First", &[]);
        assert!(signature.writes_signature() && !signature.disposed.get());
        waits();
        signature.close();
        settle(app.window());
        assert_eq!(ui.get_subject(), "First");

        // Nor does a template go away with the message it is over.
        let message = composers.in_app().unwrap();
        app.global::<AccountMailPreferences>()
            .set_composer_sender_email("me@example.test".into());
        ui.on_save({
            let message = Rc::clone(&message);
            move |_, _, _, _, _, _, _| message.dispose()
        });
        let template = app.global::<TemplateForm>();
        template.invoke_start(-1, "".into(), "".into(), "".into(), "".into());
        settle(app.window());
        share(&app, "Second", &[]);
        assert!(template.get_editing() && !message.disposed.get());
        waits();
        template.set_editing(false);
        settle(app.window());
        settle(app.window());
        assert_eq!(ui.get_subject(), "Second");

        // One made from a message is over the whole window, not this message.
        composers.in_app().unwrap().close();
        composers.open(&app).unwrap();
        settle(app.window());
        template.invoke_start(-1, "".into(), "".into(), "".into(), "".into());
        template.set_from_message(true);
        settle(app.window());
        // Its editor keeps the keyboard while the message opens beneath it.
        let focused = || {
            let window = i_slint_core::window::WindowInner::from_pub(app.window());
            let item = window.focus_item.borrow().upgrade();
            item.expect("something has the focus")
        };
        let field = focused();
        share(&app, "Third", &[]);
        assert_eq!(ui.get_subject(), "Third");
        assert!(template.get_from_message() && template.get_editing());
        assert!(focused() == field, "an open composer takes the keyboard");
        composers.in_app().unwrap().close();
        settle(app.window());
        let shared = mailto_links::Shared {
            link: Some("mailto:ana@example.test?subject=Fourth".into()),
            ..Default::default()
        };
        mailto_links::open_from_share(&app, shared);
        settle(app.window());
        assert_eq!(ui.get_subject(), "Fourth");
        assert!(focused() == field, "a new composer takes the keyboard");
        template.set_editing(false);
        template.set_from_message(false);
        settle(app.window());
        let text = labelled(app.window(), "Write your message…");
        assert!(
            text.is_some_and(|text| focused() == text),
            "the message's text has it once the editor closes"
        );
    }

    #[test]
    fn a_share_that_brings_nothing_or_too_much_says_so() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_a_phone(&app, &composers);
        let ui = app.global::<ComposerUi>();
        mailto_links::open_from_share(&app, mailto_links::Shared::default());
        settle(app.window());
        assert_eq!(
            ui.get_message().key,
            "Nothing you shared could be added to this message."
        );
        composers.in_app().unwrap().close();

        let files = vec!["content://example/1"; MAX_COMPOSE_ATTACHMENT_FILES + 1];
        share(&app, "Photos", &files);
        assert_eq!(ui.get_subject(), "Photos");
        let message = ui.get_message();
        assert_eq!(message.key, "Add at most {} files at a time.");
        assert_eq!(message.argument, "20");
        assert!(ui.get_notice_is_error() && !ui.get_attaching_files());
        assert_eq!(
            not_attached_notice("Choose at most 20 files."),
            too_many_files_notice()
        );
    }

    #[test]
    fn a_forward_goes_once_its_files_are_in() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("ana@example.test".into());
        let session = composers.in_app().unwrap();
        session.count_attaching(true);
        assert!(app.global::<ComposerUi>().get_attaching_files());

        // The wait moves with the message to a window of its own.
        app.global::<ComposerUi>().invoke_pop_out();
        let host = session.host().unwrap();
        let ui = host.ui();
        assert!(ui.get_attaching_files());
        host.preferences().set_composer_preferences_ready(true);
        let send = || session.save(1, "ana@example.test", "", "", "Fwd: Plans", "Here", true);
        send();
        assert!(!ui.get_notice_is_error(), "nothing was sent");

        // Once they're in, it goes, which with no account connected it can't.
        session.count_attaching(false);
        assert!(!ui.get_attaching_files());
        send();
        assert!(ui.get_notice_is_error());
    }

    #[test]
    fn a_template_fills_its_placeholders_and_sending_asks_about_the_rest() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("Ana María Ruiz <ana@example.test>".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        host.preferences().set_composer_preferences_ready(true);
        host.preferences()
            .set_composer_sender_email("me@example.test".into());
        composers.templates.borrow_mut().push(Snippet {
            id: 7,
            name: "Thanks".into(),
            shortcut: None,
            subject: Some("Thanks, {{recipient.first_name}}".into()),
            body_text: "Hi {{recipient.first_name}}, about {{company}}. {{sender.email}}".into(),
            usage_count: 0,
        });

        // What the message knows goes in, and what it doesn't stays for the writer.
        session.edit(|document| document.format("direction:rtl", "", 0, 0));
        assert!(session.use_template(7));
        assert_eq!(ui.get_subject(), "Thanks, Ana");
        assert_eq!(
            session.document.borrow().text(),
            "Hi Ana, about {{company}}. me@example.test"
        );
        assert_eq!(
            session.document.borrow().paragraph_style(0).direction,
            crate::rich_compose::ParagraphDirection::Rtl
        );
        let notice = ui.get_message();
        assert_eq!(notice.key, "Fill in {} before sending.");
        assert_eq!(notice.argument, "{{company}}");

        // Sending asks once about it, then sends it as it is, which with no account
        // connected it can't.
        let send = || {
            let body = session.document.borrow().text().to_owned();
            session.save(1, &ui.get_to(), "", "", &ui.get_subject(), &body, true);
        };
        send();
        let notice = ui.get_message();
        assert_eq!(notice.key, "Fill in {} or send again.");
        assert_eq!(notice.argument, "{{company}}");
        send();
        assert_eq!(
            ui.get_message().key,
            "Connect an account before saving or sending mail."
        );
    }

    #[test]
    fn sending_asks_about_a_missing_subject_then_a_mentioned_file() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("ana@example.test".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        host.preferences().set_composer_preferences_ready(true);
        ui.set_subject(" ".into());
        ui.set_body("I've attached the plan.\n> The report is attached".into());
        let send = || {
            session.save(
                1,
                &ui.get_to(),
                "",
                "",
                &ui.get_subject(),
                &ui.get_body(),
                true,
            );
        };

        send();
        assert!(ui.get_send_check_open());
        assert_eq!(ui.get_send_check(), "subject");
        // Sent without a subject, it asks about the file the message mentions.
        session.answer_send_check("send");
        assert_eq!(ui.get_send_check(), "attachment");
        assert_eq!(ui.get_send_check_keyword(), "attached");
        // Going back asks both again next time.
        session.answer_send_check("cancel");
        send();
        assert_eq!(ui.get_send_check(), "subject");

        // With a subject, and sent anyway, the message goes, which with no
        // account connected it can't.
        ui.set_subject("Plan".into());
        send();
        assert_eq!(ui.get_send_check(), "attachment");
        session.answer_send_check("send");
        assert_eq!(
            ui.get_message().key,
            "Connect an account before saving or sending mail."
        );

        // A quoted mention isn't the user's, so it asks nothing.
        session.reset_send_checks();
        ui.set_send_check_open(false);
        ui.set_notice(UiMessage::EMPTY, false);
        ui.set_body("Thanks!\n> The report is attached".into());
        send();
        assert!(!ui.get_send_check_open());
        assert_eq!(
            ui.get_message().key,
            "Connect an account before saving or sending mail."
        );
    }

    /// A message opened in place of a minimized one keeps `open` true
    /// throughout, so the count of openings is what tells the composer to
    /// focus where it is written (#1134). A minimized message brought back
    /// up is not counted again.
    #[test]
    fn a_message_opened_over_a_minimized_one_is_counted() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let main = app.global::<ComposerUi>();

        app.invoke_open_compose("".into());
        assert_eq!(main.get_openings(), 1);
        main.set_minimized(true);

        // A minimized message with nothing in it goes, and a forward opens
        // in its place.
        let forward = composers.open(&app).unwrap();
        forward.show("forward", None);
        assert!(main.get_open());
        assert!(!main.get_minimized());
        assert_eq!(main.get_mode(), "forward");
        assert_eq!(main.get_openings(), 2);

        // One with something in it goes to Drafts first. Saving can't here,
        // so it comes back up as it was instead.
        main.set_subject("Plans".into());
        main.set_minimized(true);
        assert!(composers.open(&app).is_none());
        assert!(!main.get_minimized());
        assert_eq!(main.get_subject(), "Plans");
        assert_eq!(main.get_openings(), 2);
    }

    #[test]
    fn a_message_pops_out_into_its_own_window_and_frees_the_main_one() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let main = app.global::<ComposerUi>();

        // A new message opens in the main window, which offers to pop it out.
        app.invoke_open_compose("first@example.com".into());
        assert!(main.get_open());
        assert_eq!(
            main.get_openings(),
            1,
            "a message that opens is counted once"
        );
        assert!(main.get_can_pop_out());
        assert_eq!(open_windows(), 0);
        main.set_subject("Plans".into());
        app.global::<AccountMailPreferences>()
            .set_composer_sender_email("me@example.test".into());
        let first = composers.in_app().unwrap();

        main.invoke_pop_out();
        assert_eq!(open_windows(), 1);
        assert!(!main.get_open(), "the main window's composer is free again");
        assert_eq!(main.get_to(), "");
        let popped = first.host().unwrap();
        assert!(matches!(popped, HostRef::Window(_)));
        assert!(popped.ui().get_open());
        assert_eq!(
            popped.ui().get_openings(),
            1,
            "popping out opens it once in its window"
        );
        assert!(!popped.ui().get_can_pop_out());
        assert_eq!(popped.ui().get_to(), "first@example.com");
        assert_eq!(popped.ui().get_subject(), "Plans");
        assert_eq!(popped.ui().get_account_id(), 1);
        assert_eq!(
            popped.preferences().get_composer_sender_email(),
            "me@example.test",
            "the chosen sender moves with the message"
        );

        // What the main window's composer left behind no longer reaches it.
        main.invoke_close();
        assert_eq!(open_windows(), 1);
        assert!(popped.ui().get_open());

        // Another message opens in the main window and pops out beside it.
        app.invoke_open_compose("".into());
        assert!(main.get_open());
        assert_eq!(main.get_openings(), 2);
        main.invoke_pop_out();
        assert_eq!(open_windows(), 2);
        let sessions = composers.sessions.borrow().clone();
        assert_eq!(sessions.len(), 2);
        let second = sessions[1].host().unwrap();
        assert!(second.ui().get_open());
        assert_eq!(second.ui().get_to(), "");

        // Each window lists the accounts the main window lists.
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![
            AccountRow {
                id: 1,
                ..Default::default()
            },
            AccountRow {
                id: 2,
                ..Default::default()
            },
        ])));
        accounts_changed(&app);
        assert_eq!(second.ui().get_accounts().row_count(), 2);

        // The account a message is written from is where the next new one
        // starts, wherever the message is.
        popped.preferences().invoke_composer_account_changed(2);
        assert_eq!(app.get_compose_account_id(), 2);

        // A message whose account is removed moves to the account new mail
        // starts from.
        second.ui().set_account_id(2);
        app.set_compose_account_id(1);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            ..Default::default()
        }])));
        accounts_changed(&app);
        assert_eq!(second.ui().get_account_id(), 1);
        assert_eq!(second.ui().get_accounts().row_count(), 1);
        assert_eq!(popped.ui().get_account_id(), 1);

        // The close button keeps a message with content behind the discard
        // confirmation.
        popped.window().dispatch_event(WindowEvent::CloseRequested);
        slint::platform::update_timers_and_animations();
        assert_eq!(open_windows(), 2);
        assert!(popped.ui().get_open());

        // An empty message closes, and its window goes on the next turn.
        second.window().dispatch_event(WindowEvent::CloseRequested);
        assert_eq!(open_windows(), 1);
        slint::platform::update_timers_and_animations();
        assert_eq!(composers.sessions.borrow().len(), 1);
        assert!(Rc::ptr_eq(&composers.sessions.borrow()[0], &first));
    }

    #[test]
    fn a_message_asks_for_its_times_in_the_window_that_shows_it() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        when_picker::register(&app, &composers.state, &composers.runtime);
        let main = app.global::<ComposerUi>();
        let main_picker = app.global::<WhenUi>();
        // The dialog shuts itself before it answers, as a click does.
        let choose = |picker: &WhenUi<'_>, index: usize| {
            picker.set_open(false);
            picker.invoke_choose(i32::try_from(index).unwrap());
        };

        // A message in the main window asks there.
        app.invoke_open_compose("first@example.com".into());
        let first = composers.in_app().unwrap();
        main.invoke_remind();
        assert!(main_picker.get_open());
        assert_eq!(main_picker.get_purpose(), "remind");
        choose(&main_picker, 0);
        let reminds = main.get_remind_time();
        assert_ne!(reminds, "");
        assert!(first.remind_at.get().is_some());

        // In a window of its own, it keeps its reminder and asks there; the
        // main window's picker stays shut.
        main.invoke_pop_out();
        assert_eq!(
            main.get_remind_time(),
            "",
            "the main window's composer is free"
        );
        let popped = first.host().unwrap();
        let HostRef::Window(window) = &popped else {
            panic!("the message has a window of its own");
        };
        let picker = window.global::<WhenUi>();
        assert_eq!(popped.ui().get_remind_time(), reminds);
        popped.ui().invoke_remind();
        assert!(picker.get_open());
        assert!(!main_picker.get_open());

        // "Don't remind me" comes last, and ends the reminder.
        let choices = picker.get_choices();
        let last = choices.row_count() - 1;
        assert_eq!(choices.row_data(last).unwrap().kind, "none");
        choose(&picker, last);
        assert_eq!(popped.ui().get_remind_time(), "");
        assert!(first.remind_at.get().is_none());

        // Schedule send asks there too, and refuses a time that a reminder
        // would come before: tomorrow at eight both times.
        popped.ui().invoke_remind();
        choose(&picker, 0);
        popped.ui().invoke_schedule_send();
        assert!(picker.get_open());
        assert_eq!(picker.get_purpose(), "send");
        choose(&picker, 0);
        assert_eq!(
            popped.ui().get_message().key,
            "Choose a reminder after the time the message goes out."
        );
        assert!(popped.ui().get_notice_is_error());
        assert!(popped.ui().get_open(), "the message stays to choose again");
        assert!(first.send_question.borrow().is_none());
    }

    #[test]
    fn a_message_whose_window_never_opens_comes_back_to_the_main_one() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let main = app.global::<ComposerUi>();
        app.invoke_open_compose("first@example.com".into());
        main.set_subject("Plans".into());
        let session = composers.in_app().unwrap();
        main.invoke_pop_out();
        assert_eq!(open_windows(), 1);
        assert!(!main.get_open());

        // Winit never created the window.
        session.window_never_opened();
        assert_eq!(open_windows(), 0);
        assert!(session.is_in_app());
        assert!(main.get_open());
        assert_eq!(main.get_to(), "first@example.com");
        assert_eq!(main.get_subject(), "Plans");
        assert_eq!(
            main.get_message().key,
            "Could not open the message in its own window."
        );
        assert!(main.get_notice_is_error());

        // The main window's composer works for it again.
        main.invoke_pop_out();
        assert_eq!(open_windows(), 1);
        assert_eq!(session.host().unwrap().ui().get_subject(), "Plans");
    }

    #[test]
    fn a_reply_shows_its_original_read_only_until_edited_or_removed() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_editor_width(600.0);
        ui.set_editor_viewport_height(400.0);
        let original = || {
            ComposeQuote::reply(
                "Maya wrote:",
                "مرحبا\nFirst line",
                Some("<body dir=rtl><p>مرحبا</p><p dir=ltr>First <b>line</b></p></body>"),
            )
        };

        session.set_quote(&ui, Some(original()));
        assert_eq!(ui.get_quote(), "reply");
        assert!(
            !ui.get_quote_expanded(),
            "a reply's original starts collapsed"
        );
        session.layout_changed();
        assert_eq!(ui.get_quote_tiles().row_count(), 0);

        ui.set_quote_expanded(true);
        session.layout_changed();
        assert!(ui.get_quote_tiles().row_count() > 0);
        assert!(ui.get_quote_height() > 0.0);
        ui.set_quote_expanded(false);
        session.layout_changed();
        assert_eq!(ui.get_quote_tiles().row_count(), 0);
        assert!(session.quote_renderer.borrow().is_none());

        // Editing moves the original into the editor as a quote block.
        ui.set_quote_expanded(true);
        session.edit_quote();
        assert_eq!(ui.get_quote(), "");
        let edited = || {
            session
                .document
                .borrow()
                .text()
                .ends_with("Maya wrote:\n│ مرحبا\n│ First line")
        };
        assert!(edited());
        let body = session.document.borrow().text().to_owned();
        let (text, html) = session.saved_parts(&body, false);
        let html = html.unwrap();
        assert!(text.ends_with("Maya wrote:\n> مرحبا\n> First line"));
        assert!(html.contains(
            r#"<blockquote><div dir="auto">مرحبا</div><div>First line</div></blockquote>"#
        ));
        let mut reopened = crate::rich_compose::RichComposeDocument::default();
        reopened.load_html(&html, &text).unwrap();
        assert_eq!(reopened.text(), body);
        assert_eq!(reopened.body_html().as_deref(), Some(html.as_str()));

        // Undoing that puts the drawn original back as it was, and redoing
        // moves it into the text again.
        session.history("undo");
        assert!(!edited());
        assert_eq!(ui.get_quote(), "reply");
        assert_eq!(session.quote.borrow().as_ref(), Some(&original()));
        assert!(ui.get_quote_expanded());
        assert!(ui.get_quote_tiles().row_count() > 0);
        session.history("redo");
        assert!(edited());
        assert_eq!(ui.get_quote(), "");

        // A removed original stays out of the message until put back.
        session.set_quote(&ui, Some(original()));
        session.remove_quote();
        assert_eq!(ui.get_quote(), "");
        assert!(session.quote.borrow().is_none());
        assert_eq!(ui.get_quote_left_out(), "reply");
        session.restore_quote();
        assert_eq!(ui.get_quote(), "reply");
        assert_eq!(ui.get_quote_left_out(), "");
        assert_eq!(session.quote.borrow().as_ref(), Some(&original()));
    }

    /// A window out of sight lays nothing out, and Slint keeps the rows of a
    /// model that was only replaced until the next layout. So the models the
    /// rows were made from are the ones emptied.
    #[test]
    fn a_composer_out_of_sight_gives_its_tiles_back_at_once() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_editor_width(600.0);
        ui.set_editor_viewport_height(400.0);
        let forward =
            ComposeQuote::forward(&["Forwarded".to_owned()], "Hello", Some("<p>Hello</p>"));
        session.set_quote(&ui, Some(forward));
        session.layout_changed();
        ui.set_editor_tiles(ModelRc::new(VecModel::from(vec![ComposeEditorTile {
            image: Default::default(),
            y: 0.0,
            height: 20.0,
        }])));
        let editor = ui.get_editor_tiles();
        let quote = ui.get_quote_tiles();
        assert!(quote.row_count() > 0);

        app.set_render_suspended(true);
        main_window_suspended(true);
        assert_eq!(editor.row_count(), 0);
        assert_eq!(quote.row_count(), 0);

        // Back in sight, the original is drawn again.
        app.set_render_suspended(false);
        main_window_suspended(false);
        assert!(ui.get_quote_tiles().row_count() > 0);
    }

    #[test]
    fn an_original_the_renderer_cannot_lay_out_shows_as_text() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_editor_width(600.0);
        ui.set_editor_viewport_height(400.0);
        // An image at a relative address, which the renderer cannot resolve.
        let quote =
            ComposeQuote::reply("Maya wrote:", "Hello", Some("<p>Hello</p><img src=\"x\">"));
        session.set_quote(&ui, Some(quote));
        ui.set_quote_expanded(true);
        session.layout_changed();
        assert!(ui.get_quote_tiles().row_count() > 0);
        assert!(!ui.get_notice_is_error());
        assert!(!session.quote_unavailable.get());
    }

    #[test]
    fn an_original_wider_than_the_composer_scales_down_whole() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_editor_width(300.0);
        ui.set_editor_viewport_height(400.0);
        // Wider than auto-fit zooms out to, at its least, for this width.
        let wide = "<table style=\"width:900px\"><tr><td>Wide</td></tr></table>";
        let forward = ComposeQuote::forward(&["Forwarded".to_owned()], "Wide", Some(wide));
        session.set_quote(&ui, Some(forward));
        session.layout_changed();
        let tiles = ui.get_quote_tiles();
        assert!(tiles.row_count() > 0);
        for tile in tiles.iter() {
            let size = tile.image.size();
            let shown = tile.height / 300.0;
            let drawn = size.height as f32 / size.width as f32;
            assert!((shown - drawn).abs() < 0.02, "shown {shown}, drawn {drawn}");
        }
    }

    /// A finger dragging the selection gets the system's magnifier once it
    /// has moved off where it pressed, at its x on the line it selects, until
    /// it lifts. A mouse drag, and a finger that stays put, get none.
    #[test]
    fn a_finger_dragging_the_selection_magnifies_its_line() {
        // The bridge is the process's, so only this thread's calls count.
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let thread = std::thread::current().id();
        let shown = std::sync::Arc::clone(&calls);
        let dismissed = std::sync::Arc::clone(&calls);
        crate::platform::configure_magnifier(crate::platform::MagnifierBridge {
            show: Box::new(move |x, y| {
                if std::thread::current().id() == thread {
                    shown.lock().unwrap().push(Some((x, y)));
                }
            }),
            dismiss: Box::new(move || {
                if std::thread::current().id() == thread {
                    dismissed.lock().unwrap().push(None);
                }
            }),
        });
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_editor_width(600.0);
        ui.set_editor_viewport_height(400.0);
        session
            .document
            .borrow_mut()
            .load("First line\nSecond line\nThird line", 0, 0);
        // The editor's top left corner is at (100, 200) in the window.
        let pointer = |kind: &str, touch: bool, x: f32, y: f32| {
            session.pointer(x, y, kind, false, touch, (100.0 + x, 200.0 + y));
        };
        let taken = || std::mem::take(&mut *calls.lock().unwrap());

        pointer("down", false, 4.0, 4.0);
        pointer("move", false, 60.0, 40.0);
        pointer("up", false, 60.0, 40.0);
        assert!(taken().is_empty(), "a mouse drag shows no magnifier");

        pointer("down", true, 300.0, 4.0);
        pointer("move", true, 305.0, 9.0);
        assert!(taken().is_empty(), "a finger that stays put shows none");

        pointer("move", true, 40.0, 40.0);
        assert!(
            ui.get_editor_caret_y() > 0.0,
            "the finger is on a later line"
        );
        let scale = host.window().scale_factor();
        let line_middle = 200.0 + ui.get_editor_caret_y() + ui.get_editor_caret_height() / 2.0;
        assert_eq!(taken(), vec![Some((140.0 * scale, line_middle * scale))]);
        // Nothing stands that far to the right. The line's last letter shows.
        pointer("move", true, 500.0, 40.0);
        let last = 100.0 + ui.get_editor_caret_x();
        assert!(last < 400.0, "the line is short");
        assert_eq!(taken(), vec![Some((last * scale, line_middle * scale))]);
        pointer("up", true, 500.0, 40.0);
        assert_eq!(taken(), vec![None]);

        // After two taps the selection grows by words, and the magnifier still
        // goes along with the finger.
        let words = "In internationalization";
        session.document.borrow_mut().load(words, 0, 0);
        for kind in ["down", "up", "down"] {
            pointer(kind, true, 4.0, 4.0);
        }
        for x in [40.0, 60.0, 80.0] {
            pointer("move", true, x, 4.0);
            let selected = (ui.get_selection_start(), ui.get_selection_end());
            assert_eq!(selected, (0, words.len() as i32), "at {x}");
            let line_middle = 200.0 + ui.get_editor_caret_y() + ui.get_editor_caret_height() / 2.0;
            assert_eq!(
                taken(),
                vec![Some(((100.0 + x) * scale, line_middle * scale))]
            );
        }
    }

    pub(super) fn signature(html: &str) -> Signature {
        Signature {
            id: "work".into(),
            account_id: 1,
            name: "Work".into(),
            html: html.into(),
        }
    }

    /// The `-- ` line goes in where the signature ends the message, and not above an
    /// original, which mail apps would then take for part of the signature.
    #[test]
    fn a_signature_goes_in_under_the_separator_line_only_at_the_end() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        *session.signatures.borrow_mut() = vec![signature("<div>Alex</div>")];
        let text = || session.document.borrow().text().to_owned();
        let reply = || ComposeQuote::reply("Maya wrote:", "First line", None);
        let start = |quote: Option<ComposeQuote>| {
            session.load_text("");
            *session.signature.borrow_mut() = None;
            session.set_quote(&ui, quote);
        };

        start(None);
        session.choose_signature(1);
        assert_eq!(text(), "\n\n-- \nAlex");
        // Above an original that goes below the message, even one left out for now, the
        // signature has no line, and choosing it again takes the line away.
        session.set_quote(&ui, Some(reply()));
        session.choose_signature(1);
        assert_eq!(text(), "\n\nAlex");
        session.remove_quote();
        session.choose_signature(0);
        assert_eq!(text(), "");
        session.choose_signature(1);
        assert_eq!(text(), "\n\nAlex");
        let header = ["---------- Forwarded message ----------".to_owned()];
        start(Some(ComposeQuote::forward(&header, "Body", None)));
        session.choose_signature(1);
        assert_eq!(text(), "\n\nAlex");

        // Nor above one moved into the text.
        start(None);
        session.choose_signature(1);
        session.set_quote(&ui, Some(reply()));
        session.edit_quote();
        session.choose_signature(1);
        assert_eq!(text(), "\n\nAlex\n\nMaya wrote:\n│ First line");

        // A reply written below the original, even between its lines, ends with the
        // signature.
        start(Some(reply()));
        assert!(session.start_below_quote());
        session.choose_signature(1);
        let below = "Maya wrote:\n│ First line\n\n\n\n-- \nAlex";
        assert_eq!(text(), below);
        let answered = below.replacen("\n\n\n\n", "\n\nYes\n│ More\n\nNo\n\n", 1);
        session.document.borrow_mut().synchronize(&answered, 0, 0);
        session.choose_signature(1);
        assert_eq!(text(), answered);

        // An account that leaves the line out has none anywhere.
        session.signature_separator.set(false);
        start(None);
        session.choose_signature(1);
        assert_eq!(text(), "\n\nAlex");
    }

    /// A reply from an account that answers below the original starts with it in the text,
    /// then the caret, then the signature under its line, none of it an edit to undo.
    #[test]
    fn a_reply_below_the_original_ends_with_the_signature_line() {
        use flectar_mail_core::models::SignatureDefaults;
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_mode("reply".into());
        ui.set_account_id(1);
        session.set_quote(
            &ui,
            Some(ComposeQuote::reply("Maya wrote:", "First line", None)),
        );
        let defaults = SignatureDefaults {
            reply_id: Some("work".into()),
            ..Default::default()
        };
        let settings = Settings {
            signature_list: vec![signature("<div>Alex</div>")],
            signature_defaults: [("1".to_owned(), defaults)].into(),
            ..Default::default()
        };
        let mut config = config(1, "me@example.test");
        config.settings.reply_below_quote = true;

        session.apply_preferences(1, Ok((settings, vec![config], Vec::new())));
        let quoted = "Maya wrote:\n│ First line\n\n";
        let caret = quoted.len() as i32;
        let document = || session.document.borrow();
        assert_eq!(document().text(), format!("{quoted}\n\n-- \nAlex"));
        assert_eq!(
            (document().selection().start, document().selection().end),
            (caret, caret)
        );
        assert!(session.quote.borrow().is_none());
        session.history("undo");
        assert_eq!(document().text(), format!("{quoted}\n\n-- \nAlex"));
    }

    /// The settings can arrive once the text field has the keyboard.
    #[test]
    fn typing_starts_below_the_original_when_the_settings_come_late() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_screen(&app);
        app.invoke_open_compose("maya@example.test".into());
        let session = composers.in_app().unwrap();
        let ui = app.global::<ComposerUi>();
        ui.set_mode("reply".into());
        ui.set_account_id(1);
        session.set_quote(
            &ui,
            Some(ComposeQuote::reply("Maya wrote:", "First line", None)),
        );
        settle(app.window());
        assert!(text_field::field_with(app.window(), "").is_some());

        let settings = Settings {
            signature_list: vec![signature("<div>Alex</div>")],
            ..Default::default()
        };
        let mut config = config(1, "me@example.test");
        config.settings.reply_below_quote = true;
        session.apply_preferences(1, Ok((settings, vec![config], Vec::new())));
        settle(app.window());
        press_key(app.window(), "!");
        settle(app.window());
        assert_eq!(ui.get_body(), "Maya wrote:\n│ First line\n\n!");
    }

    /// Account `id` as the core gives its settings, for [`ComposeSession::apply_preferences`].
    pub(super) fn config(id: i64, email: &str) -> AccountConfig {
        use flectar_mail_core::models::{
            AccountSettings, ConnectionSecurity, MailConnectionSettings,
        };
        AccountConfig {
            id,
            email: email.into(),
            display_name: None,
            name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: flectar_mail_core::models::AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: email.into(),
            jmap_url: String::new(),
            jmap_account_id: None,
            ews_url: String::new(),
            incoming_host: "imap.example.test".into(),
            incoming_port: 993,
            smtp_host: "smtp.example.test".into(),
            smtp_port: 465,
            settings: AccountSettings::new(MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            )),
        }
    }

    /// An account's own address and another one it sends from.
    pub(super) fn identities(account_id: i64, emails: [&str; 2]) -> Vec<SenderIdentity> {
        emails
            .iter()
            .enumerate()
            .map(|(index, email)| SenderIdentity {
                account_id,
                email: (*email).into(),
                display_name: None,
                reply_to_email: None,
                is_primary: index == 0,
                is_provider_default: index == 0,
                verification_status: "accepted".into(),
                last_synced_at: 0,
                source: Default::default(),
                delivery_status: Default::default(),
                delivery_error: None,
                bcc: Vec::new(),
            })
            .collect()
    }

    /// Another account that comes or goes leaves a message as it is. Once its own account is
    /// gone, the message takes the next one's sender and signature, and nothing of the old
    /// account's stays behind (#1572).
    #[test]
    fn a_message_keeps_its_sender_and_signature_while_its_account_is_there() {
        use flectar_mail_core::models::SignatureDefaults;
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        let state = &composers.state;
        state.borrow_mut().account_configs = vec![
            config(1, "me@example.test"),
            config(2, "sasha@example.test"),
        ];
        account_mail_preferences::register(&app, state, _runtime.handle());
        account_controller::refresh_connected_accounts(&app, state);
        app.invoke_open_compose("ben@example.test".into());
        let session = composers.in_app().unwrap();
        let ui = app.global::<ComposerUi>();
        let preferences = app.global::<AccountMailPreferences>();
        let settings = Settings {
            signature_list: vec![
                signature("<div>Alex</div>"),
                Signature {
                    id: "home".into(),
                    account_id: 2,
                    name: "Home".into(),
                    html: "<div>Sasha</div>".into(),
                },
            ],
            signature_defaults: [("1", "work"), ("2", "home")]
                .map(|(account, id)| {
                    let defaults = SignatureDefaults {
                        new_id: Some(id.into()),
                        ..Default::default()
                    };
                    (account.to_owned(), defaults)
                })
                .into(),
            ..Default::default()
        };
        let mut work = config(1, "me@example.test");
        work.settings.security.sign_by_default = true;
        let loaded = (
            settings,
            vec![work, config(2, "sasha@example.test")],
            identities(1, ["me@example.test", "team@example.test"]),
        );
        session.apply_preferences(1, Ok(loaded.clone()));
        session.choose_sender(1);
        let as_it_is = || {
            (
                ui.get_account_id(),
                preferences.get_composer_sender_email().to_string(),
                preferences.get_composer_sender_names().row_count(),
                preferences.get_composer_signature_index(),
                preferences.get_composer_signature_names().row_count(),
                preferences.get_composer_security().to_string(),
                preferences.get_composer_preferences_ready(),
                session.document.borrow().text().to_owned(),
            )
        };
        let before = as_it_is();
        assert_eq!(
            before,
            (
                1,
                "team@example.test".to_owned(),
                2,
                1,
                2,
                "signed".to_owned(),
                true,
                "\n\n-- \nAlex".to_owned()
            )
        );

        // One account more, and one less.
        let own = state.borrow().connected_accounts[0].clone();
        let other = Account {
            id: 2,
            email: "sasha@example.test".into(),
            ..own.clone()
        };
        let accounts_are = |accounts: Vec<Account>| {
            state.borrow_mut().connected_accounts = accounts;
            account_controller::refresh_connected_accounts(&app, state);
        };
        accounts_are(vec![own.clone(), other.clone()]);
        assert_eq!(as_it_is(), before);
        accounts_are(vec![own]);
        assert_eq!(as_it_is(), before);

        // Its own account goes, and for a while there is none at all.
        accounts_are(Vec::new());
        assert_eq!(preferences.get_composer_sender_email(), "");
        assert!(!preferences.get_composer_preferences_ready());
        accounts_are(vec![other]);
        assert_eq!(ui.get_account_id(), 2);
        session.apply_preferences(
            2,
            Ok((
                loaded.0,
                loaded.1,
                identities(2, ["sasha@example.test", "home@example.test"]),
            )),
        );
        assert_eq!(
            preferences.get_composer_sender_email(),
            "sasha@example.test"
        );
        assert_eq!(preferences.get_composer_security(), "");
        assert_eq!(session.document.borrow().text(), "\n\n-- \nSasha");
    }

    #[test]
    fn improving_leaves_the_signature_out() {
        // The block the composer put in, with its `-- ` line or without one.
        for block in ["\n\n-- \nAlex", "\n\nAlex"] {
            let text = format!("Hi Pat\n\nThe plan works.{block}");
            assert_eq!(
                &text[own_text(&text, Some(block))],
                "Hi Pat\n\nThe plan works."
            );
        }
        // One it didn't put in, by its `-- ` line.
        let text = "Hi Pat\n-- \nAlex";
        assert_eq!(&text[own_text(text, None)], "Hi Pat");
        let edited = "Hi Pat\n\nA. Rivera";
        assert_eq!(&edited[own_text(edited, Some("\n\nAlex"))], edited);
        // With nothing written above it, the whole text is improved.
        let text = "\n\nAlex";
        assert_eq!(own_text(text, Some(text)), 0..text.len());
    }

    #[test]
    fn a_template_leaves_out_only_the_signature() {
        let block = "\n\n-- \nAlex";
        let original = "\n\nMaya wrote:\n│ First line\n│ -- \n│ Maya";
        let forwarded = "\n\n---------- Forwarded message ----------\nFirst line\n-- \nMaya";
        for (text, signature, expected) in [
            // The block the composer put in, with its `-- ` line or without one.
            (format!("Hi Pat{block}"), Some(block), "Hi Pat".to_owned()),
            ("Hi Pat\n\nAlex".into(), Some("\n\nAlex"), "Hi Pat".into()),
            (block.into(), Some(block), String::new()),
            // Text below it stays, as an original does.
            (
                format!("Hi Pat{block}\nP.S. Bring it."),
                Some(block),
                "Hi Pat\nP.S. Bring it.".into(),
            ),
            (
                format!("Hi Pat\n\nAlex{original}"),
                Some("\n\nAlex"),
                format!("Hi Pat{original}"),
            ),
            // One that was edited, or that a draft came with, by its `-- ` line.
            (format!("Hi Pat{block} R."), Some(block), "Hi Pat".into()),
            (format!("Hi Pat{block}"), None, "Hi Pat".into()),
            (
                format!("Hi Pat{block}{original}"),
                None,
                format!("Hi Pat{original}"),
            ),
            (
                format!("Hi Pat{original}\n\nYes{block}"),
                None,
                format!("Hi Pat{original}\n\nYes"),
            ),
            // The signature of a forwarded message is part of it.
            (
                format!("Hi Pat{forwarded}"),
                None,
                format!("Hi Pat{forwarded}"),
            ),
            (
                format!("Hi Pat{forwarded}{block}"),
                Some(block),
                format!("Hi Pat{forwarded}{block}"),
            ),
            // So is what is quoted below an answer that has one.
            (
                format!("Hi Pat{original}\n\nYes{block} R.{original}"),
                None,
                format!("Hi Pat{original}\n\nYes{original}"),
            ),
            (
                format!("Hi Pat{block} R.\n│ One\n│ Two\nYes"),
                None,
                "Hi Pat\n│ One\n│ Two\nYes".into(),
            ),
            (
                format!("Hi Pat{block} R.\n\n> One\n\nYes"),
                None,
                "Hi Pat\n\n> One\n\nYes".into(),
            ),
            // Nothing is above the original.
            (
                format!("{block}{original}"),
                Some(block),
                original.trim_start().into(),
            ),
            ("Hi Pat\n\nAlex".into(), None, "Hi Pat\n\nAlex".into()),
        ] {
            let mut document = RichComposeDocument::default();
            document.load(&text, 0, 0);
            assert_eq!(template_text(&document, signature), expected, "{text:?}");
        }
    }

    #[test]
    fn saving_open_messages_on_quit_checks_all_fields_and_baseline() {
        let blank = OpenedDraft {
            body: "\n\n-- \nAlex".into(),
            ..OpenedDraft::default()
        }
        .normalized(Some("\n\n-- \nAlex"));
        assert!(!should_save_on_quit(&blank, None));

        // A new message with only recipients, subject, files or links is saved.
        let with_to = OpenedDraft {
            to: "a@example.test".into(),
            ..OpenedDraft::default()
        }
        .normalized(None);
        assert!(should_save_on_quit(&with_to, None));
        let with_cc = OpenedDraft {
            cc: "c@example.test".into(),
            ..OpenedDraft::default()
        }
        .normalized(None);
        assert!(should_save_on_quit(&with_cc, None));
        let with_bcc = OpenedDraft {
            bcc: "b@example.test".into(),
            ..OpenedDraft::default()
        }
        .normalized(None);
        assert!(should_save_on_quit(&with_bcc, None));
        let with_subject = OpenedDraft {
            subject: "Hello".into(),
            ..OpenedDraft::default()
        }
        .normalized(None);
        assert!(should_save_on_quit(&with_subject, None));
        let with_file = OpenedDraft {
            files: vec![("notes.pdf".into(), 42)],
            ..OpenedDraft::default()
        }
        .normalized(None);
        assert!(should_save_on_quit(&with_file, None));
        let with_link = OpenedDraft {
            has_links: true,
            ..OpenedDraft::default()
        }
        .normalized(None);
        assert!(should_save_on_quit(&with_link, None));

        // An untouched reply or forward leaves no draft; editing any field saves it.
        let reply = OpenedDraft {
            to: "sender@example.test".into(),
            subject: "Re: Plan".into(),
            has_quote: true,
            body: "\n\n-- \nAlex".into(),
            ..OpenedDraft::default()
        }
        .normalized(Some("\n\n-- \nAlex"));
        assert!(!should_save_on_quit(&reply, Some(&reply)));
        let mut edited_reply = reply.clone();
        edited_reply.subject = "Re: Updated Plan".into();
        assert!(should_save_on_quit(&edited_reply, Some(&reply)));
        let mut edited_body = reply.clone();
        edited_body.body = "Sounds good.".into();
        assert!(should_save_on_quit(&edited_body, Some(&reply)));
        let mut edited_files = reply.clone();
        edited_files.files.push(("doc.pdf".into(), 10));
        assert!(should_save_on_quit(&edited_files, Some(&reply)));
    }

    #[test]
    fn automatic_copies_do_not_make_a_blank_message_a_draft() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        session.copies.borrow_mut().insert(
            "me@example.test".into(),
            flectar_mail_core::models::AutomaticCopies {
                cc: vec![Address {
                    name: None,
                    email: "archive@example.test".into(),
                }],
                bcc: vec![Address {
                    name: None,
                    email: "bcc@example.test".into(),
                }],
            },
        );
        session.apply_copies("me@example.test");
        assert!(!ui.get_cc().is_empty());
        assert!(!ui.get_bcc().is_empty());
        assert!(!session.should_save_on_quit(&ui, &ui.get_body()));

        ui.set_to("reader@example.test".into());
        assert!(session.should_save_on_quit(&ui, &ui.get_body()));
    }

    #[test]
    fn reopened_draft_keeps_changes_without_a_baseline() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        composers.show_draft(
            &app,
            SaveDraftArgs {
                draft_id: Some(9),
                account_id: 1,
                from: None,
                to: Vec::new(),
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Draft".into(),
                body_text: "Hello".into(),
                body_html: None,
                mode: "draft".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: Vec::new(),
                request_read_receipt: false,
                importance: Default::default(),
            },
        );
        let session = composers.holding_draft(9).unwrap();
        assert!(session.opened_draft.borrow().is_none());
        let host = session.host().unwrap();
        let ui = host.ui();
        assert!(session.should_save_on_quit(&ui, &ui.get_body()));
    }

    #[test]
    fn start_below_quote_keeps_a_suggested_reply_and_skips_untouched() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_mode("reply".into());
        ui.set_to("sender@example.test".into());
        ui.set_subject("Re: Status".into());
        session.set_quote(
            &ui,
            Some(ComposeQuote {
                forward: false,
                plain: "> Original text.".into(),
                html: "<blockquote class=\"flectar-quote\">Original text.</blockquote>".into(),
            }),
        );
        session.record_opened(&ui);
        assert!(session.start_below_quote());
        assert!(!session.should_save_on_quit(&ui, &ui.get_body()));

        session.document.borrow_mut().load("Looks good!\n\n", 0, 0);
        session.apply_document(&host);
        assert!(session.should_save_on_quit(&ui, &ui.get_body()));
    }

    #[test]
    fn popping_out_an_untouched_reply_keeps_its_baseline() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_mode("reply".into());
        ui.set_to("sender@example.test".into());
        ui.set_subject("Re: Meeting".into());
        session.record_opened(&ui);
        assert!(!session.should_save_on_quit(&ui, &ui.get_body()));

        session.pop_out();
        assert!(session.opened_draft.borrow().is_some());
        let window_host = session.host().unwrap();
        let window_ui = window_host.ui();
        assert!(!session.should_save_on_quit(&window_ui, &window_ui.get_body()));
    }

    #[test]
    fn forward_as_attachment_skips_untouched_and_saves_after_edit() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        ui.set_mode("forward".into());
        ui.set_subject("Fwd: Report".into());
        session.record_opened(&ui);

        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("report.eml");
        std::fs::write(&file_path, "From: a@example.test\r\n\r\nhi").unwrap();
        let before = session.files.borrow().len();
        session.attach(vec![NewAttachment {
            path: file_path,
            filename: Some("report.eml".into()),
            import: None,
        }]);
        if let Some(opened) = session.opened_draft.borrow_mut().as_mut() {
            opened.files.extend(
                session.files.borrow()[before..]
                    .iter()
                    .map(|file| (file.filename.clone(), file.size)),
            );
        }
        assert!(!session.should_save_on_quit(&ui, &ui.get_body()));

        ui.set_to("friend@example.test".into());
        assert!(session.should_save_on_quit(&ui, &ui.get_body()));
    }

    pub(super) fn labelled(
        window: &slint::Window,
        label: &str,
    ) -> Option<i_slint_core::item_tree::ItemRc> {
        use i_slint_core::{
            accessibility::AccessibleStringProperty, item_tree::ItemRc, window::WindowInner,
        };
        use std::ops::ControlFlow;
        let inner = WindowInner::from_pub(window);
        let popups = inner.active_popups();
        popups
            .iter()
            .map(|popup| popup.component.clone())
            .chain([inner.component()])
            .find_map(|tree| {
                ItemRc::new_root(tree).visit_descendants(|item| {
                    let text = item.accessible_string_property(AccessibleStringProperty::Label);
                    if item.is_visible() && text.as_deref() == Some(label) {
                        ControlFlow::Break(item.clone())
                    } else {
                        ControlFlow::Continue(())
                    }
                })
            })
    }

    pub(super) fn settle(window: &slint::Window) {
        for _ in 0..4 {
            slint::platform::update_timers_and_animations();
            window.take_snapshot().unwrap();
        }
    }

    /// Answers the picker, asked now, with `at`.
    pub(super) fn pick_time(
        session: &Rc<ComposeSession>,
        what: TimeFor,
        at: Option<chrono::DateTime<chrono::Local>>,
    ) {
        let asking = session.asking(&session.host().unwrap().ui(), what);
        session.time_picked(asking, at);
    }

    /// Presses what has this label, as a screen reader does.
    pub(super) fn press(window: &slint::Window, label: &str) {
        labelled(window, label)
            .unwrap_or_else(|| panic!("nothing says {label}"))
            .accessible_action(&i_slint_core::accessibility::AccessibilityAction::Default);
        settle(window);
    }

    /// The main window on screen, as the app shows it.
    pub(super) fn on_screen(app: &AppWindow) {
        crate::window_controller::follow_answers(&app.global::<UnsavedChanges>(), app.as_weak());
        app.global::<crate::MotionSettings>().set_enabled(false);
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![crate::AccountRow {
            id: 1,
            email: "me@example.test".into(),
            ..Default::default()
        }])));
        app.show().unwrap();
        app.window().set_size(slint::PhysicalSize::new(1280, 900));
        settle(app.window());
    }

    /// Asks to end the app with a form open that has changes: kept, both
    /// stay, and once they may go the app ends.
    fn ends_once_changes_may_go(
        app: &AppWindow,
        window: &slint::Window,
        question: &str,
        is_open: impl Fn() -> bool,
    ) {
        for answer in ["Keep editing", "Discard changes"] {
            assert!(app.window().is_visible() && is_open());
            crate::window_controller::ask_to_quit(app);
            settle(window);
            assert!(app.window().is_visible());
            assert!(labelled(window, question).is_some(), "{question}");
            press(window, answer);
        }
        settle(app.window());
        assert!(!is_open());
        assert!(!app.window().is_visible());
    }

    /// Opens the template list of the composer in the main window.
    fn open_templates(app: &AppWindow) {
        // The toolbar has a button for them where there is room.
        if labelled(app.window(), "Email templates").is_some() {
            press(app.window(), "Email templates");
        } else {
            press(app.window(), "Insert");
            press(app.window(), "Email template…");
        }
    }

    #[test]
    fn the_app_asks_about_a_template_before_it_ends() {
        let Setup {
            app,
            _runtime,
            _dir,
            ..
        } = setup();
        on_screen(&app);
        app.invoke_open_compose("friend@example.com".into());
        settle(app.window());
        open_templates(&app);
        press(app.window(), "New template");
        let template = app.global::<TemplateForm>();
        assert!(template.get_editing() && !template.invoke_unsaved());
        template.set_name("Thanks".into());
        ends_once_changes_may_go(
            &app,
            app.window(),
            "Discard changes to this template?",
            || template.get_editing(),
        );
    }

    /// A message that the template goes into has a signature of its own (#1852).
    #[test]
    fn a_new_template_starts_without_the_signature_of_the_message() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_screen(&app);
        app.invoke_open_compose("friend@example.com".into());
        let session = composers.in_app().unwrap();
        *session.signatures.borrow_mut() = vec![signature("<div>Alex</div>")];
        session.load_text("Hi Pat\n\nThe plan works.");
        session.choose_signature(1);
        let text = || session.document.borrow().text().to_owned();
        assert_eq!(text(), "Hi Pat\n\nThe plan works.\n\n-- \nAlex");
        settle(app.window());
        open_templates(&app);
        press(app.window(), "New template");
        let template = app.global::<TemplateForm>();
        assert!(template.get_editing() && !template.invoke_unsaved());
        assert_eq!(template.get_body(), "Hi Pat\n\nThe plan works.");
        // The message keeps it.
        assert_eq!(text(), "Hi Pat\n\nThe plan works.\n\n-- \nAlex");
    }

    /// A template holds only text, and a picture in the message's is a character that says
    /// nothing outside it.
    #[test]
    fn a_new_template_has_the_words_for_links_pictures_and_tables() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("friend@example.com".into());
        let session = composers.in_app().unwrap();
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(4, 4)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let logo = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png);
        *session.signatures.borrow_mut() = vec![signature(&format!(
            "<div><img src=\"data:image/png;base64,{logo}\" alt=\"Logo\"></div>"
        ))];
        let link = "See <a href=\"https://example.org/plan\">the plan</a>.";
        let table = "<table><tr><td>Door</td><td>100</td></tr></table>";
        session.edit(|document| {
            document.paste_html(link, PastedLayout::Merge).unwrap();
            document.insert_text("\n");
            document.paste_html(table, PastedLayout::Keep).unwrap()
        });
        assert_eq!(session.document.borrow().layouts().count(), 1);
        for alt in ["Chart", ""] {
            session.edit(|document| {
                document.insert_image(
                    crate::rich_compose::InlineImage::from_file_bytes(png.clone(), alt).unwrap(),
                )
            });
        }
        session.choose_signature(1);
        assert!(session.signature.borrow().is_some());
        let host = session.host().unwrap();
        let body = host.ui().invoke_template_body();
        assert!(
            body.starts_with("See the plan <https://example.org/plan>.\n"),
            "{body:?}"
        );
        assert!(body.contains("Door") && body.contains("100"), "{body:?}");
        assert!(body.ends_with("Chart"), "{body:?}");
        assert!(!body.contains(crate::rich_compose::OBJECT_PLACEHOLDER));
    }

    /// Where a template is made from a message (#1668) there is no composer:
    /// its editor lies over the main window, tells what the template leaves
    /// behind, and asks before its changes go.
    #[test]
    fn the_app_asks_about_a_template_made_from_a_message_before_it_ends() {
        let Setup {
            app,
            _runtime,
            _dir,
            ..
        } = setup();
        on_screen(&app);
        app.global::<MessageTemplate>().set_leaves_out(true);
        let template = app.global::<TemplateForm>();
        let open = || {
            template.invoke_start(
                -1,
                "Prices".into(),
                "".into(),
                "Prices".into(),
                "The door is 100.".into(),
            );
            template.set_from_message(true);
            settle(app.window());
        };
        open();
        let left_out = "A template keeps only text. The message's formatting, pictures and files aren't included.";
        assert!(labelled(app.window(), left_out).is_some());
        press(app.window(), "Cancel");
        assert!(!template.get_from_message() && !template.get_editing());

        open();
        template.set_body("The door is {{price}}.".into());
        ends_once_changes_may_go(
            &app,
            app.window(),
            "Discard changes to this template?",
            || template.get_from_message(),
        );
    }

    #[test]
    fn the_app_asks_about_a_signature_before_it_ends() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_screen(&app);
        edit_signature(&app, 1, None);
        let session = composers.sessions.borrow()[0].clone();
        let host = session.host().unwrap();
        host.window().set_size(slint::PhysicalSize::new(900, 700));
        settle(host.window());
        host.ui().set_subject("Work".into());
        ends_once_changes_may_go(
            &app,
            host.window(),
            "Discard changes to this signature?",
            || !session.disposed.get(),
        );
    }

    #[test]
    fn the_app_asks_about_a_rule_before_it_ends() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        on_screen(&app);
        crate::mail_rules::install(
            &app,
            &composers.state,
            &composers.runtime,
            crate::ExternalUrlOpener::default(),
        );
        app.invoke_open_settings();
        crate::mail_rules::show_new_rule(&app);
        let rules = app.global::<MailRules>();
        assert!(!rules.invoke_unsaved());
        rules.set_name("Newsletters".into());
        ends_once_changes_may_go(&app, app.window(), "Discard changes to this rule?", || {
            rules.get_editing()
        });
    }
}
