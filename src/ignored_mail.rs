//! Conversations the user ignores and messages whose replies they ignore, on
//! the rows of the mail list and in the menus that change it
//! (ui/ignored-mail.slint).

use super::*;
use crate::mail::MailTarget;
use crate::reader_host::{row, shown_conversation_message};
use flectar_mail_core::tasks::SpawnTask as _;
use flectar_mail_core::{
    Core,
    error::CoreError,
    ignored_mail::{IgnoredMail, Ignoring},
};

struct Env {
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static ENV: RefCell<Option<Rc<Env>>> = const { RefCell::new(None) };
    static IGNORED: RefCell<IgnoredMail> = RefCell::default();
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let env = Rc::new(Env {
        state: Rc::clone(state),
        runtime: runtime.clone(),
    });
    ENV.set(Some(Rc::clone(&env)));
    let ui = app.global::<IgnoreMail>();
    let (this, host) = (Rc::clone(&env), ReaderRef::main(app).host());
    ui.on_ignore_row(move |row_id, ignored| {
        let threads = {
            let state = this.state.borrow();
            let rows = mail_operation_ids(&state.messages, &state.checked_ids, row_id);
            let rows = state.messages.iter().filter(|row| rows.contains(&row.id));
            threads(&state, rows)
        };
        this.ignore_threads(&host, threads, ignored);
    });
    let host = ReaderRef::main(app).host();
    ui.on_ignore_checked(move |ignored| {
        let threads = checked_threads(&env.state.borrow());
        env.ignore_threads(&host, threads, ignored);
    });
    attach(&ReaderRef::main(app));
}

/// The conversations of `rows`, each once. Mail on this device alone gets no
/// replies.
fn threads<'a>(state: &InboxState, rows: impl Iterator<Item = &'a MailMessage>) -> Vec<i64> {
    let local = state.local_mail.map(|local| local.account_id);
    let mut threads = rows
        .filter(|row| Some(row.account_id) != local)
        .filter_map(|row| row.thread_id)
        .collect::<Vec<_>>();
    threads.sort_unstable();
    threads.dedup();
    threads
}

fn checked_threads(state: &InboxState) -> Vec<i64> {
    let checked = |row: &&MailMessage| state.checked_ids.contains(&row.id);
    threads(state, state.messages.iter().filter(checked))
}

/// Has the menu for the checked rows say what it does to them.
pub(super) fn show_checked(app: &AppWindow, state: &InboxState) {
    let threads = checked_threads(state);
    let ui = app.global::<IgnoreMail>();
    ui.set_can_ignore_checked(!threads.is_empty());
    let ignored = |mail: &IgnoredMail| threads.iter().all(|id| mail.threads.contains(id));
    ui.set_checked_ignored(!threads.is_empty() && IGNORED.with_borrow(ignored));
}

/// Mail changed, and with it perhaps what is ignored: a new subject can start
/// a conversation that belongs to an ignored one, and another program can
/// ignore one on the server.
pub(super) fn mail_changed(app: &AppWindow) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    if let Some(core) = env.core() {
        env.load(&ReaderRef::main(app).host(), core);
    }
}

pub(super) fn core_ready(app: &AppWindow, core: Arc<Core>) {
    if let Some(env) = ENV.with_borrow(Clone::clone) {
        env.load(&ReaderRef::main(app).host(), core);
    }
}

/// The choices in the menu of a reader, for the mail it shows.
pub(super) fn attach(reader: &ReaderRef) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    let ui = reader.global::<IgnoreMail>();
    let (this, host) = (Rc::clone(&env), reader.host());
    ui.on_ignore_conversation(move |ignored| {
        if let Some(row) = row(&this.state, host.key())
            && let Some(thread_id) = row.thread_id
        {
            this.ignore_threads(&host, vec![thread_id], ignored);
        }
    });
    let host = reader.host();
    ui.on_ignore_replies(move |ignored| {
        if let Some(message_id) = shown_message_id(&env.state, host.key()) {
            env.save(&host, move |core| async move {
                if !ignored {
                    core.stop_ignoring_replies(message_id).await?;
                    return Ok(None);
                }
                let done = core.ignore_replies(message_id).await?;
                let told = UiMessage::plain("Replies to this message are ignored.");
                Ok(Some((told, done)))
            });
        }
    });
}

