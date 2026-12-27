//! Files owns one serialized async session. UI callbacks only capture input and
//! schedule work; protocol, database, dialogs and disk I/O never block Slint.
use crate::date_format::{self, DateFormats, DateStyle};
use crate::document_preview::{Preview, preview};
use crate::documents::safe_name;
use crate::file_kinds;
use crate::ui_message::{UiMessage, translated};
use crate::{AppWindow, FileDay, FileRow, FilesUi, InboxState, OperationRow};
use chrono::{Datelike, NaiveDate};
use flectar_mail_core::files::{
    self, FileClient,
    service::{
        Description, Entry, FilesService as Directory, Output as ServiceOutput,
        Preview as ServicePreview, Selection, Status,
    },
};
use flectar_mail_core::{display, mime::without_bidi_controls};
use slint::{
    ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
use tokio::sync::Mutex;

struct SyncWorker(tokio::task::JoinHandle<()>);
impl Drop for SyncWorker {
    fn drop(&mut self) {
        self.0.abort();
    }
}
#[cfg(mobile)]
static SUSPEND: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

#[cfg(mobile)]
pub(crate) fn suspend() {
    crate::pdf_preview::cancel_active();
    if let Some(suspend) = SUSPEND.get() {
        suspend();
    }
}

pub(crate) fn register(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: Arc<dyn crate::documents::DocumentProvider>,
    scratch_root: std::path::PathBuf,
    opener: crate::ExternalUrlOpener,
) {
    app.global::<FilesUi>().set_pdf_supported(true);
    #[cfg(mobile)]
    {
        let weak = app.as_weak();
        let _ = SUSPEND.set(Box::new(move || {
            let _ = weak.upgrade_in_event_loop(|app| {
                let ui = app.global::<FilesUi>();
                ui.invoke_command("release-preview".into(), "".into(), "".into());
                ui.set_preview_open(false);
            });
        }));
        crate::platform::install_preview_lifecycle();
    }
    let view_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let directory = Arc::new(Mutex::new((
        (0usize, 0u64),
        Directory {
            attachments: true,
            ..Default::default()
        },
    )));
    let pdf_document = Arc::new(std::sync::Mutex::new(None::<Arc<Vec<u8>>>));
    let profile_pdf = pdf_document.clone();
    let weak = app.as_weak();
    let inbox = Rc::clone(state);
    let handle = runtime.clone();
    let worker = Rc::new(RefCell::new(
        None::<(Arc<flectar_mail_core::Core>, SyncWorker)>,
    ));
    let preview_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pending = Rc::new(RefCell::new(None::<tokio::task::AbortHandle>));
    let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let account_epoch = Rc::new(std::cell::Cell::new(0_u64));
    let account_state = state.clone();
    let account_pending = pending.clone();
    let account_generation = generation.clone();
    let account_pdf = pdf_document.clone();
    let epoch = account_epoch.clone();
    let previous_accounts = Rc::new(RefCell::new(Vec::<i64>::new()));
    let window = app.as_weak();
    app.global::<FilesUi>().on_context_changed(move || {
        let ids = account_state
            .borrow()
            .connected_accounts
            .iter()
            .map(|a| a.id)
            .collect::<Vec<_>>();
        if *previous_accounts.borrow() == ids {
            return;
        }
        *previous_accounts.borrow_mut() = ids;
        epoch.set(epoch.get().wrapping_add(1));
        account_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(task) = account_pending.borrow_mut().take() {
            task.abort();
        }
        *account_pdf.lock().unwrap() = None;
        if let Some(app) = window.upgrade() {
            reset_profile(&app);
        }
    });
    let profile_pending = pending.clone();
    let profile_generation = generation.clone();
    let profile_ui = weak.clone();
    let worker_state = inbox.clone();
    let worker_slot = worker.clone();
    let worker_runtime = handle.clone();
    // The view asks for the next two on its own timers, which run only while
    // it is shown. This one keeps the sync worker on the profile in use.
    let keep_worker = move || {
        if profile_ui
            .upgrade()
            .is_none_or(|app| app.get_active_view() != "files")
        {
            return;
        }
        let core = worker_state.borrow().core.as_ref().map(|c| c.file_core());
        if let Some(core) = core {
            if worker_slot
                .borrow()
                .as_ref()
                .is_none_or(|(prior, _)| !Arc::ptr_eq(prior, &core))
            {
                if worker_slot.borrow().is_some() {
                    profile_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Some(task) = profile_pending.borrow_mut().take() {
                        task.abort();
                    }
                    if let Some(app) = profile_ui.upgrade() {
                        reset_profile(&app);
                        *profile_pdf.lock().unwrap() = None;
                    }
                }
                *worker_slot.borrow_mut() = Some((
                    core.clone(),
                    SyncWorker(worker_runtime.spawn(files::sync::run((*core).clone()))),
                ));
            }
        } else if worker_slot.borrow_mut().take().is_some() {
            profile_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(task) = profile_pending.borrow_mut().take() {
                task.abort();
            }
            if let Some(app) = profile_ui.upgrade() {
                reset_profile(&app);
                *profile_pdf.lock().unwrap() = None;
            }
        }
    };
    let progress = Arc::new(files::progress::Progress::default());
    let observed = progress.clone();
    // And this one says how far a transfer has come.
    let show_progress = move |app: &AppWindow| {
        let ui = app.global::<FilesUi>();
        if ui.get_busy() {
            let p = observed.snapshot();
            ui.set_transfer_status(translated(app, &progress_message(p)));
        }
    };

    app.global::<FilesUi>().on_command(move |action, a, b| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let ui = app.global::<FilesUi>();
        if action.as_str() == "worker" {
            keep_worker();
            return;
        }
        if action.as_str() == "progress" {
            show_progress(&app);
            return;
        }
        if action.as_str() == "load" { view_active.store(true, std::sync::atomic::Ordering::SeqCst); }
        if action.as_str() == "release-view" {
            view_active.store(false, std::sync::atomic::Ordering::SeqCst);
            // The sync worker only refreshes rebuildable projections. A user
            // transfer is a separate task and is allowed to finish.
            worker.borrow_mut().take();
            if preview_pending.swap(false, std::sync::atomic::Ordering::SeqCst) {
                generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(task) = pending.borrow_mut().take() { task.abort(); }
                ui.set_busy(false);
            }
            *pdf_document.lock().unwrap() = None;
            ui.set_pdf_pages(0);
            ui.set_preview_image(slint::Image::default());
            ui.set_preview_text("".into());
            ui.set_preview_open(false);
            ui.set_list_loading(false);
            ui.set_rows(Default::default());
            ui.set_operations(Default::default());
            ui.set_transfers_open(false);
            let directory = directory.clone();
            let generation = generation.clone();
            let current = generation.load(std::sync::atomic::Ordering::SeqCst);
            let view_active = view_active.clone();
            handle.spawn(async move {
                let mut workspace = directory.lock().await;
                if !view_active.load(std::sync::atomic::Ordering::SeqCst) && generation.load(std::sync::atomic::Ordering::SeqCst) == current {
                    workspace.1.entries = Vec::new();
                    workspace.1.client = None;
                    workspace.1.mail_search = None;
                }
            });
            return;
        }
        if action.as_str() == "release-preview" {
            if preview_pending.swap(false, std::sync::atomic::Ordering::SeqCst) {
                generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(task) = pending.borrow_mut().take() { task.abort(); }
                ui.set_busy(false);
            }
            *pdf_document.lock().unwrap() = None;
            ui.set_pdf_pages(0);
            ui.set_preview_image(slint::Image::default());
            ui.set_preview_text("".into());
            return;
        }
        if action.as_str() == "cancel" {
            generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(task) = pending.borrow_mut().take() {
                task.abort();
            }
            let signing_in = end_sign_in(&app);
            if signing_in && let Some(core) = inbox.borrow().core.as_ref() {
                core.cancel_oauth();
            }
            ui.set_busy(false);
            ui.set_list_loading(false);
            if signing_in {
                ui.set_status("".into());
                return;
            }
            if preview_pending.swap(false, std::sync::atomic::Ordering::SeqCst) {
                ui.set_status("".into());
                return;
            }
            ui.set_selected(-1);
            if !ui.get_activity_open() {
                close_preview(&ui);
            }
            ui.set_can_create(false);
            ui.set_can_more(false);
            ui.set_status(translated(
                &app,
                &UiMessage::plain(
                    "Cancelled. Refresh storage before retrying; a server change may have completed.",
                ),
            ));
            return;
        }
        if ui.get_busy() {
            // Double-clicking a folder fires `clicked` ("details") immediately
            // before `double-clicked` ("enter"). Let navigation preempt an
            // in-flight preview or details read instead of dropping it.
            if matches!(action.as_str(), "enter" | "up")
                && preview_pending.swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(task) = pending.borrow_mut().take() {
                    task.abort();
                }
                ui.set_busy(false);
            } else {
                return;
            }
        }
        let Some(core) = inbox.borrow().core.as_ref().map(|c| c.file_core()) else {
            ui.set_status(translated(
                &app,
                &UiMessage::plain("Mail is still starting. Try again shortly."),
            ));
            return;
        };
        let identity = (Arc::as_ptr(&core) as usize, account_epoch.get());
        if worker
            .borrow()
            .as_ref()
            .is_none_or(|(prior, _)| !Arc::ptr_eq(prior, &core))
        {
            *worker.borrow_mut() = Some((
                core.clone(),
                SyncWorker(handle.spawn(files::sync::run((*core).clone()))),
            ));
        }
        if lists_anew(&action) {
            ui.set_dialog("".into());
            ui.set_preview_open(false);
            ui.set_preview_image(slint::Image::default());
            ui.set_pdf_pages(0);
            *pdf_document.lock().unwrap() = None;
        }
        if matches!(action.as_str(), "preview" | "details" | "notifications" | "clear-notifications") {
            ui.set_preview_image(slint::Image::default());
            ui.set_preview_text("".into());
            ui.set_preview_is_image(false);
            ui.set_activity_open(matches!(action.as_str(), "notifications" | "clear-notifications"));
            ui.set_preview_open(true);
        }
        if matches!(action.as_str(), "preview" | "details" | "notifications" | "clear-notifications") {
            ui.set_pdf_pages(0);
            ui.set_pdf_zoom(100);
            *pdf_document.lock().unwrap() = None;
        }
        let pdf_source = pdf_document.lock().unwrap().clone();
        let pdf_document = pdf_document.clone();
        let selected = if action.as_str() == "enter" {
            a.parse::<i32>().unwrap_or_else(|_| ui.get_selected())
        } else {
            ui.get_selected()
        };
        // The file goes along: the row may hold another one by the time the
        // action gets there.
        let selected = usize::try_from(selected).ok().and_then(|index| {
            let row = ui.get_rows().row_data(index)?;
            Some(Selection { index, identity: row.identity.into() })
        });
        let collision = ui.get_collision();
        let case_insensitive = ui.get_case_insensitive();
        let action = action.to_string();
        let list_loading =
            lists_anew(&action) && action != "disconnect" && b.as_str() != "onedrive";
        // What the preview shows of the chosen file, read again after a change.
        let shown = if ui.get_preview_open() && !ui.get_activity_open() {
            read_again(&action, ui.get_showing_details())
        } else {
            None
        };
        let a = if action.as_str()=="filter" {
            let size = |s:slint::SharedString|->Option<u32> {s.parse().ok()};
            let min=ui.get_min_size();let max=ui.get_max_size();
            if (!min.is_empty()&&size(min.clone()).is_none())||(!max.is_empty()&&size(max.clone()).is_none()) {
                ui.set_status(translated(&app, &UiMessage::plain("Enter file sizes as whole bytes between 0 and 4294967295.")));return;
            }
            serde_json::json!({"nodeType":match ui.get_file_kind(){1=>Some("file"),2=>Some("directory"),_=>None},"minSize":size(min),"maxSize":size(max),"sort":match ui.get_file_sort(){1=>"size",2=>"nodeType",_=>"name"},"descending":ui.get_descending()}).to_string()
        } else {a.to_string()};
        let b = b.to_string();
        let onedrive_oauth = action == "connect" && b == "onedrive";
        if onedrive_oauth {
            if app.get_oauth_in_progress() || app.get_oauth_settings_saving() {
                ui.set_status(translated(&app, &UiMessage::plain(
                    "Another browser authorization is already in progress; finish it or choose Cancel.",
                )));
                return;
            }
            app.set_oauth_authorization_url("".into());
            app.set_oauth_browser_error(false);
            app.set_oauth_in_progress(true);
            ui.set_signing_in(true);
        }
        let documents = documents.clone();
        let scratch_root = scratch_root.clone();
        let opener = opener.clone();
        let directory = Arc::clone(&directory);
        let weak = weak.clone();
        progress.reset();
        ui.set_transfer_status("".into());
        let progress=progress.clone();
        preview_pending.store(matches!(action.as_str(), "preview" | "pdf-page" | "details" | "notifications" | "clear-notifications"), std::sync::atomic::Ordering::SeqCst);
        let preview_pending = preview_pending.clone();
        ui.set_list_loading(list_loading);
        ui.set_busy(true);
        ui.set_status("".into());
        // The change that was chosen in the list of transfers.
        let chosen = match action.as_str() {
            "transfers" | "retry-operation" | "cancel-operation" | "resolve-operation" => {
                a.parse::<i64>().ok()
            }
            _ => None,
        };
        if action == "retry-operation" && let Some(id) = chosen {
            change_transfer(&ui, id, |row| {
                row.state = "running".into();
                row.error = Default::default();
            });
        }
        let current_generation = generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let generation = Arc::clone(&generation);
        let task = handle.spawn(async move {
            let mut workspace = directory.lock().await;
            if workspace.0!=identity {workspace.0=identity;workspace.1=Directory{attachments:true,..Default::default()};}
            let dir=&mut workspace.1;
            dir.collision = match collision {
                1 => files::CollisionPolicy::Rename,
                2 => files::CollisionPolicy::Replace,
                3 => files::CollisionPolicy::Newest,
                _ => files::CollisionPolicy::Reject,
            };
            dir.case_insensitive = case_insensitive;
            let mut scratch = None;
            let selection = if action == "download" {
                let _ = tokio::fs::create_dir_all(&scratch_root).await;
                match tempfile::tempdir_in(&scratch_root) {
                    Ok(dir) => {
                        let path = dir.path().join("download");
                        scratch = Some(dir);
                        Ok(Some(crate::documents::ImportedDocument::source(path)))
                    }
                    Err(e) => Err(e.to_string()),
                }
            } else if matches!(action.as_str(), "upload" | "replace") {
                documents.import().await
            } else {
                Ok(None)
            };
            let export_path = selection.as_ref().ok().and_then(|v| v.as_ref()).map(|v| v.path().to_owned());
            let mut result = match selection {
                Err(error) => Err(error),
                Ok(None) if matches!(action.as_str(), "upload" | "replace") => {
                    Ok(Output::Status(UiMessage::plain("File selection cancelled.")))
                }
                Ok(_) if action == "pdf-page" => match (pdf_source, a.parse::<u32>(), b.parse::<u32>()) {
                    (Some(data), Ok(index), Ok(zoom)) => crate::pdf_preview::render(data.clone(), index, zoom).await
                        .map(|page| Output::Preview(Preview::Pdf(data, page))),
                    _ => Err("Select a PDF to preview.".into()),
                },
                Ok(document) => {
                    let auth_error = if onedrive_oauth {
                        match dir.account_id() {
                            Some(id) => {
                                let browser_app = weak.clone();
                                let opener = opener.clone();
                                core.authorize_onedrive_files(id, move |url| {
                                    crate::oauth_browser::begin(browser_app, url, opener)
                                })
                                .await
                                .err()
                                .map(|e| e.to_string())
                            }
                            None => Some("Select a Microsoft account first.".into()),
                        }
                    } else {
                        None
                    };
                    if let Some(error) = auth_error {
                        Err(error)
                    } else {
                        let name = document
                            .as_ref()
                            .filter(|_| matches!(action.as_str(), "upload" | "replace"))
                            .and_then(|document| document.name());
                        let path = document.as_ref().map(|document| document.path().to_owned());
                        match files::progress::track(progress, dir.execute(&core, &action, &a, &b, selected.as_ref(), path, name.as_deref())).await {
                            Ok(ServiceOutput::Operations(rows)) => Ok(Output::Operations(rows)),
                            Ok(ServiceOutput::Waiting(changes)) => Ok(Output::Waiting(changes)),
                            Ok(ServiceOutput::Status(Status::LinkCreated(link))) => Ok(Output::Link(link)),
                            Ok(ServiceOutput::Status(status)) => Ok(Output::Status(status_message(status))),
                            Ok(ServiceOutput::Preview(ServicePreview::Described(description))) => {
                                Ok(Output::Described(description))
                            }
                            Ok(ServiceOutput::Preview(ServicePreview::Data { data, media, name })) => {
                                preview(data, &media, &name).await.map(Output::Preview)
                            }
                            Err(e) => Err(e),
                        }
                    }
                }
            };
            if action == "download" && result.is_ok()
                && let Some(path) = export_path {
                    let (name, media) = dir
                        .selected(selected.as_ref())
                        .map(|e| match e {
                            Entry::Attachment(a) => (a.filename, Some(a.media_type)),
                            Entry::Remote(n) => (n.name, None),
                        })
                        .unwrap_or_else(|_| ("download".into(), None));
                    let dialog = crate::documents::download_dialog_for(&core).await;
                    result = documents.export_with(path, safe_name(&name, media.as_deref()), dialog).await.map(|saved| {
                        Output::Status(if saved {
                            UiMessage::plain("File downloaded.")
                        } else {
                            UiMessage::plain("Export cancelled; the cached file is still available.")
                        })
                    });
                }
            drop(scratch);
            // What became of a chosen change is what the list says now.
            let mut listed = None;
            if result.is_err() && chosen.is_some()
                && let Ok(ServiceOutput::Operations(changes)) =
                    dir.execute(&core, "transfers", "", "", None, None, None).await
            {
                listed = Some(changes);
            }
            let changed = matches!(result, Ok(Output::Status(_) | Output::Link(_)));
            let shown = shown.filter(|_| changed && !dir.offline).zip(selected.as_ref());
            let (snapshot, fresh) = list_and_preview(dir, &core, shown).await;
            let keep = !lists_anew(&action);
            let _ = weak.upgrade_in_event_loop(move |app| {
                if generation.load(std::sync::atomic::Ordering::SeqCst) != current_generation {
                    return;
                }
                if onedrive_oauth {
                    end_sign_in(&app);
                }
                let ui = app.global::<FilesUi>();
                if app.get_active_view() != "files" {
                    ui.set_busy(false);
                    ui.set_list_loading(false);
                    preview_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
                let gone = snapshot.apply(&app, keep);
                if action == "connect" && result.is_ok() { ui.set_connection_revision(ui.get_connection_revision().wrapping_add(1)); }
                if action == "more" || result.is_ok() {
                    ui.set_pagination_failed(action == "more" && result.is_err());
                }
                if result.is_ok() && !matches!(action.as_str(), "preview" | "pdf-page" | "details" | "download" | "notifications" | "clear-notifications" | "transfers") {
                    ui.set_content_revision(ui.get_content_revision().wrapping_add(1));
                }
                let show_preview = |preview: Preview| {
                    ui.set_activity_open(matches!(
                        action.as_str(),
                        "notifications" | "clear-notifications"
                    ));
                    match preview {
                        Preview::Text(text) => {
                            ui.set_preview_text(text.into());
                            ui.set_preview_is_image(false);
                        }
                        Preview::Notice(message) => {
                            ui.set_preview_text(translated(&app, &message));
                            ui.set_preview_is_image(false);
                        }
                        Preview::Pdf(data, page) => {
                            *pdf_document.lock().unwrap() = Some(data);
                            ui.set_pdf_page(page.index as i32);
                            ui.set_pdf_pages(page.count as i32);
                            let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&page.pixels, page.width, page.height);
                            ui.set_preview_image(slint::Image::from_rgba8(buffer));
                            ui.set_preview_is_image(true);
                        }
                        Preview::Image(data, w, h) => {
                            let buffer =
                                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data, w, h);
                            ui.set_preview_image(slint::Image::from_rgba8(buffer));
                            ui.set_preview_is_image(true);
                        }
                    }
                    ui.set_preview_open(true);
                };
                match result {
                    Ok(Output::Operations(changes)) => {
                        if let Some(id) = chosen {
                            focus_transfer(&ui, next_to_choose(&changes, id));
                        }
                        show_transfers(&app, changes);
                        // A change goes on when the user leaves the page.
                        if action == "transfers" && chosen.is_none() {
                            ui.set_transfers_open(true);
                        }
                    }
                    Ok(Output::Waiting(changes)) => {
                        ui.set_waiting(changes.try_into().unwrap_or(i32::MAX));
                        ui.set_dialog("disconnect".into());
                    }
                    Ok(Output::Preview(preview)) => show_preview(preview),
                    // What the storage described is written out here, where
                    // the UI language is known.
                    Ok(Output::Described(description)) => {
                        show_preview(Preview::Text(described(&app, description)))
                    }
                    Ok(Output::Status(message)) => ui.set_status(translated(&app, &message)),
                    Ok(Output::Link(link)) => {
                        ui.set_link(link.into());
                        ui.set_link_revision(ui.get_link_revision().wrapping_add(1));
                        ui.set_status(translated(&app, &UiMessage::plain("Copied link")));
                    }
                    Err(error) if onedrive_oauth && error.ends_with("sign-in cancelled") => {}
                    Err(error) if onedrive_oauth && error.ends_with("access_denied") => {
                        ui.set_status(translated(&app, &declined()));
                    }
                    // Errors stay in English, as elsewhere in the app. One
                    // about a change in the list of transfers goes there.
                    Err(error) => match chosen {
                        Some(id) => transfer_failed(&app, id, listed, error),
                        None => ui.set_status(error.into()),
                    },
                }
                if let Some(fresh) = fresh {
                    *pdf_document.lock().unwrap() = None;
                    ui.set_pdf_pages(0);
                    match fresh {
                        Ok(Output::Preview(preview)) => show_preview(preview),
                        Ok(Output::Described(description)) => {
                            show_preview(Preview::Text(described(&app, description)))
                        }
                        // What it shows is out of date.
                        _ => close_preview(&ui),
                    }
                } else if gone && !ui.get_activity_open() {
                    *pdf_document.lock().unwrap() = None;
                    close_preview(&ui);
                }
                preview_pending.store(false, std::sync::atomic::Ordering::SeqCst);
                ui.set_list_loading(false);
                ui.set_busy(false);
            });
        });
        *pending.borrow_mut() = Some(task.abort_handle());
    });
}

