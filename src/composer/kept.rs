//! Keeps a message while it's written, so that nothing written is lost however the app ends
//! (#1377, #1524).
//!
//! A moment after the last change, and every few seconds while someone types on, the core
//! notes the message on this device. A change starts the wait, so nothing runs while nothing
//! changes. The window's thread only copies the text and hands it over. The rest, from telling
//! whether anything was written to the HTML and the disk, runs off it. Pictures, attached files
//! and the original below a reply go to disk once. A note that fails is tried again for as long
//! as the message is open.
//!
//! An account that keeps its drafts on its server also gets a real draft there now and then,
//! and when a phone's app is hidden. Where it isn't time for the next upload yet, the core's
//! queue does it later, as this composer may not get to it. It is the message's own draft from
//! then on, which later saves update and discarding the message takes back.

use super::*;
use base64::Engine;
use flectar_mail_core::DraftHold;
use flectar_mail_core::error::CoreError;
use flectar_mail_core::models::{DraftAttachmentIn, MissingFile};
use flectar_mail_core::open_messages::{OpenMessage, OpenNote, OpenParts, OpenSave, without_names};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// How long a message rests before it is written.
const PAUSE: Duration = Duration::from_millis(1500);
/// The longest that typing without a pause goes unwritten.
const WRITE_AT_LEAST_EVERY: Duration = Duration::from_secs(10);
/// How often a message that changes goes to the account's Drafts on its server.
const UPLOAD_EVERY: Duration = Duration::from_secs(3 * 60);
/// A message whose files are larger goes there only as a phone's app is hidden, and not on a
/// metered connection, since each time sends them all again.
const LARGEST_UPLOADED_OFTEN: u64 = 2 * 1024 * 1024;
/// How long after a note that failed the next try waits, twice as long each time.
const FIRST_RETRY_AFTER: Duration = Duration::from_secs(2);
const RETRY_AT_LEAST_EVERY: Duration = Duration::from_secs(60);
/// The composer says so when this many notes in a row failed.
const FAILURES_TOLD: u32 = 3;
/// How long the window waits for the draft that a message took the place of, whose text may
/// have to come from the server.
const DRAFT_BEFORE_WAIT: Duration = Duration::from_secs(2);

/// What a composer keeps of its message, and what for.
#[derive(Default)]
pub(super) struct Kept {
    /// Goes off when the next thing may be due, and rests when nothing is.
    timer: Timer,
    /// The message is looked after: its composer is open, and on a phone the app on the
    /// screen.
    awake: Cell<bool>,
    /// Names the message to the core, from the first time it's written.
    key: RefCell<Option<String>>,
    /// The message as it was when last handed over, and when last handed over for the server.
    written: RefCell<Option<Stamp>>,
    uploaded: RefCell<Option<Stamp>>,
    /// The last change, and the first one since the message was last handed over.
    changed_at: Cell<Option<Instant>>,
    unwritten_since: Cell<Option<Instant>>,
    /// The last note was a passing one, which a power cut may take. Once the message rests,
    /// it is written again to stay.
    passing: Cell<bool>,
    /// When it last went to the server, or will by the queue.
    uploaded_at: Cell<Option<Instant>>,
    /// Counts the originals the message had below it, and the current one for the writer.
    quotes: Cell<u64>,
    quote: RefCell<Option<Arc<ComposeQuote>>>,
    /// A reopened draft, or a message edited as new, as it opened.
    opened: RefCell<Option<Arc<AsOpened>>>,
    job: RefCell<Option<tokio::task::JoinHandle<()>>>,
    /// How many notes in a row failed, when the next may be tried, and what the composer says
    /// about it.
    failures: Cell<u32>,
    retry_at: Cell<Option<Instant>>,
    failure_shown: RefCell<Option<crate::LocalizedMessage>>,
    /// The kinds of the notes so far.
    #[cfg(all(test, desktop))]
    notes: RefCell<Vec<OpenNote>>,
    shared: Arc<Mutex<Shared>>,
}

/// What the writer leaves for the composer and for its own next turn.
#[derive(Default)]
struct Shared {
    /// The parts the core has.
    parts: HashSet<String>,
    /// The core has a note of the message.
    noted: bool,
    /// Where the message's draft is now, until the composer takes note.
    saved: Option<SavedAs>,
    /// How the last note went, until the composer takes note.
    ended: Option<Result<(), String>>,
    /// The last one didn't make it to a draft it was meant for.
    not_uploaded: bool,
    /// What discarding the message takes back.
    draft: Option<OwnSave>,
}

/// Whether a note also goes to the account's Drafts on its server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Upload {
    No,
    Now,
    /// By the core's queue, this long from now.
    In(Duration),
}

/// Draft `draft_id` as it is now, to give back later.
async fn draft_as_it_is(
    store: &flectar_mail_core::Core,
    draft_id: i64,
) -> Result<OpenMessage, CoreError> {
    Ok(OpenMessage {
        draft: store.get_draft(draft_id).await?,
        unfinished: store.unfinished_recipients(draft_id).await?,
        missing_files: store.missing_files(draft_id).await?,
    })
}

enum SavedAs {
    Draft(i64, DraftHold),
    /// Its own draft went with the last of what was written.
    Nothing,
}

/// A draft saved without being asked.
pub(crate) enum OwnSave {
    /// It is new.
    New(i64),
    /// It was there, as it was before.
    Changed(i64, Box<OpenMessage>),
}

