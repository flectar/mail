//! Taking back what was just done, from a notice at the foot of the main
//! window: a message sent with an undo delay, which waits out the delay the
//! user chose (#225), or mail just archived, moved, deleted, marked,
//! starred (#226) or labeled. Without a delay the composer waits for a message itself
//! (src/composer.rs).

mod permission;
mod saves;
#[cfg(all(test, desktop))]
mod tests;

use permission::Request;
pub(super) use permission::set_permissions;
pub(super) use saves::{Ended, ended, saving};

use super::*;
use crate::{mail_scope::label_category, mail_work::UndoableBatch};
use flectar_mail_core::{
    DraftHold, db::repo, error::CoreError, events::ChangeFailure, models::QueueSendResult,
    unshared_drafts::MovedDrafts,
};
use i_slint_core::window::WindowInner;

/// How long "Message sent." stays.
const SENT_NOTICE_FOR: Duration = Duration::from_secs(4);
/// How long the notice of an archive, a move or a change of marks stays,
/// with Undo.
const GESTURE_NOTICE_FOR: Duration = Duration::from_secs(10);
/// How long an action on a lot of mail runs before the notice says so.
const WORKING_NOTICE_AFTER: Duration = Duration::from_secs(1);
/// How long a notice that something could not be undone stays.
const ANSWER_NOTICE_FOR: Duration = Duration::from_secs(4);

/// A message on its way out this run.
struct Pending {
    action_id: i64,
    draft_id: i64,
    /// What discarding the message takes back, once its sending is undone.
    own: Option<composer::OwnSave>,
    /// Keeps the files of the draft that `own` gives back.
    _files: Option<DraftHold>,
    /// Taken back: how it ended is no news.
    undone: bool,
    /// Waits for the user to let the app send for this account.
    needs_permission: Option<Request>,
    awake: Awake,
}

/// Keeps a phone's app running while it holds something.
#[derive(Clone, Default)]
struct Awake(Arc<Mutex<Option<Box<dyn std::any::Any + Send>>>>);

impl Awake {
    fn hold(&self) {
        #[cfg(background_checks)]
        self.set(Some(Box::new(crate::platform::stay_awake())));
    }

    fn release(&self) {
        self.set(None);
    }

    fn set(&self, held: Option<Box<dyn std::any::Any + Send>>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = held;
    }
}

/// What the notice tells of.
#[derive(Clone, PartialEq, Eq)]
enum Shown {
    /// A sent message, and its draft.
    Send { action_id: i64, draft_id: i64 },
    /// The actions of one archive, move, deletion or change of marks.
    Gesture { action_ids: Vec<i64> },
    /// A sender just blocked, and the moves of their inbox mail to Spam.
    Block {
        address: String,
        action_ids: Vec<i64>,
    },
    /// Conversations, or the replies to a message, that are ignored now.
    Ignore(flectar_mail_core::ignored_mail::Ignoring),
    /// The events a calendar file just added.
    Import { added: Vec<i64> },
    /// The mail of an account waits for the user's permission to send it.
    Permission(Request),
    /// A message that may have been sent already, and its draft.
    Uncertain { action_id: i64, draft_id: i64 },
    /// A message that went out to some, as the server refused the others.
    NotDelivered { message_id: i64 },
    /// Unsent messages moved to Drafts, as their mailbox is no longer shared.
    Moved(MovedDrafts),
    /// The events whose server's version won, by their ids, and whether what
    /// was changed here stays in copies.
    Overruled(Vec<i64>, Overruling),
    /// An action on a lot of mail still runs.
    Working,
    /// Messages are being saved as files.
    Saving,
    /// How that ended.
    Saved,
    /// A draft is on its way from the server.
    Loading,
    /// The server didn't make a change.
    Failed,
    /// An event saved in a calendar that the calendar's filter hides.
    SavedOutOfView(i64),
    /// A conversation wasn't archived with the answer to it, for this reason.
    Stayed(mail::Acted),
    /// News with nothing to take back.
    Note,
}

/// How a calendar server overruled a change made here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Overruling {
    /// Its version won, and the change stays in a copy.
    Kept,
    /// The event was deleted here, or a date of it, and is back.
    Restored,
    /// It deleted the event, and the change stays in a copy.
    Deleted,
    /// It no longer has the date of the event that was answered here.
    Unanswered,
}

/// An event whose server's version won over a change made here.
#[derive(Clone)]
pub(super) struct Overruled {
    pub(super) event_id: i64,
    pub(super) title: String,
    pub(super) outcome: Overruling,
}

/// From this many events of a kind on, one notice tells of all.
const MANY_OVERRULED: usize = 3;

struct Undo {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    /// Opens the page where Microsoft asks for a permission.
    opener: ExternalUrlOpener,
    /// The accounts whose mail waits for a permission to send it. Their
    /// notice comes back after others, until the user decides.
    asking: RefCell<std::collections::BTreeMap<i64, Request>>,
    /// The core may know of sends that may have gone out. Their notices come
    /// back after others too, until the user closes each.
    uncertain: Cell<bool>,
    /// The same for messages whose recipients the server refused in part.
    refused: Cell<bool>,
    /// The events whose server's version won. The notice of them comes back
    /// after others until the user closes it.
    overruled: RefCell<Vec<Overruled>>,
    /// The moved drafts the user hasn't closed the notice of. It comes back
    /// after others too, as nothing else tells of them.
    moved: RefCell<Vec<MovedDrafts>>,
    /// Why conversations weren't archived with their answers. It is told once
    /// the notices of other things are gone.
    stayed: RefCell<Vec<mail::Acted>>,
    /// The browser asks for one now.
    consenting: Cell<Option<Request>>,
    cancel_consent: RefCell<Option<tokio::sync::oneshot::Sender<()>>>,
    pending: RefCell<Vec<Pending>>,
    shown: RefCell<Option<Shown>>,
    /// The changes that failed since a notice last went, and why the last did.
    failed: RefCell<startup::FailedChanges>,
    /// The notice of them waits until the one that shows is gone.
    untold: Cell<bool>,
    saves: RefCell<saves::Saves>,
    /// Counts the notices shown, so that a timer hides only its own.
    serial: Cell<u64>,
    hide: slint::Timer,
    working: slint::Timer,
}

thread_local! {
    static UNDO: RefCell<Option<Rc<Undo>>> = const { RefCell::new(None) };
}

