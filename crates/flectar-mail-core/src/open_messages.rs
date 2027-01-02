//! Messages being written. What a composer holds is kept a moment after each
//! change, apart from the drafts: nothing shows it, uploads it or searches
//! it. Saving, sending and discarding the message take it out again, the
//! first two in the save's own transaction. So whatever is here when the app
//! starts was being written when it ended, and becomes a draft.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{
    DraftAttachmentIn, MailProtocol, MissingFile, SaveDraftArgs, UnfinishedRecipients,
};
use crate::{
    Core, DraftSave, MAX_DRAFT_ATTACHMENT_BYTES, MAX_DRAFT_ATTACHMENTS, MAX_DRAFT_BODY_BYTES,
};

/// A message as its composer holds it. A version of the app may read what
/// another one kept, so each field has a default.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenMessage {
    pub draft: SaveDraftArgs,
    pub unfinished: UnfinishedRecipients,
    pub missing_files: Vec<MissingFile>,
}

/// What a save of an open message is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenSave {
    /// The composer goes on with it.
    StaysOpen,
    /// As well, and the copy on the account's server waits this long. One
    /// that waits already takes the message as it is now along, at its time.
    StaysOpenFor(Duration),
    /// The composer closes.
    Closes,
    /// It is sent next, which needs a sender of the account.
    ToSend,
}

/// The contents a message's text and HTML have names for.
#[derive(Debug, Default)]
pub struct OpenParts {
    /// Those not given before, each under its name.
    pub new: Vec<(String, String)>,
    /// How many were given before.
    pub given: usize,
}

/// How safe a note has to be when the call returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenNote {
    /// The person writes on, and the next note comes soon: a power cut may
    /// take this one.
    Passing,
    /// They paused: it is on stable storage.
    Settled,
}

/// An error's text for the log, which names no file of the person's.
pub fn without_names(error: &CoreError) -> String {
    match error {
        CoreError::Other(_) => "it was refused".into(),
        error => error.to_string(),
    }
}

/// The messages composers hold, by key.
#[derive(Default)]
pub(crate) struct OpenMessages {
    open: Mutex<HashMap<String, Files>>,
}

/// The files staged for an open message, by where each came from. Each is
/// copied once, and again only when it changed.
#[derive(Default)]
struct Files {
    staged: HashMap<PathBuf, Staged>,
    /// Its save is done, and only these files are left to put away.
    saved: bool,
}

struct Staged {
    len: u64,
    modified: Option<SystemTime>,
    path: PathBuf,
}

impl OpenMessages {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Files>> {
        // Each change to the map is whole, so one a panic interrupted can't
        // leave it half done.
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_open(&self, key: &str) -> bool {
        self.lock().get(key).is_some_and(|files| !files.saved)
    }

    /// Whether the message was saved to close. Said within the save's write,
    /// so that nothing of it is kept again after, and taken back when that
    /// write fails.
    pub(crate) fn saved(&self, key: &str, saved: bool) {
        if let Some(files) = self.lock().get_mut(key) {
            files.saved = saved;
        }
    }

