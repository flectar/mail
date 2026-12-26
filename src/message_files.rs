//! Saving messages as `.eml` files (#1672), each as it arrived: the one a
//! reader shows under a name the user picks, and those chosen in the list in
//! a folder, one file each.

use super::*;
use crate::date_format::{self, DateStyle};
use crate::mail::{ListedFor, MailTarget};
use flectar_mail_core::models::{ActionTarget, ForwardedMessage};
use flectar_mail_core::{Core, SavedMessages};

struct Env {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
}

thread_local! {
    static ENV: RefCell<Option<Rc<Env>>> = const { RefCell::new(None) };
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
) {
    app.global::<MessageFiles>()
        .set_to_folder(documents.picks_folders());
    ENV.set(Some(Rc::new(Env {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        documents,
    })));
    attach(&ReaderRef::main(app));
}

/// Save the message a reader shows.
pub(super) fn attach(reader: &ReaderRef) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    let key = reader.key();
    reader.global::<MessageFiles>().on_save(move || {
        let target = match crate::reader_host::shown_target(&env.state, key) {
            Some(MailTarget::Message { id, .. }) => ActionTarget::Messages(vec![id]),
            Some(MailTarget::Thread(thread)) => ActionTarget::Threads(vec![thread]),
            None => return,
        };
        // A conversation that still loads saves its latest message, as it
        // forwards that one.
        env.save(vec![target], |mut messages| {
            messages.drain(..messages.len().saturating_sub(1));
            messages
        });
    });
}

/// The messages, or conversations, to save for row `trigger_id` of the list.
/// A row that is about a draft has none: its conversation's other messages
/// aren't what it shows.
pub(super) fn targets(state: &InboxState, trigger_id: i32) -> Vec<ActionTarget> {
    action_targets(state, trigger_id, |row| row.listed_for() == ListedFor::Mail)
}

/// Save the messages of `targets`, chosen in the list.
pub(super) fn save_chosen(targets: Vec<ActionTarget>) {
    if let Some(env) = ENV.with_borrow(Clone::clone) {
        env.save(targets, |messages| messages);
    }
}

impl Env {
    fn core(&self) -> Option<Arc<Core>> {
        self.state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core)
    }

    /// Save those of the messages of `targets` that `pick` leaves.
    fn save(
        self: &Rc<Self>,
        targets: Vec<ActionTarget>,
        pick: fn(Vec<ForwardedMessage>) -> Vec<ForwardedMessage>,
    ) {
        let Some(core) = self.core() else {
            return;
        };
        let request: documents::DocumentFuture<Vec<ForwardedMessage>> = Box::pin(async move {
            let mut messages = Vec::new();
            for target in targets {
                let found = core.forwarded_messages(target).await;
                messages.extend(found.map_err(|error| error.to_string())?);
            }
            Ok(messages)
        });
        let env = Rc::clone(self);
        documents::run_request(&self.runtime, request, move |found| match found.map(pick) {
            Ok(mut messages) if messages.len() == 1 => env.save_one(messages.remove(0)),
            Ok(messages) if messages.is_empty() => {
                env.tell(UiMessage::plain("Choose a message first."));
            }
            Ok(messages) => env.save_all(messages),
            Err(error) => env.failed(error),
        });
    }

    /// Save one message under the name and in the place the user picks.
    fn save_one(self: &Rc<Self>, message: ForwardedMessage) {
        let Some(core) = self.core() else {
            return;
        };
        let source = core.clone();
        let request: documents::DocumentFuture<Vec<u8>> = Box::pin(async move {
            source
                .message_original(message.message_id)
                .await
                .map_err(|error| error.to_string())
        });
        let env = Rc::clone(self);
        // From its server this can take a while.
        crate::undo::working();
        documents::run_request(&self.runtime, request, move |bytes| {
            crate::undo::worked();
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err(error) => return env.failed(error),
            };
            let request =
                message_source::export(Arc::clone(&env.documents), core, message.subject, bytes);
            let runtime = env.runtime.clone();
            documents::run_request(&runtime, request, move |saved| {
                if let Err(error) = saved {
                    env.failed(error);
                }
            });
        });
    }

    /// Save each of `messages` in the folder the user picks, while the app
    /// goes on, and tell what became of them.
    fn save_all(self: &Rc<Self>, messages: Vec<ForwardedMessage>) {
        let (Some(app), Some(core)) = (self.app.upgrade(), self.core()) else {
            return;
        };
        let title = translated(&app, &UiMessage::plain("Choose download location")).to_string();
        let (documents, settings) = (Arc::clone(&self.documents), core.clone());
        let request: documents::DocumentFuture<Option<std::path::PathBuf>> =
            Box::pin(async move {
                let dialog = documents::DocumentDialog {
                    title,
                    ..documents::download_dialog_for(&settings).await
                };
                documents.pick_folder(dialog).await
            });
        let env = Rc::clone(self);
        documents::run_request(&self.runtime, request, move |folder| {
            let folder = match folder {
                Ok(Some(folder)) => folder,
                Ok(None) => return,
                Err(error) => return env.failed(error),
            };
            let names: Vec<_> = messages
                .iter()
                .map(|message| {
                    (
                        message.message_id,
                        message_source::saved_name(&message.subject),
                    )
                })
                .collect();
            let request: documents::DocumentFuture<SavedMessages> =
                Box::pin(async move { Ok(core.save_messages(names, &folder).await) });
            let runtime = env.runtime.clone();
            crate::undo::working();
            documents::run_request(&runtime, request, move |saved| {
                crate::undo::worked();
                match saved {
                    Ok(saved) => env.report(&messages, &saved),
                    Err(error) => env.failed(error),
                }
            });
        });
    }

    fn report(&self, chosen: &[ForwardedMessage], saved: &SavedMessages) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let message = outcome(chosen, saved);
        if saved.files.len() == chosen.len() {
            crate::undo::tell(&app, message);
        } else {
            crate::undo::warn(&app, message);
        }
    }

    fn failed(&self, error: String) {
        if let Some(app) = self.app.upgrade() {
            let message = UiMessage::failed("Could not save the message: {}", error);
            crate::undo::warn(&app, message);
        }
    }

    fn tell(&self, message: UiMessage) {
        if let Some(app) = self.app.upgrade() {
            crate::undo::tell(&app, message);
        }
    }
}

