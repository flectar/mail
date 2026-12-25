//! The reply written under the open message (ui/quick-reply.slint). The
//! composer sends it, after all that it checks and asks first.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use slint::{ComponentHandle, SharedString};
use tokio::runtime::Handle;

use crate::{
    AppWindow, InboxState, QuickReply, UiMessage,
    composer::{self, ReplyStep},
    mail::MailMessage,
    reader_host::{PerReader, ReaderHost, ReaderRef},
    ui_message::AppWindowMessages,
};

/// The conversation and the number of its row or message, which count apart.
type ShownMessage = (Option<i64>, i32);

thread_local! {
    static SHOWN: PerReader<ShownMessage> = const { PerReader::new() };
    /// What was written under messages that no reader shows now.
    static UNSENT: RefCell<HashMap<ShownMessage, SharedString>> = RefCell::default();
}

pub(crate) fn install(app: &AppWindow, state: &Rc<RefCell<InboxState>>, runtime: &Handle) {
    attach(&ReaderRef::main(app));
    let (weak, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
    app.global::<QuickReply>().on_set_offered(move |enabled| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        offer(&app, enabled);
        let Some(core) = state.borrow().core.clone() else {
            return;
        };
        match runtime.block_on(core.set_reply_under_message(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Reply preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the reply preference: {}",
                error,
            )),
        }
    });
}

/// Shows the field in every reader, or in none.
pub(crate) fn offer(app: &AppWindow, enabled: bool) {
    app.global::<QuickReply>().set_offered(enabled);
    #[cfg(desktop)]
    crate::reader_window::quick_reply_offered(enabled);
}

pub(crate) fn attach(reader: &ReaderRef) {
    let ui = reader.global::<QuickReply>();
    let host = reader.host();
    ui.on_send(move || answer(&host, ReplyStep::Send));
    let host = reader.host();
    ui.on_send_later(move || answer(&host, ReplyStep::AskWhen));
}

pub(crate) fn project(reader: &ReaderRef, email: &MailMessage) {
    let shown = (email.thread_id, email.id);
    if SHOWN.with(|messages| messages.get(reader.key())) == Some(shown) {
        return;
    }
    clear(reader);
    SHOWN.with(|messages| messages.set(reader.key(), shown));
    let unsent = UNSENT.with_borrow_mut(|unsent| unsent.remove(&shown));
    reader
        .global::<QuickReply>()
        .set_written(unsent.unwrap_or_default());
}

/// Puts what is written away until its message shows again.
pub(crate) fn clear(reader: &ReaderRef) {
    let ui = reader.global::<QuickReply>();
    let written = ui.get_written();
    if let Some(shown) = SHOWN.with(|messages| messages.remove(reader.key()))
        && !written.trim().is_empty()
    {
        UNSENT.with_borrow_mut(|unsent| unsent.insert(shown, written));
    }
    ui.set_written(SharedString::new());
}

fn answer(host: &ReaderHost, step: ReplyStep) {
    let Some(reader) = host.upgrade() else {
        return;
    };
    let ui = reader.global::<QuickReply>();
    let written = ui.get_written();
    if !written.trim().is_empty() && composer::answer(reader.key(), &written, step) {
        ui.set_written(SharedString::new());
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

    use super::*;

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn message(id: i32) -> MailMessage {
        let fixture = serde_json::json!({
            "id": id, "account": "me@example.test", "folder": "INBOX", "sender": "Anna",
            "address": "anna@example.test", "initials": "A", "subject": "Poster", "preview": "",
            "label_summary": "", "unread": false, "starred": false, "has_attachments": false,
        });
        MailMessage::from_fixture(serde_json::from_value(fixture).unwrap())
    }

    #[test]
    fn a_reply_stays_with_its_message() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let reader = ReaderRef::main(&app);
        let ui = reader.global::<QuickReply>();

        project(&reader, &message(1));
        ui.set_written("Yes, please.".into());
        // The same message comes again, as after a sync.
        project(&reader, &message(1));
        assert_eq!(ui.get_written(), "Yes, please.");

        project(&reader, &message(2));
        assert_eq!(ui.get_written(), "");

        clear(&reader);
        project(&reader, &message(1));
        assert_eq!(ui.get_written(), "Yes, please.");
    }
}