    /// The files staged for message `key`, which its save takes over.
    pub(crate) fn staged_files(&self, key: &str) -> HashSet<PathBuf> {
        self.lock()
            .get(key)
            .map(|files| {
                files
                    .staged
                    .values()
                    .map(|file| file.path.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The staged copy of the file at `source`, if it is still what is there,
    /// or if nothing is there any more.
    fn staged(&self, key: &str, source: &Path) -> Option<PathBuf> {
        let now = std::fs::metadata(source).ok();
        let open = self.lock();
        let staged = open.get(key)?.staged.get(source)?;
        let current =
            now.is_none_or(|now| now.len() == staged.len && now.modified().ok() == staged.modified);
        (current && staged.path.is_file()).then(|| staged.path.clone())
    }

    /// Records that `path` is the staged copy of the file at `source`, and
    /// gives the copy it replaces. A message that closed meanwhile takes
    /// none, and the copy itself comes back.
    fn record(&self, key: &str, source: &Path, path: PathBuf) -> Option<PathBuf> {
        let now = std::fs::metadata(source).ok();
        let mut open = self.lock();
        let Some(files) = open.get_mut(key) else {
            return Some(path);
        };
        let staged = Staged {
            len: now.as_ref().map_or(0, std::fs::Metadata::len),
            modified: now.and_then(|now| now.modified().ok()),
            path: path.clone(),
        };
        files
            .staged
            .insert(source.to_path_buf(), staged)
            .map(|old| old.path)
            .filter(|old| *old != path)
    }

    /// The message is no longer open. Gives the files staged for it.
    pub(crate) fn close(&self, key: &str) -> Vec<PathBuf> {
        self.lock()
            .remove(key)
            .map(|files| files.staged.into_values().map(|file| file.path).collect())
            .unwrap_or_default()
    }
}

/// The setting that says messages came back which nobody was told of yet.
const CAME_BACK: &str = "open_messages.came_back";

/// Takes message `key` out, as part of the change that saves it elsewhere.
pub(crate) fn remove(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM open_messages WHERE key = ?1", params![key])?;
    conn.execute(
        "DELETE FROM open_message_parts WHERE key = ?1",
        params![key],
    )?;
    Ok(())
}

/// Keeps nothing of message `key`, which may stay open. Its parts stay for
/// what is written next.
pub(crate) fn forget(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM open_messages WHERE key = ?1", params![key])?;
    Ok(())
}

/// Removes the parts of messages that are gone, as with an account. A
/// composer that goes on with one gives them again.
pub(crate) fn forget_parts_without_message(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM open_message_parts WHERE key NOT IN (SELECT key FROM open_messages)",
        [],
    )?;
    Ok(())
}

/// Notes the Message-ID of the message `draft` answers beside its number, so
/// that it stays an answer when the number says nothing any more.
fn note_answered(conn: &Connection, draft: &mut SaveDraftArgs) -> Result<()> {
    if let Some(answered) = draft.in_reply_to_message_id {
        let header_id: Option<String> = conn
            .query_row(
                "SELECT message_id FROM messages WHERE id = ?1",
                params![answered],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if header_id.is_some() {
            draft.in_reply_to_header = header_id;
        }
    }
    Ok(())
}

/// A start over left the mail these messages name by number behind, and gives
/// the numbers to other mail. They go on as messages of their own, and know
/// the message they answer by its Message-ID.
pub(crate) fn without_other_mail(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM open_messages WHERE message_json IS NULL", [])?;
    let messages = conn
        .prepare("SELECT key, message_json FROM open_messages")?
        .query_map([], |row| {
            // What isn't text can't be read either.
            let message = row.get::<_, String>(1).unwrap_or_default();
            Ok((row.get::<_, String>(0)?, message))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (key, message) in messages {
        // One that can't be read stays as it is.
        let Ok(mut message) = serde_json::from_str::<OpenMessage>(&message) else {
            continue;
        };
        message.draft.draft_id = None;
        message.draft.in_reply_to_message_id = None;
        for file in &mut message.missing_files {
            // Found by the Message-ID from now on.
            file.message_id = 0;
            file.attachment_id = file.attachment_id.map(|_| 0);
        }
        conn.execute(
            "UPDATE open_messages SET message_json = ?2 WHERE key = ?1",
            params![key, serde_json::to_string(&message)?],
        )?;
    }
    Ok(())
}

/// Message `key` is in draft `draft_id` as it is now, and stays open. Its
/// parts stay for the changes to come.
pub(crate) fn saved_as(conn: &Connection, key: &str, draft_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE open_messages SET message_json = NULL, saved_as = ?2 WHERE key = ?1",
        params![key, draft_id],
    )?;
    Ok(())
}

/// The staged files that messages kept here still use, or `None` when one of
/// the messages can't be read, so that nothing says which are its own.
pub(crate) fn files_in_use(conn: &Connection) -> Result<Option<Vec<String>>> {
    let mut statement =
        conn.prepare("SELECT message_json FROM open_messages WHERE message_json IS NOT NULL")?;
    let messages = statement
        .query_map([], |row| Ok(row.get::<_, String>(0).unwrap_or_default()))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut files = Vec::new();
    for message in messages {
        let Ok(message) = serde_json::from_str::<OpenMessage>(&message) else {
            return Ok(None);
        };
        files.extend(
            message
                .draft
                .attachments
                .into_iter()
                .map(|file| file.file_path),
        );
    }
    Ok(Some(files))
}

impl Core {
    /// A composer opened. The key names its message to the calls below until
    /// it closes.
    pub fn open_message(&self) -> String {
        let key = crate::mime::rand_token();
        self.open_messages
            .lock()
            .insert(key.clone(), Files::default());
        key
    }

    /// Keeps message `key` as it is now, or with `None`, keeps nothing of it,
    /// as when all that was written is gone again. A message that was saved to
    /// close, or discarded, is no longer kept. An error says that not all of
    /// it was kept, and the next try has to give all of its parts.
    pub async fn keep_open_message(
        &self,
        key: &str,
        message: Option<OpenMessage>,
        parts: OpenParts,
        note: OpenNote,
    ) -> Result<()> {
        // A file that can't be copied doesn't hold up the text.
        let mut left_out = None;
        let message = match message {
            Some(mut message) => {
                let files = std::mem::take(&mut message.draft.attachments);
                let (files, failed) = self.stage_open_files(key, files, false).await?;
                message.draft.attachments = files;
                left_out = failed;
                Some(message)
            }
            None => None,
        };
        let open = self.open_messages.clone();
        let key = key.to_owned();
        // What was cleared doesn't come back after a power cut either, and
        // clearing it again would change nothing, and so sync nothing.
        let settled = note == OpenNote::Settled || message.is_none();
        let change = move |tx: &rusqlite::Transaction| {
            // A save or a discard may have come first: all writes go one
            // after the other, so none comes in between.
            if !open.is_open(&key) {
                return Ok(());
            }
            let Some(mut message) = message else {
                return forget(tx, &key);
            };
            note_answered(tx, &mut message.draft)?;
            let expected = parts.given + parts.new.len();
            for (name, content) in parts.new {
                tx.execute(
                    "INSERT OR IGNORE INTO open_message_parts (key, name, content)
                     VALUES (?1, ?2, ?3)",
                    params![key, name, content],
                )?;
            }
            // They go with an account that is removed.
            let there: i64 = tx.query_row(
                "SELECT COUNT(*) FROM open_message_parts WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )?;
            if usize::try_from(there).unwrap_or_default() < expected {
                return Err(CoreError::NotFound("part of the message".into()));
            }
            tx.execute(
                "INSERT INTO open_messages (key, account_id, message_json, settled)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(key) DO UPDATE SET account_id = excluded.account_id,
                                                message_json = excluded.message_json,
                                                saved_as = NULL,
                                                settled = excluded.settled",
                params![
                    key,
                    message.draft.account_id,
                    serde_json::to_string(&message)?,
                    settled
                ],
            )?;
            Ok(())
        };
        if settled {
            self.db.write_durable(change).await?;
        } else {
            self.db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    change(&tx)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        left_out.map_or(Ok(()), Err)
    }

    /// Saves message `key` as a draft, in place of what was kept of it.
    pub async fn save_open_message(
        &self,
        key: &str,
        mut message: OpenMessage,
        what_for: OpenSave,
    ) -> Result<i64> {
        self.open_messages.lock().entry(key.to_owned()).or_default();
        let sources: Vec<String> = message
            .draft
            .attachments
            .iter()
            .map(|file| file.file_path.clone())
            .collect();
        let files = std::mem::take(&mut message.draft.attachments);
        message.draft.attachments = self.stage_open_files(key, files, true).await?.0;
        let (closes, upload_in) = match what_for {
            OpenSave::StaysOpen => (false, None),
            OpenSave::StaysOpenFor(wait) => (false, Some(wait)),
            OpenSave::Closes | OpenSave::ToSend => (true, None),
        };
        let save = DraftSave {
            agent: None,
            unfinished: message.unfinished,
            missing_files: message.missing_files,
            any_sender: what_for != OpenSave::ToSend,
            open: Some((key.to_owned(), closes)),
            upload_in,
            to_send: what_for == OpenSave::ToSend,
        };
        let draft_id = self.save_draft_with(message.draft, save).await?;
        if !closes {
            // The draft has copies of its own when it moved to another account.
            let saved = self
                .db
                .read(move |conn| {
                    let mut statement = conn.prepare(
                        "SELECT file_path FROM draft_attachments WHERE draft_id = ?1 ORDER BY id",
                    )?;
                    Ok(statement
                        .query_map([draft_id], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await
                .unwrap_or_default();
            for (source, path) in sources.iter().zip(saved) {
                self.open_messages
                    .record(key, Path::new(source), PathBuf::from(path));
            }
        } else {
            let staged = self.open_messages.close(key);
            self.remove_unused_files(staged).await;
        }
        Ok(draft_id)
    }

    /// Message `key` was discarded: nothing of it stays.
    pub async fn discard_open_message(&self, key: &str) -> Result<()> {
        let staged = self.open_messages.close(key);
        let key = key.to_owned();
        self.db.write_durable(move |tx| remove(tx, &key)).await?;
        self.remove_unused_files(staged).await;
        Ok(())
    }

    /// Message `key` was discarded, and draft `draft_id` with it, in one step.
    pub async fn discard_open_draft(&self, key: &str, draft_id: i64) -> Result<()> {
        let deleted = self.delete_open_draft(key, draft_id).await;
        // What is written goes also when the draft has to stay.
        self.discard_open_message(key).await?;
        deleted
    }

    /// Nothing is left of what was written in message `key`, which stays open,
    /// so draft `draft_id` goes, and what is kept of the message in the same
    /// step.
    pub async fn delete_open_draft(&self, key: &str, draft_id: i64) -> Result<()> {
        match self
            .delete_draft_and_note(draft_id, Some(key.to_owned()))
            .await
        {
            Ok(_) => Ok(()),
            // Deleted elsewhere meanwhile.
            Err(CoreError::NotFound(_)) => {
                let key = key.to_owned();
                self.db.write_durable(move |tx| forget(tx, &key)).await
            }
            Err(error) => Err(error),
        }
    }

    /// Whether account `account_id` keeps its drafts on its server too.
    pub async fn uploads_drafts(&self, account_id: i64) -> Result<bool> {
        self.db
            .read(move |conn| {
                Ok(
                    repo::accounts::get_config(conn, account_id)?.is_some_and(|config| {
                        matches!(
                            config.mail_protocol,
                            MailProtocol::Gmail | MailProtocol::Jmap
                        ) && !config.settings.security.enabled()
                    }),
                )
            })
            .await
    }

    /// `files` with each in the staging area, copied there unless it is. One
    /// that can't be read stays as it is with `all`, for the save to say so.
    /// Otherwise it is left out, and the first such error comes along.
    async fn stage_open_files(
        &self,
        key: &str,
        files: Vec<DraftAttachmentIn>,
        all: bool,
    ) -> Result<(Vec<DraftAttachmentIn>, Option<CoreError>)> {
        let root = self.paths.draft_attachments_dir();
        let staging = tokio::fs::canonicalize(&root).await.ok();
        let mut staged = Vec::with_capacity(files.len());
        let mut left_out = None;
        for file in files {
            let source = PathBuf::from(&file.file_path);
            if let Some(path) = self.open_messages.staged(key, &source) {
                staged.push(DraftAttachmentIn {
                    file_path: path.to_string_lossy().into_owned(),
                    ..file
                });
                continue;
            }
            // The draft's own files are there from its last save.
            let own = tokio::fs::canonicalize(&source).await.ok();
            if let (Some(own), Some(staging)) = (own, &staging)
                && own.starts_with(staging)
            {
                staged.push(file);
                continue;
            }
            let copied = crate::stage_draft_attachment(
                &root,
                &file.file_path,
                &file.filename,
                MAX_DRAFT_ATTACHMENT_BYTES,
                &HashSet::new(),
            )
            .await;
            match copied {
                Ok((path, ..)) => {
                    let replaced = self
                        .open_messages
                        .record(key, &source, PathBuf::from(&path));
                    self.remove_unused_files(replaced.into_iter().collect())
                        .await;
                    staged.push(DraftAttachmentIn {
                        file_path: path,
                        ..file
                    });
                }
                Err(_) if all => staged.push(file),
                Err(error) => {
                    left_out.get_or_insert(error);
                }
            }
        }
        Ok((staged, left_out))
    }

    /// Removes those of `files`, staged for an open message, that no draft
    /// has.
    async fn remove_unused_files(&self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let used = self
            .db
            .read(|conn| {
                let mut statement = conn.prepare("SELECT file_path FROM draft_attachments")?;
                let mut used = statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let Some(kept) = files_in_use(conn)? else {
                    return Ok(None);
                };
                used.extend(kept);
                Ok(Some(
                    used.into_iter().map(PathBuf::from).collect::<HashSet<_>>(),
                ))
            })
            .await;
        // What stays by mistake goes at the next start.
        let Ok(Some(used)) = used else {
            return;
        };
        let root = self.paths.draft_attachments_dir();
        for path in files.iter().filter(|path| !used.contains(*path)) {
            crate::remove_staged_attachment(&root, &path.to_string_lossy()).await;
        }
    }

    /// Whether messages came back as drafts, or were in one already, after
    /// the app ended while they were written, and nobody was told yet: a start
    /// in the background finds them with nobody there to tell.
    pub async fn came_back(&self) -> Result<bool> {
        self.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM app_settings WHERE key = ?1)",
                    [CAME_BACK],
                    |row| row.get(0),
                )?)
            })
            .await
    }

    /// Messages came back another way, which nobody was told yet.
    pub async fn note_came_back(&self) -> Result<()> {
        self.db
            .write(|conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?1, '1')",
                    [CAME_BACK],
                )?;
                Ok(())
            })
            .await
    }

    /// Somebody saw that messages came back.
    pub async fn told_came_back(&self) -> Result<()> {
        self.db
            .write(|conn| {
                conn.execute("DELETE FROM app_settings WHERE key = ?1", [CAME_BACK])?;
                Ok(())
            })
            .await
    }

    /// Saves the messages that were being written when the app ended as
    /// drafts. One that can't be saved stays for the next start.
    pub(crate) async fn recover_open_messages(&self) -> Result<()> {
        let (keys, saved, left) = self
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT key FROM open_messages WHERE message_json IS NOT NULL ORDER BY key",
                )?;
                let keys = statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let (saved, left): (bool, bool) = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM open_messages o
                                   JOIN messages m ON m.id = o.saved_as AND m.is_draft = 1),
                            EXISTS(SELECT 1 FROM open_messages)
                                OR EXISTS(SELECT 1 FROM open_message_parts)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                Ok((keys, saved, left))
            })
            .await?;
        let mut came_back = saved;
        for key in keys {
            match self.recover_open_message(&key).await {
                Ok(draft_id) => {
                    tracing::info!(draft_id, "saved a message that was being written");
                    came_back = true;
                }
                Err(error) => {
                    self.open_messages.close(&key);
                    let error = without_names(&error);
                    tracing::warn!(%error, "could not save a message that was being written");
                }
            }
        }
        // Most starts find nothing, and write nothing.
        if left {
            self.db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    if came_back {
                        tx.execute(
                            "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?1, '1')",
                            [CAME_BACK],
                        )?;
                    }
                    tx.execute("DELETE FROM open_messages WHERE message_json IS NULL", [])?;
                    forget_parts_without_message(&tx)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        Ok(())
    }

