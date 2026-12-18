//! Remote image exceptions (#988). The same message policy drives the main
//! reader, messages kept open in a thread, and separate conversation windows.

use super::*;
use flectar_mail_core::remote_images::{MAX_RULES, RemoteImageRule, RemoteImageRules};

impl MailMessage {
    fn image_sender(&self) -> Option<&RemoteImageRule> {
        self.remote_image_sender
            .as_ref()
            .filter(|_| !self.sender_blocked)
    }
}

impl InboxState {
    pub(super) fn allow_remote_images(&self, message: &MailMessage, once: bool) -> bool {
        cfg!(feature = "remote-content")
            && (self.remote_images_enabled
                || once
                || message
                    .image_sender()
                    .is_some_and(|sender| self.remote_image_senders.allows(sender)))
    }
}

/// A change of message, sender or eligibility cancels an open question.
pub(super) fn project(reader: &ReaderRef, message: &MailMessage, keep_open: bool) {
    let ui = reader.remote_images();
    let sender = message.image_sender();
    let address = sender.map_or("", RemoteImageRule::as_str);
    if !keep_open || ui.get_sender() != address || address.is_empty() {
        ui.set_choosing(false);
    }
    ui.set_sender(address.into());
    ui.set_domain(sender.map_or("", RemoteImageRule::domain).into());
}

pub(super) fn settings_applied(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    rules: &RemoteImageRules,
    rerender: bool,
) {
    if !cfg!(feature = "remote-content") || &state.borrow().remote_image_senders == rules {
        return;
    }
    state.borrow_mut().remote_image_senders = rules.clone();
    app.global::<RemoteImages>()
        .set_senders(ModelRc::new(VecModel::from(
            rules
                .iter()
                .map(|rule| slint::SharedString::from(rule.as_str()))
                .collect::<Vec<_>>(),
        )));
    if rerender {
        refresh_readers(app, state, runtime);
    }
}

pub(super) fn refresh_readers(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    if let Err(error) = render_current(app, state, runtime) {
        tracing::warn!(%error, "refreshing remote images failed");
    }
    #[cfg(desktop)]
    crate::reader_window::remote_image_senders_changed();
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    attach(&ReaderRef::main(app), state, runtime);
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    app.global::<RemoteImages>().on_remove(move |key| {
        if let (Some(app), Some(rule)) = (weak.upgrade(), RemoteImageRule::parse(&key)) {
            save(&app, &state, &runtime, move |rules| {
                rules.remove(&rule);
                true
            });
        }
    });
}

pub(super) fn attach(
    reader: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let host = reader.host();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    reader.remote_images().on_allow(move |key| {
        let Some(reader) = host.upgrade() else { return };
        let Some(message) = reader_host::shown_message(&state, reader.key()) else {
            return;
        };
        let Some(sender) = message.image_sender() else {
            return;
        };
        if !reader.ui().get_remote_images_blocked()
            || reader.email().get_message_id() != message.id
            || reader.remote_images().get_sender() != sender.as_str()
            || (key != sender.as_str() && key != sender.domain())
        {
            return;
        }
        if let Some(rule) = RemoteImageRule::parse(&key) {
            save(reader.app(), &state, &runtime, move |rules| {
                rules.extend(&[rule])
            });
        }
    });
}

/// Edit the current settings on the store's writer thread. Never replace
/// a list read before a Sync run with a stale copy from a reader.
fn save(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    change: impl FnOnce(&mut RemoteImageRules) -> bool + Send + 'static,
) {
    if !cfg!(feature = "remote-content") || app.global::<RemoteImages>().get_saving() {
        return;
    }
    let Some(core) = state.borrow().core.clone() else {
        return;
    };
    reader_host::for_each_reader(app, |reader| reader.remote_images().set_saving(true));
    let request = Box::pin(async move {
        core.update_settings(move |settings| {
            let rules = &mut settings.remote_image_senders;
            change(rules).then(|| rules.clone())
        })
        .await
    });
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let handle = runtime.clone();
    documents::run_request(runtime, request, move |result| {
        let Some(app) = weak.upgrade() else { return };
        reader_host::for_each_reader(&app, |reader| reader.remote_images().set_saving(false));
        match result {
            Ok(Some(rules)) => settings_applied(&app, &state, &handle, &rules, true),
            Ok(None) => undo::tell(
                &app,
                UiMessage::detail("You can allow up to {} senders and domains.", MAX_RULES),
            ),
            Err(error) => undo::tell(
                &app,
                UiMessage::detail("Could not save allowed senders: {}", error),
            ),
        }
    });
}