fn with_undo(f: impl FnOnce(&Rc<Undo>)) {
    UNDO.with(|slot| {
        if let Some(undo) = slot.borrow().as_ref() {
            f(undo);
        }
    });
}

/// Connect the notice to the main window.
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    opener: ExternalUrlOpener,
) {
    UNDO.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(Undo {
            app: app.as_weak(),
            state: Rc::clone(state),
            runtime: runtime.clone(),
            opener,
            asking: RefCell::default(),
            uncertain: Cell::new(false),
            refused: Cell::new(false),
            overruled: RefCell::default(),
            moved: RefCell::default(),
            stayed: RefCell::default(),
            consenting: Cell::new(None),
            cancel_consent: RefCell::default(),
            pending: RefCell::default(),
            shown: RefCell::default(),
            failed: RefCell::default(),
            untold: Cell::new(false),
            saves: RefCell::default(),
            serial: Cell::new(0),
            hide: slint::Timer::default(),
            working: slint::Timer::default(),
        }));
    });
    let notice = app.global::<Notice>();
    notice.on_act(|| with_undo(|undo| undo.act()));
    notice.on_dismiss(|| with_undo(|undo| undo.dismiss()));
}

/// While the notice offers Undo, its key does what its button does, wherever
/// the focus in `window` is. A text field keeps the key for its own undo, and
/// a dialog waits for its answer. Returns whether `press` was that key.
#[cfg(desktop)]
pub(super) fn key_pressed(
    app: &AppWindow,
    window: &slint::Window,
    press: &crate::shortcuts::Press,
) -> bool {
    let notice = app.global::<Notice>();
    let single_keys = app.global::<Shortcuts>().get_single_keys();
    let undoes = notice.get_can_undo()
        && !app.get_dialog_open()
        && !app.global::<ComposerUi>().get_modal()
        && !app.get_calendar_editor_shown()
        && !crate::shortcuts::recording()
        && !WindowInner::from_pub(window).text_input_focused()
        && crate::shortcuts::runs(press, "undo", single_keys);
    if undoes {
        notice.invoke_act();
    }
    undoes
}

/// Say so when the folders of the mail kept a change from some or all of it.
pub(super) fn tell_refusals(app: &AppWindow, acted: &crate::mail::Acted) {
    match acted {
        crate::mail::Acted::Done { partly: false, .. } => {}
        crate::mail::Acted::Done { partly: true, .. } => partly_allowed(app),
        crate::mail::Acted::NotAllowed => not_allowed(app),
        crate::mail::Acted::NoArchive(address) => warn(app, no_archive(address)),
        crate::mail::Acted::Gone => warn(app, crate::mail_work::gone()),
    }
}

/// Whether a queued message waits out an undo delay before it leaves.
pub(super) fn holds(queued: &QueueSendResult) -> bool {
    queued.dispatch_at > chrono::Utc::now().timestamp_millis()
}

/// A message left its composer and waits out its delay. The conversation in
/// `archived` left with it, and Undo brings both back.
pub(super) fn sending(
    app: &AppWindow,
    queued: QueueSendResult,
    own: Option<composer::OwnSave>,
    archived: Option<composer::Archived>,
) {
    with_undo(|undo| {
        if !undo.watch(queued.action_id, queued.draft_id, own) {
            return;
        }
        undo.show(
            app,
            Shown::Send {
                action_id: queued.action_id,
                draft_id: queued.draft_id,
            },
            UiMessage::plain("Sending message…"),
            "undo",
            None,
        );
        // Another device may have archived it before.
        if let Some(archived) = archived.filter(|archived| !archived.action_ids.is_empty()) {
            app.global::<Notice>()
                .set_note(gesture_message(&archived.batch));
        }
    });
}

/// A message is out, and the conversation it answered was archived with it.
pub(super) fn archived(app: &AppWindow, archived: composer::Archived) {
    if !archived.action_ids.is_empty() {
        gesture(app, archived.action_ids, archived.batch);
    }
}

/// A message is out, but the conversation it answered wasn't archived: say
/// both, why as Archive does, now or once the notice of something else is gone.
pub(super) fn stayed(app: &AppWindow, why: mail::Acted) {
    with_undo(|undo| {
        let free = undo.shown.borrow().is_none();
        undo.tell_stayed(app, why, free);
    });
}

/// Mail was just archived, moved, deleted, marked or starred: tell of it,
/// with Undo.
pub(super) fn gesture(app: &AppWindow, action_ids: Vec<i64>, batch: UndoableBatch) {
    with_undo(|undo| {
        let failed = undo.some_failed(&action_ids);
        let message = match batch.kind {
            "label" | "unlabel" => {
                let state = undo.state.borrow();
                let names = label_names(app, &state, &batch.labels);
                labels_message(batch.kind == "label", &names)
            }
            _ => gesture_message(&batch),
        };
        undo.show(
            app,
            Shown::Gesture { action_ids },
            message,
            "undo",
            Some(GESTURE_NOTICE_FOR),
        );
        if batch.partly && !failed {
            app.global::<Notice>().set_note(partly_allowed_message());
        }
    });
}

/// A sender was just blocked: tell of it, with Undo, which unblocks them
/// and puts their mail back.
pub(super) fn blocked(app: &AppWindow, address: String, action_ids: Vec<i64>) {
    with_undo(|undo| {
        let shown = flectar_mail_core::link_safety::shown_email(&address);
        let message = UiMessage::detail("Blocked {}.", shown);
        undo.show(
            app,
            Shown::Block {
                address,
                action_ids,
            },
            message,
            "undo",
            Some(GESTURE_NOTICE_FOR),
        );
    });
}

/// The user just ignored mail: tell of it, with Undo.
pub(super) fn ignored(
    app: &AppWindow,
    message: UiMessage,
    done: flectar_mail_core::ignored_mail::Ignoring,
) {
    with_undo(|undo| {
        let hide_after = Some(GESTURE_NOTICE_FOR);
        undo.show(app, Shown::Ignore(done), message, "undo", hide_after);
    });
}