/// The action shows another list, so nothing in it is chosen yet.
fn lists_anew(action: &str) -> bool {
    matches!(
        action,
        "scope"
            | "account"
            | "account-id"
            | "space"
            | "load"
            | "search"
            | "filter"
            | "refresh"
            | "enter"
            | "up"
            | "attachment-source"
            | "connect"
            | "disconnect"
    )
}

/// What has to be read again for the preview after `action`: the details,
/// which nearly every change is in, or the file with its new content.
fn read_again(action: &str, details: bool) -> Option<&'static str> {
    match action {
        "replace" | "rename" | "move" | "share" | "unshare" | "lock" | "unlock" | "metadata"
        | "remove-property" | "keep-offline" | "release-offline"
            if details =>
        {
            Some("details")
        }
        "replace" => Some("preview"),
        _ => None,
    }
}

/// The row of the chosen file, which a change can have `moved`.
fn place_of(
    identities: impl Iterator<Item = String> + Clone,
    chosen: &str,
    moved: Option<&(String, String)>,
) -> Option<usize> {
    let now = moved.filter(|(was, _)| was == chosen).map(|(_, now)| now);
    let place = |wanted: &str| identities.clone().position(|identity| identity == wanted);
    now.and_then(|now| place(now)).or_else(|| place(chosen))
}

