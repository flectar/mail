//! Import and export only the exceptions. A device backup still can't add
//! permissions. Adding any from a file needs an explicit review in Settings.

use super::*;
use flectar_mail_core::remote_images::file::{self, ImportError};
use std::path::PathBuf;
use tokio::io::AsyncReadExt;

struct Transfer {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
    staging: PathBuf,
    reviewed: RefCell<Vec<RemoteImageRule>>,
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: &Arc<dyn documents::DocumentProvider>,
    staging: PathBuf,
) {
    let transfer = Rc::new(Transfer {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        documents: Arc::clone(documents),
        staging,
        reviewed: RefCell::default(),
    });
    let ui = app.global::<RemoteImages>();
    let open = Rc::clone(&transfer);
    ui.on_choose_file(move || open.choose());
    let export = Rc::clone(&transfer);
    ui.on_export_file(move || export.export());
    ui.on_finish_import(move |confirmed| {
        let Some(app) = transfer.app.upgrade() else {
            return;
        };
        let ui = app.global::<RemoteImages>();
        let additions = transfer.reviewed.take();
        if ui.get_preview().row_count() == 0 {
            return;
        }
        ui.set_preview(ModelRc::default());
        if confirmed && !additions.is_empty() {
            save(&app, &transfer.state, &transfer.runtime, move |rules| {
                rules.extend(&additions)
            });
        }
    });
}

fn dialog(app: &AppWindow, title: UiMessage) -> documents::DocumentDialog {
    documents::DocumentDialog {
        title: translated(app, &title).to_string(),
        filter: Some((
            translated(app, &UiMessage::plain("Allowed senders and domains")).to_string(),
            &["json"],
        )),
        directory: None,
    }
}

impl Transfer {
    fn choose(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<RemoteImages>();
        if ui.get_picking() || ui.get_saving() || !cfg!(feature = "remote-content") {
            return;
        }
        ui.set_picking(true);
        let pick = self
            .documents
            .import_with(dialog(&app, UiMessage::plain("Import allowed senders")));
        let current = self.state.borrow().remote_image_senders.clone();
        let request = Box::pin(async move {
            let Some(document) = pick.await? else {
                return Ok(None);
            };
            // Keep the host's staged document alive until the read finishes.
            let file = tokio::fs::File::open(document.path())
                .await
                .map_err(|error| error.to_string())?;
            let mut bytes = Vec::new();
            file.take(file::MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|error| error.to_string())?;
            Ok(Some(file::preview(&bytes, &current)))
        });
        let this = Rc::clone(self);
        documents::run_request(&self.runtime, request, move |result| {
            let Some(app) = this.app.upgrade() else {
                return;
            };
            let ui = app.global::<RemoteImages>();
            ui.set_picking(false);
            if !ui.get_expanded() || app.get_active_view() != "settings" {
                return;
            }
            let message = match result {
                Ok(None) => return,
                Err(error) => UiMessage::failed("Could not import allowed senders: {}", error),
                Ok(Some(Err(ImportError::TooLarge))) => {
                    UiMessage::plain("This file is too large for a list of allowed senders.")
                }
                Ok(Some(Err(ImportError::TooMany))) => {
                    UiMessage::detail("You can allow up to {} senders and domains.", MAX_RULES)
                }
                Ok(Some(Err(ImportError::Invalid))) => UiMessage::plain(
                    "Choose a valid JSON list of allowed senders exported from Flectar Mail.",
                ),
                Ok(Some(Ok(rules))) if rules.is_empty() => {
                    UiMessage::plain("No new senders or domains to add.")
                }
                Ok(Some(Ok(rules))) => {
                    let state = this.state.borrow();
                    let rows = rules
                        .iter()
                        .map(|rule| entry(rule, &state.remote_image_senders))
                        .collect::<Vec<_>>();
                    *this.reviewed.borrow_mut() = rules;
                    ui.set_preview(ModelRc::new(VecModel::from(rows)));
                    return;
                }
            };
            undo::tell(&app, message);
        });
    }

    fn export(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<RemoteImages>();
        if ui.get_picking() || ui.get_saving() || ui.get_count() == 0 {
            return;
        }
        ui.set_picking(true);
        let request = documents::export_bytes(
            Arc::clone(&self.documents),
            self.staging.clone(),
            file::export(&self.state.borrow().remote_image_senders),
            "flectar-mail-allowed-senders.json".into(),
            dialog(&app, UiMessage::plain("Export allowed senders")),
        );
        let weak = app.as_weak();
        documents::run_request(&self.runtime, request, move |result| {
            let Some(app) = weak.upgrade() else { return };
            app.global::<RemoteImages>().set_picking(false);
            match result {
                Ok(false) => {}
                Ok(true) => undo::tell(&app, UiMessage::plain("Allowed senders exported.")),
                Err(error) => undo::tell(
                    &app,
                    UiMessage::failed("Could not export allowed senders: {}", error),
                ),
            }
        });
    }
}