/// A rule just ran on mail in the Inbox: tell how much of it changed, with
/// Undo, and whether folders kept some or all of it as it was.
pub(super) fn ruled(app: &AppWindow, run: flectar_mail_core::rules::RuleRun) {
    if run.changed == 0 && run.refused > 0 {
        return not_allowed(app);
    }
    with_undo(|undo| {
        let failed = undo.some_failed(&run.action_ids);
        // Nothing changed, or only labels that no action is kept for.
        let action = if run.action_ids.is_empty() {
            ""
        } else {
            "undo"
        };
        undo.show(
            app,
            Shown::Gesture {
                action_ids: run.action_ids,
            },
            UiMessage::detail("Rule applied to {} messages.", run.changed),
            action,
            Some(GESTURE_NOTICE_FOR),
        );
        if failed {
            // The notice says so already.
        } else if run.refused > 0 {
            app.global::<Notice>().set_note(partly_allowed_message());
        } else if let Some(error) = &run.failure {
            let words = shown_words(&error.to_string(), MAX_WORDS);
            let failed = UiMessage::detail("Message action failed: {}", words);
            app.global::<Notice>().set_note(failed);
        }
    });
}

/// Tell of something done that cannot be taken back here, such as leaving
/// a mailing list.
pub(super) fn tell(app: &AppWindow, message: UiMessage) {
    with_undo(|undo| undo.show(app, Shown::Note, message, "", Some(ANSWER_NOTICE_FOR)));
}

/// An event was saved in calendar `id`, which the calendar's filter hides:
/// say so, with a button that shows the calendar again.
pub(super) fn saved_out_of_view(app: &AppWindow, id: i64) {
    with_undo(|undo| {
        undo.show(
            app,
            Shown::SavedOutOfView(id),
            UiMessage::plain("Event saved in a calendar you've hidden."),
            "show-calendar",
            Some(GESTURE_NOTICE_FOR),
        );
    });
}

/// Calendar `id` shows again, or all of them do with no `id`: the notice of
/// an event saved out of view goes.
pub(super) fn back_in_view(id: Option<i64>) {
    with_undo(|undo| {
        let told = match &*undo.shown.borrow() {
            Some(Shown::SavedOutOfView(told)) => id.is_none_or(|id| id == *told),
            _ => false,
        };
        if told {
            undo.hide_notice();
        }
    });
}

/// Mail stays as it was, as the folders it is in don't let the user do what
/// they asked for.
pub(super) fn not_allowed(app: &AppWindow) {
    tell(app, not_allowed_message());
}

fn not_allowed_message() -> UiMessage {
    UiMessage::plain("You don't have permission to change this mail.")
}

/// Why mail wasn't archived in the account `address`, which has no folder for
/// it. The name is the one the app looks for, whatever the language.
pub(super) fn no_archive(address: &str) -> UiMessage {
    let [name, ..] = flectar_mail_core::models::roles::ARCHIVE_NAMES;
    UiMessage::arguments(
        "{} has no archive folder. To archive mail, create a folder named “{}” there.",
        address,
        name,
    )
}

/// [`not_allowed`] for a part of the mail, where the rest has nothing to take
/// back.
pub(super) fn partly_allowed(app: &AppWindow) {
    tell(app, partly_allowed_message());
}

fn partly_allowed_message() -> UiMessage {
    UiMessage::plain("You don't have permission to change some of this mail.")
}

/// A calendar file was just imported: tell what came in, with Undo, and
/// what couldn't be read.
pub(super) fn imported(app: &AppWindow, import: flectar_mail_core::models::EventImport) {
    with_undo(|undo| {
        let count = import.added.len();
        let (shown, message, action) = if count == 0 {
            let message = UiMessage::plain("No new events to import.");
            (Shown::Note, message, "")
        } else {
            let message = UiMessage::detail("Imported {} events.", count);
            let added = import.added;
            (Shown::Import { added }, message, "undo")
        };
        undo.show(app, shown, message, action, Some(GESTURE_NOTICE_FOR));
        if import.unreadable > 0 {
            app.global::<Notice>().set_note(UiMessage::detail(
                "{} events can't be read and are left out",
                import.unreadable,
            ));
        }
    });
}

/// Tell of something the user must not miss: it stays until they close it
/// or another notice replaces it, so on a phone it shows once the composer
/// that covers the window closes.
pub(super) fn warn(app: &AppWindow, message: UiMessage) {
    with_undo(|undo| undo.show(app, Shown::Note, message, "", None));
}

/// Unsent messages moved to Drafts, as their mailboxes are no longer shared:
/// tell of each mailbox until the user closes the notice of it.
pub(super) fn drafts_moved(app: &AppWindow, moved: Vec<MovedDrafts>) {
    with_undo(|undo| {
        undo.moved.replace(moved);
        if undo.shown.borrow().is_none() {
            undo.ask_again(app);
        }
    });
}

/// The server's version of events won over changes made here: tell of them,
/// by their titles or, when there are many, by their number, until the user
/// closes the notice (#2046).
pub(super) fn overruled(app: &AppWindow, events: Vec<Overruled>) {
    with_undo(|undo| {
        {
            let mut overruled = undo.overruled.borrow_mut();
            for event in events {
                let known = overruled.iter_mut().find(|other| {
                    other.event_id == event.event_id && other.outcome == event.outcome
                });
                match known {
                    Some(known) => *known = event,
                    None => overruled.push(event),
                }
            }
        }
        let shown = undo.shown.borrow().clone();
        match shown {
            None => undo.ask_again(app),
            // The number it gives may be higher now.
            Some(Shown::Overruled(..)) => undo.show_overruled(app),
            Some(_) => {}
        }
    });
}

fn overruled_many_message(count: usize, outcome: Overruling) -> UiMessage {
    match outcome {
        Overruling::Kept => UiMessage::detail(
            "The calendar server kept its version of {} events. Your changes are in copies on this device.",
            count,
        ),
        Overruling::Restored => UiMessage::detail(
            "The calendar server kept its version of {} events, so what you deleted is back.",
            count,
        ),
        Overruling::Deleted => UiMessage::detail(
            "{} events were removed from their calendars on the server. Your changes are in copies on this device.",
            count,
        ),
        Overruling::Unanswered => UiMessage::detail(
            "{} events no longer have the dates you answered, so your answers weren't saved.",
            count,
        ),
    }
}

