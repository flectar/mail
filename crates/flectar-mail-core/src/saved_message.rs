//! A message saved in a file, read to be shown and never stored.
//!
//! Nothing in such a file is proof of anything. The fields a mail server
//! adds, such as Authentication-Results, count only in mail that came from
//! that server (RFC 8601 section 7.1), and anyone can write them into a file.
//! So [`SavedMessage`] says the sender isn't confirmed, whatever the file
//! has, and offers nothing that acts on the sender's word: no unsubscribing
//! in one click, no read receipt and no answer to an invitation.

use crate::error::{CoreError, Result};
use crate::mail_import::scan;
use crate::mime::{self, CidImage, WrittenBody};
use crate::models::{Address, AttachmentMeta, MessageDetail, SenderVerification, TextRepair};
use crate::{Core, InlineImageLimits, MAX_CACHED_MESSAGE_BYTES, file_io};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

/// The largest file read, the most a message of an account takes too.
pub const MAX_BYTES: usize = MAX_CACHED_MESSAGE_BYTES;

/// How much of a file is read before looking whether anybody still waits.
const READ_AT_ONCE: u64 = 1024 * 1024;

/// Why a file doesn't show as a message.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Empty,
    /// It's larger than [`MAX_BYTES`].
    TooLarge,
    NotAMessage,
    /// What the system says.
    Unreadable(String),
}

/// Why a message's own text doesn't show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sealed {
    /// It's encrypted with OpenPGP.
    OpenPgp,
    /// It's encrypted with S/MIME.
    Smime,
    /// It's inside of what S/MIME signed (RFC 8551 section 3.5.2).
    SmimeSigned,
}

/// A message read from a file.
#[derive(Debug)]
pub struct SavedMessage {
    /// The message as it was saved, or the Internet message an Outlook
    /// message file stands for.
    pub raw: Vec<u8>,
    /// What the reader shows. Its number and those of its files are below
    /// zero, and no other message or file has them while the app runs. Its
    /// date is 0 when the file has none.
    pub detail: MessageDetail,
    /// Its Message-ID, which a reply names.
    pub message_id: Option<String>,
    /// Set when its text can't show as it is.
    pub sealed: Option<Sealed>,
    /// The body as it was written, when it shows messages it carries below
    /// its text.
    written: Option<WrittenBody>,
    /// The HTML before its images were drawn in.
    plain_html: Option<String>,
    /// Where each file of `detail` is in `raw`, and its Content-ID.
    parts: Vec<Part>,
}

#[derive(Debug)]
struct Part {
    id: i64,
    part_id: String,
    content_id: Option<String>,
    /// Its copy on disk, once something needed one.
    on_disk: tokio::sync::OnceCell<tempfile::TempPath>,
}