/// Tells whether a message changed, for the price of its short fields.
#[derive(Clone, PartialEq)]
struct Stamp {
    account_id: i32,
    fields: [SharedString; 5],
    receipt: bool,
    importance: i32,
    plain_text: bool,
    text: u64,
    quote: u64,
    files: Vec<(PathBuf, u64)>,
    links: Vec<(u64, bool)>,
    missing: usize,
    shrinking: bool,
}

/// A saved draft, or a message edited as new, as its composer opened it: until it differs,
/// there is nothing to keep.
#[derive(Clone)]
struct AsOpened {
    /// The recipients with the sender's automatic copies, which are told apart only once the
    /// account's preferences are here.
    fields: [String; 4],
    files: Vec<(PathBuf, u64)>,
    links: Vec<(u64, bool)>,
    missing_files: Vec<MissingFile>,
    account_id: i32,
    sender: String,
    receipt: bool,
    importance: i32,
    plain_text: bool,
    quote: u64,
    document: Arc<RichComposeDocument>,
}

impl AsOpened {
    fn is_as(&self, other: &Self) -> bool {
        self.fields
            .iter()
            .zip(&other.fields)
            .all(|(field, other)| field.trim() == other.trim())
            && self.files == other.files
            && self.links == other.links
            && self.missing_files == other.missing_files
            && self.account_id == other.account_id
            && self.sender.eq_ignore_ascii_case(&other.sender)
            && self.receipt == other.receipt
            && self.importance == other.importance
            && self.plain_text == other.plain_text
            && self.quote == other.quote
            && self.document.is_as(&other.document)
    }
}

/// What a message starts out as.
enum Start {
    /// A reply, a forward or a message of the user's own.
    Written(Option<OpenedDraft>),
    /// A saved draft, or a message edited as new.
    Opened(Arc<AsOpened>),
}