fn overruled_message(app: &AppWindow, title: &str, outcome: Overruling) -> UiMessage {
    let shown = shown_words(title, 80);
    let shown = if shown.trim().is_empty() {
        app.global::<I18n>().invoke_untitled_event().to_string()
    } else {
        shown
    };
    match outcome {
        Overruling::Kept => UiMessage::detail(
            "The calendar server kept its version of “{}”. Your change is in a copy on this device.",
            shown,
        ),
        Overruling::Restored => UiMessage::detail(
            "The calendar server kept its version of “{}”, so what you deleted is back.",
            shown,
        ),
        Overruling::Deleted => UiMessage::detail(
            "“{}” was removed from its calendar on the server. Your change is in a copy on this device.",
            shown,
        ),
        Overruling::Unanswered => UiMessage::detail(
            "“{}” no longer has the date you answered, so your answer wasn't saved.",
            shown,
        ),
    }
}

fn moved_message(moved: &MovedDrafts) -> UiMessage {
    let mailbox = flectar_mail_core::link_safety::shown_email(&moved.mailbox);
    if moved.may_be_sent {
        UiMessage::detail(
            "{} is no longer shared with you. Unsent messages that were only on this device are now in Drafts. One of them may have been sent already.",
            mailbox,
        )
    } else {
        UiMessage::detail(
            "{} is no longer shared with you. Unsent messages that were only on this device are now in Drafts.",
            mailbox,
        )
    }
}

/// The server didn't make changes: say why. A notice that told of them as
/// done gives way, or says so in its second line while Undo still takes back
/// the rest. One of something else stays until its time is over.
pub(super) fn changes_failed(app: &AppWindow, changes: startup::FailedChanges) {
    with_undo(|undo| {
        {
            let mut failed = undo.failed.borrow_mut();
            failed.action_ids.extend(changes.action_ids);
            failed.why = changes.why;
        }
        let shown = undo.shown.borrow().clone();
        match shown {
            None | Some(Shown::Failed) => undo.show_failure(app),
            Some(Shown::Gesture { action_ids }) if undo.all_failed(&action_ids) => {
                undo.show_failure(app)
            }
            Some(Shown::Gesture { action_ids } | Shown::Block { action_ids, .. })
                if undo.some_failed(&action_ids) =>
            {
                undo.note_failure(app)
            }
            Some(_) => undo.untold.set(true),
        }
    });
}

/// The most characters of a server's words that show, as many as of an AI
/// server's answer.
pub(super) const MAX_WORDS: usize = 400;

/// Words from elsewhere, `most` characters of them, without those that would
/// change how the rest of the text reads.
pub(super) fn shown_words(words: &str, most: usize) -> String {
    let words = flectar_mail_core::mime::without_bidi_controls(words);
    let mut words = words.replace(char::is_control, " ");
    if let Some((end, _)) = words.char_indices().nth(most) {
        words.truncate(end);
        words.push('…');
    }
    words
}

/// Why changes failed.
fn failure_message(why: &ChangeFailure) -> UiMessage {
    match why {
        ChangeFailure::Said(words) => UiMessage::detail(
            "The mail server didn't make the change. It said: {}",
            shown_words(words, MAX_WORDS),
        ),
        ChangeFailure::Unsaid => UiMessage::plain("The mail server didn't make the change."),
        ChangeFailure::Unanswered => UiMessage::plain(
            "The mail server didn't answer, so the change may not have been made. Try again later.",
        ),
        ChangeFailure::MovedOn => moved_on_message(),
        ChangeFailure::FolderGone => {
            UiMessage::plain("The mail wasn't moved, because the folder was deleted.")
        }
        ChangeFailure::TrashGrew => UiMessage::plain(
            "Trash wasn't emptied, because mail was moved there in the meantime. Empty Trash again to delete everything in it.",
        ),
        ChangeFailure::NotSingly => UiMessage::plain(
            "The mail wasn't deleted, because the mail server can't delete single messages. Empty Trash to delete everything in it.",
        ),
    }
}

fn moved_on_message() -> UiMessage {
    UiMessage::plain("Could not undo. The mail was moved or deleted in the meantime.")
}

/// Why Undo took back nothing, or not all of it.
fn not_undone(error: &CoreError) -> UiMessage {
    match error {
        CoreError::NotFound(what) if what == repo::actions::MOVED_ON => moved_on_message(),
        // The folders let only a part of the mail go back.
        CoreError::NotAllowed(_) => partly_allowed_message(),
        CoreError::NotFound(what) if what == repo::labels::GONE => {
            UiMessage::plain("A label was deleted in the meantime and can't be put back.")
        }
        error => UiMessage::detail("Could not undo: {}", error),
    }
}

/// An action on a lot of mail starts: the notice says so if it takes a while.
pub(super) fn working() {
    with_undo(|undo| {
        let weak = Rc::downgrade(undo);
        undo.working.start(
            slint::TimerMode::SingleShot,
            WORKING_NOTICE_AFTER,
            move || {
                if let Some(undo) = weak.upgrade()
                    && let Some(app) = undo.app.upgrade()
                {
                    undo.show(&app, Shown::Working, UiMessage::plain("Working…"), "", None);
                }
            },
        );
    });
}

/// That action ended. What it did is told next, if there is a notice for it.
pub(super) fn worked() {
    with_undo(|undo| {
        undo.working.stop();
        let shown = undo.shown.borrow().clone();
        if shown == Some(Shown::Working) {
            undo.hide_notice();
        }
    });
}

/// A draft comes from the server, to open once it is here.
pub(super) fn loading(app: &AppWindow) {
    with_undo(|undo| {
        undo.show(
            app,
            Shown::Loading,
            UiMessage::plain("Loading message…"),
            "",
            None,
        );
    });
}

/// That draft is here, or it can't be had.
pub(super) fn loaded() {
    with_undo(|undo| {
        let shown = undo.shown.borrow().clone();
        if shown == Some(Shown::Loading) {
            undo.hide_notice();
        }
    });
}

/// What the notice says of a batch.
fn gesture_message(batch: &UndoableBatch) -> UiMessage {
    let count = batch.count;
    match (batch.kind, batch.conversations) {
        ("archive", true) => UiMessage::detail("{} conversations archived.", count),
        ("archive", false) => UiMessage::detail("{} messages archived.", count),
        ("trash", true) => UiMessage::detail("{} conversations moved to Trash.", count),
        ("trash", false) => UiMessage::detail("{} messages moved to Trash.", count),
        ("spam", true) => UiMessage::detail("{} conversations marked as spam.", count),
        ("spam", false) => UiMessage::detail("{} messages marked as spam.", count),
        ("move", true) => UiMessage::detail("{} conversations moved.", count),
        ("move", false) => UiMessage::detail("{} messages moved.", count),
        ("read", true) => UiMessage::detail("{} conversations marked as read.", count),
        ("read", false) => UiMessage::detail("{} messages marked as read.", count),
        ("unread", true) => UiMessage::detail("{} conversations marked as unread.", count),
        ("unread", false) => UiMessage::detail("{} messages marked as unread.", count),
        ("star", true) => UiMessage::detail("{} conversations starred.", count),
        ("star", false) => UiMessage::detail("{} messages starred.", count),
        (_, true) => UiMessage::detail("{} conversations unstarred.", count),
        (_, false) => UiMessage::detail("{} messages unstarred.", count),
    }
}

