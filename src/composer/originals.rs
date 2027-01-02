//! The files of the message a forward carries, and messages forwarded as attachments. They
//! go in as they're fetched, and the message isn't sent before they are here or taken out. A
//! draft saved until then remembers which it lacks and gets them when it opens again. Those
//! that couldn't be had are asked for again when the user says so, and once whenever the
//! device's network comes back.

use super::*;
use crate::email_document::take_pictures;
use flectar_mail_core::mime::referenced_cids;
use flectar_mail_core::missing_files::{FetchedFile, WhyMissing};
use flectar_mail_core::models::MissingFile;

/// A file of the forwarded message that isn't here yet.
pub(super) struct Original {
    file: MissingFile,
    /// Why it couldn't be fetched, once that was tried.
    why: Option<WhyMissing>,
    /// It couldn't, and is on its way once more.
    again: bool,
}

#[cfg(test)]
impl Original {
    pub(super) fn is_asked_again(&self) -> bool {
        self.again
    }
}

/// Whether asking again may bring a file, without anything else done first.
fn may_come(why: WhyMissing) -> bool {
    matches!(why, WhyMissing::Unreachable | WhyMissing::Failed)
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
            text_beside: None,
        })
        .collect()
}

/// The reason as the composer's texts tell it.
pub(super) fn why_word(why: WhyMissing) -> &'static str {
    match why {
        WhyMissing::SignIn => "sign-in",
        WhyMissing::Unreachable => "unreachable",
        WhyMissing::Failed => "failed",
        WhyMissing::Gone => "gone",
    }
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

impl Composers {
    /// The device's network came back.
    pub(crate) fn network_back(&self) {
        let sessions = self.sessions.borrow().clone();
        for session in sessions {
            session.network_back();
        }
    }
}

impl ComposeSession {
    /// The files the message still lacks, and the original's text if it does.
    pub(super) fn missing_files(&self) -> Vec<MissingFile> {
        self.originals
            .borrow()
            .iter()
            .map(|original| original.file.clone())
            .chain(self.missing_text())
            .collect()
    }

    /// Whether asking again may bring a file that couldn't be fetched.
    pub(super) fn files_may_come(&self) -> bool {
        let gone = |original: &Original| original.why.is_none_or(|why| why == WhyMissing::Gone);
        !self.originals.borrow().iter().all(gone)
    }

    /// Takes out the file `name` of the original that isn't here yet. False when there is none.
    pub(super) fn drop_original(&self, name: &str) -> bool {
        let mut originals = self.originals.borrow_mut();
        let named = |original: &Original| original.file.filename.as_deref() == Some(name);
        let at = originals.iter().position(named);
        at.map(|at| originals.remove(at)).is_some()
    }

    /// The files that couldn't be fetched, with why.
    pub(super) fn failed_originals(&self) -> Vec<(String, WhyMissing)> {
        self.originals
            .borrow()
            .iter()
            .filter_map(|original| Some((original.file.name(), original.why?)))
            .collect()
    }

    /// Sends without the file at `index` among those that couldn't be fetched.
    pub(super) fn drop_failed_original(&self, index: usize) {
        let mut originals = self.originals.borrow_mut();
        let at = originals
            .iter()
            .enumerate()
            .filter(|(_, original)| original.why.is_some())
            .nth(index)
            .map(|(at, _)| at);
        if let Some(at) = at {
            originals.remove(at);
        }
    }

    /// What the composer says of the files that couldn't be fetched, in one line for all: of
    /// those the user can do most about, as each file says its own.
    pub(super) fn missing_summary(&self) -> ComposeMissing {
        if let Some(text) = self.missing_text_summary() {
            return text;
        }
        let originals = self.originals.borrow();
        let failed = || originals.iter().filter_map(|original| original.why);
        let first = [
            WhyMissing::SignIn,
            WhyMissing::Unreachable,
            WhyMissing::Failed,
            WhyMissing::Gone,
        ]
        .into_iter()
        .find(|why| failed().any(|other| other == *why));
        let Some(first) = first else {
            return ComposeMissing::default();
        };
        ComposeMissing {
            why: why_word(first).into(),
            count: i32::try_from(failed().filter(|why| *why == first).count()).unwrap_or(i32::MAX),
            retry: failed().any(|why| why != WhyMissing::Gone),
            trying: originals.iter().any(|original| original.again),
            original: false,
        }
    }