/// A message as it was at one moment, for the writer.
struct Moment {
    key: String,
    start: Start,
    now: AsOpened,
    /// Without its text, and without the copies the composer added.
    written: OpenedDraft,
    quote: Option<(u64, Arc<ComposeQuote>)>,
    foreign: Option<Arc<draft_text::ForeignDraft>>,
    links: Option<(String, String)>,
    signature: Option<String>,
    shrunk: HashMap<u64, Arc<[u8]>>,
    attachments: Vec<DraftAttachmentIn>,
    missing_files: Vec<MissingFile>,
    intent: ComposeIntent,
    account_id: i64,
    upload: Upload,
    note: OpenNote,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ComposeSession {
    /// Looks after the message from now on.
    pub(super) fn start_keeping(self: &Rc<Self>) {
        self.kept.uploaded_at.set(Some(Instant::now()));
        self.kept.awake.set(true);
        // It may open with something to keep, as from another app.
        self.message_changed();
    }

    /// Something in the message may have changed: it is looked at once it rests.
    pub(super) fn message_changed(self: &Rc<Self>) {
        let kept = &self.kept;
        if !kept.awake.get() {
            return;
        }
        let now = Instant::now();
        kept.changed_at.set(Some(now));
        if kept.unwritten_since.get().is_none() {
            kept.unwritten_since.set(Some(now));
        }
        // The end of a note that is being written looks for itself.
        if !self.is_writing() {
            self.look_when_due();
        }
    }

    /// Looks at the message when it rested, or was typed in long enough, and not before a note
    /// that failed may be tried again.
    fn look_when_due(self: &Rc<Self>) {
        let kept = &self.kept;
        let rested = kept.changed_at.get().map(|at| at + PAUSE);
        let long_enough = kept
            .unwritten_since
            .get()
            .map(|since| since + WRITE_AT_LEAST_EVERY);
        if let Some(due) = rested.into_iter().chain(long_enough).min() {
            self.look_at(kept.retry_at.get().map_or(due, |retry| due.max(retry)));
        }
    }

    fn look_at(self: &Rc<Self>, due: Instant) {
        let weak = Rc::downgrade(self);
        let wait = due.saturating_duration_since(Instant::now());
        self.kept
            .timer
            .start(slint::TimerMode::SingleShot, wait, move || {
                if let Some(session) = weak.upgrade() {
                    session.look_for_changes();
                }
            });
    }

    /// Whether a note is on its way. One that said how it went is done.
    fn is_writing(&self) -> bool {
        self.kept
            .job
            .borrow()
            .as_ref()
            .is_some_and(|job| !job.is_finished())
            && lock(&self.kept.shared).ended.is_none()
    }

    /// The message below the text changed.
    pub(super) fn quote_changed(&self) {
        self.kept.quotes.set(self.kept.quotes.get() + 1);
        *self.kept.quote.borrow_mut() = None;
        if let Some(session) = self.this.upgrade() {
            session.message_changed();
        }
    }

    /// The composer opened a saved draft, or a message to edit as new, which is as it was until
    /// something differs.
    pub(super) fn opened_whole(&self, host: &HostRef) {
        *self.kept.opened.borrow_mut() = Some(Arc::new(self.as_now(host)));
    }

    /// The account's preferences are here, with the sender the message opens with: another one
    /// than it had when that can't send any more.
    pub(super) fn opened_with_sender(&self, sender: &str) {
        self.also_opened_with(|opened| opened.sender = sender.to_owned());
    }

    /// The copies mail from its sender starts with went into the message, which is how it
    /// opens too.
    pub(super) fn opened_with_copies(&self, copies: &flectar_mail_core::models::AutomaticCopies) {
        self.also_opened_with(|opened| {
            let [to, cc, bcc, _] = &mut opened.fields;
            (*cc, *bcc, _) =
                automatic_copies::apply(to, cc, bcc, &automatic_copies::Added::default(), copies);
        });
    }

    /// The files of the message edited as new that `arrived`, of which it took `added`.
    pub(super) fn opened_with_files(&self, arrived: &[MissingFile], added: Vec<(PathBuf, u64)>) {
        self.also_opened_with(|opened| {
            opened.missing_files.retain(|file| !arrived.contains(file));
            opened.files.extend(added);
        });
    }

    fn also_opened_with(&self, with: impl FnOnce(&mut AsOpened)) {
        if let Some(opened) = self.kept.opened.borrow_mut().as_mut() {
            with(Arc::make_mut(opened));
        }
    }

    /// Whether the message is as it opened, for one that remembers all of that.
    pub(super) fn is_as_opened(&self, host: &HostRef) -> Option<bool> {
        let opened = self.kept.opened.borrow();
        Some(self.as_now(host).is_as(opened.as_ref()?))
    }

    /// The key a save takes the message over by, if any of it is kept.
    pub(super) fn kept_key(&self) -> Option<String> {
        self.kept.key.borrow().clone()
    }

    /// Whether there is a message here to keep: a signature isn't one, and one being sent is
    /// a draft already.
    fn keeps(&self, host: &HostRef) -> bool {
        !self.disposed.get()
            && self.signature_target.borrow().is_none()
            && self.send_action.get().is_none()
            && !host.ui().get_sending()
    }

    /// Writes what is due, and waits for what is due next. With nothing left to do, nothing
    /// runs until the next change.
    pub(super) fn look_for_changes(self: &Rc<Self>) {
        let kept = &self.kept;
        // The end of a note looks again, and takes note of how it went.
        if !kept.awake.get() || self.is_writing() {
            return;
        }
        self.take_note_of_saves();
        kept.timer.stop();
        let Some(host) = self.host().filter(|host| self.keeps(host)) else {
            return;
        };
        let stamp = Some(self.stamp(&host));
        let now = Instant::now();
        let rests = kept.changed_at.get().is_none_or(|at| now >= at + PAUSE);
        if *kept.written.borrow() != stamp {
            let since = kept.unwritten_since.get().unwrap_or(now);
            kept.unwritten_since.set(Some(since));
            if let Some(retry) = kept.retry_at.get().filter(|&at| now < at) {
                self.look_at(retry);
            } else if rests {
                self.keep(&host, Upload::No, OpenNote::Settled);
            } else if now >= since + WRITE_AT_LEAST_EVERY {
                self.keep(&host, Upload::No, OpenNote::Passing);
            } else {
                self.look_when_due();
            }
            return;
        }
        // Whatever changed was changed back, or is written.
        kept.unwritten_since.set(None);
        if kept.passing.get() {
            if rests {
                self.keep(&host, Upload::No, OpenNote::Settled);
            } else {
                self.look_when_due();
            }
        } else if self.may_upload()
            && *kept.uploaded.borrow() != stamp
            && lock(&kept.shared).noted
            && self.size() <= LARGEST_UPLOADED_OFTEN
        {
            match self.next_upload() {
                Some(due) if now < due => self.look_at(due),
                _ => self.keep(&host, Upload::Now, OpenNote::Settled),
            }
        }
    }

    /// When the account's server may get the message again. One that waits in the core's queue
    /// takes the latest along until it goes.
    fn next_upload(&self) -> Option<Instant> {
        let last = self.kept.uploaded_at.get()?;
        Some(if last > Instant::now() {
            last
        } else {
            last + UPLOAD_EVERY
        })
    }

    /// Whether the message may be saved as a draft without being asked. One an agent asked to
    /// send would no longer be the agent's, which is for the user to do.
    fn may_upload(&self) -> bool {
        #[cfg(desktop)]
        let asked_by_agent = self.reviewing.get().is_some();
        #[cfg(not(desktop))]
        let asked_by_agent = false;
        !asked_by_agent
    }

    /// The bytes of the message's files and pictures.
    fn size(&self) -> u64 {
        let files = self.attached_files().iter().map(|(.., size)| size).sum();
        self.photos
            .image_bytes(&self.document.borrow())
            .saturating_add(files)
    }

    /// How the account's server gets the message as a phone's app is hidden: at most as often
    /// as at other times once it has a version, for which the queue waits, and large files only
    /// where data isn't paid for and at once, as nobody knows what the connection is later.
    #[cfg_attr(not(any(test, mobile)), allow(dead_code))]
    pub(super) fn upload_when_hidden(&self, metered: bool) -> Upload {
        let kept = &self.kept;
        let small = self.size() <= LARGEST_UPLOADED_OFTEN;
        let wait = self
            .next_upload()
            .filter(|_| kept.uploaded.borrow().is_some())
            .map(|due| due.saturating_duration_since(Instant::now()))
            .filter(|wait| !wait.is_zero());
        match wait {
            None if small || !metered => Upload::Now,
            Some(wait) if small => Upload::In(wait),
            _ => Upload::No,
        }
    }

    /// Keeps the message as it is now, and with `upload` saves it as a draft where the
    /// account's drafts are on its server too.
    pub(super) fn keep_now(self: &Rc<Self>, upload: Upload) {
        self.settle_kept();
        let Some(host) = self.host().filter(|host| self.keeps(host)) else {
            return;
        };
        let now = Some(self.stamp(&host));
        let written = *self.kept.written.borrow() == now && !self.kept.passing.get();
        let uploaded = *self.kept.uploaded.borrow() == now;
        if !written || upload != Upload::No && !uploaded {
            self.keep(&host, upload, OpenNote::Settled);
        }
    }

    fn keep(self: &Rc<Self>, host: &HostRef, upload: Upload, note: OpenNote) {
        let Some(composers) = self.composers() else {
            return;
        };
        let Some(core) = composers.core() else {
            return;
        };
        let kept = &self.kept;
        let stamp = self.stamp(host);
        let upload = if self.may_upload() {
            upload
        } else {
            Upload::No
        };
        let key = kept
            .key
            .borrow_mut()
            .get_or_insert_with(|| core.file_core().open_message())
            .clone();
        let moment = self.moment(&composers, host, key, upload, note);
        kept.unwritten_since.set(None);
        kept.passing.set(note == OpenNote::Passing);
        #[cfg(all(test, desktop))]
        kept.notes.borrow_mut().push(note);
        let uploaded_at = match upload {
            Upload::No => None,
            Upload::Now => Some(Instant::now()),
            Upload::In(wait) => Some(Instant::now() + wait),
        };
        if uploaded_at.is_some() {
            kept.uploaded_at.set(uploaded_at);
            *kept.uploaded.borrow_mut() = Some(stamp.clone());
        }
        *kept.written.borrow_mut() = Some(stamp);
        let shared = Arc::clone(&kept.shared);
        let runtime = composers.runtime.clone();
        // A phone's app that isn't on the screen is given the time for this.
        #[cfg(background_checks)]
        let awake = (upload != Upload::No || !kept.awake.get()).then(crate::platform::stay_awake);
        let job = composers.runtime.spawn_blocking(move || {
            let ended = moment.write(&core, &runtime, &shared);
            if let Err(error) = &ended {
                let error = without_names(error);
                tracing::warn!(%error, "could not keep a message being written");
            }
            let mut shared = lock(&shared);
            if ended.is_err() {
                // All of it is given again.
                shared.parts.clear();
            }
            shared.ended = Some(ended.map_err(|error| error.to_string()));
            drop(shared);
            // Something may be due since then, or again. Without an event loop, as when the app
            // ends, nobody waits for that.
            let _ = slint::invoke_from_event_loop(look_again);
            #[cfg(background_checks)]
            drop(awake);
        });
        *kept.job.borrow_mut() = Some(job);
    }

    /// As if the wait after a failed note were over.
    #[cfg(all(test, desktop))]
    pub(super) fn retry_now(&self) {
        assert!(self.kept.retry_at.take().is_some());
    }

    /// As if someone had been typing on for long.
    #[cfg(all(test, desktop))]
    pub(super) fn typed_for_long(self: &Rc<Self>) {
        self.message_changed();
        let long_ago = Instant::now().checked_sub(WRITE_AT_LEAST_EVERY).unwrap();
        self.kept.unwritten_since.set(Some(long_ago));
        self.look_for_changes();
    }

    /// As if the message had rested since the last change.
    #[cfg(all(test, desktop))]
    pub(super) fn rests(self: &Rc<Self>) {
        self.kept.changed_at.set(None);
        self.look_for_changes();
    }

    /// As if nothing had changed for long.
    #[cfg(all(test, desktop))]
    pub(super) fn kept_is_quiet(&self) {
        self.kept.timer.stop();
        self.kept.changed_at.set(None);
        self.kept.unwritten_since.set(None);
    }

    /// As if the last upload were long ago.
    #[cfg(all(test, desktop))]
    pub(super) fn uploaded_long_ago(&self) {
        let long_ago = Instant::now().checked_sub(UPLOAD_EVERY).unwrap();
        self.kept.uploaded_at.set(Some(long_ago));
    }

    /// Whether something is due later, and when.
    #[cfg(all(test, desktop))]
    pub(super) fn next_look(&self) -> Option<Duration> {
        let timer = &self.kept.timer;
        timer.running().then(|| timer.interval())
    }

    /// The kinds of the notes since this was last asked.
    #[cfg(all(test, desktop))]
    pub(super) fn take_notes(&self) -> Vec<OpenNote> {
        self.kept.notes.take()
    }

    /// Whether the message is looked after.
    #[cfg(all(test, desktop))]
    pub(super) fn is_looked_after(&self) -> bool {
        self.kept.awake.get()
    }

    /// Waits for what is being written of the message, so that a save or a discard comes
    /// after it.
    pub(super) fn settle_kept(&self) {
        let job = self.kept.job.borrow_mut().take();
        if let (Some(job), Some(composers)) = (job, self.composers()) {
            let _ = composers.runtime.block_on(job);
        }
        self.take_note_of_saves();
    }

    /// The message has a draft since it was last saved here, or lost its own, or it couldn't
    /// be kept.
    pub(super) fn take_note_of_saves(&self) {
        let (saved, ended, not_uploaded) = {
            let mut shared = lock(&self.kept.shared);
            (
                shared.saved.take(),
                shared.ended.take(),
                std::mem::take(&mut shared.not_uploaded),
            )
        };
        match saved {
            Some(SavedAs::Draft(draft_id, hold)) => {
                self.intent.borrow_mut().draft_id = Some(draft_id);
                *self.draft_hold.borrow_mut() = Some(hold);
            }
            Some(SavedAs::Nothing) => {
                self.intent.borrow_mut().draft_id = None;
                *self.draft_hold.borrow_mut() = None;
            }
            None => {}
        }
        if not_uploaded {
            *self.kept.uploaded.borrow_mut() = None;
        }
        if ended.is_some() {
            // It is done, so that a change from now on starts the wait.
            self.kept.job.take();
        }
        match ended {
            Some(Ok(())) => {
                self.kept.failures.set(0);
                self.kept.retry_at.set(None);
                #[cfg(desktop)]
                if let Some(host) = self.host()
                    && *self.kept.written.borrow() == Some(self.stamp(&host))
                {
                    self.note_external_save();
                }
                // A later notice stays.
                if let Some(shown) = self.kept.failure_shown.take()
                    && let Some(host) = self.host()
                    && host.ui().get_message() == shown
                {
                    host.ui().set_notice(UiMessage::EMPTY, false);
                }
            }
            Some(Err(error)) => self.not_kept(error),
            None => {}
        }
    }

    /// The last note failed. The next try waits a little longer each time, and the person is
    /// told once a few failed, as a full disk needs them.
    fn not_kept(&self, error: String) {
        let kept = &self.kept;
        *kept.written.borrow_mut() = None;
        *kept.uploaded.borrow_mut() = None;
        let failures = kept.failures.get().saturating_add(1);
        kept.failures.set(failures);
        let wait = FIRST_RETRY_AFTER * 2_u32.saturating_pow((failures - 1).min(5));
        kept.retry_at
            .set(Some(Instant::now() + wait.min(RETRY_AT_LEAST_EVERY)));
        if failures >= FAILURES_TOLD
            && let Some(host) = self.host()
        {
            let ui = host.ui();
            ui.set_notice(UiMessage::detail("Compose failed: {}", error), true);
            *kept.failure_shown.borrow_mut() = Some(ui.get_message());
        }
    }

    /// The user saved or sent the message: its draft is theirs, and what was kept went with
    /// it.
    pub(super) fn kept_as_draft(&self) {
        *self.kept.key.borrow_mut() = None;
        *self.kept.written.borrow_mut() = None;
        *lock(&self.kept.shared) = Shared::default();
    }

    /// The message went into draft `draft_id` to be sent, which then couldn't be queued. The
    /// next try goes into the same one, and discarding the message takes it back. `before` is
    /// the draft from [`Self::draft_before`].
    pub(super) fn not_queued(
        &self,
        core: &CoreMailSource,
        draft_id: i64,
        before: Option<OpenMessage>,
    ) {
        let own = self.own_save(draft_id, before);
        self.kept_as_draft();
        self.intent.borrow_mut().draft_id = Some(draft_id);
        *self.draft_hold.borrow_mut() = Some(core.file_core().hold_draft(draft_id));
        lock(&self.kept.shared).draft = own;
    }

    /// The message's draft before sending the message saves over it, unless that was noted
    /// already.
    pub(super) fn draft_before(&self, core: &CoreMailSource) -> Option<OpenMessage> {
        let draft_id = self.intent.borrow().draft_id?;
        if lock(&self.kept.shared).draft.is_some() {
            return None;
        }
        let store = core.file_core();
        let before = async {
            tokio::time::timeout(DRAFT_BEFORE_WAIT, draft_as_it_is(&store, draft_id)).await
        };
        match self.composers()?.runtime.block_on(before) {
            Ok(Ok(before)) => Some(before),
            Ok(Err(error)) => {
                let error = without_names(&error);
                tracing::warn!(%error, "could not read a draft before it was sent");
                None
            }
            Err(_) => {
                tracing::warn!("reading a draft before it was sent took too long");
                None
            }
        }
    }

    /// What discarding the message takes back, now that sending it saved it to draft
    /// `draft_id`, which was `before` until then.
    pub(super) fn own_save(&self, draft_id: i64, before: Option<OpenMessage>) -> Option<OwnSave> {
        let new = self.intent.borrow().draft_id != Some(draft_id);
        match lock(&self.kept.shared).draft.take() {
            Some(OwnSave::Changed(_, before)) => Some(OwnSave::Changed(draft_id, before)),
            Some(OwnSave::New(_)) => Some(OwnSave::New(draft_id)),
            None if new => Some(OwnSave::New(draft_id)),
            None => before.map(|before| OwnSave::Changed(draft_id, Box::new(before))),
        }
    }

    /// The message is back from being sent, as if it had never been: it is still to be saved
    /// or sent, and discarding it takes back `own`. How it opened is no longer of interest.
    pub(super) fn not_sent(&self, own: OwnSave) {
        *self.kept.opened.borrow_mut() = None;
        lock(&self.kept.shared).draft = Some(own);
    }

    /// The composer closes. A message neither saved nor sent leaves nothing behind, and a
    /// draft it changed without being asked is as it was before.
    pub(super) fn stop_keeping(&self) {
        self.rest_kept();
        self.settle_kept();
        self.take_back();
    }

    /// Nothing is looked for until the message is looked after again.
    fn rest_kept(&self) {
        self.kept.awake.set(false);
        self.kept.timer.stop();
    }

    /// Lets go of all that was kept of the message.
    pub(super) fn take_back(&self) {
        let Some(composers) = self.composers() else {
            return;
        };
        let Some(core) = composers.core() else {
            return;
        };
        let core = core.file_core();
        let key = self.kept.key.borrow_mut().take();
        let own = lock(&self.kept.shared).draft.take();
        self.kept_as_draft();
        // Each in one step with what is kept, so that no end of the app comes in between.
        let undone = composers.runtime.block_on(async {
            match (own, key) {
                (Some(OwnSave::New(draft_id)), Some(key)) => {
                    core.discard_open_draft(&key, draft_id).await
                }
                (Some(OwnSave::New(draft_id)), None) => core.delete_draft(draft_id).await.map(drop),
                (Some(OwnSave::Changed(draft_id, before)), key) => {
                    let mut before = *before;
                    before.draft.draft_id = Some(draft_id);
                    let Some(key) = key else {
                        return core
                            .save_incomplete_draft(
                                before.draft,
                                before.unfinished,
                                before.missing_files,
                            )
                            .await
                            .map(drop);
                    };
                    let restored = core
                        .save_open_message(&key, before, OpenSave::Closes)
                        .await
                        .map(drop);
                    if restored.is_err() {
                        core.discard_open_message(&key).await?;
                    }
                    restored
                }
                (None, Some(key)) => core.discard_open_message(&key).await,
                (None, None) => Ok(()),
            }
        });
        match undone {
            // A draft deleted from Drafts meanwhile is gone as well.
            Ok(()) | Err(CoreError::NotFound(_)) => {}
            Err(error) => {
                let named = without_names(&error);
                tracing::warn!(error = %named, "could not take back all of a discarded message");
                if let Some(app) = composers.app.upgrade() {
                    crate::undo::warn(
                        &app,
                        UiMessage::detail("Could not discard the draft: {}", error),
                    );
                }
            }
        }
    }

    fn stamp(&self, host: &HostRef) -> Stamp {
        let ui = host.ui();
        Stamp {
            account_id: ui.get_account_id(),
            fields: [
                ui.get_to(),
                ui.get_cc(),
                ui.get_bcc(),
                ui.get_subject(),
                host.preferences().get_composer_sender_email(),
            ],
            receipt: ui.get_request_receipt(),
            importance: ui.get_importance(),
            plain_text: self.saved_as_plain_text(),
            text: self.document.borrow().revision(),
            quote: self.kept.quotes.get(),
            files: self
                .attached_files()
                .into_iter()
                .map(|(path, _, size)| (path, size))
                .collect(),
            links: self.link_states(),
            missing: self.missing_files().len(),
            shrinking: self.photos.busy(),
        }
    }

    fn as_now(&self, host: &HostRef) -> AsOpened {
        let ui = host.ui();
        AsOpened {
            fields: [ui.get_to(), ui.get_cc(), ui.get_bcc(), ui.get_subject()]
                .map(|field| field.to_string()),
            files: self
                .attached_files()
                .into_iter()
                .map(|(path, _, size)| (path, size))
                .collect(),
            links: self.link_states(),
            missing_files: self.missing_files(),
            account_id: ui.get_account_id(),
            sender: host.preferences().get_composer_sender_email().to_string(),
            receipt: ui.get_request_receipt(),
            importance: ui.get_importance(),
            plain_text: self.saved_as_plain_text(),
            quote: self.kept.quotes.get(),
            document: Arc::new(self.document.borrow().contents()),
        }
    }

    fn moment(
        &self,
        composers: &Composers,
        host: &HostRef,
        key: String,
        upload: Upload,
        note: OpenNote,
    ) -> Moment {
        let ui = host.ui();
        let start = match &*self.kept.opened.borrow() {
            Some(opened) => Start::Opened(Arc::clone(opened)),
            None => Start::Written(self.opened_draft.borrow().clone()),
        };
        let quote = self.quote.borrow().as_ref().map(|quote| {
            let shared = self
                .kept
                .quote
                .borrow_mut()
                .get_or_insert_with(|| Arc::new(quote.clone()))
                .clone();
            (self.kept.quotes.get(), shared)
        });
        let now = self.as_now(host);
        let shrunk = now
            .document
            .images()
            .filter_map(|image| Some((image.id, self.photos.shrunk(image)?)))
            .collect();
        Moment {
            key,
            start,
            now,
            written: self.fields_now(&ui),
            quote,
            foreign: self.foreign_draft.borrow().clone(),
            links: self.link_blocks(true),
            signature: self.signature.borrow().clone(),
            shrunk,
            attachments: self.draft_attachments(),
            missing_files: self.missing_files(),
            intent: self.intent.borrow().clone(),
            account_id: i64::from(composers.draft_account(ui.get_account_id())),
            upload,
            note,
        }
    }
}

impl Moment {
    /// Whether this is what the message started out as.
    fn is_untouched(&self) -> bool {
        match &self.start {
            Start::Written(opened) => {
                let written = OpenedDraft {
                    body: self.now.document.text().to_owned(),
                    ..self.written.clone()
                };
                let written = written.normalized(self.signature.as_deref());
                !should_save_on_quit(&written, opened.as_ref())
            }
            Start::Opened(opened) => self.now.is_as(opened),
        }
    }