/// The most labels a notice names, and the most characters of each name.
const MAX_LABELS: usize = 4;
const MAX_LABEL_NAME: usize = 60;

/// What the window calls `labels`, each name once: two accounts can both have
/// a label of that name.
fn label_names(app: &AppWindow, state: &InboxState, labels: &[i64]) -> Vec<String> {
    let mut names = Vec::new();
    for label in labels
        .iter()
        .filter_map(|id| state.labels.iter().find(|label| label.id == *id))
    {
        let (mailbox, text) = label_category(label)
            .map_or_else(|| MailTitle::Text(label.name.clone()), MailTitle::Category)
            .ui();
        let name = app.global::<MailboxWords>().invoke_title(mailbox, text);
        let name = shown_words(&name, MAX_LABEL_NAME);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// What the notice says of labels put on mail (`added`) or taken off it.
fn labels_message(added: bool, names: &[String]) -> UiMessage {
    let mut shown = names[..names.len().min(MAX_LABELS)].join(", ");
    if names.len() > MAX_LABELS {
        shown.push('…');
    }
    match (added, names.len()) {
        // The label is gone already.
        (true, 0) => UiMessage::plain("Label added."),
        (false, 0) => UiMessage::plain("Label removed."),
        (true, 1) => UiMessage::detail("Label added: {}", shown),
        (false, 1) => UiMessage::detail("Label removed: {}", shown),
        (true, _) => UiMessage::detail("Labels added: {}", shown),
        (false, _) => UiMessage::detail("Labels removed: {}", shown),
    }
}

/// The app is ending: messages still waiting out their delay leave now
/// rather than at the next start, as far as `limit` allows. Without any time
/// left none begins to, as it would be cut off.
pub(super) fn send_before_exit(runtime: &tokio::runtime::Handle, limit: Duration) {
    with_undo(|undo| {
        let waiting = undo
            .pending
            .borrow()
            .iter()
            .filter(|pending| !pending.undone && pending.needs_permission.is_none())
            .map(|pending| pending.action_id)
            .collect::<Vec<_>>();
        let Some(core) = undo.state.borrow().core.clone() else {
            return;
        };
        if waiting.is_empty() || limit.is_zero() {
            return;
        }
        // The time limit is set inside the runtime, whose timer it needs.
        let _ = runtime.block_on(async {
            tokio::time::timeout(limit, async {
                for &action_id in &waiting {
                    let _ = core.send_now(action_id).await;
                }
                for &action_id in &waiting {
                    let _ = core.wait_for_send(action_id).await;
                }
            })
            .await
        });
    });
}

/// Whether a message is still on its way.
#[cfg(all(test, desktop))]
pub(super) fn sending_any() -> bool {
    let mut any = false;
    with_undo(|undo| any = !undo.pending.borrow().is_empty());
    any
}

pub(super) fn handed_over_finished(action_id: i64, result: Result<(), mail::NotSent>) {
    with_undo(|undo| undo.finished(action_id, result));
}

/// Messages may have been sent, now or before the app started: tell of each
/// until the user closes its notice.
pub(super) fn sends_uncertain(app: &AppWindow) {
    with_undo(|undo| {
        undo.uncertain.set(true);
        if undo.shown.borrow().is_none() {
            undo.ask_again(app);
        }
    });
}

/// The server refused some of the people messages go to, now or before the app
/// started: tell of each message until the user closes its notice.
pub(super) fn recipients_refused(app: &AppWindow) {
    with_undo(|undo| {
        undo.refused.set(true);
        if undo.shown.borrow().is_none() {
            undo.ask_again(app);
        }
    });
}

/// A composer tells that its message may have been sent.
pub(super) fn told_of_uncertain(action_id: i64) {
    with_undo(|undo| undo.told_of_uncertain(action_id));
}

/// Mail, a send or the accounts changed: the notice of a message that may have
/// been sent goes once that is over, as when it was sent again or deleted. So
/// does that of people the server refused.
pub(super) fn sends_changed() {
    with_undo(|undo| {
        let shown = undo.shown.borrow().clone();
        let over = match shown {
            Some(Shown::Uncertain { action_id, .. }) => undo
                .untold_uncertain()
                .is_some_and(|sends| sends.iter().all(|send| send.action_id != action_id)),
            Some(Shown::NotDelivered { message_id }) => undo
                .untold_refused()
                .is_some_and(|all| all.iter().all(|one| one.message_id != message_id)),
            _ => false,
        };
        if over {
            undo.hide_notice();
        }
    });
}

/// A question that was answered takes the focus with it when it closes, and
/// then no key reaches the mail view, Undo's neither. The view takes the keys
/// back once the question is gone, unless something else has them.
fn give_keys_back(app: &AppWindow) {
    let app = app.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        let Some(app) = app.upgrade() else {
            return;
        };
        let window = WindowInner::from_pub(app.window());
        window.ensure_tree_instantiated();
        let nothing_focused = window.focus_item.borrow().upgrade().is_none();
        if nothing_focused {
            let notice = app.global::<Notice>();
            notice.set_keys_back(notice.get_keys_back().wrapping_add(1));
        }
    });
}

impl Undo {
    /// Follow the send `action_id` of draft `draft_id` to its end. False
    /// without a mail store.
    fn watch(&self, action_id: i64, draft_id: i64, own: Option<composer::OwnSave>) -> bool {
        let Some(core) = self.state.borrow().core.clone() else {
            return false;
        };
        // A phone keeps the app running until the message is out.
        let awake = Awake::default();
        awake.hold();
        let gives_back = matches!(own, Some(composer::OwnSave::Changed(..)));
        self.pending.borrow_mut().push(Pending {
            action_id,
            draft_id,
            _files: gives_back.then(|| core.file_core().hold_draft_files(draft_id)),
            own,
            undone: false,
            needs_permission: None,
            awake: awake.clone(),
        });
        self.runtime.spawn(async move {
            let result = core.wait_for_send(action_id).await;
            awake.release();
            let _ = slint::invoke_from_event_loop(move || {
                with_undo(|undo| undo.finished(action_id, result));
            });
        });
        true
    }

