//! The files of the message a draft forwards that weren't here yet when it
//! was saved: which those are, getting them once the draft opens again, and
//! why one couldn't be had.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, params};

use crate::Core;
use crate::attachment_cache::AttachmentHold;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::jmap::sync::DOWNLOAD_REFUSED;
use crate::models::{MessageDetail, MissingFile};
use crate::sync::body_failures::BodyFailure;
use crate::sync::pop3::MISSING_ORIGINAL;

/// A file of a forwarded message, here now.
pub struct FetchedFile {
    pub path: PathBuf,
    pub filename: String,
    pub size: u64,
    /// The file is the caller's, and goes when this is dropped. Otherwise it
    /// is the app's copy of the attachment.
    pub temporary: Option<tempfile::TempPath>,
    /// Keeps the app's copy here for as long as the caller uses it.
    pub held: Option<AttachmentHold>,
}

/// Why a missing file couldn't be fetched, as far as the user does something
/// else about each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhyMissing {
    /// The account needs a sign-in first.
    SignIn,
    /// The server couldn't be reached.
    Unreachable,
    /// The server was reached and didn't send it, or this device couldn't
    /// read or keep it. It may come later.
    Failed,
    /// The original is gone from here, its server said that it doesn't have
    /// the file, or it was imported and its file is lost.
    Gone,
}

impl WhyMissing {
    fn of(error: &CoreError, signed_out: bool) -> Self {
        if is_gone(error) {
            return Self::Gone;
        }
        if signed_out || needs_sign_in(error) {
            return Self::SignIn;
        }
        match BodyFailure::of(error) {
            BodyFailure::Unreachable => Self::Unreachable,
            BodyFailure::Failed => Self::Failed,
        }
    }
}

/// Whether an error says that the server doesn't have the file: a POP3 server
/// no longer lists the message, and a JMAP server answers 404 for a blob it
/// doesn't have (RFC 8620 section 6.2). A worker's error comes as its words.
/// Any other "not found" may only be for now, as for mail just moved, whose
/// new place on the server isn't known yet.
fn is_gone(error: &CoreError) -> bool {
    let no_blob = |reason: &str| {
        reason
            .strip_prefix(DOWNLOAD_REFUSED)
            .is_some_and(|status| status.starts_with("404"))
    };
    match error {
        CoreError::NotFound(what) => what == MISSING_ORIGINAL,
        CoreError::Jmap(reason) => no_blob(reason),
        CoreError::Other(words) => match words.split_once(": ") {
            Some(("not found", what)) => what == MISSING_ORIGINAL,
            Some(("jmap error", reason)) => no_blob(reason),
            _ => false,
        },
        _ => false,
    }
}

fn needs_sign_in(error: &CoreError) -> bool {
    match error {
        CoreError::NeedsReauth | CoreError::Auth(_) => true,
        CoreError::NotConnected(error) => needs_sign_in(error),
        CoreError::Other(words) => {
            *words == CoreError::NeedsReauth.to_string() || words.starts_with("auth failed: ")
        }
        _ => false,
    }
}

/// Where a missing file is now. Mail stored again since the draft was saved
/// has other ids, so the message is found by its Message-ID then, and the
/// file by its name and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Message(i64),
    Attachment(i64),
}

