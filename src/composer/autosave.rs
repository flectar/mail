//! Saves a message as a draft while it's being written (#1377): a moment after the last change,
//! and as a phone's app leaves the front, where the system may end it without a word.
//!
//! The saves of one message keep to one draft on this device. Discarding the message takes back
//! what they did: a draft they made goes, and one opened to edit is again as it was.

use super::*;
use flectar_mail_core::error::CoreError;
use flectar_mail_core::models::SavedDraft;
use std::any::Any;

/// How long writing pauses before the message is saved.
const PAUSE: Duration = Duration::from_secs(3);
/// The longest a change waits while writing goes on.
const LONGEST_WAIT: Duration = Duration::from_secs(15);

/// What keeps a phone's app running until a save is done.
type KeepAwake = Box<dyn Any + Send>;

/// The saves of one message while it's being written.
#[derive(Default)]
pub(super) struct Autosave {
    timer: Timer,
    /// When the oldest change that isn't saved yet was made.
    changed_at: Cell<Option<Instant>>,
    /// The message as it was last saved, or as the draft or message it opened from holds it.
    /// `None` for a new message and an answer, which have nothing saved.
    saved: RefCell<Option<Written>>,
    /// Something changed that [`Written`] doesn't tell, such as the formatting.
    touched: Cell<bool>,
    running: RefCell<Option<Running>>,
    /// Bumped for each save, so the end of an older one isn't taken for a newer one's.
    serial: Cell<u64>,
    /// The draft's own copies of the message's files, by the path and size of the file each was
    /// made from, so that a save doesn't copy them all again.
    copies: RefCell<HashMap<(PathBuf, u64), String>>,
    undo: RefCell<Undo>,
    /// Keeps the files of the drafts this message was before its account changed, which the
    /// composer still names.
    earlier_drafts: RefCell<Vec<flectar_mail_core::DraftHold>>,
}

/// What a message holds, as far as a save tells one state from another.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Written {
    message: OpenedDraft,
    request_receipt: bool,
    importance: i32,
    /// The account and address it goes out from. A message that just opened doesn't know them
    /// until its account's settings are loaded.
    sender: Option<(i32, String)>,
}

impl Written {
    fn same_as(&self, saved: &Self) -> bool {
        self.message == saved.message
            && self.request_receipt == saved.request_receipt
            && self.importance == saved.importance
            && (saved.sender.is_none() || self.sender == saved.sender)
    }
}

/// A save on its way.
struct Running {
    serial: u64,
    task: tokio::task::JoinHandle<Result<Autosaved, String>>,
    written: Written,
    touched: bool,
    /// The files it saves, as in [`Autosave::copies`].
    files: Vec<(PathBuf, u64)>,
}

struct Autosaved {
    draft: SavedDraft,
    /// What discarding the message does, when this save was the first to change that.
    undo: Option<Undo>,
}

/// What discarding the message does about the draft these saves wrote.
#[derive(Default)]
enum Undo {
    /// They wrote none.
    #[default]
    Nothing,
    /// They made the draft.
    Delete,
    /// The draft was there before, and held this.
    Restore(Box<SaveDraftArgs>),
}

impl Autosave {
    /// The composer closes.
    pub(super) fn close(&self) {
        self.stop();
        self.earlier_drafts.borrow_mut().clear();
    }

    fn stop(&self) {
        self.timer.stop();
        self.changed_at.set(None);
        self.saved.take();
        self.touched.set(false);
        self.running.take();
        self.copies.borrow_mut().clear();
        self.undo.take();
    }

    /// The app attached `files` itself, as a message edited as new carries the original's. They
    /// aren't a change to save.
    pub(super) fn opened_with_files(&self, files: &[(String, u64)]) {
        self.opened_with(|written| written.message.files.extend_from_slice(files));
    }

    /// The account's settings chose whether the message asks for a read receipt.
    pub(super) fn opened_with_receipt(&self, requested: bool) {
        self.opened_with(|written| written.request_receipt = requested);
    }

    /// Adds to what the message opened with, until a save goes past that.
    fn opened_with(&self, add: impl FnOnce(&mut Written)) {
        if let Some(written) = self.saved.borrow_mut().as_mut()
            && written.sender.is_none()
        {
            add(written);
        }
    }
}