    async fn recover_open_message(&self, key: &str) -> Result<i64> {
        let looked_for = key.to_owned();
        let (mut message, parts, others) = self
            .db
            .read(move |conn| {
                let message: String = conn.query_row(
                    "SELECT message_json FROM open_messages WHERE key = ?1",
                    params![looked_for],
                    |row| row.get(0),
                )?;
                let message: OpenMessage = serde_json::from_str(&message)?;
                let mut statement =
                    conn.prepare("SELECT name, content FROM open_message_parts WHERE key = ?1")?;
                let parts = statement
                    .query_map(params![looked_for], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<HashMap<String, String>>>()?;
                // A file a draft has already isn't this message's to take.
                let mut others = HashSet::new();
                for file in &message.draft.attachments {
                    let taken = conn
                        .query_row(
                            "SELECT 1 FROM draft_attachments WHERE file_path = ?1",
                            params![file.file_path],
                            |_| Ok(()),
                        )
                        .optional()?;
                    if taken.is_some() {
                        others.insert(file.file_path.clone());
                    }
                }
                Ok((message, parts, others))
            })
            .await?;
        message.draft.body_text = with_parts(&message.draft.body_text, &parts);
        message.draft.body_html = message
            .draft
            .body_html
            .map(|html| with_parts(&html, &parts));
        // A draft deleted meanwhile took its files along.
        message
            .draft
            .attachments
            .retain(|file| Path::new(&file.file_path).is_file());
        within_limits(&mut message.draft);
        self.open_messages
            .lock()
            .insert(key.to_owned(), Files::default());
        for file in &message.draft.attachments {
            if !others.contains(&file.file_path) {
                let path = PathBuf::from(&file.file_path);
                self.open_messages.record(key, &path, path.clone());
            }
        }
        self.save_open_message(key, message, OpenSave::Closes).await
    }
}

/// Leaves out of `draft` what a save would refuse it for. Its composer said so
/// while it was open, and nobody is there to take something out now, so the
/// text comes back without it. First goes a formatted text that is too large,
/// or its images are, then the files that no longer fit.
fn within_limits(draft: &mut SaveDraftArgs) {
    let mut images = 0;
    if let Some(html) = &draft.body_html {
        let embedded = crate::mime::embedded_images(html);
        let text = (draft.body_text.len() + html.len()).saturating_sub(embedded.source_bytes);
        if text > MAX_DRAFT_BODY_BYTES || embedded.image_bytes > MAX_DRAFT_ATTACHMENT_BYTES {
            tracing::warn!("a message that was being written is too large to keep its formatting");
            draft.body_html = None;
        } else {
            images = embedded.image_bytes;
        }
    }
    let mut left = (MAX_DRAFT_ATTACHMENT_BYTES - images) as u64;
    let files = draft.attachments.len();
    draft.attachments.retain(|file| {
        let size = std::fs::metadata(&file.file_path).map_or(0, |file| file.len());
        let fits = size <= left;
        if fits {
            left -= size;
        }
        fits
    });
    draft.attachments.truncate(MAX_DRAFT_ATTACHMENTS);
    let removed = files - draft.attachments.len();
    if removed > 0 {
        tracing::warn!(
            removed,
            "files of a message that was being written don't fit"
        );
    }
}

/// `text` with each part's content where its name stands for it.
fn with_parts(text: &str, parts: &HashMap<String, String>) -> String {
    let mut found: Vec<(usize, &String, &String)> = parts
        .iter()
        .flat_map(|(name, content)| {
            text.match_indices(name.as_str())
                .map(move |(at, _)| (at, name, content))
        })
        .collect();
    found.sort_unstable_by_key(|(at, ..)| *at);
    let mut whole = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, name, content) in found {
        whole.push_str(&text[copied..at]);
        whole.push_str(content);
        copied = at + name.len();
    }
    whole.push_str(&text[copied..]);
    whole
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::db::testutil;
    use crate::models::{Address, QueueSendArgs};

