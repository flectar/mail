//! "Save as template…" in a message's menu (#1668). The template editor opens
//! over the main window with the message's subject and what its sender wrote,
//! and tells when it had formatting, pictures or files, which a template can't
//! keep. Nothing is kept until the user saves it there.

use super::*;
use flectar_mail_core::models::TemplateFromMessage;
use flectar_mail_core::tasks::SpawnTask as _;

pub(super) fn install(app: &AppWindow) {
    attach(&ReaderRef::main(app));
    let ui = app.global::<MessageTemplate>();
    ui.on_save(|name, shortcut, subject, body| {
        with_composers(|composers| composers.save_from_message(&name, &shortcut, &subject, &body))
            .unwrap_or(false)
    });
    ui.on_splice_text(|text, start, end, insert| {
        placeholders::splice(&text, start, end, &insert).into()
    });
}

/// "Save as template…" in a reader's menu.
pub(crate) fn attach(reader: &ReaderRef) {
    let host = reader.host();
    reader.global::<MessageTemplate>().on_create(move || {
        with_composers(|composers| composers.template_from_shown(&host));
    });
}

impl Composers {
    /// Read the message a reader shows, then open the editor with it.
    fn template_from_shown(&self, host: &ReaderHost) {
        let (row, shown) = self.shown_message(host.key());
        let (Some(core), Some(row)) = (self.core(), row.as_ref().and_then(MailTarget::of)) else {
            return;
        };
        // The message shown, or while its conversation loads, the newest.
        let target = shown.map_or(row, |id| MailTarget::Message {
            id,
            thread_id: row.thread_id(),
        });
        let host = host.clone();
        let task = self
            .runtime
            .spawn_task(async move { core.template_from_message(target).await });
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let made = task.await.unwrap_or_else(|error| Err(error.to_string()));
            if let Some(reader) = host.upgrade() {
                open(&reader, made);
            }
        })
        .is_err()
        {
            abort.abort();
        }
    }

    fn save_from_message(&self, name: &str, shortcut: &str, subject: &str, body: &str) -> bool {
        let Some(app) = self.app.upgrade() else {
            return false;
        };
        match self.save_template(-1, name, shortcut, subject, body) {
            Ok(()) => {
                crate::undo::tell(&app, UiMessage::plain("Email template saved."));
                true
            }
            Err(reason) => {
                app.global::<MessageTemplate>().set_reason(reason);
                false
            }
        }
    }
}

/// The editor in the main window, on what the message gives. A template with
/// unsaved changes there stays, in the editor or in the composer.
fn open(reader: &ReaderRef, made: Result<Option<TemplateFromMessage>, String>) {
    let app = reader.app();
    reader.raise_main();
    let form = app.global::<TemplateForm>();
    let refused = match made {
        Ok(Some(_)) if form.invoke_unsaved() => {
            UiMessage::plain("Save or close the template you're editing first.")
        }
        Ok(Some(made)) => {
            let ui = app.global::<MessageTemplate>();
            ui.set_leaves_out(made.leaves_out);
            ui.set_reason(UiMessage::EMPTY);
            let subject = SharedString::from(made.subject);
            form.invoke_start(
                -1,
                subject.clone(),
                SharedString::new(),
                subject,
                made.body.into(),
            );
            form.set_from_message(true);
            return;
        }
        Ok(None) => UiMessage::plain(
            "An encrypted message can't be saved as a template, as templates are stored unencrypted.",
        ),
        Err(error) => UiMessage::detail("Could not load the message: {}", error),
    };
    crate::undo::tell(app, refused);
}