/// The list after a command, and what the preview shows of the chosen file:
/// `shown` is the command that reads it again, if it has to be.
async fn list_and_preview(
    dir: &mut Directory,
    core: &flectar_mail_core::Core,
    shown: Option<(&str, &Selection)>,
) -> (Snapshot, Option<Result<Output, String>>) {
    // Reading it is a command too, after which nothing has moved.
    let moved = dir.moved.take();
    let mut fresh = None;
    if let Some((shown, chosen)) = shown {
        let identities = dir.entries.iter().map(|entry| dir.identity(entry));
        if let Some(index) = place_of(identities, &chosen.identity, moved.as_ref()) {
            let chosen = dir.selection(index);
            let read = dir.execute(core, shown, "", "", chosen.as_ref(), None, None);
            fresh = Some(match read.await {
                Ok(ServiceOutput::Preview(ServicePreview::Described(description))) => {
                    Ok(Output::Described(description))
                }
                Ok(ServiceOutput::Preview(ServicePreview::Data { data, media, name })) => {
                    preview(data, &media, &name).await.map(Output::Preview)
                }
                Ok(_) => Err(String::new()),
                Err(error) => Err(error),
            });
        }
    }
    dir.moved = moved;
    (Snapshot::new(dir), fresh)
}

/// Closes the preview and lets go of what it showed.
fn close_preview(ui: &FilesUi<'_>) {
    ui.set_preview_open(false);
    ui.set_preview_text("".into());
    ui.set_preview_image(slint::Image::default());
    ui.set_pdf_pages(0);
}

enum Output {
    Operations(Vec<files::store::Operation>),
    /// Disconnecting would drop this many waiting changes.
    Waiting(u32),
    Status(UiMessage),
    /// A new link to a file, for the clipboard.
    Link(String),
    Preview(Preview),
    /// A preview the UI thread writes out in the UI language.
    Described(Description),
}

/// A reason in the app's own words (`files::service::REASONS`), for the catalog.
fn own_reason(error: &str) -> Option<UiMessage> {
    [
        UiMessage::plain(
            "The storage has changed in the meantime. Dismiss this and make the change again.",
        ),
        UiMessage::plain(
            "Files couldn't check what is in this folder now. Dismiss this and delete the folder while connected.",
        ),
        UiMessage::plain("Cancelled before the server answered."),
        UiMessage::plain("The app was closed before the server answered."),
        UiMessage::plain("The upload was interrupted before it was sent. Choose the file again."),
    ]
    .into_iter()
    .find(|reason| reason.key() == error)
}

