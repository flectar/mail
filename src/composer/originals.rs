//! The files of the message a forward carries, and messages forwarded as attachments. They
//! go in as they're fetched, and the message isn't sent before they are here or taken out. A
//! draft saved until then remembers which it lacks and gets them when it opens again.

use super::*;
use crate::email_document::take_pictures;
use flectar_mail_core::mime::referenced_cids;
use flectar_mail_core::missing_files::FetchedFile;
use flectar_mail_core::models::MissingFile;

/// A file of the forwarded message that isn't here yet.
pub(super) struct Original {
    file: MissingFile,
    /// Why it couldn't be fetched, once that was tried.
    error: Option<String>,
}

/// The files `attachments` of message `message_id`, as a forward of it starts out without them.
pub(super) fn files_of(
    message_id: i64,
    attachments: impl IntoIterator<Item = AttachmentMeta>,
) -> Vec<MissingFile> {
    attachments
        .into_iter()
        .map(|attachment| MissingFile {
            message_id,
            header_id: None,
            attachment_id: Some(attachment.id),
            filename: attachment.filename,
            size: attachment.size,
        })
        .collect()
}

/// Those of `pictures`, which the original's `html` shows, that neither `document`, a copy of
/// it to edit, nor the `quote` below that could take: of a type or size the composer can't
/// show, or in HTML that it couldn't read. The local copy of a sent message holds its pictures
/// in its HTML, and their files may not be here to compare. There, their number tells.
pub(super) async fn pictures_left_out(
    core: &CoreMailSource,
    pictures: &[AttachmentMeta],
    html: &str,
    document: &RichComposeDocument,
    quote: Option<&ComposeQuote>,
) -> Vec<AttachmentMeta> {
    if pictures.is_empty() {
        return Vec::new();
    }
    // A layout block and the quote hold theirs in their HTML.
    let kept_html = || {
        let blocks = document.layouts().map(|block| &*block.html);
        blocks.chain(quote.map(|quote| quote.html.as_str()))
    };
    let drawn_in = |html: &str| take_pictures(html).1.addresses().count();
    let shown = document.images().count() + kept_html().map(drawn_in).sum::<usize>();
    if referenced_cids(html).is_empty() && shown == drawn_in(html) {
        return Vec::new();
    }
    let held = document
        .images()
        .map(|image| Arc::clone(&image.data))
        .chain(kept_html().flat_map(crate::compose_paste::picture_files))
        .collect();
    core.file_core()
        .pictures_left_out(pictures.to_vec(), held)
        .await
}

impl ComposeSession {
    /// The files the message still lacks.
    pub(super) fn missing_files(&self) -> Vec<MissingFile> {
        self.originals
            .borrow()
            .iter()
            .map(|original| original.file.clone())
            .collect()
    }

    /// The files that couldn't be fetched, with why.
    pub(super) fn failed_originals(&self) -> Vec<(String, String)> {
        self.originals
            .borrow()
            .iter()
            .filter_map(|original| Some((original.file.name(), original.error.clone()?)))
            .collect()
    }

    /// Sends without the file at `index` among those that couldn't be fetched.
    pub(super) fn drop_failed_original(&self, index: usize) {
        let mut originals = self.originals.borrow_mut();
        let at = originals
            .iter()
            .enumerate()
            .filter(|(_, original)| original.error.is_some())
            .nth(index)
            .map(|(at, _)| at);
        if let Some(at) = at {
            originals.remove(at);
        }
    }

    /// Tries again to get the files that couldn't be fetched.
    pub(super) fn retry_originals(self: &Rc<Self>) {
        let Some(core) = self.composers().and_then(|composers| composers.core()) else {
            return;
        };
        let files = self
            .originals
            .borrow()
            .iter()
            .filter(|original| original.error.is_some())
            .map(|original| original.file.clone())
            .collect();
        self.fetch_originals(&core, files, true);
    }

    /// Attaches a forwarded or edited message's files once they are here, the way the
    /// attachment picker adds files, unless the message was sent, discarded or replaced
    /// meanwhile.
    pub(super) fn attach_originals(
        self: &Rc<Self>,
        core: &CoreMailSource,
        files: Vec<MissingFile>,
    ) {
        let Some(host) = self.host().filter(|_| !files.is_empty()) else {
            return;
        };
        host.ui().set_notice(
            if files.iter().all(|file| file.attachment_id.is_none()) {
                UiMessage::detail("Attaching {} messages…", files.len())
            } else {
                UiMessage::plain("Attaching the original's files…")
            },
            false,
        );
        self.originals
            .borrow_mut()
            .extend(files.iter().map(|file| Original {
                file: file.clone(),
                error: None,
            }));
        self.fetch_originals(core, files, false);
    }