/// The app leaves the front of a phone: save what is being written now. The system may end the
/// app before the next change is due.
#[cfg(background_checks)]
pub(crate) fn app_left_the_front() {
    let awake = crate::platform::stay_awake();
    let _ = slint::invoke_from_event_loop(move || {
        with_composers(|composers| {
            let sessions = composers.sessions.borrow().clone();
            let mut awake = Some(awake);
            for session in sessions {
                session.finish_autosave();
                // On a phone one message is open at a time.
                session.autosave(awake.take().map(|awake| Box::new(awake) as KeepAwake));
            }
        });
    });
}

impl ComposeSession {
    /// Something in the message may have changed: save it once writing pauses.
    pub(super) fn autosave_soon(&self) {
        if !self.can_autosave() {
            return;
        }
        let now = Instant::now();
        let changed_at = self.autosave.changed_at.get().unwrap_or(now);
        self.autosave.changed_at.set(Some(changed_at));
        let wait = PAUSE.min(LONGEST_WAIT.saturating_sub(now.duration_since(changed_at)));
        let session = self.this.clone();
        self.autosave
            .timer
            .start(slint::TimerMode::SingleShot, wait, move || {
                if let Some(session) = session.upgrade() {
                    session.autosave(None);
                }
            });
    }

    /// Something changed that the message's fields and text don't tell, such as the formatting.
    pub(super) fn autosave_touched(&self) {
        self.autosave.touched.set(true);
        self.autosave_soon();
    }

    /// The message opened from a draft, or from what another app or a template wrote: that isn't
    /// a change to save.
    pub(super) fn autosave_starts(&self, ui: &ComposerUi<'_>, mode: &str) {
        // An answer that is still as it opened is known by `opened_draft`.
        let saved = (!matches!(mode, "reply" | "reply_all" | "forward")).then(|| Written {
            message: self.current_draft_snapshot(ui, &ui.get_body()),
            request_receipt: ui.get_request_receipt(),
            importance: ui.get_importance(),
            sender: None,
        });
        *self.autosave.saved.borrow_mut() = saved;
        self.autosave.touched.set(false);
    }

    /// Whether this is a message that saves go for: not a signature, nor one on its way out, nor
    /// an agent's that waits for the user's word.
    fn can_autosave(&self) -> bool {
        #[cfg(desktop)]
        if self.reviewing.get().is_some() {
            return false;
        }
        !self.disposed.get()
            && self.send_action.get().is_none()
            && self.signature_target.borrow().is_none()
    }

    fn autosave(&self, awake: Option<KeepAwake>) {
        if !self.can_autosave() {
            return;
        }
        if self
            .autosave
            .running
            .borrow()
            .as_ref()
            .is_some_and(|running| !running.task.is_finished())
        {
            self.autosave_soon();
            return;
        }
        self.finish_autosave();
        self.autosave.timer.stop();
        self.autosave.changed_at.set(None);
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let Some(core) = composers.core() else {
            return;
        };
        let ui = host.ui();
        let account_id = ui.get_account_id();
        let sender_email = host.preferences().get_composer_sender_email();
        if account_id <= 0 || sender_email.is_empty() || ui.get_sending() {
            return;
        }
        let body = ui.get_body();
        // An emptied message leaves its draft as it is, as closing it does.
        if !self.should_save_on_quit(&ui, &body) {
            return;
        }
        let written = Written {
            message: self.current_draft_snapshot(&ui, &body),
            request_receipt: ui.get_request_receipt(),
            importance: ui.get_importance(),
            sender: Some((account_id, sender_email.to_string())),
        };
        let touched = self.autosave.touched.get();
        if !touched
            && self
                .autosave
                .saved
                .borrow()
                .as_ref()
                .is_some_and(|saved| written.same_as(saved))
        {
            return;
        }

        let files = self
            .files
            .borrow()
            .iter()
            .map(|file| (file.path.clone(), file.size))
            .collect::<Vec<_>>();
        let attachments = {
            let copies = self.autosave.copies.borrow();
            self.files
                .borrow()
                .iter()
                .zip(&files)
                .map(|(file, key)| DraftAttachmentIn {
                    file_path: copies
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| file.path.to_string_lossy().into_owned()),
                    filename: file.filename.clone(),
                    mime_type: None,
                })
                .collect::<Vec<_>>()
        };
        let (text, html) = self.saved_parts(&body, false);
        let intent = self.intent.borrow().clone();
        let args = mail::autosave_args(ComposeMessage {
            draft_id: intent.draft_id,
            account_id: i64::from(account_id),
            sender_email: Some(sender_email.as_str()),
            to: &ui.get_to(),
            cc: &ui.get_cc(),
            bcc: &ui.get_bcc(),
            subject: &ui.get_subject(),
            body: &text,
            body_html: html.as_deref(),
            attachments: &attachments,
            mode: intent.mode.as_str(),
            in_reply_to_message_id: intent.in_reply_to_message_id,
            in_reply_to_header: intent.in_reply_to_header.as_deref(),
            request_read_receipt: written.request_receipt,
            importance: Importance::from_i64(i64::from(written.importance)),
        });