/// The list of transfers, in the words of the interface's language.
fn show_transfers(app: &AppWindow, changes: Vec<files::store::Operation>) {
    let ui = app.global::<FilesUi>();
    ui.set_review_needed(changes.iter().any(|change| change.state == "uncertain"));
    let row = |change: files::store::Operation| {
        let (stem, extension) = shown_name(&change.name, change.directory);
        OperationRow {
            id: change.id.to_string().into(),
            action: change.action.into(),
            folder: crate::direction::path(&change.folder),
            name: change.name.into(),
            stem,
            extension,
            state: change.state.into(),
            error: match own_reason(&change.error) {
                Some(reason) => translated(app, &reason),
                // Errors stay in English, as elsewhere in the app.
                None => change.error.into(),
            },
            bytes: if change.bytes > 0 {
                crate::number_format::bytes(change.bytes).into()
            } else {
                Default::default()
            },
        }
    };
    ui.set_operations(ModelRc::new(VecModel::from(
        changes.into_iter().map(row).collect::<Vec<_>>(),
    )));
}

/// Says at the change `id` why the app couldn't work on it. `listed` is the list
/// as it is now, if that can be read.
fn transfer_failed(
    app: &AppWindow,
    id: i64,
    listed: Option<Vec<files::store::Operation>>,
    error: String,
) {
    let ui = app.global::<FilesUi>();
    if let Some(changes) = listed {
        focus_transfer(&ui, next_to_choose(&changes, id));
        show_transfers(app, changes);
    } else {
        focus_transfer(&ui, Some(id));
    }
    change_transfer(&ui, id, |row| {
        // Nobody knows how far it came.
        if row.state == "running" {
            row.state = "uncertain".into();
            ui.set_review_needed(true);
        }
        row.error = error.into();
    });
}

fn change_transfer(ui: &FilesUi<'_>, id: i64, change: impl FnOnce(&mut OperationRow)) {
    let rows = ui.get_operations();
    let id = id.to_string();
    if let Some((index, mut row)) = rows.iter().enumerate().find(|(_, row)| row.id == id) {
        change(&mut row);
        rows.set_row_data(index, row);
    }
}

/// The entry whose buttons the focus goes to after something was chosen for
/// the change `id`: its own if it still has any, or else the next one below.
fn next_to_choose(changes: &[files::store::Operation], id: i64) -> Option<i64> {
    changes
        .iter()
        .skip_while(|change| change.id != id)
        .find(|change| matches!(change.state.as_str(), "queued" | "uncertain"))
        .map(|change| change.id)
}

/// Gives the focus to an entry's buttons, or to the page.
fn focus_transfer(ui: &FilesUi<'_>, id: Option<i64>) {
    ui.set_transfer_focus(id.map(|id| id.to_string()).unwrap_or_default().into());
    ui.set_transfer_focus_revision(ui.get_transfer_focus_revision().wrapping_add(1));
}

/// How far a transfer has come, such as "Uploading · 1.5 MB of 4 MB".
fn progress_message(progress: files::progress::Snapshot) -> UiMessage {
    let done = crate::number_format::bytes(progress.done);
    let total = crate::number_format::bytes(progress.total);
    match (progress.phase, progress.total > 0) {
        (0, _) => UiMessage::EMPTY,
        (1, true) => UiMessage::arguments("Uploading · {} of {}", done, total),
        (1, false) => UiMessage::detail("Uploading · {}", done),
        (2, true) => UiMessage::arguments("Downloading · {} of {}", done, total),
        (2, false) => UiMessage::detail("Downloading · {}", done),
        (3, true) => UiMessage::arguments("Copying · {} of {}", done, total),
        (3, false) => UiMessage::detail("Copying · {}", done),
        (_, true) => UiMessage::arguments("Working · {} of {}", done, total),
        (_, false) => UiMessage::detail("Working · {}", done),
    }
}

/// The user or an administrator didn't allow the app to use OneDrive.
fn declined() -> UiMessage {
    UiMessage::detail(
        "Microsoft did not grant permission for {}. Try again or contact your administrator.",
        "OneDrive",
    )
}
/// What a finished action says, in the catalog's words.
fn status_message(status: Status) -> UiMessage {
    match status {
        Status::Quiet => UiMessage::EMPTY,
        Status::Attachments(count) => {
            UiMessage::detail("{} attachments · synchronized mail", count)
        }
        Status::FolderItems(count) => {
            UiMessage::detail("{} items · search covers this folder", count)
        }
        Status::Items(count) => UiMessage::detail("{} items", count),
        Status::Queued(_) => UiMessage::plain(
            "This change waits for a connection. Once you are online again, resume it in Transfers.",
        ),
        Status::Indexed(count) => UiMessage::detail(
            "Indexed {} cached text attachments. Text, JSON and XML up to 1 MiB are supported; other formats remain searchable by metadata.",
            count,
        ),
        Status::OfflineCopyReleased => {
            UiMessage::plain("Offline copy may now be removed when cache space is needed.")
        }
        Status::AvailableOffline => UiMessage::plain("File is available offline."),
        Status::Downloaded => UiMessage::plain("File downloaded."),
        Status::FolderCreated => UiMessage::plain("Folder created."),
        Status::Uploaded => UiMessage::plain("File uploaded."),
        Status::CopiedToSpace => UiMessage::plain("File copied to the selected storage space."),
        Status::Updated => UiMessage::plain("File updated."),
        Status::ListNotRead => UiMessage::plain(
            "The change was made, but the list couldn't be read again. Refresh to see it.",
        ),
        Status::LinkCreated(_) => UiMessage::plain("Copied link"),
    }
}