    fn write(
        self,
        core: &CoreMailSource,
        runtime: &tokio::runtime::Handle,
        shared: &Mutex<Shared>,
    ) -> Result<(), CoreError> {
        let store = core.file_core();
        if self.is_untouched() {
            return self.forget(&store, runtime, shared);
        }
        // The window's thread may ask for the lock meanwhile.
        let known = lock(shared).parts.clone();
        let (message, new) = self.noted(&known);
        let names: Vec<String> = new.iter().map(|(name, _)| name.clone()).collect();
        let parts = OpenParts {
            new,
            given: known.len(),
        };
        // Also when it fails: some of it may be there.
        lock(shared).noted = true;
        runtime.block_on(store.keep_open_message(&self.key, Some(message?), parts, self.note))?;
        lock(shared).parts.extend(names);
        if self.upload != Upload::No
            && let Err(error) = self.save(&store, runtime, shared)
        {
            // It is safe here, and goes up the next time.
            let error = without_names(&error);
            tracing::warn!(%error, "could not save a message being written as a draft");
            lock(shared).not_uploaded = true;
        }
        Ok(())
    }

    /// Nothing is left of what was written: nothing of it is kept either, and a draft it was
    /// saved to meanwhile goes, or is as it was before.
    fn forget(
        &self,
        store: &flectar_mail_core::Core,
        runtime: &tokio::runtime::Handle,
        shared: &Mutex<Shared>,
    ) -> Result<(), CoreError> {
        let (own, noted) = {
            let mut shared = lock(shared);
            (shared.draft.take(), shared.noted)
        };
        let forgotten = runtime.block_on(async {
            match &own {
                Some(OwnSave::New(draft_id)) => store.delete_open_draft(&self.key, *draft_id).await,
                Some(OwnSave::Changed(draft_id, before)) => {
                    let mut before = (**before).clone();
                    before.draft.draft_id = Some(*draft_id);
                    store
                        .save_open_message(&self.key, before, OpenSave::StaysOpen)
                        .await
                        .map(drop)
                }
                None if noted => Ok(()),
                None => return Ok(()),
            }?;
            store
                .keep_open_message(&self.key, None, OpenParts::default(), self.note)
                .await
        });
        let mut shared = lock(shared);
        match (&forgotten, own) {
            (Ok(()), Some(OwnSave::New(_))) => shared.saved = Some(SavedAs::Nothing),
            (Ok(()), _) => {}
            // The next try takes it back.
            (Err(_), own) => shared.draft = own,
        }
        shared.noted = forgotten.is_err();
        forgotten
    }