/// What became of the messages `chosen`: how many are saved, and which ones
/// could not be had.
fn outcome(chosen: &[ForwardedMessage], saved: &SavedMessages) -> UiMessage {
    let count = saved.files.len();
    if let Some(error) = &saved.stopped {
        return UiMessage::arguments(
            "{} messages saved. Could not save the rest: {}",
            count,
            error,
        );
    }
    if saved.missing.is_empty() {
        return UiMessage::detail("{} messages saved.", count);
    }
    let names: Vec<_> = chosen.iter().map(told_name).collect();
    let mut uses = HashMap::new();
    for name in &names {
        *uses.entry(name).or_insert(0) += 1;
    }
    let missing: Vec<_> = chosen
        .iter()
        .zip(&names)
        .filter(|(message, _)| saved.missing.contains(&message.message_id))
        .map(|(message, name)| match told_date(message) {
            // The replies of a conversation share their subject.
            Some(date) if uses[name] > 1 => format!("{name} ({date})"),
            _ => name.clone(),
        })
        .collect();
    UiMessage::arguments(
        "{} messages saved. Could not fetch: {}",
        count,
        missing.join(", "),
    )
}

/// How the notice names a message it couldn't save: by its subject, as its
/// file would be but without `.eml`, which a file in the folder may be called.
fn told_name(message: &ForwardedMessage) -> String {
    let file = message_source::saved_name(&message.subject);
    file.strip_suffix(".eml").unwrap_or(&file).to_owned()
}

/// When a message is from, if that is known.
fn told_date(message: &ForwardedMessage) -> Option<String> {
    let date = chrono::DateTime::from_timestamp_millis(message.date)
        .filter(|_| message.date > 0)?
        .with_timezone(&chrono::Local);
    Some(date_format::current().date_time(DateStyle::Medium, date.naive_local()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(message_id: i64, subject: &str) -> ForwardedMessage {
        ForwardedMessage {
            message_id,
            account_id: 1,
            thread_id: Some(1),
            subject: subject.to_owned(),
            date: message_id * 86_400_000,
        }
    }

    /// Two messages with one subject are told apart by when they're from, and
    /// neither is called what a file in the folder is.
    #[test]
    fn the_outcome_tells_replies_with_one_subject_apart() {
        let chosen = [
            message(1, "Re: Plan"),
            message(2, "Re: Plan"),
            message(3, "Lunch"),
        ];
        let [first, second] = [0, 1].map(|index| told_date(&chosen[index]).unwrap());
        assert_ne!(first, second);
        let saved = SavedMessages {
            missing: vec![2, 3],
            ..SavedMessages::default()
        };
        assert_eq!(
            outcome(&chosen, &saved).english(),
            format!("0 messages saved. Could not fetch: Re Plan ({second}), Lunch")
        );
    }

    #[test]
    fn the_outcome_names_the_messages_that_could_not_be_had() {
        let chosen = [message(1, "Invoice"), message(2, "Trip"), message(3, "Lunch")];
        let file = |id: i64| (id, std::path::PathBuf::from(format!("{id}.eml")));
        let all = SavedMessages {
            files: vec![file(1), file(2), file(3)],
            ..SavedMessages::default()
        };
        assert_eq!(outcome(&chosen, &all).english(), "3 messages saved.");
        let some = SavedMessages {
            files: vec![file(2)],
            missing: vec![1, 3],
            stopped: None,
        };
        assert_eq!(
            outcome(&chosen, &some).english(),
            "1 messages saved. Could not fetch: Invoice, Lunch"
        );
        let full = SavedMessages {
            files: vec![file(1)],
            missing: Vec::new(),
            stopped: Some(flectar_mail_core::error::CoreError::Other(
                "the disk is full".into(),
            )),
        };
        assert_eq!(
            outcome(&chosen, &full).english(),
            "1 messages saved. Could not save the rest: the disk is full"
        );
    }
}