    /// The core as a start of the app gives it. Starting it again on the same
    /// folder is what follows when the app ended, however it did.
    async fn start(dir: &Path) -> Core {
        let credentials = std::sync::Arc::new(
            crate::credentials::DevelopmentFileCredentialStore::new(dir.join("credentials.json")),
        );
        Core::start_mail_ui_with_credentials(Paths::for_tests(dir), credentials)
            .await
            .unwrap()
    }

    async fn first_start(dir: &Path) -> Core {
        let core = start(dir).await;
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        core
    }

    fn message(text: &str, files: &[&Path]) -> OpenMessage {
        OpenMessage {
            draft: SaveDraftArgs {
                draft_id: None,
                account_id: 1,
                from: None,
                to: vec![Address {
                    name: None,
                    email: "ben@example.test".into(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Plans".into(),
                body_text: text.into(),
                body_html: Some(format!("<p>{text}</p>")),
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: files
                    .iter()
                    .map(|path| DraftAttachmentIn {
                        file_path: path.to_string_lossy().into_owned(),
                        filename: path.file_name().unwrap().to_string_lossy().into_owned(),
                        mime_type: None,
                    })
                    .collect(),
                request_read_receipt: false,
                importance: Default::default(),
            },
            unfinished: UnfinishedRecipients::default(),
            missing_files: Vec::new(),
        }
    }

    async fn keep(
        core: &Core,
        key: &str,
        message: Option<OpenMessage>,
        new: Vec<(String, String)>,
    ) -> Result<()> {
        let parts = OpenParts { new, given: 0 };
        core.keep_open_message(key, message, parts, OpenNote::Settled)
            .await
    }

    /// An edit of draft `id`.
    fn edit(id: i64, text: &str) -> OpenMessage {
        let mut edited = message(text, &[]);
        edited.draft.draft_id = Some(id);
        edited
    }

    async fn drafts(core: &Core) -> Vec<(i64, String)> {
        core.db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT m.id, b.text_body FROM messages m
                     JOIN message_bodies b ON b.message_id = m.id
                     WHERE m.is_draft = 1 ORDER BY m.id",
                )?;
                Ok(statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    /// How many messages, and parts of them, are kept.
    async fn kept(core: &Core) -> (i64, i64) {
        core.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM open_messages
                             WHERE message_json IS NOT NULL),
                            (SELECT COUNT(*) FROM open_message_parts)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap()
    }

    /// Every file in the staging area.
    fn staged(core: &Core) -> Vec<PathBuf> {
        let Ok(folders) = std::fs::read_dir(core.paths.draft_attachments_dir()) else {
            return Vec::new();
        };
        folders
            .flat_map(|folder| std::fs::read_dir(folder.unwrap().path()).unwrap())
            .map(|file| file.unwrap().path())
            .collect()
    }

    #[tokio::test]
    async fn a_message_being_written_when_the_app_ended_becomes_one_draft() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("plan.txt");
        std::fs::write(&file, "the plan").unwrap();
        let core = first_start(temp.path()).await;
        let key = core.open_message();
        keep(&core, &key, Some(message("Hel", &[&file])), Vec::new())
            .await
            .unwrap();
        assert!(drafts(&core).await.is_empty(), "nothing shows it");
        let mut last = message("Hello [quote-1]", &[&file]);
        last.draft.body_html = Some("<p>Hello</p><img src=\"[image-1]\">[quote-1]".into());
        last.unfinished.to.push("anna".into());
        last.missing_files.push(MissingFile {
            message_id: 40,
            header_id: None,
            attachment_id: Some(7),
            filename: Some("report.pdf".into()),
            size: Some(9),
            text_beside: None,
        });
        let parts = vec![
            ("[quote-1]".to_owned(), "> as [image-1] was".to_owned()),
            (
                "[image-1]".to_owned(),
                "data:image/png;base64,AAAA".to_owned(),
            ),
        ];
        keep(&core, &key, Some(last.clone()), parts).await.unwrap();
        // The parts were given, so a later change needs only the text.
        last.draft.body_text = "Hello! [quote-1]".into();
        keep(&core, &key, Some(last), Vec::new()).await.unwrap();
        assert_eq!(kept(&core).await, (1, 2));
        assert_eq!(staged(&core).len(), 1, "the file was copied once");
        // The message has the file, even when the one it was made from goes.
        std::fs::remove_file(&file).unwrap();
        drop(core);

        let core = start(temp.path()).await;
        let saved = drafts(&core).await;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].1, "Hello! > as [image-1] was");
        assert_eq!(kept(&core).await, (0, 0));
        let draft = core.get_draft(saved[0].0).await.unwrap();
        assert_eq!(
            draft.body_html.as_deref(),
            Some("<p>Hello</p><img src=\"data:image/png;base64,AAAA\">> as [image-1] was")
        );
        assert_eq!(draft.attachments.len(), 1);
        assert_eq!(draft.attachments[0].filename, "plan.txt");
        assert_eq!(
            std::fs::read(&draft.attachments[0].file_path).unwrap(),
            b"the plan"
        );
        assert_eq!(staged(&core).len(), 1);
        let unfinished = core.unfinished_recipients(saved[0].0).await.unwrap();
        assert_eq!(unfinished.to, ["anna"]);
        assert_eq!(core.missing_files(saved[0].0).await.unwrap().len(), 1);
        drop(core);
        // Nobody was told at that start, so the next one still does, once.
        let core = start(temp.path()).await;
        assert!(core.came_back().await.unwrap());
        core.told_came_back().await.unwrap();
        assert!(!core.came_back().await.unwrap());
        drop(core);

        // And no other at the start after that.
        let core = start(temp.path()).await;
        assert_eq!(drafts(&core).await, saved);
        assert_eq!(staged(&core).len(), 1);
        assert!(!core.came_back().await.unwrap());
    }