    /// The message with a name in place of each large part, and the parts the core hasn't
    /// got, `known` being those it has.
    fn noted(
        &self,
        known: &HashSet<String>,
    ) -> (Result<OpenMessage, CoreError>, Vec<(String, String)>) {
        let mut parts = Vec::new();
        let quote = self.quote.as_ref().map(|(number, quote)| {
            let name = |part| format!("[{}:quote:{number:016x}:{part}]", self.key);
            let named = ComposeQuote {
                forward: quote.forward,
                plain: name("text"),
                html: name("html"),
            };
            if !known.contains(&named.plain) {
                parts.push((named.plain.clone(), self.quoted_text(&quote.plain)));
                parts.push((named.html.clone(), quote.html.clone()));
            }
            named
        });
        // A pasted layout holds pictures of its own. The text is still that of the block.
        let named = self.now.document.with_layouts(|block| {
            let name = format!("[{}:layout:{:016x}]", self.key, block.id);
            if !known.contains(&name) && !parts.iter().any(|(part, _)| *part == name) {
                parts.push((name.clone(), block.html.to_string()));
            }
            name.into()
        });
        let kept = self.kept_html().map(|html| {
            let name = format!("[{}:draft]", self.key);
            if !known.contains(&name) {
                parts.push((name.clone(), html.to_owned()));
            }
            name
        });
        let pictures = RefCell::new(parts);
        let base64 = base64::engine::general_purpose::STANDARD;
        // The composer writes a picture as the base64 of its file, so the name stands in
        // place of the file's bytes, and its base64 for that of the file.
        let (text, html) = self.parts(named.as_ref(), kept.as_deref(), quote.as_ref(), |image| {
            if image.on_the_web.is_some() {
                return None;
            }
            let shrunk = self.shrunk.get(&image.id);
            let kind = if shrunk.is_some() { "shrunk" } else { "asitis" };
            let name = format!("[{}:{kind}:{:016x}]", self.key, image.id);
            let encoded = base64.encode(&name);
            let mut parts = pictures.borrow_mut();
            if !known.contains(&encoded) && !parts.iter().any(|(name, _)| *name == encoded) {
                let data = shrunk.unwrap_or(&image.data);
                parts.push((encoded, base64.encode(data)));
            }
            Some(name.into_bytes().into())
        });
        (self.message(&text, html.as_deref()), pictures.into_inner())
    }