/// The next number for a message or one of its files. They start far from the
/// numbers the files of drafts have, and fit in the 32 bits the interface
/// keeps them in. Each run starts somewhere else, as a draft may name a file
/// of an earlier one.
fn next_number() -> i64 {
    static NEXT: LazyLock<AtomicI32> =
        LazyLock::new(|| AtomicI32::new(i32::MIN + rand::random_range(1..=1 << 30)));
    i64::from(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The messages opened from files that a window shows, by their numbers.
#[derive(Default)]
pub(crate) struct OpenFiles(Mutex<HashMap<i64, Arc<SavedMessage>>>);

impl OpenFiles {
    fn lock(&self) -> MutexGuard<'_, HashMap<i64, Arc<SavedMessage>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A message opened from a file, which the core answers for like a stored one
/// until this is dropped.
#[must_use = "the message is open only while its hold lives"]
pub struct SavedHold {
    files: Arc<OpenFiles>,
    message: Arc<SavedMessage>,
}

impl SavedHold {
    pub fn message(&self) -> &SavedMessage {
        &self.message
    }
}

impl Drop for SavedHold {
    fn drop(&mut self) {
        self.files.lock().remove(&self.message.detail.id);
    }
}

impl Core {
    /// Answer for `message` as for a stored one while the hold lives: its
    /// original and its files come from memory.
    pub fn hold_saved_message(&self, message: SavedMessage) -> SavedHold {
        let message = Arc::new(message);
        self.open_files
            .lock()
            .insert(message.detail.id, Arc::clone(&message));
        SavedHold {
            files: Arc::clone(&self.open_files),
            message,
        }
    }

    /// The message opened from a file that has number `id`.
    pub fn saved_message(&self, id: i64) -> Option<Arc<SavedMessage>> {
        self.open_files.lock().get(&id).cloned()
    }

    /// The message opened from a file that has the file numbered `id`.
    pub(crate) fn saved_message_with(&self, id: i64) -> Option<Arc<SavedMessage>> {
        let files = self.open_files.lock();
        let mut messages = files.values();
        messages
            .find(|message| message.parts.iter().any(|part| part.id == id))
            .cloned()
    }

    /// Write `bytes` to a file of their own in this app's temporary directory,
    /// which goes when its path is dropped.
    pub(crate) async fn temporary_file(
        &self,
        prefix: &str,
        suffix: &str,
        bytes: &[u8],
    ) -> Result<tempfile::TempPath> {
        let directory = self.paths.temp_dir();
        tokio::fs::create_dir_all(&directory).await?;
        let path = tempfile::Builder::new()
            .prefix(prefix)
            .suffix(suffix)
            .tempfile_in(&directory)?
            .into_temp_path();
        tokio::fs::write(&path, bytes).await?;
        file_io::restrict_permissions(&directory, &[&*path])?;
        Ok(path)
    }

    /// The file numbered `id` of `message`, on disk while the message is
    /// open.
    pub(crate) async fn saved_file(&self, message: &Arc<SavedMessage>, id: i64) -> Result<String> {
        let part = message.part(id)?;
        let path = part
            .on_disk
            .get_or_try_init(async || {
                let bytes = message.read_file(id).await?;
                self.temporary_file("saved-", "", &bytes).await
            })
            .await?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// All of `message` on disk, to forward as a file.
    pub(crate) async fn saved_original(
        &self,
        message: &SavedMessage,
    ) -> Result<tempfile::TempPath> {
        let raw = mime::without_bcc(&message.raw);
        self.temporary_file("forward-", ".eml", &raw).await
    }

    /// The file numbered `id` of `message`, on disk for as long as whoever
    /// asked needs it.
    pub(crate) async fn saved_file_copy(
        &self,
        message: &Arc<SavedMessage>,
        id: i64,
    ) -> Result<tempfile::TempPath> {
        let bytes = message.read_file(id).await?;
        self.temporary_file("saved-", "", &bytes).await
    }
}

impl SavedMessage {
    /// Read the message in the file at `path`. It takes as long as the disk
    /// and the message need, so not on a thread others wait for. Gives `None`
    /// once `wanted` says that nobody waits for it any more.
    pub fn open(
        path: &Path,
        wanted: impl Fn() -> bool,
    ) -> std::result::Result<Option<Self>, Refused> {
        use std::io::Read;

        let unreadable = |error: std::io::Error| Refused::Unreadable(error.to_string());
        // Opening a pipe waits for someone to write to it.
        if !std::fs::metadata(path).map_err(unreadable)?.is_file() {
            return Err(Refused::NotAMessage);
        }
        let file = std::fs::File::open(path).map_err(unreadable)?;
        let size = file.metadata().map_err(unreadable)?.len();
        if size > MAX_BYTES as u64 {
            return Err(Refused::TooLarge);
        }
        let mut raw = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
        // The file may have grown since.
        let mut file = file.take(MAX_BYTES as u64 + 1);
        loop {
            if !wanted() {
                return Ok(None);
            }
            let piece = file.by_ref().take(READ_AT_ONCE).read_to_end(&mut raw);
            if piece.map_err(unreadable)? == 0 {
                break;
            }
        }
        Self::read(raw).map(Some)
    }

    /// Read a message from what a file holds: an Internet message (RFC 5322)
    /// or an Outlook message file.
    pub fn read(raw: Vec<u8>) -> std::result::Result<Self, Refused> {
        if raw.len() > MAX_BYTES {
            return Err(Refused::TooLarge);
        }
        if raw.iter().all(u8::is_ascii_whitespace) {
            return Err(Refused::Empty);
        }
        let raw = if mime::msg::is_compound_file(&raw) {
            mime::msg::to_eml(&raw).ok_or(Refused::NotAMessage)?
        } else {
            message_in(raw)
        };
        let parsed = mime::parse_message(&raw).map_err(|_| Refused::NotAMessage)?;
        let headers = parsed.headers;
        // Any text parses, but only a message says who wrote it or when.
        if headers.from.is_none() && headers.date_ms.is_none() {
            return Err(Refused::NotAMessage);
        }

        let mut parts = Vec::with_capacity(parsed.attachments.len());
        let mut attachments = Vec::with_capacity(parsed.attachments.len());
        for file in parsed.attachments {
            let id = next_number();
            attachments.push(AttachmentMeta {
                id,
                filename: file.filename,
                mime_type: file.mime_type,
                size: Some(file.size),
                is_inline: file.is_inline,
                in_body: false,
                holds_files: false,
                inside_message: file.inside_message,
            });
            parts.push(Part {
                id,
                part_id: file.part_id,
                content_id: file.content_id,
                on_disk: tokio::sync::OnceCell::new(),
            });
        }
        let id = next_number();
        let mut message = Self {
            raw,
            detail: MessageDetail {
                id,
                thread_id: id,
                // No account has it.
                account_id: 0,
                from: headers.from.unwrap_or_else(|| Address {
                    name: None,
                    email: String::new(),
                }),
                to: headers.to,
                cc: headers.cc,
                reply_to: headers.reply_to,
                subject: headers.subject,
                date: headers.date_ms.or(headers.received_ms).unwrap_or(0),
                is_read: true,
                is_starred: false,
                is_draft: false,
                is_outgoing: false,
                snippet: parsed.snippet,
                body_state: "cached".to_owned(),
                body_failure: None,
                text_body: parsed.text,
                html_body: None,
                automation_note: None,
                attachments,
                list_unsubscribe: None,
                list_unsubscribe_post: None,
                list_post: headers.list_post,
                via: headers.via,
                sender_verification: SenderVerification::None,
                sender_doubt: None,
                send_state: None,
                send_error: None,
                in_spam: false,
                in_drafts: false,
                in_shared_mailbox: false,
                sender_blocked: false,
                receipt_request: None,
                returned_receipts: Vec::new(),
                shows_messages_inside: parsed.written.is_some(),
                text_repair: TextRepair::None,
            },
            message_id: headers.message_id,
            sealed: None,
            written: parsed.written,
            plain_html: parsed.html,
            parts,
        };
        if let Some(html) = message.plain_html.clone() {
            let (html, shown) = message.with_images(html, InlineImageLimits::READER);
            message.detail.html_body = Some(html);
            for file in &mut message.detail.attachments {
                file.in_body = shown.contains(&file.id);
            }
        }
        message.sealed = match mime::smime_type(&message.raw).as_deref() {
            Some("signed-data") => Some(Sealed::SmimeSigned),
            Some("certs-only" | "compressed-data") => None,
            Some(_) => Some(Sealed::Smime),
            None => message.has_openpgp().then_some(Sealed::OpenPgp),
        };
        Ok(message)
    }

    /// The text and HTML a reply quotes and a forward carries: as written,
    /// without the messages it carries, and with its images.
    pub fn written_body(&self) -> (Option<String>, Option<String>) {
        let (text, html) = match &self.written {
            Some(written) => (written.text.clone(), written.html.clone()),
            None => (self.detail.text_body.clone(), self.plain_html.clone()),
        };
        let html = html.map(|html| self.with_images(html, InlineImageLimits::QUOTE).0);
        (text, html)
    }

    /// The bytes of the file numbered `id`.
    pub fn file(&self, id: i64) -> Result<Vec<u8>> {
        let part = self.part(id)?;
        mime::extract_attachment(&self.raw, &part.part_id).map(|(bytes, _)| bytes)
    }

    /// [`Self::file`], on a thread that may take its time.
    async fn read_file(self: &Arc<Self>, id: i64) -> Result<Vec<u8>> {
        let message = Arc::clone(self);
        tokio::task::spawn_blocking(move || message.file(id))
            .await
            .map_err(|error| CoreError::Other(error.to_string()))?
    }

    fn part(&self, id: i64) -> Result<&Part> {
        self.parts
            .iter()
            .find(|part| part.id == id)
            .ok_or_else(|| CoreError::NotFound("attachment".into()))
    }

    /// Whether its own text is encrypted with OpenPGP in a form that
    /// [`Self::openpgp_data`] opens: as RFC 3156 section 4 has it, also once a
    /// server made its two parts files.
    fn has_openpgp(&self) -> bool {
        if let Some(kind) = self.openpgp_multipart() {
            return kind == "encrypted";
        }
        // A file of that name alone may be anything somebody attached.
        let has_control = self.detail.attachments.iter().any(|file| {
            let mime_type = file.mime_type.as_deref().unwrap_or_default();
            !file.inside_message && mime_type.eq_ignore_ascii_case("application/pgp-encrypted")
        });
        has_control
            && self
                .encrypted_file()
                .and_then(|id| self.file(id).ok())
                .is_some_and(|data| {
                    data.trim_ascii_start()
                        .starts_with(b"-----BEGIN PGP MESSAGE-----")
                })
    }

    /// What OpenPGP did to all of it, "encrypted" or "signed".
    fn openpgp_multipart(&self) -> Option<&'static str> {
        [
            ("encrypted", "application/pgp-encrypted"),
            ("signed", "application/pgp-signature"),
        ]
        .into_iter()
        .find(|(kind, protocol)| mime::is_openpgp_multipart(&self.raw, kind, protocol))
        .map(|(kind, _)| kind)
    }

    /// The number of the file a server made of the encrypted part.
    fn encrypted_file(&self) -> Option<i64> {
        let file = self.detail.attachments.iter().find(|file| {
            let name = file.filename.as_deref().unwrap_or_default();
            !file.inside_message && name.eq_ignore_ascii_case("encrypted.asc")
        })?;
        Some(file.id)
    }

    /// What OpenPGP opens of it: the whole message where that is encrypted or
    /// signed, else the encrypted part a server made a file.
    pub(crate) fn openpgp_data(&self) -> Result<Vec<u8>> {
        let file = self
            .encrypted_file()
            .filter(|_| self.openpgp_multipart().is_none());
        match file {
            Some(id) => Ok(self.file(id)?.trim_ascii_start().to_vec()),
            None => Ok(self.raw.clone()),
        }
    }

    /// `html` with the images it names by Content-ID drawn in, up to
    /// `limits`, and the files it now shows.
    fn with_images(&self, html: String, limits: InlineImageLimits) -> (String, HashSet<i64>) {
        let named = mime::referenced_cids(&html);
        let mut remaining = limits.message;
        let mut chosen = Vec::new();
        let mut over_limits = HashMap::new();
        for (part, file) in self.parts.iter().zip(&self.detail.attachments) {
            let Some(content_id) = part.content_id.as_deref().map(mime::normalize_cid) else {
                continue;
            };
            let mime_type = file.mime_type.as_deref();
            if !named.contains(&content_id) || !mime::may_be_image(mime_type) {
                continue;
            }
            let size = file.size.and_then(|size| usize::try_from(size).ok());
            let fits = size.filter(|size| *size <= limits.image.min(remaining));
            match fits.filter(|_| chosen.len() < limits.images) {
                Some(size) => {
                    remaining -= size;
                    chosen.push((content_id, mime_type, part));
                }
                None => {
                    over_limits.insert(content_id, part.id);
                }
            }
        }
        // Two files can share an ID, and the one that fits is drawn.
        for (content_id, ..) in &chosen {
            over_limits.remove(content_id);
        }
        let html = if limits.mark && !over_limits.is_empty() {
            mime::name_cid_images_over_limits(&html, &over_limits)
        } else {
            html
        };
        if chosen.is_empty() {
            return (html, HashSet::new());
        }
        let part_ids = chosen.iter().map(|(_, _, part)| part.part_id.as_str());
        let Ok(contents) = mime::extract_attachments(&self.raw, part_ids) else {
            return (html, HashSet::new());
        };
        let images = chosen
            .into_iter()
            .zip(contents)
            .filter_map(|((content_id, mime_type, part), bytes)| {
                let image = CidImage {
                    attachment_id: part.id,
                    mime_type: mime::shown_image_type(mime_type, &bytes)?,
                    bytes,
                };
                Some((content_id, image))
            })
            .collect::<HashMap<_, _>>();
        mime::rewrite_cid_src_with_images(&html, &images, limits.mark)
    }
}

/// The message in `raw`, without the byte order mark an editor puts before
/// it and the "From " line of a mailbox file (RFC 4155).
fn message_in(mut raw: Vec<u8>) -> Vec<u8> {
    let mark = b"\xEF\xBB\xBF";
    let mut start = if raw.starts_with(mark) { mark.len() } else { 0 };
    if scan::is_mbox(&raw[start..]) {
        let blank = raw[start..]
            .iter()
            .take_while(|byte| matches!(byte, b'\r' | b'\n'));
        start += blank.count();
        let line = raw[start..].iter().position(|&byte| byte == b'\n');
        start = line.map_or(raw.len(), |end| start + end + 1);
    }
    raw.drain(..start);
    raw
}

#[cfg(test)]
#[path = "saved_message_tests.rs"]
mod tests;