    #[tokio::test]
    async fn a_saved_or_sent_message_never_comes_back() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        let saved = core.open_message();
        keep(&core, &saved, Some(message("Saved", &[])), Vec::new())
            .await
            .unwrap();
        assert_eq!(kept(&core).await, (1, 0));
        let saved_id = core
            .save_open_message(&saved, message("Saved", &[]), OpenSave::Closes)
            .await
            .unwrap();
        let sent = core.open_message();
        keep(&core, &sent, Some(message("Sent", &[])), Vec::new())
            .await
            .unwrap();
        assert_eq!(kept(&core).await, (1, 0));
        let sent_id = core
            .save_open_message(&sent, message("Sent", &[]), OpenSave::ToSend)
            .await
            .unwrap();
        assert_eq!(kept(&core).await, (0, 0));
        // A change that was on its way when they were saved comes too late.
        for key in [&saved, &sent] {
            let part = vec![("[1]".to_owned(), "late".to_owned())];
            keep(&core, key, Some(message("Late", &[])), part)
                .await
                .unwrap();
        }
        assert_eq!(kept(&core).await, (0, 0));
        drop(core);

        // The app ended before the send was queued: a draft, and one only.
        let core = start(temp.path()).await;
        let both = vec![(saved_id, "Saved".to_owned()), (sent_id, "Sent".to_owned())];
        assert_eq!(drafts(&core).await, both);
        assert!(!core.came_back().await.unwrap());
        core.queue_send(QueueSendArgs {
            draft_id: sent_id,
            send_at: None,
            remind_at: None,
        })
        .await
        .unwrap();
        core.db
            .write(move |conn| {
                conn.execute("UPDATE messages SET is_draft = 0 WHERE id = ?1", [sent_id])?;
                Ok(())
            })
            .await
            .unwrap();
        drop(core);
        let core = start(temp.path()).await;
        assert_eq!(drafts(&core).await, [(saved_id, "Saved".to_owned())]);
    }

    #[tokio::test]
    async fn saves_of_an_open_message_keep_to_one_draft_and_one_copy_of_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("plan.txt");
        std::fs::write(&file, "the plan").unwrap();
        let core = first_start(temp.path()).await;
        let key = core.open_message();
        keep(&core, &key, Some(message("One", &[&file])), Vec::new())
            .await
            .unwrap();
        let copy = staged(&core);
        assert_eq!(copy.len(), 1);
        let id = core
            .save_open_message(&key, message("One", &[&file]), OpenSave::StaysOpen)
            .await
            .unwrap();
        assert_eq!(kept(&core).await, (0, 0));
        assert_eq!(staged(&core), copy, "the draft took the copy over");

        // Writing goes on in the same draft.
        let mut two = message("Two", &[&file]);
        two.draft.draft_id = Some(id);
        keep(&core, &key, Some(two.clone()), Vec::new())
            .await
            .unwrap();
        assert_eq!(drafts(&core).await, [(id, "One".to_owned())]);
        let again = core
            .save_open_message(&key, two.clone(), OpenSave::StaysOpen)
            .await
            .unwrap();
        assert_eq!(again, id);
        assert_eq!(staged(&core), copy);

