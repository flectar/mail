//! "Redirect…" in a message's More menu: the message goes on as it arrived,
//! with its own sender (`Core::redirect_message`).

use super::*;
use crate::compose_controller::{
    complete_compose_recipient, compose_recipient_query, suggested_contact,
};
use crate::mail::MailTarget;
use crate::reader_host::{row, shown_conversation_message};
use flectar_mail_core::Core;
use flectar_mail_core::error::CoreError;
use flectar_mail_core::link_safety::shown_email;
use flectar_mail_core::models::{Address, Provider};

/// The most contacts suggested under the field.
const SUGGESTIONS: i64 = 6;

/// What a reader's dialog is about.
#[derive(Clone, Default)]
struct Form {
    message_id: i64,
    account_id: i64,
    suggestions: Vec<Address>,
    /// Bumped with each search for contacts, so an older answer that comes
    /// late goes nowhere.
    lookup: u64,
}

struct Env {
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static ENV: RefCell<Option<Rc<Env>>> = const { RefCell::new(None) };
    static FORMS: PerReader<Form> = const { PerReader::new() };
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    ENV.set(Some(Rc::new(Env {
        state: Rc::clone(state),
        runtime: runtime.clone(),
    })));
    attach(&ReaderRef::main(app));
}

/// Offer it for a message of an account that sends through a mail server of
/// its own. [`flectar_mail_core::models::AccountConfig::redirects_mail`]
/// knows the server and has the last word.
pub(super) fn show_selected(
    reader: &ReaderRef,
    accounts: &[Account],
    message: Option<&MailMessage>,
) {
    let available = message.is_some_and(|message| {
        accounts.iter().any(|account| {
            account.id == message.account_id
                && account.provider == Provider::Generic
                && matches!(
                    account.mail_protocol,
                    MailProtocol::Imap | MailProtocol::Pop3
                )
        })
    });
    reader.global::<Redirect>().set_available(available);
}

/// Send on the message a reader shows, from its menu and dialog.
pub(super) fn attach(reader: &ReaderRef) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    let ui = reader.global::<Redirect>();
    let (this, host) = (Rc::clone(&env), reader.host());
    ui.on_start(move || this.start(&host));
    let (this, host) = (Rc::clone(&env), reader.host());
    ui.on_send(move || this.send(&host));
    let host = reader.host();
    ui.on_edited(move || env.edited(&host));
    let host = reader.host();
    ui.on_select_contact(move |index| {
        if let Some(reader) = host.upgrade() {
            select_contact(&reader, index);
        }
    });
    let host = reader.host();
    ui.on_dismiss_contacts(move || {
        if let Some(reader) = host.upgrade() {
            suggest(&reader, Vec::new());
        }
    });
    let host = reader.host();
    ui.on_close(move || {
        if let Some(reader) = host.upgrade() {
            reader.global::<Redirect>().set_stage("".into());
        }
    });
}

/// A reader's window closed.
#[cfg(desktop)]
pub(super) fn forget(key: ReaderKey) {
    FORMS.with(|forms| forms.remove(key));
}

fn form(key: ReaderKey) -> Form {
    FORMS.with(|forms| forms.get(key)).unwrap_or_default()
}

