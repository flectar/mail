//! Mail attachment metadata and an independent dialog session. Files and Mail
//! share bounded decoders/PDF workers; opening Mail never changes Files state.
use crate::document_preview::{Preview, PreviewKind, image_thumbnail, preview, preview_kind};
use crate::documents::{DocumentFuture, run_request};
use crate::file_kinds::{file_kind, media_essence, split_extension};
use crate::reader_host::{ReaderHost, ReaderKey, ReaderRef};
use crate::ui_message::{UiMessage, translated};
use crate::undo::Ended;
use crate::{
    AppWindow, EmailReader, InboxState, ListAttachment, MailAttachment, MailAttachments,
    mail::MailMessage,
};
use flectar_mail_core::models::{AttachmentMeta, AttachmentsPlace};
use slint::{ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

thread_local! {
    /// The file name of a message forwarded without a name or a subject to
    /// name it by, in the UI language.
    static UNNAMED_MESSAGE: RefCell<Rc<str>> = RefCell::new(Rc::from("Forwarded message.eml"));
}

/// The UI language changed: a forwarded message without a name of its own
/// or a subject is a file called `words` (#455).
pub(crate) fn set_unnamed_message(words: &str) {
    UNNAMED_MESSAGE.with(|name| *name.borrow_mut() = Rc::from(format!("{words}.eml")));
}

#[cfg(mobile)]
static SUSPEND: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();
/// A phone shows one of the dialogs that save a file at a time.
#[cfg(mobile)]
static SAVE_DIALOG: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[cfg(mobile)]
pub(crate) fn suspend() {
    if let Some(suspend) = SUSPEND.get() {
        suspend();
    }
}

pub(crate) fn clear(reader: &ReaderRef) {
    let ui = reader.global::<MailAttachments>();
    ui.invoke_command("close".into(), "".into());
    ui.set_rows(ModelRc::default());
    ui.set_names(ModelRc::default());
}
pub(crate) fn project(reader: &ReaderRef, email: &MailMessage, same: bool) {
    let previous = same.then(|| {
        let rows = reader.global::<MailAttachments>().get_rows();
        (0..rows.row_count())
            .filter_map(|index| rows.row_data(index))
            .filter(|row| row.has_thumbnail)
            .map(|row| (row.id, row.thumbnail))
            .collect::<std::collections::HashMap<_, _>>()
    });
    if !same {
        clear(reader);
    }
    let body_drawn = reader.global::<MailAttachments>().get_body_drawn();
    let mut rows = attachment_rows(&email.attachments, body_drawn);
    if let Some(previous) = previous {
        for row in &mut rows {
            if let Some(thumbnail) = previous.get(row.id.as_str()) {
                row.thumbnail = thumbnail.clone();
                row.has_thumbnail = true;
            }
        }
    }
    let thumbnail_ids = thumbnail_ids(&email.attachments, &rows, body_drawn);
    let ui = reader.global::<MailAttachments>();
    let names: Vec<slint::SharedString> = rows.iter().map(|row| row.name.clone()).collect();
    ui.set_names(ModelRc::new(VecModel::from(names)));
    ui.set_only_signatures(listed(&email.attachments, body_drawn).all(is_signature));
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
    for id in thumbnail_ids {
        ui.invoke_command("thumbnail".into(), id);
    }
}

/// Show a message's files where the user chose, in every window (#1593).
pub(crate) fn apply_place(app: &AppWindow, place: AttachmentsPlace) {
    let above = place == AttachmentsPlace::Above;
    app.global::<MailAttachments>().set_above(above);
    #[cfg(desktop)]
    crate::reader_window::attachments_placed(above);
}

/// Whether the reader lists a file: every one but those the body shows
/// while it's drawn (`body_drawn`), whatever their disposition says, as
/// mail apps do. A view that shows the body as text lists them all. A
/// message forwarded inside this one is a file as well as what the body
/// shows (#455): the body never draws one as an image.
fn visible_attachment(
    attachment: &flectar_mail_core::models::AttachmentMeta,
    body_drawn: bool,
) -> bool {
    !(body_drawn && attachment.in_body)
}

/// The files the reader lists, in their order. A digital signature stands
/// after what the sender attached (#1593).
fn listed(
    attachments: &[AttachmentMeta],
    body_drawn: bool,
) -> impl Iterator<Item = &AttachmentMeta> {
    let shown = move |signatures: bool| {
        attachments.iter().filter(move |attachment| {
            visible_attachment(attachment, body_drawn) && is_signature(attachment) == signatures
        })
    };
    shown(false).chain(shown(true))
}

/// Whether a file is the digital signature of its message, for mail apps to
/// check and not for people to read (RFC 1847).
fn is_signature(attachment: &AttachmentMeta) -> bool {
    matches!(
        media_type(attachment).as_str(),
        "application/pgp-signature"
            | "application/pkcs7-signature"
            | "application/x-pkcs7-signature"
    )
}

fn is_message(attachment: &flectar_mail_core::models::AttachmentMeta) -> bool {
    attachment
        .mime_type
        .as_deref()
        .is_some_and(flectar_mail_core::mime::is_message_type)
}

// attachment_rows preserves this filtered metadata order. Walk the two in
// lockstep instead of formatting an ID for every row in a nested search.
fn thumbnail_ids(
    attachments: &[flectar_mail_core::models::AttachmentMeta],
    rows: &[MailAttachment],
    body_drawn: bool,
) -> Vec<slint::SharedString> {
    listed(attachments, body_drawn)
        .zip(rows)
        .filter(|(attachment, row)| thumbnail_candidate(attachment) && !row.has_thumbnail)
        .take(4)
        .map(|(_, row)| row.id.clone())
        .collect()
}

fn thumbnail_candidate(attachment: &flectar_mail_core::models::AttachmentMeta) -> bool {
    attachment.size.is_none_or(|size| size <= 4 * 1024 * 1024)
        && kind_of_preview(attachment) == Some(PreviewKind::Image)
}

async fn read_preview_bytes(file: tokio::fs::File, max_bytes: usize) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;
    let mut reader = file.take(max_bytes as u64);
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8 * 1024];
    loop {
        let count = reader
            .read(&mut chunk)
            .await
            .map_err(|error| error.to_string())?;
        if count == 0 {
            return Ok(bytes);
        }
        let required = bytes.len() + count;
        if required > bytes.capacity() {
            let target = required
                .max(bytes.capacity().saturating_mul(2))
                .min(max_bytes);
            bytes.reserve_exact(target - bytes.len());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}
fn attachment_rows(
    attachments: &[flectar_mail_core::models::AttachmentMeta],
    body_drawn: bool,
) -> Vec<MailAttachment> {
    listed(attachments, body_drawn)
        .map(|a| {
            let name = file_name(a);
            let media = media_type(a);
            // The name it is saved under can have an ending that this one lacks.
            let saved = crate::documents::safe_name(&name, a.mime_type.as_deref());
            let (_, extension) = split_extension(&saved);
            MailAttachment {
                id: a.id.to_string().into(),
                name: name.as_ref().into(),
                format: extension.trim_start_matches('.').to_uppercase().into(),
                size: a
                    .size
                    .and_then(|size| u64::try_from(size).ok())
                    .map(crate::number_format::bytes)
                    .unwrap_or_default()
                    .into(),
                previewable: kind_of_preview(a).is_some(),
                openable: opens(&saved),
                kind: file_kind(&name, &media).into(),
                detail: media.into(),
                thumbnail: Default::default(),
                has_thumbnail: false,
                holds_files: a.holds_files,
            }
        })
        .collect::<Vec<_>>()
}

/// Whether another program can open a file that is saved as `saved`. On phones
/// none can.
fn opens(saved: &str) -> bool {
    #[cfg(desktop)]
    {
        crate::attachment_open::opens(saved)
    }
    #[cfg(mobile)]
    {
        let _ = saved;
        false
    }
}

/// A message-list row's file chip.
pub(crate) fn list_attachment(
    attachment: &flectar_mail_core::models::AttachmentMeta,
) -> ListAttachment {
    let name = file_name(attachment);
    let media = media_type(attachment);
    let (stem, extension) = split_extension(&name);
    ListAttachment {
        id: attachment.id.to_string().into(),
        stem: stem.into(),
        extension: extension.into(),
        kind: file_kind(&name, &media).into(),
        previewable: kind_of_preview(attachment).is_some(),
    }
}

fn file_name(attachment: &AttachmentMeta) -> Cow<'_, str> {
    let unnamed = UNNAMED_MESSAGE.with(|name| Rc::clone(&name.borrow()));
    name_or(attachment, &unnamed)
}