        let first = matches!(*self.autosave.undo.borrow(), Undo::Nothing);
        let core = core.file_core();
        let (done, finished) = tokio::sync::oneshot::channel::<()>();
        let task = composers.runtime.spawn(async move {
            let saved = write(&core, args, first).await;
            drop(awake);
            drop(done);
            saved
        });
        let serial = self.autosave.serial.get().wrapping_add(1);
        self.autosave.serial.set(serial);
        self.autosave.touched.set(false);
        *self.autosave.running.borrow_mut() = Some(Running {
            serial,
            task,
            written,
            touched,
            files,
        });
        let session = self.this.clone();
        // Without an event loop to tell it, the next save sees that this one ended.
        let _ = slint::spawn_local(async move {
            let _ = finished.await;
            if let Some(session) = session.upgrade()
                && session
                    .autosave
                    .running
                    .borrow()
                    .as_ref()
                    .is_some_and(|running| running.serial == serial)
            {
                session.finish_autosave();
            }
        });
    }

    /// Wait for a save on its way, and keep the draft it wrote as this message's. Whatever saves,
    /// sends or discards the message calls this first, so that it works on that draft and doesn't
    /// make another.
    pub(super) fn finish_autosave(&self) {
        let Some(running) = self.autosave.running.take() else {
            return;
        };
        let Some(composers) = self.composers() else {
            return;
        };
        let saved = composers
            .runtime
            .block_on(running.task)
            .unwrap_or_else(|error| Err(error.to_string()));
        let Autosaved { draft, undo } = match saved {
            Ok(saved) => saved,
            Err(error) => {
                // The message is still open, and its next change tries again.
                tracing::warn!(%error, "could not save the message being written");
                if running.touched {
                    self.autosave.touched.set(true);
                }
                return;
            }
        };
        if self.intent.borrow().draft_id != Some(draft.draft_id)
            || self.draft_hold.borrow().is_none()
        {
            self.intent.borrow_mut().draft_id = Some(draft.draft_id);
            let hold = composers
                .core()
                .map(|core| core.file_core().hold_draft(draft.draft_id));
            let earlier = self.draft_hold.replace(hold);
            self.autosave.earlier_drafts.borrow_mut().extend(earlier);
        }
        if let Some(undo) = undo {
            *self.autosave.undo.borrow_mut() = undo;
        }
        *self.autosave.copies.borrow_mut() = running.files.into_iter().zip(draft.files).collect();
        *self.autosave.saved.borrow_mut() = Some(running.written);
    }

    /// The message is saved or sent by the user's hand: the draft is theirs from here on, and
    /// discarding the message later leaves it.
    pub(super) fn keep_autosaved(&self) {
        self.autosave.stop();
        if let Some(host) = self.host() {
            let ui = host.ui();
            self.autosave_starts(&ui, "draft");
        }
    }

    /// The user discards the message: take back what the saves wrote.
    pub(super) fn discard_autosaved(&self) {
        self.finish_autosave();
        self.autosave.timer.stop();
        let undo = self.autosave.undo.take();
        let (Some(composers), Some(draft_id)) = (self.composers(), self.intent.borrow().draft_id)
        else {
            return;
        };
        let Some(core) = composers.core().map(|core| core.file_core()) else {
            return;
        };
        let undone = match undo {
            Undo::Nothing => return,
            Undo::Delete => composers
                .runtime
                .block_on(core.delete_draft(draft_id))
                .map(|_| ()),
            // This composer still holds the draft, so the files it opened with are there.
            Undo::Restore(original) => composers
                .runtime
                .block_on(core.save_draft(SaveDraftArgs {
                    draft_id: Some(draft_id),
                    ..*original
                }))
                .map(|_| ()),
        };
        match undone {
            // Deleted from Drafts meanwhile.
            Ok(()) | Err(CoreError::NotFound(_)) => {}
            Err(error) => {
                if let Some(app) = composers.app.upgrade() {
                    app.set_render_status(UiMessage::detail(
                        "Could not discard the draft: {}",
                        error,
                    ));
                }
            }
        }
    }
}