    /// Show `message` about `shown`; `action` is what its button does.
    fn show(
        self: &Rc<Self>,
        app: &AppWindow,
        shown: Shown,
        message: UiMessage,
        action: &str,
        hide_after: Option<Duration>,
    ) {
        // The server can refuse a change before the notice of it shows.
        let some_failed = match &shown {
            Shown::Gesture { action_ids } if self.all_failed(action_ids) => {
                return self.show_failure(app);
            }
            Shown::Gesture { action_ids } | Shown::Block { action_ids, .. } => {
                self.some_failed(action_ids)
            }
            _ => false,
        };
        // A failure that the user hasn't closed comes back after this.
        if shown != Shown::Failed && *self.shown.borrow() == Some(Shown::Failed) {
            self.untold.set(true);
        }
        // So does why a conversation stayed.
        if let Some(Shown::Stayed(why)) = self.shown.borrow().as_ref()
            && shown != Shown::Stayed(why.clone())
        {
            let mut stayed = self.stayed.borrow_mut();
            if !stayed.contains(why) {
                stayed.insert(0, why.clone());
            }
        }
        let notice = app.global::<Notice>();
        notice.set_text(message);
        notice.set_note(UiMessage::EMPTY);
        notice.set_action(action.into());
        notice.set_error(matches!(action, "open-draft" | "edit-as-new"));
        notice.set_shown(true);
        *self.shown.borrow_mut() = Some(shown);
        let serial = self.serial.get().wrapping_add(1);
        self.serial.set(serial);
        match hide_after {
            Some(after) => {
                let weak = Rc::downgrade(self);
                self.hide
                    .start(slint::TimerMode::SingleShot, after, move || {
                        if let Some(undo) = weak.upgrade()
                            && undo.serial.get() == serial
                        {
                            undo.hide_notice();
                        }
                    });
            }
            None => self.hide.stop(),
        }
        if action == "undo" {
            give_keys_back(app);
        }
        if some_failed {
            self.note_failure(app);
        }
    }

    fn some_failed(&self, action_ids: &[i64]) -> bool {
        let failed = self.failed.borrow();
        action_ids.iter().any(|id| failed.action_ids.contains(id))
    }

    fn all_failed(&self, action_ids: &[i64]) -> bool {
        let failed = self.failed.borrow();
        !action_ids.is_empty() && action_ids.iter().all(|id| failed.action_ids.contains(id))
    }

    /// Say why changes failed, in a notice of its own.
    fn show_failure(self: &Rc<Self>, app: &AppWindow) {
        let message = failure_message(&self.failed.borrow().why);
        self.show(app, Shown::Failed, message, "", None);
        self.untold.set(false);
    }

    /// Say it in the second line of the notice that shows, which then stays
    /// until the user closes it.
    fn note_failure(&self, app: &AppWindow) {
        let message = failure_message(&self.failed.borrow().why);
        app.global::<Notice>().set_note(message);
        self.hide.stop();
        self.untold.set(false);
    }

    fn hide_notice(self: &Rc<Self>) {
        self.hide.stop();
        let gone = self.shown.take();
        self.saves_read(gone.as_ref());
        if let Some(app) = self.app.upgrade() {
            app.global::<Notice>().set_shown(false);
            if self.untold.get() {
                self.show_failure(&app);
            } else {
                self.failed.borrow_mut().action_ids.clear();
                self.ask_again(&app);
                self.show_saves();
                let why = self.stayed.borrow().first().cloned();
                if let Some(why) = why.filter(|_| self.shown.borrow().is_none()) {
                    self.tell_stayed(&app, why, true);
                }
            }
        }
    }

    /// Say why a conversation wasn't archived with the answer to it, or with
    /// `now` unset keep that for later.
    fn tell_stayed(self: &Rc<Self>, app: &AppWindow, why: mail::Acted, now: bool) {
        let shown = Shown::Stayed(why.clone());
        self.stayed.borrow_mut().retain(|other| *other != why);
        if !now {
            if self.shown.borrow().as_ref() != Some(&shown) {
                self.stayed.borrow_mut().push(why);
            }
            return;
        }
        // Each stays as long as the one Archive shows.
        let (reason, hide_after) = match &why {
            mail::Acted::NoArchive(address) => (no_archive(address), None),
            _ => (not_allowed_message(), Some(ANSWER_NOTICE_FOR)),
        };
        self.show(
            app,
            shown,
            UiMessage::plain("Message sent."),
            "",
            hide_after,
        );
        app.global::<Notice>().set_note(reason);
    }

    /// The notice's Close button.
    fn dismiss(self: &Rc<Self>) {
        let shown = self.shown.borrow().clone();
        match shown {
            Some(Shown::Permission(request)) if self.consenting.get() == Some(request) => {
                self.cancel_allow()
            }
            Some(Shown::Permission(request)) => self.decline(request),
            Some(Shown::Uncertain { action_id, .. }) => self.told_of_uncertain(action_id),
            Some(Shown::NotDelivered { message_id }) => self.told_of_refused(message_id),
            Some(Shown::Moved(moved)) => self.told_of(moved),
            Some(Shown::Overruled(events, outcome)) => {
                self.overruled
                    .borrow_mut()
                    .retain(|other| other.outcome != outcome || !events.contains(&other.event_id));
                self.hide_notice();
            }
            Some(Shown::Saving) => self.close_saves(),
            _ => self.hide_notice(),
        }
    }

    /// The user has read which drafts moved.
    fn told_of(self: &Rc<Self>, moved: MovedDrafts) {
        self.moved.borrow_mut().retain(|other| *other != moved);
        if let Some(core) = self.state.borrow().core.clone() {
            let core = core.file_core();
            self.runtime.spawn(async move {
                if let Err(error) = core.told_of_moved_drafts(moved).await {
                    tracing::warn!(%error, "the notice of moved drafts comes back");
                }
            });
        }
        self.hide_notice();
    }

