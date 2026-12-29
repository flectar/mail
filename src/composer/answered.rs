//! Send and archive (#1862): sending a reply or a forward also archives the
//! conversation it answers, as Archive would have where the answer was begun.
//! The core does it with the send (crates/flectar-mail-core/src/answered_archive.rs).
//! Here are where an answer began, and what the windows show once the
//! conversation is gone.

use super::*;
use crate::{
    SendAndArchive,
    mail::{Acted, MailTarget},
    mail_limits,
    mail_view_model::refresh_rows_only,
    mail_work::UndoableBatch,
    reader_host::{self, ReaderKey},
    shortcuts::{self, Press},
};
use flectar_mail_core::{ArchiveAnswered, models::ArchiveFrom};

/// What archives with an answer, and the list it was begun from.
#[derive(Clone, Debug)]
pub(super) struct Answered {
    archive: ArchiveAnswered,
    place: Place,
    /// The actions that archived it before the message was out, which the
    /// windows followed already.
    followed: Option<Vec<i64>>,
}

#[derive(Clone, Debug)]
struct Place {
    reader: ReaderKey,
    row: i32,
    target: MailTarget,
    from: ArchiveFrom,
    scope: Scope,
    query: String,
    search_filter: String,
}

/// The mail archived with an answer that was sent.
pub(crate) struct Archived {
    /// What Undo takes back. Empty for a conversation that was only
    /// snoozed.
    pub(crate) action_ids: Vec<i64>,
    pub(crate) batch: UndoableBatch,
}

/// The conversation or the message Archive takes from what `row` stands for,
/// and where from. None where Archive isn't offered.
fn archivable(row: &MailMessage) -> Option<(MailTarget, ArchiveFrom)> {
    let from = row.archives()?;
    if row.drafts_lack("archive") || !mail_limits::allows(row.rights, "archive") {
        return None;
    }
    MailTarget::of(row)
        .filter(|target| matches!(target, MailTarget::Thread(_) | MailTarget::Message { .. }))
        .map(|target| (target, from))
}

/// Whether an answer to the message shown with `row` can archive it.
pub(crate) fn takes(row: &MailMessage) -> bool {
    archivable(row).is_some()
}

fn place(state: &RefCell<InboxState>, reader: ReaderKey) -> Option<Place> {
    let row = reader_host::row(state, reader)?;
    let (target, from) = archivable(&row)?;
    let state = state.borrow();
    Some(Place {
        reader,
        row: row.id,
        target,
        from,
        scope: state.scope,
        query: state.query.clone(),
        search_filter: state.search_filter.clone(),
    })
}

/// Connects the switch in Settings.
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let (weak, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
    app.global::<SendAndArchive>()
        .on_set_offered(move |enabled| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            offer(&app, enabled);
            let Some(core) = state.borrow().core.clone() else {
                return;
            };
            let saved = runtime.block_on(core.set_send_and_archive(enabled));
            if let Err(error) = saved {
                crate::undo::warn(
                    &app,
                    UiMessage::detail("Could not save the reply preference: {}", error),
                );
            }
        });
}

/// Shows the button beside Send in every answer, or in none.
pub(crate) fn offer(app: &AppWindow, enabled: bool) {
    app.global::<SendAndArchive>().set_offered(enabled);
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            session.show_offer();
        }
    });
    crate::quick_reply::show_replies();
}

pub(crate) fn is_offered(app: &AppWindow) -> bool {
    app.global::<SendAndArchive>().get_offered()
}

/// Answers whether a key pressed in a window is the action's.
pub(crate) fn answer_keys(ui: &SendAndArchive<'_>, app: &slint::Weak<AppWindow>) {
    let app = app.clone();
    ui.on_has_key(move |text, control, alt, shift, meta| {
        let Some(app) = app.upgrade() else {
            return false;
        };
        let press = Press {
            text: text.into(),
            control,
            alt,
            shift,
            meta,
        };
        let single_keys = app.global::<Shortcuts>().get_single_keys();
        shortcuts::runs(&press, "send-and-archive", single_keys)
    });
}

/// Whether the open answer to `message` archives with it. None without one.
pub(crate) fn open_answer_archives(message: i64) -> Option<bool> {
    with_composers(|composers| {
        let session = composers.reply_to(message)?;
        let archives = session.answered.borrow().is_some();
        Some(archives)
    })
    .flatten()
}

/// The message of `draft_id`, sent with `action_id`, went out. Returns the
/// conversation that waited for that, such as a snoozed one, and is gone only
/// now.
pub(crate) fn sent(draft_id: i64, action_id: i64) -> Option<Archived> {
    with_composers(|composers| {
        let answered = composers.answered.borrow_mut().remove(&draft_id)?;
        composers.archived(&answered, action_id)
    })
    .flatten()
}

/// Why the conversation answered with the send `action_id` stays though it was
/// to be archived, if there is something to tell of.
pub(crate) fn not_archived(action_id: i64) -> Option<Acted> {
    with_composers(|composers| composers.not_archived(action_id)).flatten()
}

impl Composers {
    pub(super) fn not_archived(&self, action_id: i64) -> Option<Acted> {
        self.runtime
            .block_on(self.core()?.not_archived_with(action_id))
            .inspect_err(|error| tracing::warn!(%error, "why a conversation stays"))
            .ok()?
    }