    fn fetch_originals(
        self: &Rc<Self>,
        core: &CoreMailSource,
        files: Vec<MissingFile>,
        again: bool,
    ) {
        let Some(composers) = self.composers().filter(|_| !files.is_empty()) else {
            return;
        };
        self.count_attaching(true);
        core.file_core().ask_for_credentials_again();
        let core = core.clone();
        let request: documents::DocumentFuture<_> =
            Box::pin(async move { Ok(core.fetch_missing_files(files).await) });
        let weak = Rc::downgrade(self);
        let started_in = self.generation.get();
        // Files that reach no message are removed as they're dropped.
        documents::run_request(&composers.runtime, request, move |fetched| {
            let Some(session) = weak.upgrade() else {
                return;
            };
            if session.generation.get() != started_in {
                return;
            }
            session.count_attaching(false);
            session.originals_fetched(fetched.unwrap_or_default(), again);
        });
    }

    /// Puts the files that came into the message, and shows those that couldn't.
    pub(super) fn originals_fetched(
        self: &Rc<Self>,
        fetched: Vec<(MissingFile, Result<Vec<FetchedFile>, String>)>,
        again: bool,
    ) {
        let Some(host) = self.host() else {
            return;
        };
        let mut failure = None;
        let mut parts = Vec::new();
        let mut messages = Vec::new();
        let mut arrived = Vec::new();
        for (file, result) in fetched {
            let mut originals = self.originals.borrow_mut();
            let Some(at) = originals.iter().position(|original| original.file == file) else {
                // Taken out while it was on its way.
                continue;
            };
            match result {
                Ok(files) => {
                    originals.remove(at);
                    arrived.push(file);
                    for file in files {
                        match file.temporary {
                            Some(path) => messages.push(NewAttachment {
                                path: file.path.clone(),
                                filename: Some(file.filename),
                                // The file goes with the attachment.
                                import: Some(documents::ImportedDocument::temporary(
                                    file.path,
                                    move |_| {
                                        let _ = path.close();
                                    },
                                )),
                            }),
                            None => parts.push(file),
                        }
                    }
                }
                Err(error) => {
                    originals[at].error = Some(error.clone());
                    failure.get_or_insert_with(|| match file.attachment_id {
                        Some(_) => UiMessage::detail(
                            "Could not attach the original's files: {}",
                            format!("{}: {error}", file.name()),
                        ),
                        None => {
                            UiMessage::detail("Could not attach a forwarded message: {}", error)
                        }
                    });
                }
            }
        }
        let ui = host.ui();
        let before = self.files.borrow().len();
        // What Send said about them stays until they are here.
        if !again || self.failed_originals().is_empty() {
            ui.set_notice(UiMessage::EMPTY, false);
        }
        self.attach(messages);
        let too_large = self.add_parts(parts);
        apply_compose_files(&ui, &self.files.borrow());
        if let Some(opened) = self.opened_draft.borrow_mut().as_mut() {
            opened.files.extend(
                self.files.borrow()[before..]
                    .iter()
                    .map(|file| (file.filename.clone(), file.size)),
            );
        }
        // A draft that gets its files now is another one than it was saved as.
        if ui.get_mode() == "edit_as_new" {
            let added = self.files.borrow()[before..]
                .iter()
                .map(|file| (file.path.clone(), file.size))
                .collect();
            self.opened_with_files(&arrived, added);
        }
        if let Some(failure) = failure.filter(|_| !again) {
            ui.set_notice(failure, true);
        } else if too_large {
            ui.set_notice(
                UiMessage::plain(
                    "Some of the original's files are over the 25 MB limit for attachments.",
                ),
                true,
            );
        }
        self.refresh_links();
        self.refresh_photos();
    }

    /// Adds the original's own files, and says whether some are too large for the message.
    fn add_parts(&self, parts: Vec<FetchedFile>) -> bool {
        let mut files = self.files.borrow_mut();
        let mut total_size = files
            .iter()
            .map(|file| file.size)
            .sum::<u64>()
            .saturating_add(self.photos.image_bytes(&self.document.borrow()));
        let mut too_large = false;
        for part in parts {
            if total_size.saturating_add(part.size) > MAX_COMPOSE_ATTACHMENT_BYTES {
                too_large = true;
                continue;
            }
            total_size += part.size;
            files.push(ComposeFile {
                shrinkable: crate::photo_shrink::can_shrink_file(&part.path),
                path: part.path,
                filename: part.filename,
                size: part.size,
                _import: None,
                original: None,
            });
        }
        too_large
    }
}