    /// Saves the message as a draft its account's server gets too.
    fn save(
        &self,
        store: &flectar_mail_core::Core,
        runtime: &tokio::runtime::Handle,
        shared: &Mutex<Shared>,
    ) -> Result<(), CoreError> {
        if !runtime.block_on(store.uploads_drafts(self.account_id))? {
            return Ok(());
        }
        let before = match (self.intent.draft_id, &lock(shared).draft) {
            (Some(draft_id), None) => Some(draft_id),
            _ => None,
        };
        // Discarding the message gives the draft back as it is now.
        let before = match before {
            Some(draft_id) => Some(runtime.block_on(draft_as_it_is(store, draft_id))?),
            None => None,
        };
        let quote = self.quote.as_ref().map(|(_, quote)| &**quote);
        let (text, html) = self.parts(None, self.kept_html(), quote, |image| {
            self.shrunk.get(&image.id).cloned()
        });
        let message = self.message(&text, html.as_deref())?;
        let what_for = match self.upload {
            Upload::In(wait) => OpenSave::StaysOpenFor(wait),
            _ => OpenSave::StaysOpen,
        };
        let draft_id = runtime.block_on(store.save_open_message(&self.key, message, what_for))?;
        let mut shared = lock(shared);
        shared.noted = false;
        shared.draft = Some(match (shared.draft.take(), before) {
            (Some(OwnSave::New(_)), _) | (None, None) => OwnSave::New(draft_id),
            (Some(OwnSave::Changed(_, before)), _) => OwnSave::Changed(draft_id, before),
            (None, Some(before)) => OwnSave::Changed(draft_id, Box::new(before)),
        });
        shared.saved = Some(SavedAs::Draft(draft_id, store.hold_draft(draft_id)));
        Ok(())
    }

