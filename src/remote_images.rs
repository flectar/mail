//! Allowed senders and domains for automatic remote images (#988). A message
//! whose sender is listed and whose From: address passed authentication loads
//! its remote images without asking; any other message keeps the choice on
//! its blocked-images banner. Settings lists the entries.

use super::*;
use std::future::Future;

const SENDER_SAVE_FAILED: &str = "Could not save allowed senders: {}";

/// Whether `message` may load remote images without asking because its sender
/// is allowed. Only authenticated mail uses an entry, so a forged From:
/// cannot borrow one.
pub(crate) fn message_allowed(senders: &[String], message: &MailMessage) -> bool {
    let verified = !message.sender_verification.is_empty();
    flectar_mail_core::models::remote_image_sender_allowed(senders, &message.address, verified)
}

/// Show the allowed senders from saved settings, and redraw when the list
/// changed. Called when startup, Sync, a restore or a data reset applies
/// settings. `rerender` is false for startup, which renders afterwards.
pub(super) fn settings_applied(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    senders: &[String],
    rerender: bool,
) {
    let changed = {
        let mut state = state.borrow_mut();
        if state.remote_image_senders == senders {
            false
        } else {
            state.remote_image_senders = senders.to_vec();
            true
        }
    };
    show_senders(app, senders);
    if !changed || !rerender {
        return;
    }
    if let Err(error) = render_current(app, state, runtime) {
        tracing::warn!(%error, "redrawing the message with new allowed senders failed");
    }
    #[cfg(desktop)]
    crate::reader_window::remote_image_senders_changed();
}

fn show_senders(app: &AppWindow, senders: &[String]) {
    set_senders(app.global::<RemoteImages>(), senders);
    crate::reader_host::for_each_reader(app, |reader| {
        set_senders(reader.remote_images(), senders);
    });
}

fn set_senders(ui: RemoteImages<'_>, senders: &[String]) {
    ui.set_senders(ModelRc::new(VecModel::from(
        senders
            .iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    )));
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static CONTROLLER: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
}

fn with_controller(f: impl FnOnce(&Rc<Controller>)) {
    let controller = CONTROLLER.with(|slot| slot.borrow().clone());
    if let Some(controller) = controller {
        f(&controller);
    }
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    CONTROLLER.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(Controller {
            app: app.as_weak(),
            state: Rc::clone(state),
            runtime: runtime.clone(),
        }));
    });
    // Settings' list of allowed senders.
    app.global::<RemoteImages>().on_remove(|sender| {
        with_controller(|controller| controller.remove(sender.to_string()));
    });
    attach(&ReaderRef::main(app));
}

/// The blocked-images banner of a reader: remember its message's sender, or
/// the sender's domain.
pub(super) fn attach(reader: &ReaderRef) {
    let ui = reader.remote_images();
    let host = reader.host();
    ui.on_allow_sender(move || with_controller(|controller| controller.allow(&host, false)));
    let host = reader.host();
    ui.on_allow_domain(move || with_controller(|controller| controller.allow(&host, true)));
}

impl Controller {
    fn core(&self) -> Option<CoreMailSource> {
        self.state.borrow().core.clone()
    }

    /// Remember the open message's sender, or with `domain`, its domain.
    fn allow(&self, host: &ReaderHost, domain: bool) {
        let Some(reader) = host.upgrade() else {
            return;
        };
        // The banner only offers these on authenticated mail; refuse if a
        // stale click arrives after the message changed.
        if reader
            .ui()
            .get_selected_sender_verification()
            .is_empty()
        {
            return;
        }
        let address = reader.ui().get_selected_address().to_string();
        let sender = if domain {
            crate::favicon::domain_from_address(&address).unwrap_or_default()
        } else {
            address
        };
        if sender.is_empty() {
            return;
        }
        let Some(core) = self.core() else {
            return;
        };
        self.spawn(
            async move { core.allow_remote_image_sender(&sender).await },
            |app, result| match result {
                Ok(senders) => with_controller(|controller| controller.changed(&app, senders)),
                Err(error) => {
                    crate::undo::tell(&app, UiMessage::detail(SENDER_SAVE_FAILED, error))
                }
            },
        );
    }

    /// Settings: stop loading images automatically from `sender`.
    fn remove(&self, sender: String) {
        let Some(core) = self.core() else {
            return;
        };
        self.spawn(
            async move { core.disallow_remote_image_sender(&sender).await },
            |app, result| match result {
                Ok(senders) => with_controller(|controller| controller.changed(&app, senders)),
                Err(error) => {
                    crate::undo::tell(&app, UiMessage::detail(SENDER_SAVE_FAILED, error))
                }
            },
        );
    }

    fn changed(&self, app: &AppWindow, senders: Vec<String>) {
        settings_applied(app, &self.state, &self.runtime, &senders, true);
    }

    /// Run `work` on the runtime and `apply` its result on the UI thread.
    fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
        apply: impl FnOnce(AppWindow, Result<T, String>) + 'static,
    ) {
        let weak = self.app.clone();
        let task = self.runtime.spawn(work);
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            if let Some(app) = weak.upgrade() {
                apply(app, result);
            }
        })
        .is_err()
        {
            abort.abort();
        }
    }
}