    /// What archives with an answer to `message` begun in `reader`, as it is
    /// now. Without a message it is the newest of the conversation.
    fn answered_in(&self, reader: ReaderKey, message: Option<i64>) -> Option<Answered> {
        let place = place(&self.state, reader)?;
        let (thread, message, alone) = match place.target {
            MailTarget::Thread(thread) => (thread, message, false),
            // Only the message itself is archived there.
            MailTarget::Message { id, thread_id } => {
                message.is_none_or(|message| message == id).then_some(())?;
                (thread_id, Some(id), true)
            }
            MailTarget::Drafts(_) | MailTarget::Scheduled(_) => return None,
        };
        let core = self.core()?;
        let archive = self
            .runtime
            .block_on(core.archive_answered(thread, message, alone, place.from))
            .inspect_err(|error| tracing::warn!(%error, "what an answer archives"))
            .ok()??;
        Some(Answered {
            archive,
            place,
            followed: None,
        })
    }

    /// The draft in `row` opens from `reader`: it goes on as an answer to what
    /// is there now, or as one to nothing.
    pub(super) fn goes_on_from(&self, reader: ReaderKey, row: &MailMessage) {
        let Some(draft_id) = row.message_id else {
            return;
        };
        let answers = match place(&self.state, reader).map(|place| place.target) {
            // On its own a message is archived with an answer to it alone.
            Some(MailTarget::Message { id, .. }) => self.core().is_some_and(|core| {
                let draft = self.runtime.block_on(core.draft_answering(id));
                draft.is_ok_and(|draft| draft.is_some_and(|(draft, _)| draft == draft_id))
            }),
            place => place.is_some(),
        };
        let answered = answers.then(|| self.answered_in(reader, None)).flatten();
        let mut all = self.answered.borrow_mut();
        match answered {
            Some(answered) => all.insert(draft_id, answered),
            None => all.remove(&draft_id),
        };
    }

    /// [`Self::archived`] for the message of `draft_id`, which can still be
    /// taken back.
    pub(super) fn archived_at_once(
        &self,
        answered: &Answered,
        draft_id: i64,
        action_id: i64,
    ) -> Option<Archived> {
        let archived = self.archived(answered, action_id)?;
        if let Some(kept) = self.answered.borrow_mut().get_mut(&draft_id) {
            kept.followed = Some(archived.action_ids.clone());
        }
        Some(archived)
    }

    /// The conversation went with the message of `action_id`, if it did: the
    /// windows show what they show after Archive.
    pub(super) fn archived(&self, answered: &Answered, action_id: i64) -> Option<Archived> {
        let (app, core) = (self.app.upgrade()?, self.core()?);
        let action_ids = self
            .runtime
            .block_on(core.archived_with(action_id))
            .inspect_err(|error| tracing::warn!(%error, "what was archived with an answer"))
            .ok()??;
        // Whoever moved it back since may be reading it.
        if answered.followed.as_ref() == Some(&action_ids) {
            return None;
        }
        let place = &answered.place;
        let same_list = {
            let mut state = self.state.borrow_mut();
            let same = state.scope == place.scope
                && state.query == place.query
                && state.search_filter == place.search_filter;
            if same {
                state.checked_ids.remove(&place.row);
                state.whole_list.left(&[place.row]);
            }
            same
        };
        let gone = [place.row];
        let gone = if same_list { &gone[..] } else { &[] };
        if same_list {
            refresh_rows_only(&app, &self.state, &self.runtime);
        }
        if let Err(error) = refresh_from_source(&app, &self.state, &self.runtime, true, gone) {
            app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
        }
        reader_host::conversation_left(place.reader);
        Some(Archived {
            action_ids,
            batch: UndoableBatch {
                kind: "archive",
                conversations: matches!(place.target, MailTarget::Thread(_)),
                count: 1,
                partly: false,
                labels: Vec::new(),
            },
        })
    }
}

impl ComposeSession {
    /// The message answers `message`, which `reader` shows.
    pub(super) fn answers_in(&self, reader: ReaderKey, message: i64) {
        let answered = self
            .composers()
            .and_then(|composers| composers.answered_in(reader, Some(message)));
        self.goes_on_as(answered);
    }

    pub(super) fn goes_on_as(&self, answered: Option<Answered>) {
        *self.answered.borrow_mut() = answered.map(|answered| Answered {
            followed: None,
            ..answered
        });
        self.show_offer();
    }

    fn show_offer(&self) {
        let app = self
            .composers()
            .and_then(|composers| composers.app.upgrade());
        if let (Some(app), Some(host)) = (app, self.host()) {
            let offers = is_offered(&app) && self.answered.borrow().is_some();
            host.ui().set_offers_archive(offers);
        }
    }

    /// What goes with the message as it is sent now.
    pub(super) fn to_archive(&self) -> Option<Answered> {
        self.answered
            .borrow()
            .clone()
            .filter(|_| self.archives.get())
    }
}

impl Answered {
    pub(super) fn archive(&self) -> ArchiveAnswered {
        self.archive.clone()
    }
}