/// The name of a file, with `unnamed` for a message that has none.
fn name_or<'a>(attachment: &'a AttachmentMeta, unnamed: &str) -> Cow<'a, str> {
    match attachment.filename.as_deref().filter(|s| !s.is_empty()) {
        Some(name) => Cow::Borrowed(name),
        None if is_message(attachment) => Cow::Owned(unnamed.to_owned()),
        None => Cow::Borrowed("attachment"),
    }
}

fn media_type(attachment: &flectar_mail_core::models::AttachmentMeta) -> String {
    media_essence(attachment.mime_type.as_deref().unwrap_or(""))
}

/// How a file previews, if it does: the card, the chip, the thumbnail and the
/// preview itself all go by this.
fn kind_of_preview(attachment: &flectar_mail_core::models::AttachmentMeta) -> Option<PreviewKind> {
    preview_kind(
        attachment.mime_type.as_deref().unwrap_or(""),
        attachment.filename.as_deref().unwrap_or(""),
    )
}

/// How often an open session is checked against the message and profile shown.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

struct Session {
    task: Option<tokio::task::AbortHandle>,
    document: Option<Arc<Vec<u8>>>,
    selected: Option<flectar_mail_core::models::AttachmentMeta>,
}
impl Session {
    fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.document = None;
        self.selected = None;
    }

    /// Nothing is shown or on its way, so there is nothing left to end.
    fn is_over(&self) -> bool {
        self.task.is_none() && self.document.is_none() && self.selected.is_none()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

fn close(ui: &MailAttachments<'_>, generation: &AtomicU64, session: &RefCell<Session>) {
    generation.fetch_add(1, Ordering::SeqCst);
    session.borrow_mut().stop();
    ui.set_open(false);
    ui.set_busy(false);
    ui.set_image(Default::default());
    ui.set_text("".into());
    ui.set_status("".into());
    ui.set_pages(0);
    ui.set_is_image(false);
}

/// How long a file is on its way before an open preview says so. The notice at
/// the foot of the window waits as long.
const SAVING_LINE_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// The downloads of a reader. They run apart from its preview, and go on when
/// another message opens.
struct Downloads {
    runtime: tokio::runtime::Handle,
    documents: Arc<dyn crate::documents::DocumentProvider>,
    /// Makes a file the one that the preview's dialog is about.
    hold: HoldFile,
    /// The files on their way or in the system's dialog, by their profile's
    /// core and what is done with them, so that a double click asks for one
    /// place.
    running: RefCell<HashSet<Key>>,
    /// How many of the system's dialogs are open.
    asking: Cell<usize>,
    /// The line that told of a failure in the preview, after the one it
    /// replaced. It goes once the next download starts.
    failure: RefCell<Option<(slint::SharedString, slint::SharedString)>>,
    /// The dialog that shows only such a line, and no preview.
    failure_alone: Cell<Option<i32>>,
}

impl Downloads {
    /// Put back the preview's own line if it still tells of a failure.
    fn forget_failure(&self, ui: &MailAttachments<'_>) {
        if let Some((before, line)) = self.failure.take()
            && ui.get_status() == line
        {
            ui.set_status(before);
        }
    }

    /// Tell of a failure in the line of the preview's dialog.
    fn tell(&self, ui: &MailAttachments<'_>, line: slint::SharedString) {
        *self.failure.borrow_mut() = Some((ui.get_status(), line.clone()));
        ui.set_status(line);
    }
}

/// A profile's core, a file or for [`Doing::SaveAll`] a message, and what is
/// done with it.
type Key = (usize, i64, Doing);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Doing {
    Save,
    SaveAll,
    #[cfg(desktop)]
    Open,
}

type HoldFile = Box<
    dyn Fn(&ReaderRef, &Arc<flectar_mail_core::Core>, &flectar_mail_core::models::AttachmentMeta),
>;

/// A file that the user saves or opens.
struct Download {
    core: Arc<flectar_mail_core::Core>,
    file: flectar_mail_core::models::AttachmentMeta,
    /// As the reader lists it.
    name: String,
    host: ReaderHost,
    app: slint::Weak<AppWindow>,
    /// The preview that was open: how the file goes is told in it, as it covers
    /// the notice at the foot of the window.
    preview: Option<i32>,
    downloads: Rc<Downloads>,
    key: Key,
    /// The file stays until it is saved, however long the dialog is open.
    _held: flectar_mail_core::attachment_cache::AttachmentHold,
}

impl Download {
    /// `file`, which `reader` lists as `name`, unless the same is done with it
    /// already.
    fn start(
        reader: &ReaderRef,
        core: Arc<flectar_mail_core::Core>,
        file: AttachmentMeta,
        name: String,
        (id, doing): (i64, Doing),
        downloads: &Rc<Downloads>,
    ) -> Option<Self> {
        let key = (Arc::as_ptr(&core) as usize, id, doing);
        if !downloads.running.borrow_mut().insert(key) {
            return None;
        }
        let ui = reader.global::<MailAttachments>();
        downloads.forget_failure(&ui);
        Some(Self {
            _held: core.hold_attachment(file.id),
            core,
            file,
            name,
            host: reader.host(),
            app: reader.app().as_weak(),
            preview: ui.get_open().then(|| ui.get_revision()),
            downloads: Rc::clone(downloads),
            key,
        })
    }

    /// The preview the file was saved from, if that is still open.
    fn with_preview(&self, tell: impl FnOnce(&MailAttachments<'_>)) -> bool {
        let Some(reader) = self.host.upgrade() else {
            return false;
        };
        let ui = reader.global::<MailAttachments>();
        let open = ui.get_open() && self.preview == Some(ui.get_revision());
        if open {
            tell(&ui);
        }
        open
    }

    fn words(&self, message: &UiMessage) -> slint::SharedString {
        self.app
            .upgrade()
            .map(|app| translated(&app, message))
            .unwrap_or_default()
    }

    /// Say in the open preview that the file is on its way, if that takes a
    /// while. Returns what puts back the line that was there.
    fn say_if_slow(self: &Rc<Self>) -> impl FnOnce() + use<> {
        let line = Rc::new(RefCell::new(None));
        let timer = slint::Timer::default();
        if self.preview.is_some() {
            let (download, line) = (Rc::clone(self), Rc::clone(&line));
            timer.start(slint::TimerMode::SingleShot, SAVING_LINE_AFTER, move || {
                let saving = download.words(&UiMessage::plain("Saving…"));
                download.with_preview(|ui| {
                    *line.borrow_mut() = Some((ui.get_status(), saving.clone()));
                    ui.set_status(saving);
                });
            });
        }
        let download = Rc::clone(self);
        move || {
            drop(timer);
            if let Some((before, saving)) = line.take() {
                download.with_preview(|ui| {
                    if ui.get_status() == saving {
                        ui.set_status(before);
                    }
                });
            }
        }
    }

    /// Tell of a failure in the open preview, or in the message's own window,
    /// which has no notice. Returns it if it's for the main window's notice.
    fn failed(&self, message: UiMessage) -> Option<UiMessage> {
        let told = self.with_preview(|ui| self.downloads.tell(ui, self.words(&message)));
        (!told && !self.tell_in_own_window(&message)).then_some(message)
    }

    /// Tell of a failure where the user sees it.
    fn warn(&self, message: UiMessage) {
        if let Some(message) = self.failed(message)
            && let Some(app) = self.app.upgrade()
        {
            crate::undo::warn(&app, message);
        }
    }

    /// Open the preview's dialog in the message's own window with the file's
    /// name and the reason, unless another file previews there.
    fn tell_in_own_window(&self, message: &UiMessage) -> bool {
        let Some(reader) = self.host.upgrade() else {
            return false;
        };
        let ui = reader.global::<MailAttachments>();
        let previews =
            ui.get_open() && self.downloads.failure_alone.get() != Some(ui.get_revision());
        if reader.key() == ReaderKey::Main || previews {
            return false;
        }
        (self.downloads.hold)(&reader, &self.core, &self.file);
        name_file(&ui, &self.name);
        ui.set_status("".into());
        self.downloads.tell(&ui, self.words(message));
        ui.set_open(true);
        self.downloads.failure_alone.set(Some(ui.get_revision()));
        true
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        self.downloads.running.borrow_mut().remove(&self.key);
    }
}

/// Save `file`, which the reader lists as `name`, where the user picks. A
/// winmail.dat opens as the files inside it, and an Outlook message file as the
/// message it holds, which then list in its place (#257). One holding none is
/// a file.
fn download(
    reader: &ReaderRef,
    core: Arc<flectar_mail_core::Core>,
    file: flectar_mail_core::models::AttachmentMeta,
    name: String,
    downloads: &Rc<Downloads>,
) {
    let opens = file.holds_files;
    let id = file.id;
    let source = Arc::clone(&core);
    let Some(download) = Download::start(reader, core, file, name, (id, Doing::Save), downloads)
    else {
        return;
    };
    let download = Rc::new(download);
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    // None once the user chose Cancel, or if other files take its place.
    let request: DocumentFuture<Option<std::path::PathBuf>> = Box::pin(async move {
        let fetch = async {
            if opens {
                let inside = source.files_inside(id).await?;
                if inside.iter().any(|inside| inside.id != id) {
                    return Ok(None);
                }
            }
            source.get_attachment(id).await.map(Some)
        };
        let fetched: flectar_mail_core::error::Result<_> = tokio::select! {
            biased;
            _ = &mut stopped, if !opens => Ok(None),
            path = fetch => path,
        };
        fetched
            .map(|path| path.map(Into::into))
            .map_err(|error| error.to_string())
    });
    // From its server this can take a while.
    let number = if opens {
        crate::undo::working();
        None
    } else {
        Some(crate::undo::saving(stop))
    };
    let unsay_saving = download.say_if_slow();
    run_request(&downloads.runtime, request, move |path| {
        unsay_saving();
        let (path, failed) = match path {
            Ok(path) => (path, None),
            Err(error) if opens => (
                None,
                download.failed(UiMessage::failed("The file could not be read: {}", error)),
            ),
            Err(error) => (None, download.failed(not_saved(&error))),
        };
        match number {
            Some(number) => {
                let told = failed.map(|text| Ended {
                    text,
                    note: UiMessage::EMPTY,
                    stays: true,
                });
                crate::undo::ended(number, told.into_iter().collect());
            }
            None => {
                crate::undo::worked();
                if let (Some(failed), Some(app)) = (failed, download.app.upgrade()) {
                    crate::undo::warn(&app, failed);
                }
            }
        }
        let Some(path) = path else {
            return;
        };
        let documents = Arc::clone(&download.downloads.documents);
        let core = Arc::clone(&download.core);
        let name = crate::documents::safe_name(&download.name, download.file.mime_type.as_deref());
        let request: DocumentFuture<bool> = Box::pin(async move {
            #[cfg(mobile)]
            let _turn = SAVE_DIALOG.lock().await;
            let dialog = crate::documents::download_dialog_for(&core).await;
            documents.export_with(path, name, dialog).await
        });
        let asking = &download.downloads.asking;
        asking.set(asking.get() + 1);
        let runtime = download.downloads.runtime.clone();
        run_request(&runtime, request, move |saved| {
            let asking = &download.downloads.asking;
            asking.set(asking.get() - 1);
            if let Err(error) = saved {
                download.warn(not_saved(&error));
            }
        });
    });
}

/// Open `file`, which the reader lists as `name`, in the program the system
/// has for it.
#[cfg(desktop)]
fn open(
    reader: &ReaderRef,
    core: Arc<flectar_mail_core::Core>,
    file: AttachmentMeta,
    name: String,
    downloads: &Rc<Downloads>,
) {
    use crate::attachment_open::{clear_when_due, copy, hand_over};
    let saved = crate::documents::safe_name(&name, file.mime_type.as_deref());
    if !opens(&saved) {
        return;
    }
    let id = file.id;
    let source = Arc::clone(&core);
    let Some(opening) = Download::start(reader, core, file, name, (id, Doing::Open), downloads)
    else {
        return;
    };
    let temporary = source.temporary_folder();
    let copies = temporary.clone();
    let request: DocumentFuture<std::path::PathBuf> = Box::pin(async move {
        let path = source
            .get_attachment(id)
            .await
            .map_err(|error| error.to_string())?;
        let copied = tokio::task::spawn_blocking(move || copy(&copies, path.as_ref(), &saved));
        copied
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
    });
    // From its server this can take a while.
    crate::undo::working();
    let runtime = downloads.runtime.clone();
    run_request(&downloads.runtime, request, move |copied| {
        crate::undo::worked();
        let not_opened = |error| UiMessage::failed("Could not open the file: {}", error);
        let copied = match copied {
            Ok(copied) => copied,
            Err(error) => return opening.warn(not_opened(error)),
        };
        runtime.spawn(clear_when_due(temporary));
        run_request(&runtime, hand_over(copied), move |opened| match opened {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => opening.warn(reason.message()),
            Err(error) => opening.warn(not_opened(error)),
        });
    });
}

/// Save all of `files`, which the reader lists for `message`, in the folder
/// the user picks.
fn save_all(
    reader: &ReaderRef,
    core: Arc<flectar_mail_core::Core>,
    message: i32,
    files: Vec<AttachmentMeta>,
    downloads: &Rc<Downloads>,
) {
    let Some(first) = files.first().cloned() else {
        return;
    };
    let body_drawn = reader.global::<MailAttachments>().get_body_drawn();
    let what = (i64::from(message), Doing::SaveAll);
    let source = Arc::clone(&core);
    let Some(mut download) = Download::start(reader, core, first, String::new(), what, downloads)
    else {
        return;
    };
    let title = download
        .words(&UiMessage::plain("Choose download location"))
        .to_string();
    let documents = Arc::clone(&downloads.documents);
    let settings = Arc::clone(&source);
    let request: DocumentFuture<Option<std::path::PathBuf>> = Box::pin(async move {
        let dialog = crate::documents::DocumentDialog {
            title,
            ..crate::documents::download_dialog_for(&settings).await
        };
        documents.pick_folder(dialog).await
    });
    // Only this thread has the words for a message without a name.
    let unnamed = UNNAMED_MESSAGE.with(|name| name.borrow().to_string());
    let runtime = downloads.runtime.clone();
    run_request(&downloads.runtime, request, move |folder| {
        let folder = match folder {
            Ok(Some(folder)) => folder,
            Ok(None) => return,
            Err(error) => {
                download.name = file_name(&download.file).into_owned();
                return download.warn(not_saved(&error));
            }
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let request: DocumentFuture<Vec<NotSaved>> = Box::pin(async move {
            let stop = async {
                let _ = stopped.await;
            };
            Ok(save_files(&source, files, body_drawn, &unnamed, &folder, stop).await)
        });
        let number = crate::undo::saving(stop);
        run_request(&runtime, request, move |failed| {
            let message = match failed.as_deref() {
                Ok([]) => None,
                Ok(failed) => {
                    // The dialog that tells of it is about the first of them.
                    download.file = failed[0].file.clone();
                    download.name = failed[0].name.clone();
                    Some(not_saved(&which_failed(failed)))
                }
                Err(error) => Some(not_saved(error)),
            };
            let told = message.and_then(|message| download.failed(message));
            let told = told.map(|text| Ended {
                text,
                note: UiMessage::EMPTY,
                stays: true,
            });
            crate::undo::ended(number, told.into_iter().collect());
        });
    });
}

/// A file that could not be saved, and why.
struct NotSaved {
    file: AttachmentMeta,
    name: String,
    error: String,
}

/// Save `files` in `folder`, and return those that failed. A winmail.dat goes
/// there as the files inside it, as the reader lists them once it is read
/// (#257).
async fn save_files(
    core: &flectar_mail_core::Core,
    files: Vec<AttachmentMeta>,
    body_drawn: bool,
    unnamed: &str,
    folder: &std::path::Path,
    stop: impl Future<Output = ()>,
) -> Vec<NotSaved> {
    let named = |file: &AttachmentMeta| name_or(file, unnamed).into_owned();
    let hold = |file: &AttachmentMeta| core.hold_attachment(file.id);
    let _held: Vec<_> = files.iter().map(hold).collect();
    let mut failed = Vec::new();
    let mut found = Vec::new();
    let mut stop = std::pin::pin!(stop);
    for file in files {
        if !file.holds_files {
            found.push(file);
            continue;
        }
        let inside = tokio::select! {
            biased;
            () = &mut stop => return failed,
            inside = core.files_inside(file.id) => inside,
        };
        match inside {
            Ok(inside) => found.extend(listed(&inside, body_drawn).cloned()),
            Err(error) => failed.push(NotSaved {
                name: named(&file),
                file,
                error: error.to_string(),
            }),
        }
    }
    let _held_inside: Vec<_> = found.iter().map(hold).collect();
    let names = found.iter().map(|file| {
        let name = crate::documents::safe_name(&named(file), file.mime_type.as_deref());
        (file.id, name)
    });
    let refused = core.save_attachments(names.collect(), folder, stop).await;
    failed.extend(refused.into_iter().filter_map(|(id, error)| {
        let file = found.iter().find(|file| file.id == id)?.clone();
        Some(NotSaved {
            name: named(&file),
            file,
            error: error.to_string(),
        })
    }));
    failed
}

/// How many files a notice names.
const MAX_NAMES: usize = 3;

/// The names of the files that failed, with the reason behind them if they
/// share one, and otherwise the first one's behind its name.
fn which_failed(failed: &[NotSaved]) -> String {
    let Some(first) = failed.first() else {
        return String::new();
    };
    let shared = failed.iter().all(|other| other.error == first.error);
    let mut names: Vec<_> = failed.iter().map(|failed| failed.name.clone()).collect();
    if !shared {
        names[0] = format!("{} ({})", first.name, first.error);
    }
    if names.len() > MAX_NAMES {
        names.truncate(MAX_NAMES);
        names.push("…".into());
    }
    let names = names.join(", ");
    if shared {
        format!("{names} ({})", first.error)
    } else {
        names
    }
}

/// Name the file that the preview's dialog is about, and empty the dialog.
fn name_file(ui: &MailAttachments<'_>, name: &str) {
    ui.set_name(name.into());
    ui.set_pages(0);
    ui.set_image(Default::default());
    ui.set_text("".into());
    ui.set_is_image(false);
    ui.set_revision(ui.get_revision().wrapping_add(1));
}

fn not_saved(error: &str) -> UiMessage {
    UiMessage::failed("Could not save the file: {}", error)
}

/// Attachments for a reader: the files of the message it shows, their
/// thumbnails, and the dialog that previews one. Each reader's window has its
/// own, so a preview in one doesn't close another's.
pub(crate) fn register(
    reader: &ReaderRef,
    inbox: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: Arc<dyn crate::documents::DocumentProvider>,
) {
    reader
        .global::<MailAttachments>()
        .set_to_folder(documents.picks_folders());
    let session = Rc::new(RefCell::new(Session {
        task: None,
        document: None,
        selected: None,
    }));
    let generation = Arc::new(AtomicU64::new(0));
    let host = reader.host();
    let key = reader.key();
    #[cfg(mobile)]
    {
        let weak = reader.app().as_weak();
        let _ = SUSPEND.set(Box::new(move || {
            let _ = weak.upgrade_in_event_loop(|app| {
                app.global::<MailAttachments>()
                    .invoke_command("suspend".into(), "".into())
            });
        }));
    }
    // Profile IDs are not globally unique: compare Core identity as well as
    // message identity before allowing an old session to remain actionable.
    let context = Rc::new(RefCell::new(None::<(Arc<flectar_mail_core::Core>, i32)>));
    // Ends a session once its message or its profile is no longer the one
    // shown. A session starts the watch, which stops when none is left, so a
    // reader with nothing open doesn't wake the window ten times a second.
    let watch = Rc::new(slint::Timer::default());
    let state = inbox.clone();
    let observed = context.clone();
    let window = host.clone();
    let watched = session.clone();
    let running = Rc::downgrade(&watch);
    let check: Rc<dyn Fn()> = Rc::new(move || {
        let Some(reader) = window.upgrade() else {
            return;
        };
        let current = state.borrow().core.as_ref().map(|core| {
            (
                core.file_core(),
                reader.global::<EmailReader>().get_message_id(),
            )
        });
        let changed = match (&*observed.borrow(), &current) {
            (Some((a, id)), Some((b, next))) => !Arc::ptr_eq(a, b) || id != next,
            (None, None) => false,
            _ => true,
        };
        if changed {
            reader
                .global::<MailAttachments>()
                .invoke_command("close".into(), "".into());
            *observed.borrow_mut() = current;
        }
        if watched.borrow().is_over()
            && let Some(watch) = running.upgrade()
        {
            // Nothing is checked from here on, so the profile isn't held.
            *observed.borrow_mut() = None;
            watch.stop();
        }
    });
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<(
        u64,
        i32,
        Arc<flectar_mail_core::Core>,
        Result<Option<Preview>, String>,
    )>(2);
    let (thumbnail_sender, mut thumbnail_receiver) = tokio::sync::mpsc::channel::<(
        i32,
        i64,
        Arc<flectar_mail_core::Core>,
        Result<(Vec<u8>, u32, u32), String>,
    )>(8);
    let (thumbnail_job_sender, mut thumbnail_job_receiver) = tokio::sync::mpsc::channel::<(
        i32,
        flectar_mail_core::models::AttachmentMeta,
        Arc<flectar_mail_core::Core>,
    )>(8);
    let thumbnail_window = host.clone();
    runtime.spawn(async move {
        while let Some((message, attachment, core)) = thumbnail_job_receiver.recv().await {
            let attachment_id = attachment.id;
            let result = async {
                let _held = core.hold_attachment(attachment_id);
                let path = core
                    .get_attachment(attachment_id)
                    .await
                    .map_err(|error| error.to_string())?;
                let file = tokio::fs::File::open(path)
                    .await
                    .map_err(|error| error.to_string())?;
                let bytes = read_preview_bytes(file, 4 * 1024 * 1024 + 1).await?;
                image_thumbnail(bytes).await
            }
            .await;
            if thumbnail_sender
                .send((message, attachment_id, core, result))
                .await
                .is_err()
            {
                break;
            }
            thumbnail_window
                .clone()
                .in_event_loop(|reader| reader.global::<MailAttachments>().invoke_deliver());
        }
    });
    let thumbnail_pending = Rc::new(RefCell::new(HashSet::<(usize, i32, i64)>::new()));
    let state = inbox.clone();
    let session_for_delivery = session.clone();
    let current = generation.clone();
    let pending_for_delivery = thumbnail_pending.clone();
    let window = host.clone();
    reader.global::<MailAttachments>().on_deliver(move || {
        let Some(reader) = window.upgrade() else {
            return;
        };
        let session = &session_for_delivery;
        while let Ok((revision, message, core, result)) = receiver.try_recv() {
            if current.load(Ordering::SeqCst) != revision
                || reader.global::<EmailReader>().get_message_id() != message
            {
                continue;
            }

            if !state
                .borrow()
                .core
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(&core, &c.file_core()))
            {
                continue;
            }

            let ui = reader.global::<MailAttachments>();
            ui.set_busy(false);
            match result {
                Ok(Some(Preview::Pdf(data, page))) => {
                    session.borrow_mut().document = Some(data);
                    ui.set_page(page.index as i32);
                    ui.set_pages(page.count as i32);
                    ui.set_image(slint::Image::from_rgba8(
                        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                            &page.pixels,
                            page.width,
                            page.height,
                        ),
                    ));
                    ui.set_is_image(true);
                }
                Ok(Some(Preview::Image(data, w, h))) => {
                    ui.set_image(slint::Image::from_rgba8(
                        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data, w, h),
                    ));
                    ui.set_is_image(true);
                }
                Ok(Some(Preview::Text(text))) => ui.set_text(text.into()),
                Ok(Some(Preview::Notice(message))) => {
                    ui.set_text(translated(reader.app(), &message))
                }
                Ok(None) => close(&ui, &current, session),
                Err(error) => ui.set_status(error.into()),
            }
        }
        while let Ok((message, attachment_id, core, result)) = thumbnail_receiver.try_recv() {
            let core_id = Arc::as_ptr(&core) as usize;
            pending_for_delivery
                .borrow_mut()
                .remove(&(core_id, message, attachment_id));
            if reader.global::<EmailReader>().get_message_id() != message
                || !state
                    .borrow()
                    .core
                    .as_ref()
                    .is_some_and(|candidate| Arc::ptr_eq(&core, &candidate.file_core()))
            {
                continue;
            }
            let Ok((pixels, width, height)) = result else {
                continue;
            };
            let rows = reader.global::<MailAttachments>().get_rows();
            let attachment_id = attachment_id.to_string();
            for index in 0..rows.row_count() {
                let Some(mut row) = rows.row_data(index) else {
                    continue;
                };
                if row.id.as_str() != attachment_id {
                    continue;
                }
                row.thumbnail = slint::Image::from_rgba8(
                    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, width, height),
                );
                row.has_thumbnail = true;
                rows.set_row_data(index, row);
                break;
            }
        }
    });
    // The body switched between drawing its images and showing as text: the
    // rows follow, keeping the thumbnails they have.
    let state = inbox.clone();
    let shown = host.clone();
    reader.global::<MailAttachments>().on_view_changed(move || {
        let Some(reader) = shown.upgrade() else {
            return;
        };
        let message = reader.global::<EmailReader>().get_message_id();
        if let Some(email) = crate::reader_host::kept_message(&state, key, message) {
            project(&reader, &email, true);
        }
    });
    let state = inbox.clone();
    let handle = runtime.clone();
    // The file the dialog is about, and what ends the dialog with its message.
    let hold = {
        let (session, context) = (session.clone(), context.clone());
        Rc::new(
            move |core: &Arc<flectar_mail_core::Core>,
                  message: i32,
                  selected: &flectar_mail_core::models::AttachmentMeta| {
                session.borrow_mut().selected = Some(selected.clone());
                *context.borrow_mut() = Some((core.clone(), message));
                if !watch.running() {
                    let check = check.clone();
                    watch.start(slint::TimerMode::Repeated, WATCH_EVERY, move || check());
                }
            },
        )
    };
    let hold_file = hold.clone();
    let downloads = Rc::new(Downloads {
        runtime: runtime.clone(),
        documents,
        hold: Box::new(
            move |reader: &ReaderRef,
                  core: &Arc<flectar_mail_core::Core>,
                  file: &flectar_mail_core::models::AttachmentMeta| {
                let message = reader.global::<EmailReader>().get_message_id();
                hold_file(core, message, file);
            },
        ),
        running: RefCell::default(),
        asking: Cell::new(0),
        failure: RefCell::default(),
        failure_alone: Cell::default(),
    });
    let pending_thumbnails = thumbnail_pending.clone();
    reader
        .global::<MailAttachments>()
        .on_command(move |action, value| {
            let Some(reader) = host.upgrade() else {
                return;
            };
            let ui = reader.global::<MailAttachments>();
            // A phone lets go of a preview when the app leaves the screen, but
            // not when that is for the dialog that saves a file.
            if action == "close" || action == "suspend" {
                if action == "close" || downloads.asking.get() == 0 {
                    close(&ui, &generation, &session);
                }
                return;
            }
            let Some(core) = state.borrow().core.as_ref().map(|core| core.file_core()) else {
                return;
            };
            let message = reader.global::<EmailReader>().get_message_id();
            // A profile switch may happen before the watch's next check.
            // Never use a retained attachment ID with a different Core.
            if (action == "page" || action == "download-current")
                && !context
                    .borrow()
                    .as_ref()
                    .is_some_and(|(owner, id)| Arc::ptr_eq(owner, &core) && *id == message)
            {
                close(&ui, &generation, &session);
                return;
            }
            // A message-list chip offers the first file of a conversation
            // that may not be open, so its file comes from the list rows.
            let from_list = matches!(action.as_str(), "preview-listed" | "download-listed");
            let mut files = Vec::new();
            let selected = if action == "page" || action == "download-current" {
                session.borrow().selected.clone()
            } else {
                value.parse::<i64>().ok().and_then(|id| {
                    if from_list {
                        return state
                            .borrow()
                            .messages
                            .iter()
                            .filter_map(|m| m.first_attachment.as_ref())
                            .find(|a| a.id == id)
                            .cloned();
                    }
                    let with_file = |m: &MailMessage| {
                        let files = &m.attachments;
                        files.iter().any(|a| a.id == id).then(|| files.clone())
                    };
                    files = crate::reader_host::kept_message(&state, key, message)
                        .as_ref()
                        .and_then(with_file)
                        // The main window's reader shows a list row until its
                        // conversation is here.
                        .or_else(|| {
                            (key == ReaderKey::Main)
                                .then(|| {
                                    let state = state.borrow();
                                    state
                                        .messages
                                        .iter()
                                        .find(|m| m.id == message)
                                        .and_then(with_file)
                                })
                                .flatten()
                        })?;
                    files.iter().find(|a| a.id == id).cloned()
                })
            };
            let Some(selected) = selected else {
                return;
            };
            let action = match action.as_str() {
                "preview-listed" => "preview".into(),
                "download-listed" => "download".into(),
                _ => action,
            };
            if action == "thumbnail" {
                let core_id = Arc::as_ptr(&core) as usize;
                if !thumbnail_candidate(&selected)
                    || !pending_thumbnails
                        .borrow_mut()
                        .insert((core_id, message, selected.id))
                {
                    return;
                }
                if thumbnail_job_sender
                    .try_send((message, selected.clone(), core))
                    .is_err()
                {
                    pending_thumbnails
                        .borrow_mut()
                        .remove(&(core_id, message, selected.id));
                }
                return;
            }
            // As the list names it. Only this thread has the words for a message
            // without a name.
            let name = file_name(&selected).into_owned();
            if action == "download-all" {
                core.ask_for_credentials_again();
                let files = listed(&files, ui.get_body_drawn()).cloned().collect();
                save_all(&reader, core, message, files, &downloads);
                return;
            }
            #[cfg(desktop)]
            if action == "open" {
                core.ask_for_credentials_again();
                open(&reader, core, selected, name, &downloads);
                return;
            }
            if action == "download" || action == "download-current" {
                core.ask_for_credentials_again();
                if downloads.failure_alone.take() == Some(ui.get_revision()) {
                    close(&ui, &generation, &session);
                }
                download(&reader, core, selected, name, &downloads);
                return;
            }
            if ui.get_busy() {
                return;
            }
            let page = value.parse::<u32>().unwrap_or(0);
            if action == "page" && page >= ui.get_pages().max(0) as u32 {
                return;
            }
            if !matches!(action.as_str(), "preview" | "page") {
                return;
            }
            let revision = generation.fetch_add(1, Ordering::SeqCst) + 1;
            let data = session.borrow().document.clone();
            hold(&core, message, &selected);
            if action != "page" {
                core.ask_for_credentials_again();
                name_file(&ui, &name);
                session.borrow_mut().document = None;
            }
            ui.set_open(true);
            ui.set_busy(true);
            ui.set_status("".into());
            let window = host.clone();
            let sender = sender.clone();
            let task = handle.spawn(async move {
                let result: Result<Option<Preview>, String> = async {
                    if action == "page" {
                        let data = data.ok_or("PDF preview has been closed")?;
                        return crate::pdf_preview::render(data.clone(), page, 200)
                            .await
                            .map(|page| Some(Preview::Pdf(data, page)));
                    }
                    // A winmail.dat opens as the files inside it, and an
                    // Outlook message file as the message it holds, which
                    // then list in its place (#257). One holding none is a
                    // file.
                    if selected.holds_files
                        && core
                            .files_inside(selected.id)
                            .await
                            .map_err(|e| e.to_string())?
                            .iter()
                            .any(|file| file.id != selected.id)
                    {
                        return Ok(None);
                    }
                    if selected.size.is_some_and(|size| size > 16 * 1024 * 1024) {
                        return Err(
                            "This attachment is too large to preview. Download it to view locally."
                                .into(),
                        );
                    }
                    let _held = core.hold_attachment(selected.id);
                    let path = core
                        .get_attachment(selected.id)
                        .await
                        .map_err(|e| e.to_string())?;
                    let file = tokio::fs::File::open(path)
                        .await
                        .map_err(|e| e.to_string())?;
                    let bytes = read_preview_bytes(file, 16 * 1024 * 1024 + 1).await?;
                    if bytes.len() > 16 * 1024 * 1024 {
                        return Err(
                            "This attachment is too large to preview. Download it to view locally."
                                .into(),
                        );
                    }
                    preview(
                        bytes,
                        selected.mime_type.as_deref().unwrap_or(""),
                        selected.filename.as_deref().unwrap_or(""),
                    )
                    .await
                    .map(Some)
                }
                .await;
                if sender.send((revision, message, core, result)).await.is_ok() {
                    window.in_event_loop(|reader| {
                        reader.global::<MailAttachments>().invoke_deliver()
                    });
                }
            });
            session.borrow_mut().task = Some(task.abort_handle());
        });
}

