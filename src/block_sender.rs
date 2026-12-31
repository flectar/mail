//! Blocking the sender of the open message (#227). A dialog asks first;
//! their mail in an inbox then moves to Spam, with Undo, and sync sends what
//! they mail later there too (`Core::block_sender`). Settings lists the
//! blocked addresses.

use super::*;
use flectar_mail_core::{display, link_safety::shown_email};
use std::future::Future;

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
    // Settings' list of blocked addresses.
    app.global::<BlockSender>().on_unblock(|address| {
        with_controller(|controller| controller.unblock(address.to_string(), false));
    });
    attach(&ReaderRef::main(app));
}

/// Block the sender of the message a reader shows, from its menu and dialog.
pub(super) fn attach(reader: &ReaderRef) {
    let ui = reader.global::<BlockSender>();
    ui.on_shown_address(|address| shown_email(&address).into());
    let host = reader.host();
    ui.on_start(move || with_controller(|controller| controller.start(&host)));
    let host = reader.host();
    ui.on_confirm(move || with_controller(|controller| controller.confirm(&host)));
    let host = reader.host();
    ui.on_close(move || with_controller(|controller| controller.close(&host)));
}

/// Show the blocked addresses in Settings, once the core is there.
pub(super) fn refresh() {
    with_controller(|controller| controller.refresh_list());
}

/// Undo took a block back.
pub(super) fn unblocked(address: &str) {
    with_controller(|controller| controller.changed(address, false));
}

/// Another device changed the list through Flectar Mail Sync: Settings, the
/// open message's menu and the loaded rows follow.
pub(super) fn reload() {
    with_controller(|controller| controller.reload());
}

impl Controller {
    fn core(&self) -> Option<CoreMailSource> {
        self.state.borrow().core.clone()
    }

    fn raw_address(&self, reader: &ReaderRef) -> String {
        crate::reader_host::shown_message(&self.state, reader.key())
            .map(|message| message.address)
            .unwrap_or_else(|| reader.ui().get_selected_address().to_string())
    }

    /// The menu: ask before blocking the sender of the open message, or
    /// unblock them.
    fn start(&self, host: &ReaderHost) {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let ui = reader.global::<BlockSender>();
        if !ui.get_stage().is_empty() || !ui.get_available() {
            return;
        }
        let address = self.raw_address(&reader);
        if ui.get_blocked() {
            self.unblock(address, true);
            return;
        }
        let Some(core) = self.core() else {
            return;
        };
        let name = reader.ui().get_selected_sender().to_string();
        self.spawn_for(
            host,
            async move { core.block_offer(&address).await },
            move |reader, result| match result {
                Ok(Some(offer)) => {
                    let ui = reader.global::<BlockSender>();
                    // A sender known only by address is named by it once.
                    let name = if name.eq_ignore_ascii_case(&offer.address) {
                        String::new()
                    } else {
                        name
                    };
                    ui.set_name(name.into());
                    ui.set_address(offer.address.into());
                    ui.set_inbox_count(i32::try_from(offer.inbox_count).unwrap_or(i32::MAX));
                    ui.set_stage("confirm".into());
                }
                Ok(None) => {}
                Err(error) => crate::undo::tell(
                    reader.app(),
                    UiMessage::detail("Could not block: {}", error),
                ),
            },
        );
    }

    /// The dialog's Block button.
    fn confirm(&self, host: &ReaderHost) {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let ui = reader.global::<BlockSender>();
        if ui.get_stage() != "confirm" {
            return;
        }
        let Some(core) = self.core() else {
            return;
        };
        let address = ui.get_address().to_string();
        ui.set_stage("working".into());
        self.spawn_for(
            host,
            async move { core.block_sender(&address).await },
            |reader, result| {
                reader.global::<BlockSender>().set_stage("".into());
                match result {
                    Ok(blocked) => {
                        with_controller(|controller| controller.changed(&blocked.address, true));
                        crate::undo::blocked(reader.app(), blocked.address, blocked.action_ids);
                    }
                    Err(error) => crate::undo::tell(
                        reader.app(),
                        UiMessage::detail("Could not block: {}", error),
                    ),
                }
            },
        );
    }

    fn close(&self, host: &ReaderHost) {
        if let Some(reader) = host.upgrade() {
            let ui = reader.global::<BlockSender>();
            if ui.get_stage() != "working" {
                ui.set_stage("".into());
            }
        }
    }