        // The file changed, so the draft gets it as it is now.
        std::fs::write(&file, "the plan, changed").unwrap();
        core.save_open_message(&key, two, OpenSave::Closes)
            .await
            .unwrap();
        assert_eq!(drafts(&core).await, [(id, "Two".to_owned())]);
        let files = staged(&core);
        assert_eq!(files.len(), 1);
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"the plan, changed");
    }

    #[tokio::test]
    async fn a_discarded_or_emptied_message_leaves_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("plan.txt");
        std::fs::write(&file, "the plan").unwrap();
        let core = first_start(temp.path()).await;
        let part = || vec![("[1]".to_owned(), "quote".to_owned())];
        let discarded = core.open_message();
        keep(&core, &discarded, Some(message("No", &[&file])), part())
            .await
            .unwrap();
        core.discard_open_message(&discarded).await.unwrap();
        assert_eq!(kept(&core).await, (0, 0));
        assert!(staged(&core).is_empty());

        let emptied = core.open_message();
        keep(&core, &emptied, Some(message("No", &[&file])), part())
            .await
            .unwrap();
        keep(&core, &emptied, None, Vec::new()).await.unwrap();
        assert_eq!(kept(&core).await, (0, 1));
        drop(core);
        let core = start(temp.path()).await;
        assert!(drafts(&core).await.is_empty());
        assert_eq!(kept(&core).await, (0, 0));
        assert!(staged(&core).is_empty());
    }

    #[tokio::test]
    async fn an_edit_of_a_draft_goes_into_that_draft() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        let edited = core.save_draft(message("Old", &[]).draft).await.unwrap();
        let deleted = core.save_draft(message("Gone", &[]).draft).await.unwrap();
        for (id, text) in [(edited, "New"), (deleted, "Kept")] {
            let key = core.open_message();
            keep(&core, &key, Some(edit(id, text)), Vec::new())
                .await
                .unwrap();
        }
        // The other draft is deleted while its edit is open.
        core.delete_draft(deleted).await.unwrap();
        assert_eq!(drafts(&core).await, [(edited, "Old".to_owned())]);
        drop(core);

        let core = start(temp.path()).await;
        let after = drafts(&core).await;
        assert_eq!(after.len(), 2);
        assert_eq!(after[0], (edited, "New".to_owned()));
        assert_eq!(after[1].1, "Kept");
    }

    /// The composer is gone, although all of its message is in the draft.
    #[tokio::test]
    async fn a_message_saved_while_it_stayed_open_is_told_of_too() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        let (open, closed) = (core.open_message(), core.open_message());
        for key in [&open, &closed] {
            keep(&core, key, Some(message("Hello", &[])), Vec::new())
                .await
                .unwrap();
        }
        let open_id = core
            .save_open_message(&open, message("Hello", &[]), OpenSave::StaysOpen)
            .await
            .unwrap();
        let closed_id = core
            .save_open_message(&closed, message("Hello", &[]), OpenSave::StaysOpen)
            .await
            .unwrap();
        core.discard_open_message(&closed).await.unwrap();
        core.delete_draft(closed_id).await.unwrap();
        drop(core);

        let core = start(temp.path()).await;
        assert_eq!(drafts(&core).await, [(open_id, "Hello".to_owned())]);
        assert!(core.came_back().await.unwrap());
        drop(core);
        // Until somebody saw it.
        let core = start(temp.path()).await;
        assert!(core.came_back().await.unwrap());
        core.told_came_back().await.unwrap();
        drop(core);
        let core = start(temp.path()).await;
        assert!(!core.came_back().await.unwrap());
    }

    /// A message that can't be saved at the start stays, with its files, for
    /// the next one, and the other messages don't wait for it.
    #[tokio::test]
    async fn a_message_that_cannot_be_saved_waits_for_the_next_start() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("plan.txt");
        std::fs::write(&file, "the plan").unwrap();
        let core = first_start(temp.path()).await;
        let (stuck, other) = (core.open_message(), core.open_message());
        keep(
            &core,
            &stuck,
            Some(message("[long]", &[&file])),
            vec![("[long]".to_owned(), "x".repeat(MAX_DRAFT_BODY_BYTES + 1))],
        )
        .await
        .unwrap();
        keep(&core, &other, Some(message("Fine", &[])), Vec::new())
            .await
            .unwrap();
        drop(core);

        let core = start(temp.path()).await;
        let saved = drafts(&core).await;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].1, "Fine");
        assert_eq!(kept(&core).await, (1, 1));
        assert_eq!(staged(&core).len(), 1);
        core.db
            .write(|conn| {
                conn.execute("UPDATE open_message_parts SET content = 'short'", [])?;
                Ok(())
            })
            .await
            .unwrap();
        drop(core);

        let core = start(temp.path()).await;
        let saved = drafts(&core).await;
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[1].1, "short");
        let draft = core.get_draft(saved[1].0).await.unwrap();
        assert_eq!(draft.attachments.len(), 1);
        assert_eq!(kept(&core).await, (0, 0));
    }

    /// The save would refuse all of it, and at every start again.
    #[tokio::test]
    async fn a_message_too_large_for_a_draft_comes_back_without_what_does_not_fit() {
        let temp = tempfile::tempdir().unwrap();
        let sizes = [("a.bin", 15 << 20), ("b.bin", 15 << 20), ("c.bin", 5 << 20)];
        let files = sizes.map(|(name, size)| {
            let path = temp.path().join(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(size).unwrap();
            path
        });
        let core = first_start(temp.path()).await;
        let key = core.open_message();
        let mut large = message("Words", &[&files[0], &files[1], &files[2]]);
        large.draft.body_html = Some("<p>[long]</p>".into());
        keep(
            &core,
            &key,
            Some(large),
            vec![("[long]".to_owned(), "x".repeat(MAX_DRAFT_BODY_BYTES))],
        )
        .await
        .unwrap();
        drop(core);

        let core = start(temp.path()).await;
        let saved = drafts(&core).await;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].1, "Words");
        let draft = core.get_draft(saved[0].0).await.unwrap();
        let names: Vec<_> = draft
            .attachments
            .iter()
            .map(|file| &file.filename)
            .collect();
        assert_eq!(names, ["a.bin", "c.bin"]);
        assert_eq!(kept(&core).await, (0, 0));
        assert_eq!(staged(&core).len(), 2);
    }

    #[tokio::test]
    async fn only_accounts_that_keep_drafts_on_the_server_upload_them() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        assert!(!core.uploads_drafts(1).await.unwrap());
        assert!(!core.uploads_drafts(9).await.unwrap());
        core.db
            .write(|conn| {
                conn.execute("UPDATE accounts SET mail_protocol = 'jmap'", [])?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(core.uploads_drafts(1).await.unwrap());
        // What is written goes nowhere before a save.
        let key = core.open_message();
        keep(&core, &key, Some(message("Secret", &[])), Vec::new())
            .await
            .unwrap();
        let queued: i64 = core
            .db
            .read(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(queued, 0);
        // It is kept all the same, and a save is what sends it there.
        assert_eq!(kept(&core).await, (1, 0));
        core.save_open_message(&key, message("Secret", &[]), OpenSave::StaysOpen)
            .await
            .unwrap();
        let queued: Vec<String> = core
            .db
            .read(|conn| {
                Ok(conn
                    .prepare("SELECT kind FROM pending_actions")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap();
        assert_eq!(queued, ["save_draft"]);
    }

    /// The uploads of draft `id` that wait, each with when it is due.
    async fn waiting_uploads(core: &Core, id: i64) -> Vec<(i64, Option<i64>)> {
        core.db
            .read(move |conn| {
                Ok(conn
                    .prepare(
                        "SELECT id, not_before FROM pending_actions
                         WHERE kind = 'save_draft' AND state = 'pending' AND message_id = ?1",
                    )?
                    .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_upload_that_waits_takes_the_latest_along_and_ends_with_its_message() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let wait = OpenSave::StaysOpenFor(Duration::from_secs(120));
        let key = core.open_message();
        let started = crate::models::now_ms();
        let id = core
            .save_open_message(&key, message("One", &[]), wait)
            .await
            .unwrap();
        let first = waiting_uploads(&core, id).await;
        assert_eq!(first.len(), 1);
        assert!(first[0].1.unwrap() >= started + 120_000);

        // Changed once more, it is the same upload at the same time.
        let later = OpenSave::StaysOpenFor(Duration::from_secs(170));
        core.save_open_message(&key, edit(id, "Two"), later)
            .await
            .unwrap();
        assert_eq!(waiting_uploads(&core, id).await, first);
        assert_eq!(drafts(&core).await, [(id, "Two".to_owned())]);

        // It is there after the app ended.
        drop(core);
        let core = start(temp.path()).await;
        assert_eq!(waiting_uploads(&core, id).await, first);

        // A save by hand takes its place, and goes at once.
        let key = core.open_message();
        core.save_open_message(&key, edit(id, "Three"), OpenSave::Closes)
            .await
            .unwrap();
        let by_hand = waiting_uploads(&core, id).await;
        assert_eq!(by_hand.len(), 1);
        assert_ne!(by_hand[0].0, first[0].0);
        assert_eq!(by_hand[0].1, None);

        // Sent, none is left.
        let key = core.open_message();
        let sent = core
            .save_open_message(&key, message("Hello", &[]), wait)
            .await
            .unwrap();
        assert_eq!(waiting_uploads(&core, sent).await.len(), 1);
        core.save_open_message(&key, edit(sent, "Hello, Ben"), OpenSave::ToSend)
            .await
            .unwrap();
        core.queue_send(crate::models::QueueSendArgs {
            draft_id: sent,
            send_at: Some(started + 3_600_000),
            remind_at: None,
        })
        .await
        .unwrap();
        assert!(waiting_uploads(&core, sent).await.is_empty());

        // Discarded, none is left either.
        let key = core.open_message();
        let discarded = core
            .save_open_message(&key, message("Never mind", &[]), wait)
            .await
            .unwrap();
        assert_eq!(waiting_uploads(&core, discarded).await.len(), 1);
        core.discard_open_draft(&key, discarded).await.unwrap();
        assert!(waiting_uploads(&core, discarded).await.is_empty());

        // And none with its account.
        let key = core.open_message();
        let left = core
            .save_open_message(&key, message("Bye", &[]), wait)
            .await
            .unwrap();
        assert_eq!(waiting_uploads(&core, left).await.len(), 1);
        core.remove_account(1).await.unwrap();
        assert!(waiting_uploads(&core, left).await.is_empty());
    }

    /// A crash finds the draft and the note both there or both gone.
    #[tokio::test]
    async fn a_message_discarded_or_emptied_goes_with_its_own_draft() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        for discarded in [true, false] {
            let key = core.open_message();
            let part = vec![("[1]".to_owned(), "quote".to_owned())];
            keep(&core, &key, Some(message("[1]", &[])), part)
                .await
                .unwrap();
            let id = core
                .save_open_message(&key, message("Hello", &[]), OpenSave::StaysOpen)
                .await
                .unwrap();
            keep(&core, &key, Some(edit(id, "Hello, Ben [1]")), Vec::new())
                .await
                .unwrap();
            if discarded {
                core.discard_open_draft(&key, id).await.unwrap();
                assert_eq!(kept(&core).await, (0, 0));
            } else {
                core.delete_open_draft(&key, id).await.unwrap();
                assert_eq!(kept(&core).await, (0, 1));
                // The composer is still there, and goes on with a new one.
                keep(&core, &key, Some(message("Again", &[])), Vec::new())
                    .await
                    .unwrap();
                assert_eq!(kept(&core).await, (1, 1));
                // Deleted elsewhere, it is no error.
                core.delete_open_draft(&key, id).await.unwrap();
                assert_eq!(kept(&core).await, (0, 1));
            }
            assert!(drafts(&core).await.is_empty());
        }
        drop(core);
        let core = start(temp.path()).await;
        assert!(drafts(&core).await.is_empty());
        assert!(!core.came_back().await.unwrap());
    }

    #[tokio::test]
    async fn a_note_that_fails_says_so_and_the_next_one_is_whole() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("plan.txt");
        let core = first_start(temp.path()).await;
        let key = core.open_message();
        // The file isn't there: the text is kept without it.
        keep(&core, &key, Some(message("One", &[&file])), Vec::new())
            .await
            .unwrap_err();
        assert_eq!(kept(&core).await, (1, 0));
        std::fs::write(&file, "the plan").unwrap();
        keep(&core, &key, Some(message("One", &[&file])), Vec::new())
            .await
            .unwrap();
        assert_eq!(staged(&core).len(), 1);
        // The store takes nothing for a while.
        let refuse = |sql: &'static str| {
            let db = core.db.clone();
            async move {
                db.write(move |conn| Ok(conn.execute_batch(sql)?))
                    .await
                    .unwrap();
            }
        };
        refuse(
            "CREATE TRIGGER refuse BEFORE UPDATE ON open_messages
             BEGIN SELECT RAISE(ABORT, 'full'); END",
        )
        .await;
        let part = || vec![("[1]".to_owned(), "quote".to_owned())];
        keep(&core, &key, Some(message("Two [1]", &[&file])), part())
            .await
            .unwrap_err();
        assert_eq!(kept(&core).await, (1, 0), "all of it or nothing");
        refuse("DROP TRIGGER refuse").await;
        keep(&core, &key, Some(message("Two [1]", &[&file])), part())
            .await
            .unwrap();
        drop(core);
        let core = start(temp.path()).await;
        assert_eq!(drafts(&core).await[0].1, "Two quote");
    }

    #[tokio::test]
    async fn what_is_written_goes_with_its_account_and_with_all_local_data() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                                           incoming_host, incoming_port, smtp_host, smtp_port,
                                           created_at, mail_protocol, settings_json)
                     SELECT 2, 'other@example.test', provider, auth_kind, 'other', incoming_host,
                            incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                            settings_json
                     FROM accounts WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let part = |text: &str| vec![("[1]".to_owned(), text.to_owned())];
        let (first, second) = (core.open_message(), core.open_message());
        keep(&core, &first, Some(message("[1]", &[])), part("first"))
            .await
            .unwrap();
        let mut other = message("[1]", &[]);
        other.draft.account_id = 2;
        keep(&core, &second, Some(other), part("second"))
            .await
            .unwrap();
        assert_eq!(kept(&core).await, (2, 2));
        core.remove_account(2).await.unwrap();
        assert_eq!(kept(&core).await, (1, 1));
        // Its composer goes on from another account, and has to give the part again.
        let moved = || Some(message("[1] moved", &[]));
        let given = OpenParts {
            new: Vec::new(),
            given: 1,
        };
        core.keep_open_message(&second, moved(), given, OpenNote::Passing)
            .await
            .unwrap_err();
        assert_eq!(kept(&core).await, (1, 1));
        keep(&core, &second, moved(), part("second")).await.unwrap();
        assert_eq!(kept(&core).await, (2, 2));
        core.delete_all_local_data().await.unwrap();
        assert_eq!(kept(&core).await, (0, 0));
    }

    /// Whether a power cut could take what a message at rest holds.
    #[tokio::test]
    async fn a_message_at_rest_is_on_stable_storage() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        let log = {
            let mut log = core.paths.db_file().into_os_string();
            log.push("-wal");
            PathBuf::from(log)
        };
        let logged = || std::fs::metadata(&log).map_or(0, |log| log.len());
        // How each change of a note was committed: 1 is NORMAL, 2 is FULL.
        core.db
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TEMP TABLE levels (level INTEGER);
                     CREATE TEMP TRIGGER noted AFTER INSERT ON main.open_messages
                     BEGIN INSERT INTO levels SELECT synchronous FROM pragma_synchronous; END;
                     CREATE TEMP TRIGGER again AFTER UPDATE ON main.open_messages
                     BEGIN INSERT INTO levels SELECT synchronous FROM pragma_synchronous; END;
                     CREATE TEMP TRIGGER gone AFTER DELETE ON main.open_messages
                     BEGIN INSERT INTO levels SELECT synchronous FROM pragma_synchronous; END;",
                )?;
                // From its start, the log grows with each change.
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
                Ok(())
            })
            .await
            .unwrap();
        let levels = || {
            core.db.write(|conn| {
                let levels = conn
                    .prepare("SELECT level FROM levels ORDER BY rowid")?
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                conn.execute("DELETE FROM levels", [])?;
                Ok(levels)
            })
        };
        let settled = || {
            core.db.read(|conn| {
                Ok(
                    conn.query_row("SELECT settled FROM open_messages", [], |row| {
                        row.get::<_, bool>(0)
                    })?,
                )
            })
        };
        let key = core.open_message();
        let note =
            |message, kind| core.keep_open_message(&key, message, OpenParts::default(), kind);

        note(Some(message("Hello", &[])), OpenNote::Passing)
            .await
            .unwrap();
        assert_eq!(levels().await.unwrap(), [1]);
        assert!(!settled().await.unwrap());
        // The same again, now that the message rests.
        let before = logged();
        note(Some(message("Hello", &[])), OpenNote::Settled)
            .await
            .unwrap();
        assert!(logged() > before, "what changes nothing isn't synced");
        assert_eq!(levels().await.unwrap(), [2]);
        assert!(settled().await.unwrap());

        // Cleared, it is gone for good at once: a second time changes nothing.
        let before = logged();
        note(None, OpenNote::Passing).await.unwrap();
        assert!(logged() > before);
        assert_eq!(levels().await.unwrap(), [2]);
    }

    #[tokio::test]
    async fn an_answer_being_written_notes_the_message_id_it_answers() {
        let temp = tempfile::tempdir().unwrap();
        let core = first_start(temp.path()).await;
        let answered = core
            .db
            .write(|conn| {
                let (_, id) = testutil::seed_message(conn, "ben@example.test", "Plans", false);
                conn.execute(
                    "UPDATE messages SET message_id = 'plans@example.test' WHERE id = ?1",
                    [id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        let mut answer = message("Yes", &[]);
        answer.draft.mode = "reply".into();
        answer.draft.in_reply_to_message_id = Some(answered);
        keep(&core, &core.open_message(), Some(answer), Vec::new())
            .await
            .unwrap();
        let noted = core
            .db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT message_json FROM open_messages", [], |row| {
                        row.get::<_, String>(0)
                    })?,
                )
            })
            .await
            .unwrap();
        let noted: OpenMessage = serde_json::from_str(&noted).unwrap();
        assert_eq!(noted.draft.in_reply_to_message_id, Some(answered));
        assert_eq!(
            noted.draft.in_reply_to_header.as_deref(),
            Some("plans@example.test")
        );

        // As a start over leaves it, the number is gone.
        core.db
            .write(|conn| without_other_mail(conn))
            .await
            .unwrap();
        drop(core);
        let core = start(temp.path()).await;
        let id = drafts(&core).await[0].0;
        let headers = core
            .db
            .read(move |conn| repo::messages::draft_reply_headers(conn, id))
            .await
            .unwrap();
        let plans = "plans@example.test".to_owned();
        assert_eq!(headers, (vec![plans.clone()], Some(plans)));
    }

    /// As one of a later version may be.
    #[tokio::test]
    async fn a_message_that_cannot_be_read_keeps_its_files() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("plan.txt");
        std::fs::write(&file, "the plan").unwrap();
        let core = first_start(temp.path()).await;
        let key = core.open_message();
        keep(&core, &key, Some(message("Hello", &[&file])), Vec::new())
            .await
            .unwrap();
        let change = |sql: &'static str| {
            let db = core.db.clone();
            async move {
                db.write(move |conn| Ok(conn.execute_batch(sql)?))
                    .await
                    .unwrap();
            }
        };
        change("UPDATE open_messages SET message_json = 'x' || message_json").await;
        drop(core);
        let core = start(temp.path()).await;
        assert!(drafts(&core).await.is_empty());
        assert_eq!(kept(&core).await, (1, 0));
        assert_eq!(staged(&core).len(), 1);
        core.db
            .write(|conn| {
                // Written before a field was there.
                conn.execute(
                    "UPDATE open_messages SET message_json =
                         json_remove(substr(message_json, 2), '$.missingFiles', '$.draft.mode')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(core);
        let core = start(temp.path()).await;
        let saved = drafts(&core).await;
        assert_eq!(saved.len(), 1);
        let draft = core.get_draft(saved[0].0).await.unwrap();
        assert_eq!(draft.attachments.len(), 1);
    }
}