/// Save the message, and with `first`, find out what discarding it does.
async fn write(
    core: &flectar_mail_core::Core,
    args: SaveDraftArgs,
    first: bool,
) -> Result<Autosaved, String> {
    let undo = match args.draft_id.filter(|_| first) {
        // Without what the draft held it couldn't come back, so it isn't written over.
        Some(draft_id) => match core.get_draft(draft_id).await {
            Ok(original) => Some(Undo::Restore(Box::new(original))),
            Err(CoreError::NotFound(_)) => Some(Undo::Delete),
            Err(error) => return Err(error.to_string()),
        },
        None => first.then_some(Undo::Delete),
    };
    let draft = core
        .autosave_draft(args)
        .await
        .map_err(|error| error.to_string())?;
    Ok(Autosaved { draft, undo })
}

#[cfg(all(test, desktop))]
mod tests {
    use super::super::tests::{Setup, setup_with};
    use super::*;
    use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
    use flectar_mail_core::oauth::redirect::LoopbackRedirectBroker;

    /// A composer over a mail store with one account.
    fn setup() -> (Setup, Arc<flectar_mail_core::Core>) {
        // Saves run on the runtime while this thread waits for them.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let source = runtime
            .block_on(CoreMailSource::start(
                Paths::for_tests(dir.path()),
                Arc::new(DevelopmentFileCredentialStore::new(
                    dir.path().join("credentials.json"),
                )),
                Arc::new(LoopbackRedirectBroker::default()),
            ))
            .unwrap();
        let core = source.file_core();
        runtime
            .block_on(core.db.write(|conn| {
                conn.execute(
                    "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                     VALUES (1,'me@example.test','generic','password','me','imap.example.test',993,'smtp.example.test',465,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                    [],
                )?;
                Ok(())
            }))
            .unwrap();
        (setup_with(runtime, dir, Some(source)), core)
    }

    /// The drafts on this device.
    fn drafts(setup: &Setup, core: &flectar_mail_core::Core) -> Vec<i64> {
        setup
            ._runtime
            .block_on(core.db.read(|conn| {
                let mut statement =
                    conn.prepare("SELECT id FROM messages WHERE is_draft = 1 ORDER BY id")?;
                Ok(statement
                    .query_map([], |row| row.get(0))?
                    .collect::<Result<Vec<i64>, _>>()?)
            }))
            .unwrap()
    }

    fn draft(setup: &Setup, core: &flectar_mail_core::Core, id: i64) -> SaveDraftArgs {
        setup._runtime.block_on(core.get_draft(id)).unwrap()
    }

    fn open(setup: &Setup) -> Rc<ComposeSession> {
        setup.app.invoke_open_compose("".into());
        let session = setup.composers.in_app().unwrap();
        session
            .host()
            .unwrap()
            .preferences()
            .set_composer_sender_email("me@example.test".into());
        session
    }

    /// Save now, as the pause in writing does, and wait for it.
    fn save_now(session: &ComposeSession) {
        session.autosave(None);
        session.finish_autosave();
    }

    #[test]
    fn a_message_being_written_stays_one_draft() {
        let (setup, core) = setup();
        let session = open(&setup);
        save_now(&session);
        assert_eq!(drafts(&setup, &core), [0_i64; 0], "nothing is written yet");

        let host = session.host().unwrap();
        host.ui().set_subject("Plan".into());
        save_now(&session);
        let saved = drafts(&setup, &core);
        assert_eq!(saved.len(), 1);
        assert_eq!(session.intent.borrow().draft_id, Some(saved[0]));

        session.edit(|document| document.load("See you at nine", 0, 0));
        // An address that is still being typed doesn't hold the rest back.
        host.ui().set_to("ana@example.test, bo".into());
        save_now(&session);
        assert_eq!(drafts(&setup, &core), saved);
        let written = draft(&setup, &core, saved[0]);
        assert_eq!(written.subject, "Plan");
        assert!(written.body_text.contains("See you at nine"));
        assert_eq!(written.to.len(), 1);
        assert_eq!(written.to[0].email, "ana@example.test");
    }