    /// Tries again to get the files that couldn't be fetched, unless they're gone. Sending asks
    /// again about those that still don't come.
    pub(super) fn retry_originals(self: &Rc<Self>) {
        self.sent_without.borrow_mut().clear();
        if let Some(core) = self.composers().and_then(|composers| composers.core()) {
            core.file_core().ask_for_credentials_again();
        }
        self.fetch_again(|why| why != WhyMissing::Gone);
    }

    /// The network came back: asks once more for the files that didn't come. One on its way
    /// now may fail for having left before, and is asked for again then. A keyring the user
    /// left locked stays so, as nobody asked for anything. While sending asks something,
    /// or when, the files wait: the answer would find them on their way and send nothing.
    pub(super) fn network_back(self: &Rc<Self>) {
        if self.asks_to_send() {
            self.network_came_back.set(true);
            return;
        }
        let on_the_way = self
            .originals
            .borrow()
            .iter()
            .any(|original| original.why.is_none() || original.again)
            || self.text_is_coming();
        self.network_came_back.set(on_the_way);
        self.fetch_again(may_come);
    }

    /// What sending asked was answered or left: asks for the files if the network came back
    /// meanwhile, unless the message is out or something else is asked.
    pub(super) fn heed_network_back(self: &Rc<Self>) {
        let waits =
            self.asks_to_send() || self.send_action.get().is_some() || self.attaching.get() > 0;
        if !waits && self.network_came_back.take() {
            self.fetch_again(may_come);
        }
    }

    /// What was on its way as the network came back has failed: asks for it once more.
    pub(super) fn network_heard(self: &Rc<Self>) {
        if !self.asks_to_send() && self.network_came_back.take() {
            self.fetch_again(may_come);
        }
    }

    fn fetch_again(self: &Rc<Self>, wanted: impl Fn(WhyMissing) -> bool) {
        let Some(core) = self.composers().and_then(|composers| composers.core()) else {
            return;
        };
        self.fetch_text_again(&core, &wanted);
        let files: Vec<_> = self
            .originals
            .borrow_mut()
            .iter_mut()
            .filter(|original| !original.again && original.why.is_some_and(&wanted))
            .map(|original| {
                original.again = true;
                original.file.clone()
            })
            .collect();
        if files.is_empty() {
            return;
        }
        self.refresh_links();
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
                why: None,
                again: false,
            }));
        core.file_core().ask_for_credentials_again();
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
        if let Some(host) = self.host() {
            host.ui().set_files_added(0);
        }
        self.count_attaching(true);
        let core = core.clone();
        let asked = files.clone();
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
            let fetched = fetched.unwrap_or_else(|_| {
                let failed = |file| (file, Err(WhyMissing::Failed));
                asked.into_iter().map(failed).collect()
            });
            session.originals_fetched(fetched, again);
            if session.network_came_back.take() {
                session.fetch_again(may_come);
            }
            session.go_on_sending();
        });
    }

    /// Puts the files that came into the message, and shows those that couldn't.
    pub(super) fn originals_fetched(
        self: &Rc<Self>,
        fetched: Vec<(MissingFile, Result<Vec<FetchedFile>, WhyMissing>)>,
        again: bool,
    ) {
        let Some(host) = self.host() else {
            return;
        };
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
                Err(why) => {
                    originals[at].why = Some(why);
                    originals[at].again = false;
                }
            }
        }
        let ui = host.ui();
        let before = self.files.borrow().len();
        // That they're being attached is over. Another notice stays.
        if !again {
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
        let added = self.files.borrow().len() - before;
        ui.set_files_added(i32::try_from(added).unwrap_or(i32::MAX));
        if too_large {
            ui.set_notice(
                UiMessage::plain(
                    "Some of the original's files are over the 25 MB limit for attachments.",
                ),
                true,
            );
        }
        // A send that waited for them goes on only when none was left out.
        if ui.get_notice_is_error()
            && let Some(asked) = self.waiting_send.take()
        {
            self.original_limit.stop();
            ui.set_sending(false);
            self.held_time.set(asked.send_at);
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
                _held: part.held.map(Rc::new),
                original: None,
            });
        }
        too_large
    }
}