pub(super) fn is_ignored(row: &MailMessage) -> bool {
    row.thread_id
        .is_some_and(|thread_id| IGNORED.with_borrow(|mail| mail.threads.contains(&thread_id)))
}

/// Has the reader's menu say what is ignored of the mail it shows.
pub(super) fn show_selected(reader: &ReaderRef, state: &RefCell<InboxState>) {
    let ui = reader.global::<IgnoreMail>();
    ui.set_conversation_ignored(row(state, reader.key()).is_some_and(|row| is_ignored(&row)));
    let shown = shown_message_id(state, reader.key());
    ui.set_one_message(shown.is_some());
    ui.set_replies_ignored(
        shown.is_some_and(|id| IGNORED.with_borrow(|mail| mail.replies.contains(&id))),
    );
}

/// The one message a reader shows, unless it shows a conversation.
fn shown_message_id(state: &RefCell<InboxState>, key: ReaderKey) -> Option<i64> {
    shown_conversation_message(state, key).or_else(|| match MailTarget::of(&row(state, key)?)? {
        MailTarget::Message { id, .. } => Some(id),
        MailTarget::Thread(_) | MailTarget::Drafts(_) | MailTarget::Scheduled(_) => None,
    })
}

/// What the notice says of a choice that was made, and what takes it back.
type Told = Option<(UiMessage, Ignoring)>;

impl Env {
    fn core(&self) -> Option<Arc<Core>> {
        let state = self.state.borrow();
        state
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core)
    }

    fn ignore_threads(self: &Rc<Self>, host: &ReaderHost, threads: Vec<i64>, ignored: bool) {
        if threads.is_empty() {
            return;
        }
        self.save(host, move |core| async move {
            if !ignored {
                core.stop_ignoring_threads(threads).await?;
                return Ok(None);
            }
            let done = core.ignore_threads(threads).await?;
            let told = UiMessage::detail("{} conversations ignored.", done.conversations);
            Ok(Some((told, done)))
        });
    }

    fn save<F: Future<Output = Result<Told, CoreError>> + Send + 'static>(
        self: &Rc<Self>,
        host: &ReaderHost,
        saving: impl FnOnce(Arc<Core>) -> F,
    ) {
        let Some(core) = self.core() else {
            return;
        };
        let (this, again) = (Rc::clone(self), host.clone());
        self.spawn(host, saving(Arc::clone(&core)), move |reader, saved| {
            match saved {
                Ok(None) => {}
                Ok(Some((told, done))) => crate::undo::ignored(reader.app(), told, done),
                Err(error) => {
                    let failed = UiMessage::detail("Could not save the choice: {}", error);
                    crate::undo::tell(reader.app(), failed);
                }
            }
            this.load(&again, core);
        });
    }

    /// Reads what is ignored, and shows it if it changed.
    fn load(self: &Rc<Self>, host: &ReaderHost, core: Arc<Core>) {
        let this = Rc::clone(self);
        self.spawn(
            host,
            async move { core.ignored_mail().await },
            move |reader, ignored| match ignored {
                Ok(ignored) => {
                    if IGNORED.replace(ignored.clone()) != ignored {
                        this.show_again(&reader);
                    }
                }
                Err(error) => tracing::warn!(%error, "the ignored conversations could not be read"),
            },
        );
    }

    fn show_again(&self, reader: &ReaderRef) {
        crate::mail_view_model::refresh_rows_only(reader.app(), &self.state, &self.runtime);
        show_checked(reader.app(), &self.state.borrow());
        crate::reader_host::for_each_reader(reader.app(), |reader| {
            show_selected(reader, &self.state);
        });
    }

    /// Run `work` on the runtime and `apply` its result to a reader on the
    /// UI thread, while its window is open.
    fn spawn<T: Send + 'static>(
        &self,
        host: &ReaderHost,
        work: impl Future<Output = Result<T, CoreError>> + Send + 'static,
        apply: impl FnOnce(ReaderRef, Result<T, String>) + 'static,
    ) {
        let host = host.clone();
        let task = self.runtime.spawn_task(work);
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = match task.await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            if let Some(reader) = host.upgrade() {
                apply(reader, result);
            }
        })
        .is_err()
        {
            abort.abort();
        }
    }
}

#[cfg(test)]
mod tests;
