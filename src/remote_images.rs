//! Remote image exceptions (#988). The same message policy drives the main
//! reader, messages kept open in a thread, and separate conversation windows.

mod transfer;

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
    /// Whether `message` loads its images from the web: `once` it was asked
    /// for them, or by a choice in Settings. Neither choice covers Spam or a
    /// blocked sender.
    pub(super) fn allow_remote_images(&self, message: &MailMessage, once: bool) -> bool {
        let all = self.remote_images_enabled && !message.in_spam && !message.sender_blocked;
        cfg!(feature = "remote-content")
            && (all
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
    ui.set_domain(
        sender
            .and_then(RemoteImageRule::domain_to_offer)
            .unwrap_or_default()
            .into(),
    );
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
    // A restore, reset or Sync can change the list during an import.
    // Invalidate a preview made against the previous set of exceptions.
    let ui = app.global::<RemoteImages>();
    if ui.get_preview().row_count() > 0 {
        ui.invoke_finish_import(false);
    }
    state.borrow_mut().remote_image_senders = rules.clone();
    show_rules(app, rules);
    if rerender {
        refresh_readers(app, state, runtime);
    }
}

fn entry(rule: &RemoteImageRule, rules: &RemoteImageRules) -> RemoteImageEntry {
    RemoteImageEntry {
        key: rule.as_str().into(),
        domain: !rule.is_address(),
        covered: rule.is_address() && rules.contains(rule.domain()),
    }
}

fn show_rules(app: &AppWindow, rules: &RemoteImageRules) {
    let ui = app.global::<RemoteImages>();
    ui.set_count(rules.len() as i32);
    if rules.is_empty() {
        ui.set_query(slint::SharedString::default());
    }
    let query = ui.get_query().trim().to_ascii_lowercase();
    let rows = rules
        .iter()
        .filter(|rule| rule.as_str().to_ascii_lowercase().contains(&query))
        .map(|rule| entry(rule, rules))
        .collect::<Vec<_>>();
    ui.set_senders(ModelRc::new(VecModel::from(rows)));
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
    documents: &Arc<dyn documents::DocumentProvider>,
    staging: std::path::PathBuf,
) {
    transfer::install(app, state, runtime, documents, staging);
    attach(&ReaderRef::main(app), state, runtime);
    let ui = app.global::<RemoteImages>();
    let weak = app.as_weak();
    let current = Rc::clone(state);
    ui.on_search(move || {
        if let Some(app) = weak.upgrade() {
            show_rules(&app, &current.borrow().remote_image_senders);
        }
    });
    let weak = app.as_weak();
    let current = Rc::clone(state);
    let handle = runtime.clone();
    ui.on_clear(move || {
        if let Some(app) = weak.upgrade() {
            save(&app, &current, &handle, |rules| {
                *rules = RemoteImageRules::default();
                true
            });
        }
    });
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    ui.on_remove(move |key| {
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
            || (key != sender.as_str() && Some(key.as_str()) != sender.domain_to_offer())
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