    #[test]
    fn a_message_is_saved_only_after_a_change() {
        let (setup, core) = setup();
        let session = open(&setup);
        session.host().unwrap().ui().set_subject("Plan".into());
        session.autosave(None);
        assert!(session.autosave.running.borrow().is_some());
        session.finish_autosave();
        session.autosave(None);
        assert!(session.autosave.running.borrow().is_none());

        // Formatting leaves the text as it is, and is a change all the same.
        session.autosave_touched();
        session.autosave(None);
        assert!(session.autosave.running.borrow().is_some());
        session.finish_autosave();
        assert_eq!(drafts(&setup, &core).len(), 1);
    }

    #[test]
    fn a_waiting_change_is_saved_while_writing_goes_on() {
        let (setup, _core) = setup();
        let session = open(&setup);
        session.host().unwrap().ui().set_subject("Plan".into());
        session.autosave_soon();
        assert!(session.autosave.timer.running());
        assert_eq!(session.autosave.timer.interval(), PAUSE);
        session
            .autosave
            .changed_at
            .set(Instant::now().checked_sub(LONGEST_WAIT));
        session.autosave_soon();
        assert_eq!(session.autosave.timer.interval(), Duration::ZERO);
    }

    #[test]
    fn discarding_a_new_message_removes_its_draft() {
        let (setup, core) = setup();
        let session = open(&setup);
        session.host().unwrap().ui().set_subject("Plan".into());
        save_now(&session);
        assert_eq!(drafts(&setup, &core).len(), 1);
        session.close();
        assert_eq!(drafts(&setup, &core), [0_i64; 0]);
    }

    /// A save that is still on its way when the message is discarded leaves nothing either.
    #[test]
    fn discarding_waits_for_a_save_on_its_way() {
        let (setup, core) = setup();
        let session = open(&setup);
        session.host().unwrap().ui().set_subject("Plan".into());
        session.autosave(None);
        session.close();
        assert_eq!(drafts(&setup, &core), [0_i64; 0]);
    }

    #[test]
    fn discarding_changes_to_a_draft_puts_it_back() {
        let (setup, core) = setup();
        let file = setup._dir.path().join("plan.txt");
        std::fs::write(&file, "plan").unwrap();
        let id = setup
            ._runtime
            .block_on(core.save_draft(SaveDraftArgs {
                draft_id: None,
                account_id: 1,
                from: None,
                to: Vec::new(),
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Before".into(),
                body_text: "Hello".into(),
                body_html: None,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: vec![DraftAttachmentIn {
                    file_path: file.to_string_lossy().into_owned(),
                    filename: "plan.txt".into(),
                    mime_type: None,
                }],
                request_read_receipt: false,
                importance: Default::default(),
            }))
            .unwrap();
        let original = draft(&setup, &core, id);
        setup.composers.show_draft(&setup.app, original);
        let session = setup.composers.holding_draft(id).unwrap();
        let host = session.host().unwrap();
        host.preferences()
            .set_composer_sender_email("me@example.test".into());
        session.autosave(None);
        assert!(
            session.autosave.running.borrow().is_none(),
            "a draft that just opened has nothing new"
        );

        host.ui().set_subject("After".into());
        session.files.borrow_mut().clear();
        save_now(&session);
        let changed = draft(&setup, &core, id);
        assert_eq!(changed.subject, "After");
        assert!(changed.attachments.is_empty());

        session.close();
        assert_eq!(drafts(&setup, &core), [id]);
        let restored = draft(&setup, &core, id);
        assert_eq!(restored.subject, "Before");
        assert_eq!(restored.attachments.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&restored.attachments[0].file_path).unwrap(),
            "plan"
        );
    }

    /// Saving the message by hand goes on with the draft, and keeps it.
    #[test]
    fn saving_by_hand_keeps_the_one_draft() {
        let (setup, core) = setup();
        let session = open(&setup);
        let host = session.host().unwrap();
        host.ui().set_subject("Plan".into());
        save_now(&session);
        let saved = drafts(&setup, &core);
        host.ui().set_subject("New plan".into());
        session.save_to_drafts();
        assert_eq!(drafts(&setup, &core), saved);
        assert_eq!(draft(&setup, &core, saved[0]).subject, "New plan");
    }
}