    /// The notice's button: take back what it tells of, or open the draft
    /// of a message that could not be sent.
    fn act(self: &Rc<Self>) {
        let (Some(app), Some(shown)) = (self.app.upgrade(), self.shown.borrow().clone()) else {
            return;
        };
        let action = app.global::<Notice>().get_action();
        match (action.as_str(), shown) {
            (
                "undo",
                Shown::Send {
                    action_id,
                    draft_id,
                },
            ) => self.undo_send(&app, action_id, draft_id),
            ("undo", Shown::Gesture { action_ids }) => self.undo_gesture(&app, action_ids),
            (
                "undo",
                Shown::Block {
                    address,
                    action_ids,
                },
            ) => self.undo_block(&app, address, action_ids),
            ("undo", Shown::Ignore(done)) => self.undo_ignore(&app, done),
            ("undo", Shown::Import { added }) => self.undo_import(&app, added),
            ("open-draft", Shown::Send { draft_id, .. }) => {
                self.hide_notice();
                composer::reopen_draft(draft_id);
            }
            (
                "open-draft",
                Shown::Uncertain {
                    action_id,
                    draft_id,
                },
            ) => {
                if composer::reopen_draft(draft_id) {
                    self.told_of_uncertain(action_id);
                }
            }
            ("edit-as-new", Shown::NotDelivered { message_id }) => {
                if composer::edit_refused(message_id) {
                    self.told_of_refused(message_id);
                }
            }
            ("show-calendar", Shown::SavedOutOfView(id)) => {
                self.hide_notice();
                app.invoke_calendar_toggle_agenda_filter(id as i32, true);
            }
            ("allow-send", Shown::Permission(request)) => self.allow(&app, request),
            ("cancel-allow", Shown::Permission(_)) => self.cancel_allow(),
            ("cancel-save", Shown::Saving) => self.cancel_saves(),
            _ => {}
        }
    }

    /// The sends the user hasn't been told may have gone out, oldest first.
    fn untold_uncertain(&self) -> Option<Vec<flectar_mail_core::models::UncertainSend>> {
        let core = self.state.borrow().core.clone()?;
        self.runtime
            .block_on(core.file_core().untold_uncertain_sends())
            .inspect_err(|error| tracing::warn!(%error, "could not read which sends may be out"))
            .ok()
    }

    /// The oldest send the user hasn't been told may have gone out.
    fn show_uncertain(self: &Rc<Self>, app: &AppWindow) {
        let Some(sends) = self.untold_uncertain() else {
            return;
        };
        let Some(send) = sends.into_iter().next() else {
            self.uncertain.set(false);
            return;
        };
        let subject = flectar_mail_core::mime::without_bidi_controls(&send.subject);
        let subject = subject.replace(char::is_control, " ");
        let message = match subject.trim() {
            "" => mail::NotSent::MayBeOut.message(),
            subject => UiMessage::detail(
                "“{}” may already have been sent. If you send it again, it may arrive twice. Your draft is kept.",
                subject,
            ),
        };
        let shown = Shown::Uncertain {
            action_id: send.action_id,
            draft_id: send.draft_id,
        };
        self.show(app, shown, message, "open-draft", None);
    }

    /// The event told of first, with the others of its kind when they are
    /// many.
    fn show_overruled(self: &Rc<Self>, app: &AppWindow) {
        let (message, shown) = {
            let overruled = self.overruled.borrow();
            let Some(first) = overruled.first() else {
                return;
            };
            let alike: Vec<_> = overruled
                .iter()
                .filter(|other| other.outcome == first.outcome)
                .map(|other| other.event_id)
                .collect();
            if alike.len() < MANY_OVERRULED {
                (
                    overruled_message(app, &first.title, first.outcome),
                    Shown::Overruled(vec![first.event_id], first.outcome),
                )
            } else {
                (
                    overruled_many_message(alike.len(), first.outcome),
                    Shown::Overruled(alike, first.outcome),
                )
            }
        };
        self.show(app, shown, message, "", None);
    }

    /// The user has read that this send may have gone out.
    fn told_of_uncertain(self: &Rc<Self>, action_id: i64) {
        if let Some(core) = self.state.borrow().core.clone()
            && let Err(error) = self
                .runtime
                .block_on(core.file_core().told_of_uncertain_send(action_id))
        {
            tracing::warn!(%error, "the notice of a send that may be out comes back");
            // Not right away, or its Close button would do nothing.
            self.uncertain.set(false);
        }
        self.hide_uncertain(action_id);
    }

    fn hide_uncertain(self: &Rc<Self>, action_id: i64) {
        let shows = matches!(
            &*self.shown.borrow(),
            Some(Shown::Uncertain { action_id: shown, .. }) if *shown == action_id
        );
        if shows {
            self.hide_notice();
        }
    }

    /// The messages the user hasn't been told that the server refused some
    /// people of, oldest first.
    fn untold_refused(&self) -> Option<Vec<flectar_mail_core::models::PartlyRefused>> {
        let core = self.state.borrow().core.clone()?;
        self.runtime
            .block_on(core.file_core().untold_refused_recipients())
            .inspect_err(|error| tracing::warn!(%error, "could not read whom the server refused"))
            .ok()
    }

    /// The oldest of them.
    fn show_refused(self: &Rc<Self>, app: &AppWindow) {
        let Some(messages) = self.untold_refused() else {
            return;
        };
        let Some(message) = messages.into_iter().next() else {
            self.refused.set(false);
            return;
        };
        let shown = Shown::NotDelivered {
            message_id: message.message_id,
        };
        let text = crate::refused_recipients::notice(&message.recipients);
        self.show(app, shown, text, "edit-as-new", None);
    }

    /// The user has read whom the server refused of this message.
    fn told_of_refused(self: &Rc<Self>, message_id: i64) {
        if let Some(core) = self.state.borrow().core.clone()
            && let Err(error) = self
                .runtime
                .block_on(core.file_core().told_of_refused_recipients(message_id))
        {
            tracing::warn!(%error, "the notice of refused recipients comes back");
            // Not right away, or its Close button would do nothing.
            self.refused.set(false);
        }
        if *self.shown.borrow() == Some(Shown::NotDelivered { message_id }) {
            self.hide_notice();
        }
    }