fn find(conn: &Connection, file: &MissingFile) -> Result<Option<Found>> {
    // An id may be another message's by now.
    let same = conn
        .query_row(
            "SELECT 1 FROM messages
             WHERE id = ?1 AND (?2 IS NULL OR message_id IS ?2)",
            params![file.message_id, file.header_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    let mut messages = Vec::new();
    // A draft is no original: its own files that went with a mailbox no
    // longer shared are kept under its id, and only their names are left.
    if same && (file.attachment_id.is_some() || !is_draft(conn, file.message_id)?) {
        messages.push(file.message_id);
    }
    if let Some(header_id) = &file.header_id {
        // By account, as the index is.
        let mut statement = conn.prepare(
            "SELECT m.id FROM accounts a
             JOIN messages m ON m.account_id = a.id AND m.message_id = ?1
             WHERE m.id != ?2 AND m.is_draft = 0
             ORDER BY m.id",
        )?;
        for id in statement.query_map(params![header_id, file.message_id], |row| row.get(0))? {
            messages.push(id?);
        }
    }
    let Some(attachment_id) = file.attachment_id else {
        return Ok(messages.first().copied().map(Found::Message));
    };
    // A file the composer attached to a message sent from here.
    if attachment_id < 0 {
        let staged = conn
            .query_row(
                "SELECT 1 FROM draft_attachments WHERE id = ?1 AND draft_id = ?2",
                params![attachment_id.saturating_neg(), file.message_id],
                |_| Ok(()),
            )
            .optional()?;
        if same && staged.is_some() {
            return Ok(Some(Found::Attachment(attachment_id)));
        }
    }
    let mut statement = conn.prepare(
        "SELECT id FROM attachments
         WHERE message_id = ?1 AND filename IS ?2
         ORDER BY id != ?3, size IS NOT ?4, id
         LIMIT 1",
    )?;
    for message_id in messages {
        let found = statement
            .query_row(
                params![message_id, file.filename, attachment_id, file.size],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = found {
            return Ok(Some(Found::Attachment(id)));
        }
    }
    Ok(None)
}

fn is_draft(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT is_draft FROM messages WHERE id = ?1",
            [message_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// Where what was found comes from.
#[derive(Default)]
struct Origin {
    /// Its account waits for a sign-in.
    signed_out: bool,
    /// Its account has no server, so the file here is the only one.
    local: bool,
    /// The file here of its whole message.
    original: Option<String>,
}

impl Origin {
    fn of(conn: &Connection, place: &Found) -> Result<Self> {
        let sql = match place {
            Found::Message(_) => {
                "SELECT a.sync_state IS 'needs_reauth', a.mail_protocol IS 'local', m.raw_path
                 FROM messages m
                 JOIN accounts a ON a.id = m.account_id WHERE m.id = ?1"
            }
            Found::Attachment(_) => {
                "SELECT a.sync_state IS 'needs_reauth', a.mail_protocol IS 'local', m.raw_path
                 FROM attachments f
                 JOIN messages m ON m.id = f.message_id
                 JOIN accounts a ON a.id = m.account_id WHERE f.id = ?1"
            }
        };
        let (Found::Message(id) | Found::Attachment(id)) = place;
        Ok(conn
            .query_row(sql, [id], |row| {
                Ok(Self {
                    signed_out: row.get(0)?,
                    local: row.get(1)?,
                    original: row.get(2)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    /// Whether nothing can bring the message any more.
    async fn is_lost(&self) -> bool {
        self.local
            && match &self.original {
                Some(path) => !tokio::fs::try_exists(path).await.unwrap_or(true),
                None => true,
            }
    }
}

impl Core {
    /// The message whose text `missing` stands for, if this device still has it.
    pub async fn original_of(&self, missing: &MissingFile) -> Option<i64> {
        match self.place_of(missing).await {
            Ok(Some(Found::Message(id))) => Some(id),
            _ => None,
        }
    }

    async fn place_of(&self, missing: &MissingFile) -> Result<Option<Found>> {
        let looked_for = missing.clone();
        self.db.read(move |conn| find(conn, &looked_for)).await
    }

    /// The message whose text `missing` stands for, once all of it is on this
    /// device, for as long as its download takes. A download that failed
    /// before isn't tried once more unless `again`.
    pub async fn fetch_original_text(
        &self,
        missing: &MissingFile,
        again: bool,
    ) -> std::result::Result<MessageDetail, WhyMissing> {
        let id = match self.place_of(missing).await {
            Ok(Some(Found::Message(id))) => id,
            Ok(_) => return Err(WhyMissing::Gone),
            Err(error) => {
                tracing::warn!(%error, "the original of a message could not be looked for");
                return Err(WhyMissing::Failed);
            }
        };
        if again {
            self.forget_body_failure(id);
        }
        let error = match self.wait_for_body(id).await {
            Ok(detail) if detail.body_state == "cached" => return Ok(detail),
            Ok(detail) => match detail.body_failure {
                Some(BodyFailure::Unreachable) => CoreError::Offline,
                // Its account has nothing running that could ask for it.
                Some(BodyFailure::Failed) | None => {
                    CoreError::Other("the text could not be downloaded".into())
                }
            },
            Err(error) => error,
        };
        tracing::warn!(%error, "the text of an original could not be fetched");
        // It may have been deleted meanwhile.
        if matches!(self.place_of(missing).await, Ok(None)) {
            return Err(WhyMissing::Gone);
        }
        Err(self.why_missing(&error, Some(Found::Message(id))).await)
    }

    /// Gets each of `files`, downloading what isn't here. One that holds
    /// others, such as a winmail.dat, comes as those (#257). The answers are
    /// in the order asked, and the log has the errors.
    /// [`Self::fetch_original_text`] gets a text, which is no file.
    pub async fn fetch_missing_files(
        &self,
        files: Vec<MissingFile>,
    ) -> Vec<(
        MissingFile,
        std::result::Result<Vec<FetchedFile>, WhyMissing>,
    )> {
        let mut found = Vec::with_capacity(files.len());
        for file in files.into_iter().filter(|file| !file.is_text()) {
            let looked_for = file.clone();
            let place = self.db.read(move |conn| find(conn, &looked_for)).await;
            found.push((file, place));
        }
        // Whole messages come together, over one connection.
        let messages: Vec<i64> = found
            .iter()
            .filter_map(|(_, place)| match place {
                Ok(Some(Found::Message(id))) => Some(*id),
                _ => None,
            })
            .collect();
        let mut originals: HashMap<i64, Result<tempfile::TempPath>> = if messages.is_empty() {
            HashMap::new()
        } else {
            self.forwarded_originals(messages)
                .await
                .into_iter()
                .collect()
        };
        let mut fetched = Vec::with_capacity(found.len());
        for (file, place) in found {
            let account = place.as_ref().ok().copied().flatten();
            let result = match place {
                Ok(None) => {
                    tracing::warn!("the original of a file of a forwarded message is gone");
                    fetched.push((file, Err(WhyMissing::Gone)));
                    continue;
                }
                Ok(Some(Found::Message(id))) => match originals.remove(&id) {
                    Some(Ok(path)) => whole_message(&file, path).await,
                    Some(Err(error)) => Err(error),
                    None => Err(CoreError::NotFound("the original message".into())),
                },
                Ok(Some(Found::Attachment(id))) => self.original_attachment(id, &file).await,
                Err(error) => Err(error),
            };
            let result = match result {
                Ok(files) => Ok(files),
                Err(error) => {
                    tracing::warn!(%error, "a file of a forwarded message could not be fetched");
                    Err(self.why_missing(&error, account).await)
                }
            };
            fetched.push((file, result));
        }
        fetched
    }

    async fn why_missing(&self, error: &CoreError, place: Option<Found>) -> WhyMissing {
        let origin = match place {
            Some(place) => self.db.read(move |conn| Origin::of(conn, &place)).await,
            None => Ok(Origin::default()),
        }
        .unwrap_or_default();
        if origin.is_lost().await {
            return WhyMissing::Gone;
        }
        WhyMissing::of(error, origin.signed_out)
    }

    async fn original_attachment(&self, id: i64, file: &MissingFile) -> Result<Vec<FetchedFile>> {
        let listed = if id < 0 {
            Vec::new()
        } else {
            self.files_inside(id).await?
        };
        let mut parts: Vec<(i64, Option<String>)> = listed
            .into_iter()
            .map(|part| (part.id, part.filename))
            .collect();
        if parts.is_empty() {
            parts.push((id, file.filename.clone()));
        }
        let mut fetched = Vec::with_capacity(parts.len());
        for (id, filename) in parts {
            let held = self.hold_attachment(id);
            let path = PathBuf::from(self.get_attachment(id).await?);
            fetched.push(FetchedFile {
                size: tokio::fs::metadata(&path).await?.len(),
                path,
                filename: filename.unwrap_or_else(|| "attachment".into()),
                temporary: None,
                held: Some(held),
            });
        }
        Ok(fetched)
    }

    /// The files of the message it forwards that draft `draft_id` was saved
    /// without.
    pub async fn missing_files(&self, draft_id: i64) -> Result<Vec<MissingFile>> {
        self.db
            .read(move |conn| repo::draft_gaps::missing_files(conn, draft_id))
            .await
    }
}

async fn whole_message(file: &MissingFile, path: tempfile::TempPath) -> Result<Vec<FetchedFile>> {
    Ok(vec![FetchedFile {
        path: path.to_path_buf(),
        filename: file.name(),
        size: tokio::fs::metadata(&path).await?.len(),
        temporary: Some(path),
        held: None,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::db::testutil;
    use crate::models::{QueueSendArgs, SaveDraftArgs, UnfinishedRecipients};
    use std::path::Path;

    async fn start(dir: &Path) -> Core {
        let core = Core::start_mail_ui(Paths::for_tests(dir)).await.unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        core
    }

    /// Message `id` with a file already downloaded to `path`.
    async fn original(core: &Core, id: i64, path: &Path) {
        let path = path.to_string_lossy().into_owned();
        core.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO threads (id, account_id, subject_norm) VALUES (?1, 1, 'Report')",
                    [id],
                )?;
                conn.execute(
                    "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id,
                                           subject, date)
                     VALUES (?1, 1, 1, ?1, 'report@example.test', 'Report', 1)",
                    [id],
                )?;
                for (name, size) in [("report.pdf", 9), ("report.pdf", 6), ("notes.txt", 6)] {
                    conn.execute(
                        "INSERT INTO attachments (message_id, part_id, filename, mime_type,
                                                  size, file_path)
                         VALUES (?1, ?2, ?3, 'application/octet-stream', ?2, ?4)",
                        params![id, size, name, path],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn second_file(core: &Core, message_id: i64) -> MissingFile {
        core.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT id FROM attachments WHERE message_id = ?1 AND size = 6
                     ORDER BY id LIMIT 1",
                    [message_id],
                    |row| {
                        Ok(MissingFile {
                            message_id,
                            header_id: None,
                            attachment_id: Some(row.get(0)?),
                            filename: Some("report.pdf".into()),
                            size: Some(6),
                            text_beside: None,
                        })
                    },
                )?)
            })
            .await
            .unwrap()
    }

    fn forward(draft_id: Option<i64>) -> SaveDraftArgs {
        SaveDraftArgs {
            draft_id,
            account_id: 1,
            from: None,
            to: vec![crate::models::Address {
                name: None,
                email: "ben@example.test".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Fwd: Report".into(),
            body_text: "Have a look.".into(),
            body_html: None,
            mode: "forward".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        }
    }

    async fn uploads(core: &Core) -> i64 {
        core.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM pending_actions
                     WHERE kind = 'save_draft' AND state = 'pending'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// A forward saved before the original's files are here remembers them,
    /// stays on this device and isn't sent, also after a restart, until it
    /// is saved with them or without.
    #[tokio::test]
    async fn a_forward_saved_without_its_files_waits_for_them() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("report.pdf");
        std::fs::write(&file, "report").unwrap();
        let core = start(temp.path()).await;
        core.db
            .write(|conn| {
                conn.execute("UPDATE accounts SET mail_protocol = 'jmap'", [])?;
                Ok(())
            })
            .await
            .unwrap();
        original(&core, 50, &file).await;
        let missing = second_file(&core, 50).await;
        let id = core
            .save_incomplete_draft(
                forward(None),
                UnfinishedRecipients::default(),
                vec![missing.clone()],
            )
            .await
            .unwrap();
        assert_eq!(uploads(&core).await, 0);

        let kept = core.missing_files(id).await.unwrap();
        assert_eq!(
            kept,
            [MissingFile {
                header_id: Some("report@example.test".into()),
                ..missing
            }]
        );
        let send = || QueueSendArgs {
            draft_id: id,
            send_at: None,
            remind_at: None,
        };
        let refused = core.queue_send(send()).await.unwrap_err();
        assert!(refused.to_string().contains("report.pdf"), "{refused}");

        let fetched = core.fetch_missing_files(kept).await;
        assert_eq!(fetched.len(), 1);
        let files = fetched[0].1.as_ref().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename, "report.pdf");
        assert_eq!(std::fs::read(&files[0].path).unwrap(), b"report");

        // Saved with the file, or once the person took it out, it lacks none.
        core.save_draft(forward(Some(id))).await.unwrap();
        assert!(core.missing_files(id).await.unwrap().is_empty());
        assert_eq!(uploads(&core).await, 1);
        core.queue_send(send()).await.unwrap();
    }

    #[test]
    fn a_missing_file_says_what_the_user_can_do() {
        for (error, why) in [
            (
                CoreError::NotFound(MISSING_ORIGINAL.into()),
                WhyMissing::Gone,
            ),
            // The message was moved and has no UID yet.
            (
                CoreError::NotFound("remote attachment location".into()),
                WhyMissing::Failed,
            ),
            // The account's worker is being replaced.
            (CoreError::NotFound("account 1".into()), WhyMissing::Failed),
            (
                CoreError::Jmap(format!("{DOWNLOAD_REFUSED}404 Not Found")),
                WhyMissing::Gone,
            ),
            (
                CoreError::Jmap(format!("{DOWNLOAD_REFUSED}503 Service Unavailable")),
                WhyMissing::Failed,
            ),
            (CoreError::NeedsReauth, WhyMissing::SignIn),
            (CoreError::Auth("refused".into()), WhyMissing::SignIn),
            (CoreError::Offline, WhyMissing::Unreachable),
            (
                CoreError::Imap("connect 127.0.0.1:1143: Connection refused".into()),
                WhyMissing::Unreachable,
            ),
            (CoreError::Mime("no such part".into()), WhyMissing::Failed),
        ] {
            assert_eq!(WhyMissing::of(&error, false), why, "{error}");
            let words = CoreError::Other(error.to_string());
            assert_eq!(WhyMissing::of(&words, false), why, "{error}");
        }
        // A signed-out account is asked for its sign-in first, unless the file
        // is gone in any case.
        assert_eq!(
            WhyMissing::of(&CoreError::Offline, true),
            WhyMissing::SignIn
        );
        assert_eq!(
            WhyMissing::of(&CoreError::NotFound(MISSING_ORIGINAL.into()), true),
            WhyMissing::Gone
        );
    }

    /// A draft moved out of a mailbox no longer shared keeps only the names of
    /// files that were on its server. The draft itself isn't their original.
    #[tokio::test]
    async fn a_file_lost_with_a_shared_mailbox_is_gone() {
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        let mut lost = MissingFile {
            message_id: 0,
            header_id: None,
            attachment_id: None,
            filename: Some("report.pdf".into()),
            size: None,
            text_beside: None,
        };
        lost.message_id = core
            .save_incomplete_draft(forward(None), UnfinishedRecipients::default(), Vec::new())
            .await
            .unwrap();
        let looked_for = lost.clone();
        let place = core.db.read(move |conn| find(conn, &looked_for)).await;
        assert_eq!(place.unwrap(), None, "the draft is no original");
        let fetched = core.fetch_missing_files(vec![lost]).await;
        assert_eq!(fetched[0].1.as_ref().err(), Some(&WhyMissing::Gone));
    }

    /// Imported mail has no server, so nothing brings it once its file here is
    /// gone.
    #[tokio::test]
    async fn imported_mail_whose_file_is_lost_is_gone() {
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        original(&core, 50, &temp.path().join("not-here.pdf")).await;
        let kept = temp.path().join("original.eml");
        std::fs::write(&kept, "Subject: Report\r\n\r\nNo files.\r\n").unwrap();
        let raw_path = kept.to_string_lossy().into_owned();
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE accounts
                     SET mail_protocol = 'local', email = NULL, provider = NULL, auth_kind = NULL,
                         username = NULL, incoming_host = NULL, incoming_port = NULL,
                         smtp_host = NULL, smtp_port = NULL, settings_json = NULL",
                    [],
                )?;
                conn.execute("UPDATE messages SET raw_path = ?1", [raw_path])?;
                Ok(())
            })
            .await
            .unwrap();
        let file = second_file(&core, 50).await;
        let whole = MissingFile {
            attachment_id: None,
            ..file.clone()
        };
        let unread = core.fetch_missing_files(vec![file.clone()]).await;
        assert_eq!(unread[0].1.as_ref().err(), Some(&WhyMissing::Failed));

        std::fs::remove_file(&kept).unwrap();
        for (file, answer) in core.fetch_missing_files(vec![file, whole]).await {
            assert_eq!(answer.err(), Some(WhyMissing::Gone), "{file:?}");
        }
    }

    /// The text of the message a reply or forward shows is missing in its
    /// draft as a file is, and is never taken for the message as a file.
    #[tokio::test]
    async fn a_draft_that_lacks_a_text_waits_for_it() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("report.pdf");
        std::fs::write(&path, "report").unwrap();
        let core = start(temp.path()).await;
        original(&core, 50, &path).await;
        let text = MissingFile::text_of(50, vec!["report.pdf".into()]);
        let id = core
            .save_incomplete_draft(
                forward(None),
                UnfinishedRecipients::default(),
                vec![text.clone()],
            )
            .await
            .unwrap();
        let kept = core.missing_files(id).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text_beside, text.text_beside);
        assert_eq!(kept[0].header_id.as_deref(), Some("report@example.test"));
        assert!(core.fetch_missing_files(kept.clone()).await.is_empty());
        let refused = core
            .queue_send(QueueSendArgs {
                draft_id: id,
                send_at: None,
                remind_at: None,
            })
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("text of the original"));

        // The account has no worker to ask for it.
        let failed = core.fetch_original_text(&kept[0], false).await;
        assert_eq!(failed.err(), Some(WhyMissing::Failed));
        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'cached' WHERE id = 50",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let here = core.fetch_original_text(&kept[0], false).await;
        assert_eq!(here.unwrap().id, 50);
        core.db
            .write(|conn| {
                conn.execute("DELETE FROM messages WHERE id = 50", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let gone = core.fetch_original_text(&kept[0], true).await;
        assert_eq!(gone.err(), Some(WhyMissing::Gone));

        // As earlier versions noted a file.
        let earlier = r#"{"messageId":50,"headerId":null,"attachmentId":null,"filename":"Plan.eml","size":null}"#;
        let earlier: MissingFile = serde_json::from_str(earlier).unwrap();
        assert!(!earlier.is_text());
        assert!(
            !serde_json::to_string(&earlier)
                .unwrap()
                .contains("textBeside")
        );
    }

    /// Mail stored again has other ids. The file is still found, by its
    /// message's Message-ID, its name and its size. It is gone only once
    /// its message is.
    #[tokio::test]
    async fn a_missing_file_is_found_in_mail_stored_again() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("report.pdf");
        std::fs::write(&path, "report").unwrap();
        let core = start(temp.path()).await;
        original(&core, 50, &path).await;
        let missing = MissingFile {
            header_id: Some("report@example.test".into()),
            ..second_file(&core, 50).await
        };
        let found = |file: MissingFile| {
            let core = &core;
            async move { core.db.read(move |conn| find(conn, &file)).await.unwrap() }
        };
        assert_eq!(
            found(missing.clone()).await,
            missing.attachment_id.map(Found::Attachment)
        );
        let whole = MissingFile {
            attachment_id: None,
            filename: Some("Report.eml".into()),
            ..missing.clone()
        };
        assert_eq!(found(whole.clone()).await, Some(Found::Message(50)));

        // The copy here is lost, and the account has no worker to ask for it.
        std::fs::remove_file(&path).unwrap();
        let later = core.fetch_missing_files(vec![missing.clone()]).await;
        assert_eq!(later[0].1.as_ref().err(), Some(&WhyMissing::Failed));

        core.db
            .write(|conn| {
                conn.execute("DELETE FROM messages WHERE id = 50", [])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(found(missing.clone()).await, None);
        let gone = core.fetch_missing_files(vec![missing.clone()]).await;
        assert_eq!(gone[0].1.as_ref().err(), Some(&WhyMissing::Gone));

        // Another message has the id now, and the original one of its own.
        original(&core, 70, &path).await;
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id,
                                           subject, date)
                     VALUES (50, 1, 1, 70, 'other@example.test', 'Other', 2)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO attachments (id, message_id, part_id, filename, size)
                     VALUES (900, 50, '1', 'report.pdf', 6)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let again = second_file(&core, 70).await;
        assert_eq!(
            found(missing).await,
            again.attachment_id.map(Found::Attachment)
        );
        assert_eq!(found(whole).await, Some(Found::Message(70)));
    }
}