    /// The HTML of a draft another app wrote, in which nothing changed.
    fn kept_html(&self) -> Option<&str> {
        let quote = self.quote.as_ref().map(|(_, quote)| &**quote);
        self.foreign
            .as_ref()
            .filter(|_| self.shrunk.is_empty())?
            .html_if_unchanged(&self.now.document, quote)
    }

    fn parts(
        &self,
        html: Option<&RichComposeDocument>,
        kept: Option<&str>,
        quote: Option<&ComposeQuote>,
        file: impl Fn(&crate::rich_compose::InlineImage) -> Option<Arc<[u8]>>,
    ) -> (String, Option<String>) {
        written_parts(
            &self.now.document,
            &Around {
                html,
                kept,
                quote,
                links: self.links.as_ref(),
                signature: self.signature.as_deref(),
                rich: !self.now.plain_text,
                send: false,
            },
            file,
        )
    }

    /// The original's text as [`written_parts`] leaves it in a draft.
    fn quoted_text(&self, plain: &str) -> String {
        if !self.now.plain_text {
            crate::rich_compose::with_plain_text_quotes(plain)
        } else {
            plain.to_owned()
        }
    }

    fn message(&self, body: &str, body_html: Option<&str>) -> Result<OpenMessage, CoreError> {
        let [to, cc, bcc, subject] = &self.now.fields;
        let sender = Some(self.now.sender.as_str()).filter(|sender| !sender.is_empty());
        let message = ComposeMessage {
            draft_id: self.intent.draft_id,
            account_id: self.account_id,
            sender_email: sender,
            to,
            cc,
            bcc,
            subject,
            body,
            body_html,
            attachments: &self.attachments,
            mode: &self.intent.mode,
            in_reply_to_message_id: self.intent.in_reply_to_message_id,
            in_reply_to_header: self.intent.in_reply_to_header.as_deref(),
            request_read_receipt: self.now.receipt,
            importance: Importance::from_i64(i64::from(self.now.importance)),
        };
        crate::mail::open_message(message, self.missing_files.clone()).map_err(CoreError::Other)
    }
}

fn is_seen(app: &AppWindow) -> bool {
    #[cfg(background_checks)]
    if !crate::platform::app_is_active() {
        return false;
    }
    app.window().is_visible()
}

/// The mail store opened, or the window did: says so when messages came back that were being
/// written as the app ended, so that nobody writes them again. One notice does for several,
/// and it counts as told once it was in a window for a moment.
pub(crate) fn tell_what_came_back(app: &AppWindow) {
    const SEEN_AFTER: Duration = Duration::from_secs(3);

    if !is_seen(app) {
        return;
    }
    with_composers(|composers| {
        let Some(core) = composers.core() else {
            return;
        };
        let core = core.file_core();
        let app = app.as_weak();
        composers.runtime.spawn(async move {
            match core.came_back().await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::warn!(%error, "could not tell which messages came back");
                    return;
                }
            }
            let _ = app.upgrade_in_event_loop(move |app| {
                crate::undo::warn(
                    &app,
                    UiMessage::plain("The message you were writing was saved to Drafts."),
                );
                let app = app.as_weak();
                Timer::single_shot(SEEN_AFTER, move || {
                    if app.upgrade().is_some_and(|app| is_seen(&app)) {
                        with_composers(|composers| {
                            composers.runtime.spawn(async move {
                                if let Err(error) = core.told_came_back().await {
                                    tracing::warn!(%error, "could not note what was told");
                                }
                            });
                        });
                    }
                });
            });
        });
    });
}