    fn undo_send(self: &Rc<Self>, app: &AppWindow, action_id: i64, draft_id: i64) {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        let shown = Shown::Send {
            action_id,
            draft_id,
        };
        match self.runtime.block_on(core.cancel_send(action_id)) {
            Ok(true) => {
                let mut own = None;
                if let Some(pending) = self
                    .pending
                    .borrow_mut()
                    .iter_mut()
                    .find(|pending| pending.action_id == action_id)
                {
                    pending.undone = true;
                    own = pending.own.take();
                }
                self.hide_notice();
                composer::reopen_unsent(draft_id, own);
            }
            // Already on its way: its end comes as usual.
            Ok(false) => self.show(
                app,
                shown,
                UiMessage::plain("This message has already been sent."),
                "",
                None,
            ),
            Err(error) => self.show(
                app,
                shown,
                UiMessage::detail("Could not take the message back: {}", error),
                "",
                None,
            ),
        }
    }

    fn undo_gesture(self: &Rc<Self>, app: &AppWindow, action_ids: Vec<i64>) {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        // The mail list follows the core's update of the mail put back.
        self.take_back(app, async move {
            let undone = core.undo_actions(action_ids).await;
            undone.map_err(|error| not_undone(&error))
        });
    }

    fn undo_block(self: &Rc<Self>, app: &AppWindow, address: String, action_ids: Vec<i64>) {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        if let Err(error) = self.runtime.block_on(core.unblock_sender(&address)) {
            let message = UiMessage::detail("Could not undo: {}", error);
            self.taken_back(self.serial.get(), Err(message));
            return;
        }
        crate::block_sender::unblocked(&address);
        self.take_back(app, async move {
            if action_ids.is_empty() {
                return Ok(true);
            }
            let undone = core.undo_actions(action_ids).await;
            undone.map_err(|error| not_undone(&error))
        });
    }

    fn undo_ignore(
        self: &Rc<Self>,
        app: &AppWindow,
        done: flectar_mail_core::ignored_mail::Ignoring,
    ) {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        // The marks in the list follow the core's update of its mail.
        let core = core.file_core();
        self.take_back(app, async move {
            let undone = core.undo_ignore(done).await;
            undone.map(|()| true).map_err(|error| not_undone(&error))
        });
    }

    fn undo_import(self: &Rc<Self>, app: &AppWindow, added: Vec<i64>) {
        let core = self
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::file_core);
        let Some(core) = core else {
            return;
        };
        self.take_back(app, async move {
            let undone = core.undo_event_import(added).await;
            undone.map(|()| true).map_err(|error| not_undone(&error))
        });
    }

    /// Run `undo` beside the window, as a lot of mail takes a while to go
    /// back. Until it has, the notice stays, without its button.
    fn take_back(
        self: &Rc<Self>,
        app: &AppWindow,
        undo: impl Future<Output = Result<bool, UiMessage>> + Send + 'static,
    ) {
        self.hide.stop();
        app.global::<Notice>().set_action("".into());
        let serial = self.serial.get();
        self.runtime.spawn(async move {
            let result = undo.await;
            let _ = slint::invoke_from_event_loop(move || {
                with_undo(|undo| undo.taken_back(serial, result));
            });
        });
    }

    /// What the notice `serial` told of is taken back, or could not be.
    fn taken_back(self: &Rc<Self>, serial: u64, result: Result<bool, UiMessage>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let message = match result {
            Ok(true) => {
                // Another notice may have taken its place.
                if self.serial.get() == serial {
                    self.hide_notice();
                }
                return;
            }
            Ok(false) => UiMessage::plain("This can no longer be undone."),
            Err(message) => message,
        };
        self.show(&app, Shown::Note, message, "", Some(ANSWER_NOTICE_FOR));
    }

    /// A message left, or could not.
    fn finished(self: &Rc<Self>, action_id: i64, result: Result<(), mail::NotSent>) {
        let ended = {
            let mut pending = self.pending.borrow_mut();
            pending
                .iter()
                .position(|pending| pending.action_id == action_id)
                .map(|index| pending.remove(index))
        };
        let (Some(ended), Some(app)) = (ended, self.app.upgrade()) else {
            return;
        };
        // It went out after all, as with a permission given on another device,
        // or it won't.
        let asked = ended
            .needs_permission
            .is_some_and(|request| self.stop_asking(action_id, request));
        if ended.undone {
            return;
        }
        let _ = refresh_from_source(&app, &self.state, &self.runtime, true, &[]);
        let archived = result
            .is_ok()
            .then(|| composer::sent(ended.draft_id, action_id))
            .flatten()
            .filter(|archived| !archived.action_ids.is_empty());
        let stayed = (result.is_ok() && archived.is_none())
            .then(|| composer::not_archived(action_id))
            .flatten();
        let shown = Shown::Send {
            action_id,
            draft_id: ended.draft_id,
        };
        let showing = asked || self.shown.borrow().as_ref() == Some(&shown);
        match result {
            // Not to everyone, which the notice that comes now says.
            Ok(())
                if showing
                    && self.untold_refused().is_some_and(|all| {
                        all.iter().any(|one| one.message_id == ended.draft_id)
                    }) =>
            {
                self.refused.set(true);
                self.stayed.borrow_mut().extend(stayed);
                self.hide_notice();
            }
            // As for a message that had no delay.
            Ok(()) if showing && archived.is_some() => {
                if let Some(archived) = archived {
                    let message = gesture_message(&archived.batch);
                    let action_ids = archived.action_ids;
                    self.show(
                        &app,
                        Shown::Gesture { action_ids },
                        message,
                        "undo",
                        Some(GESTURE_NOTICE_FOR),
                    );
                }
            }
            Ok(()) if stayed.is_some() => {
                if let Some(why) = stayed {
                    let free = showing || self.shown.borrow().is_none();
                    self.tell_stayed(&app, why, free);
                }
            }
            Ok(()) if showing => self.show(
                &app,
                shown,
                UiMessage::plain("Message sent."),
                "",
                Some(SENT_NOTICE_FOR),
            ),
            Ok(()) => {}
            // A notice of its own, that comes back until the user closes it.
            Err(mail::NotSent::MayBeOut) => {
                self.uncertain.set(true);
                if showing {
                    self.hide_notice();
                } else if self.shown.borrow().is_none() {
                    self.ask_again(&app);
                }
            }
            // The draft stays in Drafts to fix and send again.
            Err(error) => self.show(&app, shown, error.message(), "open-draft", None),
        }
    }
}
