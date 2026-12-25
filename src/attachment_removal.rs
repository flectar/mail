//! The button that takes a file out of the open message
//! (`Core::remove_file`), and saves it first when asked.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use flectar_mail_core::{
    error::CoreError,
    models::{Account, MailProtocol},
};

use crate::{
    AttachmentRemoval, InboxState, UiMessage,
    documents::{self, DocumentProvider},
    mail::MailMessage,
    number_format,
    reader_host::{ReaderHost, ReaderRef},
    ui_message::translated,
};

/// Offer it for a message of an account on an IMAP server.
pub(crate) fn show_selected(
    reader: &ReaderRef,
    accounts: &[Account],
    message: Option<&MailMessage>,
) {
    let available = message.is_some_and(|message| {
        accounts.iter().any(|account| {
            account.id == message.account_id && account.mail_protocol == MailProtocol::Imap
        })
    });
    reader
        .global::<AttachmentRemoval>()
        .set_available(available);
}

pub(crate) fn register(
    reader: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: Arc<dyn DocumentProvider>,
) {
    let ui = reader.global::<AttachmentRemoval>();
    // The file a dialog is about, and its size.
    let file = Rc::new(Cell::new(None));

    let (host, inbox, tasks, chosen) = (
        reader.host(),
        Rc::clone(state),
        runtime.clone(),
        Rc::clone(&file),
    );
    ui.on_start(move |id, name| {
        let core = inbox.borrow().core.clone();
        let (Some(core), Ok(id)) = (core, id.parse::<i64>()) else {
            return;
        };
        let core = core.account_preferences_core();
        let looking = async move { core.removable_file(id).await };
        let chosen = Rc::clone(&chosen);
        run(&host, &tasks, looking, move |reader, found| {
            let refused = match found {
                Ok(Some(found)) => {
                    let ui = reader.global::<AttachmentRemoval>();
                    ui.set_name(name);
                    ui.set_signed(found.signed);
                    ui.set_error("".into());
                    ui.set_stage("confirm".into());
                    chosen.set(Some((id, found.bytes)));
                    return;
                }
                Ok(None) => UiMessage::plain("This file can't be removed from its message."),
                Err(error) => UiMessage::detail("Could not remove the attachment: {}", error),
            };
            crate::undo::tell(reader.app(), refused);
        });
    });

    let (host, inbox, tasks) = (reader.host(), Rc::clone(state), runtime.clone());
    let remove = Rc::new(move |save_with: Option<Arc<dyn DocumentProvider>>| {
        let core = inbox.borrow().core.clone();
        let (Some(reader), Some(core), Some((id, bytes))) = (host.upgrade(), core, file.get())
        else {
            return;
        };
        let ui = reader.global::<AttachmentRemoval>();
        ui.set_error("".into());
        ui.set_stage("removing".into());
        let name = ui.get_name();
        let note = UiMessage::arguments(
            "Removed attachment: {}, {}",
            &name,
            number_format::bytes(bytes),
        );
        let note = translated(reader.app(), &note);
        let even_signed = ui.get_signed();
        let core = core.account_preferences_core();
        let reading = Arc::clone(&core);
        let saving = async move {
            let Some(provider) = save_with else {
                return Ok(true);
            };
            let path = reading.get_attachment(id).await?;
            let dialog = documents::download_dialog_for(&reading).await;
            provider
                .export_with(path.into(), documents::safe_name(&name, None), dialog)
                .await
                .map_err(CoreError::Other)
        };
        let removing = async move { core.remove_file(id, &note, even_signed).await };
        run(&host, &tasks, after_saving(saving, removing), |reader, removed| {
            let ui = reader.global::<AttachmentRemoval>();
            match removed {
                Ok(false) => ui.set_stage("confirm".into()),
                Ok(true) => {
                    ui.set_stage("".into());
                    let done = UiMessage::detail("Removed from the message: {}", ui.get_name());
                    crate::undo::tell(reader.app(), done);
                }
                Err(error) => {
                    let failed = UiMessage::detail("Could not remove the attachment: {}", error);
                    ui.set_error(translated(reader.app(), &failed));
                    ui.set_stage("confirm".into());
                }
            }
        });
    });
    let saving = Rc::clone(&remove);
    ui.on_save_and_remove(move || saving(Some(Arc::clone(&documents))));
    ui.on_remove(move || remove(None));

    let host = reader.host();
    ui.on_close(move || {
        if let Some(reader) = host.upgrade() {
            reader.global::<AttachmentRemoval>().set_stage("".into());
        }
    });
}

/// Runs `work` and gives its result to the reader, while its window is open.
fn run<T: Send + 'static>(
    host: &ReaderHost,
    runtime: &tokio::runtime::Handle,
    work: impl Future<Output = Result<T, CoreError>> + Send + 'static,
    apply: impl FnOnce(ReaderRef, Result<T, String>) + 'static,
) {
    let host = host.clone();
    let task = runtime.spawn(work);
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

/// Removes only what was saved. `false` when nothing was: the user closed the
/// dialog.
async fn after_saving(
    saving: impl Future<Output = Result<bool, CoreError>>,
    removing: impl Future<Output = Result<(), CoreError>>,
) -> Result<bool, CoreError> {
    let is_saved = saving.await?;
    if is_saved {
        removing.await?;
    }
    Ok(is_saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_file_leaves_its_message_only_once_it_is_saved() {
        for (saved, expected) in [(Ok(true), true), (Ok(false), false)] {
            let removed = Cell::new(false);
            let done = after_saving(async { saved }, async {
                removed.set(true);
                Ok(())
            })
            .await;
            assert_eq!((done.unwrap(), removed.get()), (expected, expected));
        }

        let removed = Cell::new(false);
        let failed = after_saving(async { Err(CoreError::Other("disk full".into())) }, async {
            removed.set(true);
            Ok(())
        });
        assert!(failed.await.is_err());
        assert!(!removed.get());
    }
}