#[cfg(all(test, desktop))]
mod download_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn preview_reads_bound_capacity_and_keep_the_over_limit_sentinel() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("attachment.bin");
        let source = (0..200_000)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        tokio::fs::write(&path, &source).await.unwrap();
        for limit in [0, 1, 8191, 8192, 8193, 65_537, 200_001] {
            let bytes = read_preview_bytes(tokio::fs::File::open(&path).await.unwrap(), limit)
                .await
                .unwrap();
            assert_eq!(bytes, source[..source.len().min(limit)]);
            assert!(bytes.capacity() <= limit);
        }
    }
    #[test]
    fn thumbnail_plan_keeps_visible_order_and_four_item_limit() {
        use flectar_mail_core::models::AttachmentMeta;
        let files = (0..10)
            .map(|id| AttachmentMeta {
                id,
                filename: (id != 0).then(|| "photo.png".into()),
                mime_type: Some("image/png".into()),
                size: Some(42),
                is_inline: id == 0,
                // The body shows the first.
                in_body: id == 0,
                holds_files: false,
                inside_message: false,
            })
            .collect::<Vec<_>>();
        let mut rows = attachment_rows(&files, true);
        rows[0].has_thumbnail = true;
        let ids = thumbnail_ids(&files, &rows, true);
        assert_eq!(
            ids.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            ["2", "3", "4", "5"]
        );
        assert_eq!(ids[0].as_ptr(), rows[1].id.as_ptr());
    }

    #[test]
    fn list_chips_keep_the_extension_of_a_cut_name() {
        assert_eq!(
            split_extension("Joel-Solano-CV.pdf"),
            ("Joel-Solano-CV", ".pdf")
        );
        assert_eq!(split_extension("archive.tar.gz"), ("archive.tar", ".gz"));
        assert_eq!(split_extension("photo.jpeg"), ("photo", ".jpeg"));
        assert_eq!(split_extension(".bashrc"), (".bashrc", ""));
        assert_eq!(split_extension("README"), ("README", ""));
        assert_eq!(
            split_extension("version 1.2 final"),
            ("version 1.2 final", "")
        );
        let chip = list_attachment(&flectar_mail_core::models::AttachmentMeta {
            id: 7,
            filename: Some("portfolio.zip".into()),
            mime_type: Some("application/zip".into()),
            size: Some(9000),
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        });
        assert_eq!(chip.id, "7");
        assert_eq!(chip.stem, "portfolio");
        assert_eq!(chip.extension, ".zip");
        assert_eq!(chip.kind, "archive");
        assert!(!chip.previewable);
    }

    #[test]
    fn attachment_rows_preserve_large_ids_and_offer_safe_previews() {
        use flectar_mail_core::models::AttachmentMeta;
        let files = vec![
            AttachmentMeta {
                id: i64::MAX,
                filename: Some("Report.PDF".into()),
                mime_type: None,
                size: Some(1024),
                is_inline: false,
                in_body: false,
                holds_files: false,
                inside_message: false,
            },
            AttachmentMeta {
                id: 2,
                filename: Some("photo.png".into()),
                mime_type: Some("image/png".into()),
                size: Some(42),
                is_inline: false,
                in_body: false,
                holds_files: false,
                inside_message: false,
            },
            AttachmentMeta {
                id: 3,
                filename: None,
                mime_type: Some("image/png".into()),
                size: Some(42),
                is_inline: true,
                in_body: true,
                holds_files: false,
                inside_message: false,
            },
            AttachmentMeta {
                id: 4,
                filename: Some("archive.zip".into()),
                mime_type: Some("application/zip".into()),
                size: Some(42),
                is_inline: false,
                in_body: false,
                holds_files: false,
                inside_message: false,
            },
        ];
        let rows = attachment_rows(&files, true);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id.as_str(), i64::MAX.to_string());
        assert!(rows[0].previewable && rows[1].previewable);
        assert!(!rows[2].previewable);
        assert_eq!(rows[0].kind, "pdf");
        assert_eq!(rows[1].kind, "image");
        assert_eq!(rows[2].kind, "archive");
        assert!(!thumbnail_candidate(&files[0]));
        assert!(thumbnail_candidate(&files[1]));
        assert!(!rows[1].has_thumbnail);
    }

    /// Some mail systems send every file as application/octet-stream (#1860).
    #[test]
    fn a_photo_without_its_type_is_offered_as_a_photo() {
        use flectar_mail_core::models::AttachmentMeta;
        let file = |filename: &str, mime_type: Option<&str>| AttachmentMeta {
            id: 1,
            filename: Some(filename.into()),
            mime_type: mime_type.map(str::to_owned),
            size: Some(42),
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        };
        let generic = Some("application/octet-stream");
        for (file, previews, thumbnail) in [
            (file("photo.jpg", generic), true, true),
            (file("photo.jpg", Some("application/x-jpg")), true, true),
            (file("PHOTO.PNG", None), true, true),
            (file("notes.txt", generic), true, false),
            (file("report.pdf", generic), true, false),
            (file("site.zip", generic), false, false),
            (file("photo.jpg", Some("application/zip")), false, false),
            (file("drawing.svg", Some("image/svg+xml")), false, false),
        ] {
            let shown = (&file.filename, &file.mime_type);
            assert_eq!(list_attachment(&file).previewable, previews, "{shown:?}");
            assert_eq!(thumbnail_candidate(&file), thumbnail, "{shown:?}");
            let rows = attachment_rows(std::slice::from_ref(&file), true);
            assert_eq!(rows[0].previewable, previews, "{shown:?}");
        }
    }

    /// A message forwarded inside another shows in the body and is a file
    /// too, named by its subject or else as the UI language says (#455).
    #[test]
    fn issue_455_a_forwarded_message_is_listed_as_a_file() {
        use flectar_mail_core::models::AttachmentMeta;
        let message = |id, filename: Option<&str>| AttachmentMeta {
            id,
            filename: filename.map(str::to_owned),
            mime_type: Some("message/rfc822".into()),
            size: Some(300),
            is_inline: true,
            in_body: false,
            holds_files: false,
            inside_message: false,
        };
        set_unnamed_message("Mensaje reenviado");
        let rows = attachment_rows(
            &[message(1, Some("Original message.eml")), message(2, None)],
            true,
        );
        set_unnamed_message("Forwarded message");
        let rows: Vec<_> = rows
            .iter()
            .map(|row| (row.name.as_str(), row.kind.as_str(), row.previewable))
            .collect();
        assert_eq!(
            rows,
            [
                ("Original message.eml", "message", false),
                ("Mensaje reenviado.eml", "message", false),
            ]
        );
    }

    /// A signature's logo shows in the body and isn't listed, whatever its
    /// disposition says, while every file the body doesn't show is, named or
    /// not. Views that show the body as text list them all.
    #[test]
    fn files_the_body_shows_are_listed_only_in_text_views() {
        use flectar_mail_core::models::AttachmentMeta;
        let file =
            |id, filename: Option<&str>, mime_type: &str, is_inline, in_body| AttachmentMeta {
                id,
                filename: filename.map(str::to_owned),
                mime_type: Some(mime_type.into()),
                size: Some(42),
                is_inline,
                in_body,
                holds_files: false,
                inside_message: false,
            };
        let files = [
            file(1, Some("image001.png"), "image/png", true, true),
            file(2, Some("banner.jpg"), "image/jpeg", false, true),
            file(3, Some("chart.png"), "image/png", true, false),
            file(4, None, "image/gif", true, false),
            file(5, Some("report.pdf"), "application/pdf", false, false),
        ];
        let listed = |body_drawn| {
            attachment_rows(&files, body_drawn)
                .iter()
                .map(|row| (row.name.to_string(), row.detail.to_string()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            listed(true),
            [
                ("chart.png".to_owned(), "image/png".to_owned()),
                ("attachment".to_owned(), "image/gif".to_owned()),
                ("report.pdf".to_owned(), "application/pdf".to_owned()),
            ]
        );
        assert_eq!(listed(false).len(), files.len());
        assert_eq!(listed(false)[0].0, "image001.png");
    }
}