    /// Settings, or the menu of a blocked sender's message: stop blocking
    /// `address`, and say so when asked from a message.
    fn unblock(&self, address: String, tell: bool) {
        let Some(core) = self.core() else {
            return;
        };
        self.spawn(
            async move { core.unblock_sender(&address).await.map(|()| address) },
            move |app, result| match result {
                Ok(address) => {
                    with_controller(|controller| controller.changed(&address, false));
                    if tell {
                        let shown = shown_email(&address);
                        crate::undo::tell(
                            &app,
                            UiMessage::detail("Unblocked {}.", display::address(&shown)),
                        );
                    }
                }
                Err(error) => {
                    crate::undo::tell(&app, UiMessage::detail("Could not unblock: {}", error))
                }
            },
        );
    }

    /// The block list changed: the open message's menu, the loaded rows from
    /// that sender, and Settings follow.
    fn changed(&self, address: &str, blocked: bool) {
        if let Some(app) = self.app.upgrade() {
            crate::reader_host::for_each_reader(&app, |reader| {
                if self.raw_address(reader).eq_ignore_ascii_case(address) {
                    reader.global::<BlockSender>().set_blocked(blocked);
                }
            });
        }
        let from = |message: &MailMessage| message.address.eq_ignore_ascii_case(address);
        self.mark_blocked(|message| from(message).then_some(blocked));
        self.refresh_list();
    }

    /// The loaded rows, the conversations the readers keep and those read
    /// ahead follow the block list: `blocked` says what a message's sender is
    /// now, if it changed. Remote images that load by a choice in Settings do
    /// so only while their sender isn't blocked (#988).
    fn mark_blocked(&self, blocked: impl Fn(&MailMessage) -> Option<bool>) {
        let mut redraw = false;
        let from_all = self.state.borrow().remote_images_enabled;
        let mut mark = |message: &mut MailMessage| {
            if let Some(blocked) = blocked(message) {
                redraw |= message.sender_blocked != blocked
                    && (from_all || message.remote_image_sender.is_some());
                message.sender_blocked = blocked;
            }
        };
        self.state
            .borrow_mut()
            .messages
            .iter_mut()
            .for_each(&mut mark);
        crate::reader_host::each_kept_message(&self.state, &mut mark);
        // Messages read ahead show only once opened, so they need no redraw.
        crate::body_prefetch::each_message(&mut |message: &mut MailMessage| {
            if let Some(blocked) = blocked(message) {
                message.sender_blocked = blocked;
            }
        });
        if redraw && let Some(app) = self.app.upgrade() {
            crate::remote_images::refresh_readers(&app, &self.state, &self.runtime);
        }
    }

    fn reload(&self) {
        let Some(core) = self.core() else {
            return;
        };
        self.spawn(
            async move { core.blocked_addresses().await },
            |app, result| {
                let Ok(addresses) = result else {
                    return;
                };
                // Kept lowercase, as the list compares them.
                let blocked = |address: &str| addresses.contains(&address.to_ascii_lowercase());
                with_controller(|controller| {
                    crate::reader_host::for_each_reader(&app, |reader| {
                        let selected = controller.raw_address(reader);
                        if !selected.is_empty() {
                            reader
                                .global::<BlockSender>()
                                .set_blocked(blocked(selected.as_str()));
                        }
                    });
                    controller.mark_blocked(|message| Some(blocked(&message.address)));
                });
                app.global::<BlockSender>()
                    .set_addresses(ModelRc::new(VecModel::from(
                        addresses
                            .iter()
                            .map(slint::SharedString::from)
                            .collect::<Vec<_>>(),
                    )));
            },
        );
    }

    fn refresh_list(&self) {
        let Some(core) = self.core() else {
            return;
        };
        self.spawn(
            async move { core.blocked_addresses().await },
            |app, result| {
                if let Ok(addresses) = result {
                    let addresses = addresses
                        .into_iter()
                        .map(slint::SharedString::from)
                        .collect::<Vec<_>>();
                    app.global::<BlockSender>()
                        .set_addresses(ModelRc::new(VecModel::from(addresses)));
                }
            },
        );
    }

    /// Run `work` on the runtime and `apply` its result to a reader on the
    /// UI thread, while its window is open.
    fn spawn_for<T: Send + 'static>(
        &self,
        host: &ReaderHost,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
        apply: impl FnOnce(ReaderRef, Result<T, String>) + 'static,
    ) {
        let host = host.clone();
        let task = self.runtime.spawn(work);
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            if let Some(reader) = host.upgrade() {
                apply(reader, result);
            }
        })
        .is_err()
        {
            abort.abort();
        }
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