impl Env {
    fn core(&self) -> Option<Arc<Core>> {
        self.state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core)
    }

    /// The menu: ask whom the open message goes to.
    fn start(&self, host: &ReaderHost) {
        let key = host.key();
        let (Some(reader), Some(core), Some(row)) =
            (host.upgrade(), self.core(), row(&self.state, key))
        else {
            return;
        };
        let Some(target) = MailTarget::of(&row) else {
            return;
        };
        let shown = shown_conversation_message(&self.state, key);
        let account_id = row.account_id;
        let sender = reader.ui().get_selected_address();
        self.spawn(
            host,
            async move {
                let message_id = match (shown, target) {
                    (Some(id), _) | (None, MailTarget::Message { id, .. }) => id,
                    (None, MailTarget::Thread(thread_id)) => {
                        core.get_latest_thread_body(thread_id).await?.id
                    }
                };
                let account = core
                    .list_account_configs()
                    .await?
                    .into_iter()
                    .find(|account| account.id == account_id && account.redirects_mail());
                Ok(account.map(|account| (message_id, account.email)))
            },
            move |reader, result| match result {
                Ok(Some((message_id, account))) => {
                    let form = Form {
                        message_id,
                        account_id,
                        ..form(reader.key())
                    };
                    FORMS.with(|forms| forms.set(reader.key(), form));
                    suggest(&reader, Vec::new());
                    let ui = reader.global::<Redirect>();
                    ui.set_sender(sender);
                    ui.set_account(account.into());
                    ui.set_to("".into());
                    ui.set_error("".into());
                    ui.set_stage("edit".into());
                }
                Ok(None) => crate::undo::tell(
                    reader.app(),
                    UiMessage::plain(
                        "The mail server of this account puts its own address in place of the sender. Use “Forward as attachment” instead.",
                    ),
                ),
                Err(error) => crate::undo::tell(
                    reader.app(),
                    UiMessage::detail("Could not redirect the message: {}", error),
                ),
            },
        );
    }

    /// The dialog's Redirect button.
    fn send(&self, host: &ReaderHost) {
        let (Some(reader), Some(core)) = (host.upgrade(), self.core()) else {
            return;
        };
        let ui = reader.global::<Redirect>();
        if ui.get_stage() != "edit" {
            return;
        }
        let to = match recipients(&ui.get_to()) {
            Ok(to) => to,
            Err(mistake) => {
                ui.set_error(translated(reader.app(), &mistake));
                return;
            }
        };
        suggest(&reader, Vec::new());
        ui.set_error("".into());
        ui.set_stage("sending".into());
        let message_id = form(reader.key()).message_id;
        let shown = to
            .iter()
            .map(|to| shown_email(&to.email))
            .collect::<Vec<_>>()
            .join(", ");
        self.spawn(
            host,
            async move { core.redirect_message(message_id, &to).await },
            move |reader, result| {
                let ui = reader.global::<Redirect>();
                match result {
                    Ok(()) => {
                        ui.set_stage("".into());
                        crate::undo::tell(
                            reader.app(),
                            UiMessage::detail("Redirected to: {}", shown),
                        );
                    }
                    Err(error) => {
                        ui.set_error(translated(
                            reader.app(),
                            &UiMessage::detail("Could not redirect the message: {}", error),
                        ));
                        ui.set_stage("edit".into());
                    }
                }
            },
        );
    }

    /// The contacts that match the address being typed, without those the
    /// field has already.
    fn edited(&self, host: &ReaderHost) {
        let (Some(reader), Some(core)) = (host.upgrade(), self.core()) else {
            return;
        };
        let ui = reader.global::<Redirect>();
        ui.set_error("".into());
        let typed = ui.get_to().to_lowercase();
        let query = compose_recipient_query(&ui.get_to());
        suggest(&reader, Vec::new());
        if query.is_empty() {
            return;
        }
        let Form {
            account_id, lookup, ..
        } = form(reader.key());
        self.spawn(
            host,
            async move {
                core.list_contacts(query, Some(account_id), SUGGESTIONS)
                    .await
            },
            move |reader, result| {
                if form(reader.key()).lookup != lookup {
                    return;
                }
                match result {
                    Ok(mut contacts) => {
                        contacts.retain(|contact| !typed.contains(&contact.email.to_lowercase()));
                        suggest(&reader, contacts);
                    }
                    Err(error) => tracing::warn!(%error, "no contacts to suggest"),
                }
            },
        );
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

/// Suggest `contacts` under the field, in place of what an earlier search
/// found or may still find.
fn suggest(reader: &ReaderRef, contacts: Vec<Address>) {
    let rows = contacts
        .iter()
        .map(|contact| suggested_contact(contact, false))
        .collect::<Vec<_>>();
    let mut form = form(reader.key());
    form.suggestions = contacts;
    form.lookup = form.lookup.wrapping_add(1);
    FORMS.with(|forms| forms.set(reader.key(), form));
    reader
        .global::<Redirect>()
        .set_contacts(ModelRc::new(VecModel::from(rows)));
}

/// The suggested contact at `index` in place of the address being typed.
fn select_contact(reader: &ReaderRef, index: i32) {
    let suggestions = form(reader.key()).suggestions;
    let Some(contact) = usize::try_from(index)
        .ok()
        .and_then(|index| suggestions.get(index))
    else {
        return;
    };
    let ui = reader.global::<Redirect>();
    ui.set_to(complete_compose_recipient(&ui.get_to(), contact).into());
    suggest(reader, Vec::new());
}

fn recipients(field: &str) -> Result<Vec<Address>, UiMessage> {
    match crate::calendar_form::parse_attendees(field) {
        Ok(to) if to.is_empty() => Err(UiMessage::plain("Enter the address of the new recipient.")),
        Ok(to) => Ok(to),
        Err(entry) => Err(UiMessage::detail("“{}” is not an email address.", entry)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_goes_to_addresses_only() {
        let to = recipients("Ana <ana@client.example>; sam@client.example, ANA@client.example,")
            .unwrap();
        let to: Vec<_> = to.iter().map(|to| to.email.as_str()).collect();
        assert_eq!(to, ["ana@client.example", "sam@client.example"]);
        assert_eq!(
            recipients(" , ").unwrap_err().english(),
            "Enter the address of the new recipient."
        );
        assert_eq!(
            recipients("sam@client.example, Ana").unwrap_err().english(),
            "“Ana” is not an email address."
        );
    }
}