/// A preview the storage described, written out in the UI language. What
/// the storage defines itself, such as media types, roles and sharing
/// rights, stays as it wrote it.
fn described(app: &AppWindow, description: Description) -> String {
    let say = |message: UiMessage| translated(app, &message).to_string();
    let words = app.global::<crate::FileWords>();
    let kind =
        |(kind, format): (&str, String)| words.invoke_kind(kind.into(), format.into()).to_string();
    let formats = date_format::current();
    let time = |value: &str| {
        stored_time(value).map_or_else(
            || value.to_owned(),
            |time| formats.date_time(DateStyle::Medium, time.naive_local()),
        )
    };
    match description {
        Description::TooLarge => say(UiMessage::plain(
            "This file is too large to preview. Download it to view locally.",
        )),
        Description::Notifications(changes) if changes.is_empty() => {
            say(UiMessage::plain("No sharing notifications."))
        }
        Description::Notifications(changes) => changes
            .iter()
            .map(|change| {
                let name = change.name.as_deref().map_or_else(
                    || kind(("file", String::new())),
                    |name| display::label(name).into_owned(),
                );
                format!(
                    "{name}\n{}\n{}",
                    crate::direction::join(&[&change.changed_by, &time(&change.created)], " · "),
                    say(if change.access_removed {
                        UiMessage::plain("Access removed")
                    } else {
                        UiMessage::plain("Permissions updated")
                    }),
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Description::Details { entry, properties } => match *entry {
            Entry::Attachment(a) => format!(
                "{}\n{}\n\n{}\n{}\n\n{}",
                display::label(&a.filename),
                crate::direction::join(
                    &[&a.media_type, &crate::number_format::bytes(a.size)],
                    " · "
                ),
                say(UiMessage::detail("From: {}", display::person(&a.sender),)),
                say(UiMessage::detail("Subject: {}", &a.subject)),
                say(if a.cached {
                    UiMessage::plain("Available offline")
                } else {
                    UiMessage::plain("Downloads on demand")
                }),
            ),
            Entry::Remote(n) => {
                let what = n
                    .media_type
                    .clone()
                    .unwrap_or_else(|| kind(stored_kind(n.is_directory(), &n.name, None)));
                let what = match n.size {
                    Some(size) => {
                        crate::direction::join(&[&what, &crate::number_format::bytes(size)], " · ")
                            .into()
                    }
                    None => what,
                };
                let date =
                    |value: &Option<String>| value.as_deref().map_or_else(|| "—".into(), time);
                let facts = [
                    say(UiMessage::detail("Created: {}", date(&n.created))),
                    say(UiMessage::detail("Modified: {}", date(&n.modified))),
                    say(UiMessage::detail("Accessed: {}", date(&n.accessed))),
                    say(UiMessage::detail(
                        "Role: {}",
                        n.role.as_deref().unwrap_or("—"),
                    )),
                    say(if n.executable {
                        UiMessage::plain("Executable: Yes")
                    } else {
                        UiMessage::plain("Executable: No")
                    }),
                    say(if n.is_subscribed.unwrap_or(true) {
                        UiMessage::plain("Subscribed: Yes")
                    } else {
                        UiMessage::plain("Subscribed: No")
                    }),
                ];
                let sharing = n.share_with.as_ref().map_or_else(
                    || say(UiMessage::plain("No sharing details returned")),
                    |rights| serde_json::to_string_pretty(rights).unwrap_or_default(),
                );
                let mut text = format!(
                    "{}\n{what}\n\n{}\n\n{}\n{sharing}",
                    display::label(&n.name),
                    facts.join("\n"),
                    say(UiMessage::plain("Sharing:")),
                );
                if let Some(properties) = properties {
                    text.push_str("\n\n");
                    text.push_str(&say(UiMessage::plain("WebDAV properties:")));
                    text.push('\n');
                    text.push_str(&properties);
                }
                text
            }
        },
    }
}

/// The first choice of accounts, which lists every account's files.
fn all_accounts(app: &AppWindow) -> SharedString {
    translated(app, &UiMessage::plain("All accounts"))
}

/// Ends the sign-in that connecting OneDrive began, and says whether there was
/// one. Another part of the app may have one of its own under way.
fn end_sign_in(app: &AppWindow) -> bool {
    let ui = app.global::<FilesUi>();
    if !ui.get_signing_in() {
        return false;
    }
    ui.set_signing_in(false);
    app.set_oauth_in_progress(false);
    app.set_oauth_authorization_url("".into());
    app.set_oauth_browser_error(false);
    true
}

fn reset_profile(app: &AppWindow) {
    end_sign_in(app);
    let ui = app.global::<FilesUi>();
    ui.set_rows(ModelRc::new(VecModel::from(Vec::<FileRow>::new())));
    ui.set_operations(ModelRc::new(VecModel::from(Vec::<OperationRow>::new())));
    ui.set_accounts(ModelRc::new(VecModel::from(vec![all_accounts(app)])));
    ui.set_storage_accounts(ModelRc::new(VecModel::from(
        Vec::<slint::SharedString>::new(),
    )));
    ui.set_account(0);
    ui.set_selected_account_id(-1);
    ui.set_storage_account(0);
    ui.set_selected(-1);
    ui.set_pdf_pages(0);
    ui.set_pdf_zoom(100);
    ui.set_pagination_failed(false);
    ui.set_busy(false);
    ui.set_list_loading(false);
    ui.set_connected(false);
    ui.set_can_create(false);
    ui.set_can_more(false);
    ui.set_can_up(false);
    ui.set_preview_open(false);
    ui.set_preview_text("".into());
    ui.set_preview_image(slint::Image::default());
    ui.set_dialog("".into());
    ui.set_transfers_open(false);
    ui.set_attachments(true);
    ui.set_server_attachments(false);
    ui.set_query("".into());
    ui.set_endpoint("".into());
    ui.set_webdav(false);
    ui.set_onedrive(false);
    ui.set_account_is_microsoft(false);
    ui.set_quota("".into());
    ui.set_quota_fraction(-1.0);
    ui.set_status("".into());
}
struct Snapshot {
    rows: Vec<FileRow>,
    /// The accounts' names. `apply` puts the choice of all of them first, in
    /// the UI language.
    accounts: Vec<String>,
    account: i32,
    account_id: i32,
    spaces: Vec<String>,
    space: i32,
    attachments: bool,
    connected: bool,
    endpoint: String,
    webdav: bool,
    onedrive: bool,
    account_is_microsoft: bool,
    can_create: bool,
    can_lock: bool,
    can_more: bool,
    can_up: bool,
    path: String,
    query: String,
    quota: String,
    quota_used: Option<u64>,
    quota_total: Option<u64>,
    moved: Option<(String, String)>,
}

/// The local day of a file's date. Snapshots are built off the UI thread,
/// which words it in the current language in `Snapshot::apply`.
fn iso_day(date: chrono::DateTime<chrono::Local>) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// A time as a storage writes it. JMAP stores RFC 3339 times and WebDAV
/// reports RFC 2822 ones.
fn stored_time(value: &str) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .or_else(|_| chrono::DateTime::parse_from_rfc2822(value))
        .ok()
        .map(|time| time.with_timezone(&chrono::Local))
}

/// The local day a file last changed.
fn modified_day(modified: &str) -> Option<String> {
    stored_time(modified).map(iso_day)
}

/// Which day a file last changed, as its row words it, and that day written
/// out as the mail list writes its dates: without the year within this one.
/// Today and yesterday are named instead, and a file whose storage doesn't
/// say when it changed has no day to write.
fn modified_words(
    formats: &DateFormats,
    iso_date: &str,
    today: NaiveDate,
) -> (FileDay, SharedString) {
    let Ok(date) = NaiveDate::parse_from_str(iso_date, "%Y-%m-%d") else {
        return (FileDay::Dated, SharedString::default());
    };
    let day = match today.signed_duration_since(date).num_days() {
        0 => FileDay::Today,
        1 => FileDay::Yesterday,
        _ => FileDay::Dated,
    };
    let style = if date.year() == today.year() {
        DateStyle::ShortDayMonth
    } else {
        DateStyle::Short
    };
    (day, formats.date(style, date).into())
}

/// What a stored file is: a folder, or the kind and the format's name that
/// `file_kinds::named_kind` reads from its media type and its name.
fn stored_kind(directory: bool, name: &str, media_type: Option<&str>) -> (&'static str, String) {
    if directory {
        ("folder", String::new())
    } else {
        file_kinds::named_kind(name, &file_kinds::media_essence(media_type.unwrap_or("")))
    }
}

/// A name in the parts that a row shows, without directional controls. A dot
/// in a folder name is ordinary text.
fn shown_name(name: &str, directory: bool) -> (SharedString, SharedString) {
    let label = display::label(name);
    let (stem, extension) = if directory {
        (label.as_ref(), "")
    } else {
        file_kinds::split_extension(&label)
    };
    (stem.into(), extension.into())
}

/// Rename, move and copy need the exact storage name.
fn named_row(name: &str, directory: bool) -> FileRow {
    let (stem, extension) = shown_name(name, directory);
    FileRow {
        name: name.into(),
        directory,
        stem,
        extension,
        ..Default::default()
    }
}

/// A file's size in the UI language, from the bytes its row keeps. A
/// folder, or a file whose storage doesn't say, has none.
fn size_words(bytes: &str) -> SharedString {
    bytes
        .parse()
        .map(crate::number_format::bytes)
        .unwrap_or_default()
        .into()
}

/// Words the listed files' sizes and days, and the choice of all accounts,
/// again after the language or the date formats changed.
pub(crate) fn refresh_words(app: &AppWindow) {
    let ui = app.global::<FilesUi>();
    let accounts = ui.get_accounts();
    if accounts.row_count() > 0 {
        accounts.set_row_data(0, all_accounts(app));
    }
    let rows = ui.get_rows();
    let formats = date_format::current();
    let today = chrono::Local::now().date_naive();
    for index in 0..rows.row_count() {
        if let Some(mut row) = rows.row_data(index) {
            let (day, date) = modified_words(&formats, &row.iso_date, today);
            let size = size_words(&row.bytes);
            if row.day != day || row.date != date || row.size != size {
                row.day = day;
                row.date = date;
                row.size = size;
                rows.set_row_data(index, row);
            }
        }
    }
    let transfers = ui.get_operations();
    for index in 0..transfers.row_count() {
        if let Some(mut row) = transfers.row_data(index) {
            row.folder = crate::direction::path(&without_bidi_controls(&row.folder));
            transfers.set_row_data(index, row);
        }
    }
}

impl Snapshot {
    fn new(dir: &Directory) -> Self {
        let rows = dir
            .entries
            .iter()
            .map(|entry| match entry {
                Entry::Attachment(a) => FileRow {
                    identity: dir.identity(entry).into(),
                    sender: a.sender.as_str().into(),
                    subject: a.subject.as_str().into(),
                    bytes: a.size.to_string().into(),
                    iso_date: chrono::DateTime::from_timestamp_millis(a.date)
                        .map(|date| iso_day(date.with_timezone(&chrono::Local)))
                        .unwrap_or_default()
                        .into(),
                    attachment: true,
                    readable: true,
                    ..named_row(&a.filename, false)
                },
                Entry::Remote(n) => {
                    let (kind, format) =
                        stored_kind(n.is_directory(), &n.name, n.media_type.as_deref());
                    FileRow {
                        identity: dir.identity(entry).into(),
                        created: n.created.clone().unwrap_or_default().into(),
                        modified: n.modified.clone().unwrap_or_default().into(),
                        accessed: n.accessed.clone().unwrap_or_default().into(),
                        executable: n.executable,
                        subscribed: n.is_subscribed.unwrap_or(true),
                        kind: kind.into(),
                        format: format.into(),
                        bytes: n
                            .size
                            .map(|size| size.to_string())
                            .unwrap_or_default()
                            .into(),
                        iso_date: n
                            .modified
                            .as_deref()
                            .and_then(modified_day)
                            .unwrap_or_default()
                            .into(),
                        shortcut: n.target.is_some(),
                        foreign: n.is_foreign(),
                        readable: n.my_rights.may_read,
                        writable: n.my_rights.modify(),
                        renameable: n.my_rights.rename(),
                        deletable: n.my_rights.delete(),
                        shareable: n.my_rights.may_share,
                        locked: n.locked,
                        owns_lock: matches!(
                            &dir.client,
                            Some(FileClient::Dav(c)) if c.owns_lock(&n.id)
                        ),
                        ..named_row(&n.name, n.is_directory())
                    }
                }
            })
            .collect();
        let (spaces, space) = if dir.offline {
            (
                dir.cached_spaces
                    .iter()
                    .map(|(_, name, _)| name.clone())
                    .collect(),
                dir.cached_spaces
                    .iter()
                    .position(|(id, _, _)| Some(*id) == dir.cached_space)
                    .unwrap_or(0) as i32,
            )
        } else {
            match &dir.client {
                Some(FileClient::Jmap(c)) => (
                    c.accounts.iter().map(|a| a.name.clone()).collect(),
                    c.accounts
                        .iter()
                        .position(|a| a.id == c.account_id)
                        .unwrap_or(0) as i32,
                ),
                _ => (Vec::new(), 0),
            }
        };
        Self {
            rows,
            accounts: dir.accounts.iter().map(|a| a.1.clone()).collect(),
            account: dir.account as i32,
            account_id: dir
                .account_id()
                .and_then(|id| i32::try_from(id).ok())
                .unwrap_or(-1),
            spaces,
            space,
            attachments: dir.attachments,
            connected: dir.client.is_some() || dir.cached_space.is_some(),
            endpoint: dir.settings.endpoint.clone(),
            webdav: dir.settings.webdav,
            onedrive: dir.settings.onedrive,
            account_is_microsoft: dir.account_is_microsoft,
            can_create: dir.can_create,
            can_lock: matches!(&dir.client,Some(FileClient::Dav(c)) if c.supports_locks),
            can_more: dir.next.is_some(),
            can_up: !dir.history.is_empty(),
            path: if dir.attachments {
                "Files from your email, in one place".into()
            } else {
                format!(
                    "/{}",
                    dir.history
                        .iter()
                        .map(|n| n.name.as_str())
                        .collect::<Vec<_>>()
                        .join(" / ")
                )
            },
            query: dir.query.clone(),
            quota: dir.quota.clone(),
            quota_used: dir.quota_used,
            quota_total: dir.quota_total,
            moved: dir.moved.clone(),
        }
    }
    /// Shows the list. The chosen file stays chosen when `keep` is set, in
    /// whichever row it is now. Says whether it is no longer there.
    fn apply(mut self, app: &AppWindow, keep: bool) -> bool {
        let ui = app.global::<FilesUi>();
        let chosen = usize::try_from(ui.get_selected())
            .ok()
            .and_then(|index| ui.get_rows().row_data(index));
        let row = chosen.as_ref().filter(|_| keep).and_then(|chosen| {
            let identities = self.rows.iter().map(|row| row.identity.to_string());
            let row = place_of(identities, &chosen.identity, self.moved.as_ref())?;
            i32::try_from(row).ok()
        });
        let gone = keep && chosen.is_some() && row.is_none();
        if gone {
            ui.set_dialog("".into());
        }
        let formats = date_format::current();
        let today = chrono::Local::now().date_naive();
        for row in &mut self.rows {
            (row.day, row.date) = modified_words(&formats, &row.iso_date, today);
            row.size = size_words(&row.bytes);
        }
        // Reuse Mail's reconciliation so appending pages retains the viewport
        // and existing row delegates instead of rebuilding the entire list.
        let retained = ui.get_rows();
        if let Some(model) = retained.as_any().downcast_ref::<VecModel<FileRow>>() {
            crate::reconcile_model_rows_by(
                model,
                self.rows,
                |row| row.identity.clone(),
                PartialEq::eq,
            );
        } else {
            ui.set_rows(ModelRc::new(VecModel::from(self.rows)));
        }
        ui.set_selected(row.unwrap_or(-1));
        ui.set_accounts(ModelRc::new(VecModel::from(
            std::iter::once(all_accounts(app))
                .chain(self.accounts.into_iter().map(Into::into))
                .collect::<Vec<_>>(),
        )));
        ui.set_account(self.account);
        ui.set_selected_account_id(self.account_id);
        ui.set_storage_accounts(ModelRc::new(VecModel::from(
            self.spaces.into_iter().map(Into::into).collect::<Vec<_>>(),
        )));
        ui.set_storage_account(self.space);
        ui.set_attachments(self.attachments);
        ui.set_connected(self.connected);
        ui.set_endpoint(self.endpoint.into());
        ui.set_webdav(self.webdav);
        ui.set_onedrive(self.onedrive);
        ui.set_account_is_microsoft(self.account_is_microsoft);
        ui.set_can_create(self.can_create);
        ui.set_can_lock(self.can_lock);
        ui.set_can_more(self.can_more);
        ui.set_can_up(self.can_up);
        ui.set_path(self.path.into());
        ui.set_query(self.query.into());
        ui.set_quota(self.quota.into());
        // The storage bar: how full it is, and both sizes in the language's
        // own way of writing numbers.
        match (self.quota_used, self.quota_total) {
            (Some(used), Some(total)) if total > 0 => {
                ui.set_quota_fraction((used as f64 / total as f64).min(1.0) as f32);
                ui.set_quota_used(crate::number_format::bytes(used).into());
                ui.set_quota_total(crate::number_format::bytes(total).into());
            }
            _ => ui.set_quota_fraction(-1.0),
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::date_format::HourCycle;

    #[test]
    fn file_labels_keep_the_extension_and_leave_the_storage_name_intact() {
        let name = "تقرير_\u{202e}fdp.exe";
        let file = named_row(name, false);
        assert_eq!(file.name, name);
        assert_eq!(file.stem, "تقرير_fdp");
        assert_eq!(file.extension, ".exe");
        let folder = named_row("צוות.v2", true);
        assert_eq!(folder.stem, folder.name);
        assert!(folder.extension.is_empty());
    }

    /// The day the demo data calls today.
    fn demo_today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 9, 9).unwrap()
    }

    #[test]
    fn file_dates_read_jmap_and_webdav_times() {
        let noon = chrono::DateTime::parse_from_rfc3339("2026-10-22T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Local);
        let day = iso_day(noon);
        assert_eq!(modified_day("2026-10-22T12:00:00Z"), Some(day.clone()));
        assert_eq!(modified_day("Thu, 22 Oct 2026 12:00:00 GMT"), Some(day));
        assert_eq!(modified_day("yesterday"), None);
    }

    #[test]
    fn a_file_names_today_and_yesterday_and_dates_any_other_day() {
        let formats = DateFormats::english(HourCycle::TwentyFour);
        let words = |iso_date: &str| {
            let (day, date) = modified_words(&formats, iso_date, demo_today());
            (day, date.to_string())
        };
        assert_eq!(words("2026-09-09"), (FileDay::Today, "Sep 9".to_owned()));
        assert_eq!(
            words("2026-09-08"),
            (FileDay::Yesterday, "Sep 8".to_owned())
        );
        assert_eq!(words("2026-09-07"), (FileDay::Dated, "Sep 7".to_owned()));
        assert_eq!(words("2026-01-01"), (FileDay::Dated, "Jan 1".to_owned()));
        // With its year once that is another, as the mail list does.
        assert_eq!(
            words("2025-12-31"),
            (FileDay::Dated, "Dec 31, 2025".to_owned())
        );
        // A clock that runs ahead dates its files too.
        assert_eq!(words("2026-09-10"), (FileDay::Dated, "Sep 10".to_owned()));
        // The storage doesn't say when.
        assert_eq!(words(""), (FileDay::Dated, String::new()));
    }

    #[test]
    fn a_stored_file_is_a_folder_or_what_its_type_and_name_say() {
        assert_eq!(
            stored_kind(true, "Research", None),
            ("folder", String::new())
        );
        // Some servers type a folder as well, and a folder's name may end as
        // a file's does.
        assert_eq!(
            stored_kind(true, "Scans.pdf", Some("httpd/unix-directory")),
            ("folder", String::new())
        );
        assert_eq!(
            stored_kind(false, "Launch plan.pdf", Some("application/pdf")),
            ("pdf", String::new())
        );
        // A media type arrives with its parameters and in any case.
        assert_eq!(
            stored_kind(false, "Project brief", Some("Text/Plain; charset=utf-8")),
            ("text", String::new())
        );
        // Without one, the name tells.
        assert_eq!(
            stored_kind(false, "Inbox concepts.png", None),
            ("image", "PNG".to_owned())
        );
    }

    /// The pictures of the Files view show the rows that
    /// resources/screenshots/demo-data.json spells out. Each stays what
    /// this file makes of a file of that name, changed on that day.
    #[test]
    fn the_demo_rows_are_what_the_app_makes_of_their_files() {
        #[derive(serde::Deserialize)]
        struct Demo {
            #[serde(rename = "FilesUi")]
            files: DemoFiles,
        }
        #[derive(serde::Deserialize)]
        struct DemoFiles {
            rows: Vec<DemoRow>,
        }
        #[derive(serde::Deserialize)]
        struct DemoRow {
            name: String,
            stem: String,
            extension: String,
            directory: bool,
            kind: String,
            format: String,
            day: String,
            date: String,
            #[serde(rename = "iso-date")]
            iso_date: String,
        }
        let demo: Demo =
            serde_json::from_str(include_str!("../resources/screenshots/demo-data.json"))
                .expect("valid shared screenshot fixture");
        let formats = DateFormats::english(HourCycle::Twelve);
        assert!(!demo.files.rows.is_empty());
        for row in &demo.files.rows {
            let shown = named_row(&row.name, row.directory);
            assert_eq!(shown.stem, row.stem.as_str());
            assert_eq!(shown.extension, row.extension.as_str());
            let (kind, format) = stored_kind(row.directory, &row.name, None);
            assert_eq!(
                (kind, format.as_str()),
                (row.kind.as_str(), row.format.as_str()),
                "{}",
                row.name
            );
            let (day, date) = modified_words(&formats, &row.iso_date, demo_today());
            let day = match day {
                FileDay::Dated => "dated",
                FileDay::Yesterday => "yesterday",
                FileDay::Today => "today",
            };
            assert_eq!(
                (day, date.as_str()),
                (row.day.as_str(), row.date.as_str()),
                "{}",
                row.name
            );
        }
    }

    fn headless_app() -> AppWindow {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        AppWindow::new().unwrap()
    }

    /// Another page can sort before the rows that are there.
    #[test]
    fn the_chosen_file_stays_chosen_when_its_row_moves() {
        let app = headless_app();
        let ui = app.global::<FilesUi>();
        let show = |ids: &[&str], keep, moved: Option<(&str, &str)>| {
            let entries = ids
                .iter()
                .map(|id| {
                    Entry::Remote(files::FileNode {
                        id: (*id).into(),
                        name: (*id).into(),
                        ..Default::default()
                    })
                })
                .collect();
            let mut dir = Directory {
                entries,
                ..Default::default()
            };
            let identity = |id: &str| {
                dir.identity(&Entry::Remote(files::FileNode {
                    id: id.into(),
                    ..Default::default()
                }))
            };
            dir.moved = moved.map(|(was, now)| (identity(was), identity(now)));
            Snapshot::new(&dir).apply(&app, keep)
        };
        assert!(!show(&["b", "d"], false, None));
        ui.set_selected(1);
        ui.set_dialog("delete".into());
        assert!(!show(&["a", "b", "d"], true, None));
        assert_eq!((ui.get_selected(), ui.get_dialog().as_str()), (2, "delete"));
        // It is gone, and so is what was asked about it.
        assert!(show(&["a", "b"], true, None));
        assert_eq!((ui.get_selected(), ui.get_dialog().as_str()), (-1, ""));
        ui.set_selected(0);
        assert!(!show(&["a", "b"], false, None));
        assert_eq!(ui.get_selected(), -1);

        // A new name can make it another file for the storage.
        ui.set_selected(0);
        assert!(!show(&["b", "c"], true, Some(("a", "c"))));
        assert_eq!(ui.get_selected(), 1);
        // The list couldn't be read again.
        assert!(!show(&["b", "c"], true, Some(("c", "d"))));
        assert_eq!(ui.get_selected(), 1);
        // It went to another folder.
        assert!(show(&["b"], true, Some(("c", "e"))));
        assert_eq!(ui.get_selected(), -1);
    }

    /// WebDAV takes a renamed folder for another one, and reading its details
    /// again doesn't lose that.
    #[test]
    fn a_renamed_folder_keeps_its_details_and_its_name() {
        let app = headless_app();
        let ui = app.global::<FilesUi>();
        let profile = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let core = runtime.block_on(crate::test_support::start_core(
            flectar_mail_core::config::Paths::for_tests(profile.path()),
        ));
        let folder = |name: &str| {
            Entry::Remote(files::FileNode {
                id: format!("https://files.example.com/{name}/"),
                name: name.into(),
                ..Default::default()
            })
        };
        let mut dir = Directory {
            entries: vec![folder("Garden")],
            ..Default::default()
        };
        Snapshot::new(&dir).apply(&app, false);
        ui.set_selected(0);
        let chosen = dir.selection(0).unwrap();

        dir.entries = vec![folder("Attic"), folder("Yard")];
        let now = dir.selection(1).unwrap().identity;
        dir.moved = Some((chosen.identity.clone(), now));
        let (snapshot, fresh) = runtime.block_on(list_and_preview(
            &mut dir,
            &core,
            Some(("details", &chosen)),
        ));
        assert!(!snapshot.apply(&app, true));
        let row = ui.get_rows().row_data(ui.get_selected() as usize).unwrap();
        assert_eq!(row.name, "Yard");
        let Some(Ok(Output::Described(Description::Details { entry, .. }))) = fresh else {
            panic!("no details");
        };
        assert!(matches!(*entry, Entry::Remote(node) if node.name == "Yard"));
    }

    /// A change keeps the chosen file and its preview, and reads again only
    /// what it made out of date.
    #[test]
    fn a_change_keeps_the_list_and_what_the_preview_shows() {
        for action in [
            "rename",
            "move",
            "delete",
            "copy",
            "upload",
            "poll",
            "transfers",
        ] {
            assert!(!lists_anew(action), "{action}");
        }
        assert!(lists_anew("search") && lists_anew("disconnect"));
        assert_eq!(read_again("rename", false), None);
        assert_eq!(read_again("rename", true), Some("details"));
        assert_eq!(read_again("replace", false), Some("preview"));
        assert_eq!(read_again("replace", true), Some("details"));
        assert_eq!(read_again("poll", true), None);
    }

    /// A row keeps its size in bytes, to write it in the UI language again
    /// when that changes.
    #[test]
    fn sizes_follow_the_ui_language() {
        let app = headless_app();
        let ui = app.global::<FilesUi>();
        crate::number_format::set_language("en", "en");
        let row = |bytes: &str| FileRow {
            bytes: bytes.into(),
            size: size_words(bytes),
            ..Default::default()
        };
        // A folder has no size.
        ui.set_rows(ModelRc::new(VecModel::from(vec![
            row("1536"),
            row("2576980378"),
            row(""),
        ])));
        let sizes = || {
            let rows = ui.get_rows();
            (0..rows.row_count())
                .map(|index| rows.row_data(index).unwrap().size.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(sizes(), ["1.5\u{a0}kB", "2.4\u{a0}GB", ""]);
        crate::number_format::set_language("fr", "fr");
        refresh_words(&app);
        assert_eq!(sizes(), ["1,5\u{a0}ko", "2,4\u{a0}Go", ""]);
        crate::number_format::set_language("en", "en");
    }

    /// A transfer says how far it has come in the UI language's sizes.
    #[test]
    fn a_transfer_says_how_far_it_has_come() {
        crate::number_format::set_language("fr", "fr");
        let said = |phase, done, total| {
            progress_message(files::progress::Snapshot { done, total, phase }).english()
        };
        assert_eq!(
            said(1, 1536, 2_576_980_378),
            "Uploading · 1,5\u{a0}ko of 2,4\u{a0}Go"
        );
        assert_eq!(said(2, 1536, 0), "Downloading · 1,5\u{a0}ko");
        assert_eq!(said(3, 512, 1536), "Copying · 512\u{a0}o of 1,5\u{a0}ko");
        assert_eq!(said(7, 512, 0), "Working · 512\u{a0}o");
        // Before it begins.
        assert_eq!(said(0, 0, 0), "");
        crate::number_format::set_language("en", "en");
    }

    /// What a finished action says, with a count in its plural form.
    #[test]
    fn an_action_says_what_it_did() {
        let app = headless_app();
        slint::select_bundled_translation("en").unwrap();
        let said = |status| translated(&app, &status_message(status)).to_string();
        assert_eq!(said(Status::Items(1)), "1 item");
        assert_eq!(said(Status::Items(12)), "12 items");
        assert_eq!(
            said(Status::Attachments(1)),
            "1 attachment · synchronized mail"
        );
        assert_eq!(
            said(Status::FolderItems(0)),
            "0 items · search covers this folder"
        );
        assert_eq!(
            said(Status::Queued(7)),
            "This change waits for a connection. Once you are online again, resume it in Transfers."
        );
        assert_eq!(said(Status::FolderCreated), "Folder created.");
        assert_eq!(said(Status::Quiet), "");
    }

    /// Details and sharing activity are written out in the UI language. What
    /// the storage defines itself stays as it wrote it.
    #[test]
    fn details_are_written_out_in_the_ui_language() {
        let app = headless_app();
        slint::select_bundled_translation("en").unwrap();
        crate::number_format::set_language("en", "en");
        let attachment = files::AttachmentFile {
            remote: None,
            id: 1,
            account_id: 1,
            thread_id: None,
            filename: "Report.pdf".into(),
            media_type: "application/pdf".into(),
            size: 1536,
            sender: "Ana Silva".into(),
            subject: "Quarterly report".into(),
            date: 0,
            cached: true,
        };
        assert_eq!(
            described(
                &app,
                Description::Details {
                    entry: Box::new(Entry::Attachment(attachment)),
                    properties: None,
                },
            ),
            "Report.pdf\napplication/pdf · 1.5\u{a0}kB\n\nFrom: Ana Silva\n\
             Subject: Quarterly report\n\nAvailable offline"
        );
        let created = "2026-10-22T12:00:00Z";
        let at = date_format::current().date_time(
            DateStyle::Medium,
            stored_time(created).unwrap().naive_local(),
        );
        // A time it can't read stays as the storage wrote it.
        let folder = files::FileNode {
            name: "Research".into(),
            node_type: Some("directory".into()),
            created: Some(created.into()),
            modified: Some("yesterday".into()),
            ..Default::default()
        };
        assert_eq!(
            described(
                &app,
                Description::Details {
                    entry: Box::new(Entry::Remote(folder)),
                    properties: Some("getetag: 1".into()),
                },
            ),
            format!(
                "Research\nFolder\n\nCreated: {at}\nModified: yesterday\nAccessed: —\n\
                 Role: —\nExecutable: No\nSubscribed: Yes\n\nSharing:\n\
                 No sharing details returned\n\nWebDAV properties:\ngetetag: 1"
            )
        );
        let change = |name: Option<&str>, access_removed| files::service::SharingChange {
            name: name.map(str::to_owned),
            changed_by: "Ana Silva".into(),
            created: created.into(),
            access_removed,
        };
        assert_eq!(
            described(
                &app,
                Description::Notifications(vec![
                    change(Some("Plan.pdf"), false),
                    change(None, true),
                ]),
            ),
            format!(
                "Plan.pdf\nAna Silva · {at}\nPermissions updated\n\n\
                 File\nAna Silva · {at}\nAccess removed"
            )
        );
        assert_eq!(
            described(&app, Description::Notifications(Vec::new())),
            "No sharing notifications."
        );
        assert_eq!(
            described(&app, Description::TooLarge),
            "This file is too large to preview. Download it to view locally."
        );
    }

    /// Each change's line in Transfers, in the words of ui/file-words.slint.
    #[test]
    fn transfers_say_what_each_change_is_and_where_it_stands() {
        let app = headless_app();
        slint::select_bundled_translation("en").unwrap();
        let words = app.global::<crate::FileWords>();
        let line = |action: &str, folder: &str, state: &str, sent: &str| {
            words.invoke_operation_line(action.into(), folder.into(), state.into(), sent.into())
        };
        assert_eq!(
            line("upload", "/Documents", "uncertain", "1.5\u{a0}kB"),
            "Upload · /Documents · Needs review · 1.5\u{a0}kB"
        );
        // Nothing was sent yet.
        assert_eq!(
            line("unshare", "/", "queued", ""),
            "Stop sharing · / · Queued"
        );
        // A code this version doesn't know stays as it is.
        assert_eq!(line("archive", "/", "paused", ""), "archive · / · paused");
    }

    fn change(id: i64, state: &str, error: &str) -> files::store::Operation {
        files::store::Operation {
            id,
            action: "rename".into(),
            state: state.into(),
            error: error.into(),
            bytes: 0,
            folder: "/Documents".into(),
            name: format!("{id}.txt"),
            directory: false,
        }
    }

    /// A name has the parts it has in the list of files, and each folder on
    /// the way to it stays apart from the next.
    #[test]
    fn a_transfer_shows_names_as_the_files_do() {
        let app = headless_app();
        let named = |name: &str, directory| files::store::Operation {
            folder: "/Work / עבודה / תוכניות".into(),
            name: name.into(),
            directory,
            ..change(1, "queued", "")
        };
        show_transfers(
            &app,
            vec![named("דוח.pdf", false), named("תוכנית 2.0", true)],
        );
        let rows = app.global::<FilesUi>().get_operations();
        let shown = |index| {
            let row = rows.row_data(index).unwrap();
            assert_eq!(row.name, slint::format!("{}{}", row.stem, row.extension));
            (row.stem.to_string(), row.extension.to_string())
        };
        assert_eq!(shown(0), ("דוח".into(), ".pdf".into()));
        assert_eq!(shown(1), ("תוכנית 2.0".into(), String::new()));
        assert_eq!(
            rows.row_data(0).unwrap().folder,
            "/Work / \u{2068}עבודה\u{2069} / \u{2068}תוכניות\u{2069}"
        );
    }

    /// The reasons that are the app's own come from its catalog, and an entry
    /// changes in its place while it is sent.
    #[test]
    fn transfers_say_why_a_change_waits() {
        let app = headless_app();
        slint::select_bundled_translation("en").unwrap();
        let ui = app.global::<FilesUi>();
        let known = |reason: &&str| own_reason(reason).is_some();
        assert!(files::service::REASONS.iter().all(known));
        let mut changes = files::service::REASONS
            .iter()
            .zip(1..)
            .map(|(reason, id)| change(id, "queued", reason))
            .collect::<Vec<_>>();
        changes.push(change(9, "queued", "507 Insufficient Storage"));
        let told = changes.iter().map(|change| change.error.clone());
        let told = told.collect::<Vec<_>>();
        show_transfers(&app, changes);
        let shown = || {
            let rows = ui.get_operations();
            rows.iter()
                .map(|row| row.error.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(), told);
        assert!(!ui.get_review_needed());

        change_transfer(&ui, 9, |row| row.state = "running".into());
        let rows = ui.get_operations();
        let states = rows.iter().map(|row| row.state.to_string());
        let states = states.collect::<Vec<_>>();
        assert_eq!(
            states,
            ["queued", "queued", "queued", "queued", "queued", "running"]
        );

        show_transfers(&app, vec![change(1, "uncertain", "")]);
        assert!(ui.get_review_needed());
    }

    /// The app's own files can fail too, such as on a full disk.
    #[test]
    fn a_change_the_app_could_not_work_on_says_what_the_list_knows() {
        let app = headless_app();
        let ui = app.global::<FilesUi>();
        let entry = || {
            let row = ui.get_operations().row_data(0).unwrap();
            (row.state.to_string(), row.error.to_string())
        };
        show_transfers(&app, vec![change(1, "running", "")]);
        let listed = Some(vec![change(1, "queued", "")]);
        transfer_failed(&app, 1, listed, "The disk is full".into());
        assert_eq!(entry(), ("queued".into(), "The disk is full".into()));
        assert_eq!(ui.get_transfer_focus(), "1");
        assert!(!ui.get_review_needed());

        // It may have been sent when the list can't be read either.
        show_transfers(&app, vec![change(1, "running", "")]);
        transfer_failed(&app, 1, None, "The disk is full".into());
        assert_eq!(entry(), ("uncertain".into(), "The disk is full".into()));
        assert!(ui.get_review_needed());
    }

    #[test]
    fn the_focus_goes_on_to_the_next_change_with_buttons() {
        let changes = [
            change(5, "queued", ""),
            change(4, "cancelled", ""),
            change(3, "completed", ""),
            change(2, "uncertain", ""),
            change(1, "failed", ""),
        ];
        // Refused, it still has its own.
        assert_eq!(next_to_choose(&changes, 5), Some(5));
        assert_eq!(next_to_choose(&changes, 4), Some(2));
        assert_eq!(next_to_choose(&changes, 1), None);
        assert_eq!(next_to_choose(&changes, 7), None);
    }

    /// The line under a stored file's name, in the words of
    /// ui/file-words.slint.
    #[test]
    fn a_row_says_what_a_file_is_and_when_it_changed() {
        let app = headless_app();
        slint::select_bundled_translation("en").unwrap();
        let words = app.global::<crate::FileWords>();
        let formats = DateFormats::english(HourCycle::Twelve);
        let line = |(kind, format): (&str, String), iso_date: &str| {
            let (day, date) = modified_words(&formats, iso_date, demo_today());
            words.invoke_summary(kind.into(), format.into(), day, date)
        };
        assert_eq!(
            line(stored_kind(true, "Brand assets", None), "2026-09-08"),
            "Folder · Modified yesterday"
        );
        for (name, iso_date, shown) in [
            (
                "Project brief.txt",
                "2026-09-09",
                "Text document · Modified today",
            ),
            (
                "Launch plan.pdf",
                "2026-09-07",
                "PDF document · Modified Sep 7",
            ),
            (
                "Inbox concepts.png",
                "2026-09-05",
                "PNG image · Modified Sep 5",
            ),
            (
                "Release notes.md",
                "2026-09-03",
                "Markdown document · Modified Sep 3",
            ),
            (
                "budget.xlsx",
                "2025-12-31",
                "Excel spreadsheet · Modified Dec 31, 2025",
            ),
            (
                "deck.pptx",
                "2026-09-01",
                "PowerPoint presentation · Modified Sep 1",
            ),
            ("clip.mov", "2026-09-01", "MOV video · Modified Sep 1"),
            ("voice memo.m4a", "2026-09-01", "M4A audio · Modified Sep 1"),
            ("config.json", "2026-09-01", "JSON file · Modified Sep 1"),
            ("data.bin", "2026-09-01", "BIN file · Modified Sep 1"),
            (
                "Original message.eml",
                "2026-09-01",
                "Email message · Modified Sep 1",
            ),
            ("invite.ics", "2026-09-01", "Calendar file · Modified Sep 1"),
            // Only what it is where the storage doesn't say when it changed.
            ("site.zip", "", "ZIP archive"),
        ] {
            assert_eq!(
                line(stored_kind(false, name, None), iso_date),
                shown,
                "{name}"
            );
        }
        // A kind stands alone where the format has no name to go with it.
        for (kind, shown) in [
            ("document", "Document"),
            ("spreadsheet", "Spreadsheet"),
            ("presentation", "Presentation"),
            ("image", "Image"),
            ("video", "Video"),
            ("audio", "Audio"),
            ("archive", "Archive"),
            ("code", "File"),
            ("file", "File"),
        ] {
            assert_eq!(
                words.invoke_kind(kind.into(), SharedString::default()),
                shown,
                "{kind}"
            );
        }
    }
}