/// A note ended, which may leave something to do.
fn look_again() {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            session.look_for_changes();
        }
    });
}

/// A phone's app left the front, as for another window beside it or a question of the
/// system's: the messages being written are kept on this device as they are now.
#[cfg_attr(not(any(test, mobile)), allow(dead_code))]
pub(crate) fn app_left_the_front() {
    each_session(|session| session.keep_now(Upload::No));
}

/// A phone's app isn't on the screen any more, where the system may end it without a word. The
/// messages also go to the account's Drafts on its server, and nobody writes until it is back.
#[cfg_attr(not(any(test, mobile)), allow(dead_code))]
pub(crate) fn app_was_hidden() {
    let mut metered = false;
    with_composers(|composers| {
        metered = composers
            .core()
            .is_some_and(|core| core.file_core().connection_metered());
    });
    each_session(|session| {
        session.rest_kept();
        session.keep_now(session.upload_when_hidden(metered));
    });
}

/// A phone's app is on the screen again.
#[cfg_attr(not(any(test, mobile)), allow(dead_code))]
pub(crate) fn app_came_back() {
    with_composers(|composers| {
        for session in composers.sessions.borrow().iter() {
            if !session.disposed.get() && !session.kept.awake.replace(true) {
                session.look_for_changes();
            }
        }
        if let Some(app) = composers.app.upgrade() {
            tell_what_came_back(&app);
        }
    });
}

/// Does `work` with each message being written, the word in the input method in its text.
#[cfg_attr(not(any(test, mobile)), allow(dead_code))]
fn each_session(work: impl Fn(&Rc<ComposeSession>)) {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            if let Some(host) = session.host().filter(|host| session.keeps(host)) {
                crate::input_method::finish_word(host.window());
            }
            work(&session);
        }
    });
}
