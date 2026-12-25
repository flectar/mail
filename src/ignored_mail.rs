//! Conversations the user ignores and messages whose replies they ignore, on
//! the rows of the mail list and in the menus that change it
//! (ui/ignored-mail.slint).

use super::*;
use crate::mail::MailTarget;
use crate::reader_host::{row, shown_conversation_message};
use flectar_mail_core::{Core, error::CoreError, ignored_mail::IgnoredMail};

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
    let host = ReaderRef::main(app).host();
    app.global::<IgnoreMail>()
        .on_ignore_row(move |row_id, ignored| {
            let thread_id = {
                let state = env.state.borrow();
                let row = state.messages.iter().find(|message| message.id == row_id);
                row.and_then(|row| row.thread_id)
            };
            if let Some(thread_id) = thread_id {
                env.ignore_thread(&host, thread_id, ignored);
            }
        });
    attach(&ReaderRef::main(app));
}

pub(super) fn core_ready(app: &AppWindow, core: Arc<Core>) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    let this = Rc::clone(&env);
    env.spawn(
        &ReaderRef::main(app).host(),
        async move { core.ignored_mail().await },
        move |reader, ignored| match ignored {
            Ok(ignored) => {
                IGNORED.set(ignored);
                this.show_again(&reader);
            }
            Err(error) => tracing::warn!(%error, "the ignored conversations could not be read"),
        },
    );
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
            this.ignore_thread(&host, thread_id, ignored);
        }
    });
    let host = reader.host();
    ui.on_ignore_replies(move |ignored| {
        if let Some(message_id) = shown_message_id(&env.state, host.key()) {
            env.save(
                &host,
                move |core| async move { core.ignore_replies(message_id, ignored).await },
                move |mail| change(&mut mail.replies, message_id, ignored),
            );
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
        MailTarget::Thread(_) => None,
    })
}

fn change(ids: &mut std::collections::HashSet<i64>, id: i64, ignored: bool) {
    if ignored {
        ids.insert(id);
    } else {
        ids.remove(&id);
    }
}

impl Env {
    fn ignore_thread(self: &Rc<Self>, host: &ReaderHost, thread_id: i64, ignored: bool) {
        self.save(
            host,
            move |core| async move { core.ignore_thread(thread_id, ignored).await },
            move |mail| change(&mut mail.threads, thread_id, ignored),
        );
    }

    fn save<F: Future<Output = Result<(), CoreError>> + Send + 'static>(
        self: &Rc<Self>,
        host: &ReaderHost,
        saving: impl FnOnce(Arc<Core>) -> F,
        change: impl FnOnce(&mut IgnoredMail) + 'static,
    ) {
        let core = self
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core);
        let Some(core) = core else {
            return;
        };
        let this = Rc::clone(self);
        self.spawn(host, saving(core), move |reader, saved| {
            if let Err(error) = saved {
                let failed = UiMessage::detail("Could not save the choice: {}", error);
                return crate::undo::tell(reader.app(), failed);
            }
            IGNORED.with_borrow_mut(change);
            this.show_again(&reader);
        });
    }

    fn show_again(&self, reader: &ReaderRef) {
        crate::mail_view_model::refresh_rows_only(reader.app(), &self.state, &self.runtime);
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
        let task = self.runtime.spawn(work);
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
