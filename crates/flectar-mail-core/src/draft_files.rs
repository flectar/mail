//! The files that the composer attached to a draft, as the reader shows
//! them. These files are in the app's staging area until the draft is
//! sent, not in the `attachments` table. They replace the attachments that
//! sync stored for the draft, as in `get_draft`.

use crate::Core;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{AttachmentMeta, MessageDetail};

/// The `id` that a file of a draft has in an [`AttachmentMeta`]: the negative
/// `id` of its `draft_attachments` row. The ids of synced attachments are
/// positive, thus the two kinds do not mix.
pub(crate) fn staged_file_id(row_id: i64) -> i64 {
    -row_id
}

/// The `draft_attachments` row of an attachment `id`, if it is a file of a
/// draft.
pub(crate) fn staged_row_id(attachment_id: i64) -> Option<i64> {
    (attachment_id < 0).then(|| attachment_id.saturating_neg())
}

impl Core {
    /// The files that the composer or an agent attached to draft `draft_id`.
    /// The app and the agent view show them with the same `id`.
    pub(crate) async fn staged_files(&self, draft_id: i64) -> Result<Vec<AttachmentMeta>> {
        let staged = self
            .db
            .read(move |conn| repo::messages::staged_attachments(conn, draft_id))
            .await?;
        let mut files = Vec::with_capacity(staged.len());
        for file in staged {
            let size = tokio::fs::metadata(&file.file_path)
                .await
                .ok()
                .map(|metadata| i64::try_from(metadata.len()).unwrap_or(i64::MAX));
            files.push(AttachmentMeta {
                id: staged_file_id(file.id),
                mime_type: Some(
                    file.mime_type
                        .unwrap_or_else(|| crate::queue::mime_guess_from_name(&file.filename)),
                ),
                filename: Some(crate::mime::shown_attachment_name(&file.filename)),
                size,
                is_inline: false,
                in_body: false,
                holds_files: false,
                inside_message: false,
            });
        }
        Ok(files)
    }

    /// Give each draft in `messages` the files that the composer attached to
    /// it. These files replace the files that sync stored for the draft. The
    /// parts that the body shows stay, thus call this after
    /// `mark_shown_attachments`.
    pub(crate) async fn show_draft_files(&self, messages: &mut [MessageDetail]) -> Result<()> {
        for message in messages.iter_mut().filter(|message| message.is_draft) {
            let staged = self.staged_files(message.id).await?;
            if staged.is_empty() {
                continue;
            }
            message.attachments.retain(|attachment| attachment.in_body);
            message.attachments.extend(staged);
        }
        Ok(())
    }

    /// The path of the file of a draft with this `draft_attachments` row.
    /// Only a file in the app's staging area is given.
    pub(crate) async fn staged_file_path(&self, row_id: i64) -> Result<String> {
        let path = self
            .db
            .read(move |conn| repo::messages::staged_attachment_path(conn, row_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("attachment {}", staged_file_id(row_id))))?;
        let root = tokio::fs::canonicalize(self.paths.draft_attachments_dir()).await?;
        let path = tokio::fs::canonicalize(&path).await?;
        if !path.starts_with(&root) {
            return Err(CoreError::Other(
                "refusing to open a draft file outside the staging area".into(),
            ));
        }
        Ok(path.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::db::testutil;
    use crate::models::{DraftAttachmentIn, ListOrder, SaveDraftArgs, View};
    use crate::{Core, MessagePageRequest};
    use std::path::Path;

    #[test]
    fn the_ids_of_draft_files_do_not_mix_with_synced_ones() {
        assert_eq!(staged_file_id(7), -7);
        assert_eq!(staged_row_id(staged_file_id(7)), Some(7));
        assert_eq!(staged_row_id(7), None);
        assert_eq!(staged_row_id(0), None);
    }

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

    /// A draft of account 1 with the files at `files`.
    fn draft(draft_id: Option<i64>, files: Vec<DraftAttachmentIn>) -> SaveDraftArgs {
        SaveDraftArgs {
            draft_id,
            account_id: 1,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Offer".into(),
            body_text: "The offer and the plan.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: files,
            request_read_receipt: false,
            importance: Default::default(),
        }
    }

    /// Two files on the computer, as the composer attaches them.
    fn two_files(dir: &Path) -> Vec<DraftAttachmentIn> {
        ["offer.pdf", "plan.txt"]
            .into_iter()
            .map(|name| {
                let path = dir.join(name);
                std::fs::write(&path, format!("The {name} file")).unwrap();
                DraftAttachmentIn {
                    file_path: path.to_string_lossy().into_owned(),
                    filename: name.into(),
                    mime_type: None,
                }
            })
            .collect()
    }

    async fn save(core: &Core, args: SaveDraftArgs) -> i64 {
        core.save_draft(args).await.unwrap()
    }

    /// The paperclip, the name and the type of the first file, and the count
    /// of files of the draft in the list of messages and in the list of
    /// conversations.
    async fn listed(core: &Core) -> [(bool, Option<String>, i64); 2] {
        let page = MessagePageRequest {
            cursor: None,
            limit: 10,
            order: ListOrder::NewestFirst,
        };
        let messages = core
            .list_messages(View::Drafts, None, None, None, None, page)
            .await
            .unwrap()
            .messages;
        let threads = core
            .list_threads(View::Drafts, None, None, None, None, (None, 10))
            .await
            .unwrap()
            .threads;
        let [message] = &messages[..] else {
            panic!("{} drafts", messages.len())
        };
        let [thread] = &threads[..] else {
            panic!("{} conversations", threads.len())
        };
        let name = |file: &Option<AttachmentMeta>| {
            file.as_ref().map(|f| {
                format!(
                    "{} {}",
                    f.filename.clone().unwrap(),
                    f.mime_type.clone().unwrap()
                )
            })
        };
        [
            (
                message.has_attachments,
                name(&message.first_attachment),
                message.attachment_total,
            ),
            (
                thread.has_attachments,
                name(&thread.first_attachment),
                thread.attachment_total,
            ),
        ]
    }

    /// The names of the files that the reader shows for the draft, and the
    /// text of each file as the reader opens it.
    async fn shown(core: &Core, draft_id: i64) -> Vec<(String, String)> {
        let message = core.get_body(draft_id).await.unwrap();
        let thread = core.get_thread(message.thread_id).await.unwrap();
        let in_thread = thread.messages.iter().find(|m| m.id == draft_id).unwrap();
        let names = |files: &[AttachmentMeta]| {
            files
                .iter()
                .map(|file| (file.id, file.filename.clone().unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&message.attachments), names(&in_thread.attachments));
        let mut files = Vec::new();
        for (id, name) in names(&message.attachments) {
            let path = core.get_attachment(id).await.unwrap();
            files.push((name, std::fs::read_to_string(path).unwrap()));
        }
        files
    }

    async fn found(core: &Core, query: &str) -> usize {
        core.search(query.into(), None, 10).await.unwrap().len()
    }

    #[tokio::test]
    async fn the_files_of_a_draft_show_before_the_composer_opens() {
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        let draft_id = save(&core, draft(None, two_files(temp.path()))).await;

        let first = Some("offer.pdf application/pdf".to_owned());
        assert_eq!(
            listed(&core).await,
            [(true, first.clone(), 2), (true, first, 2)]
        );
        assert_eq!(
            shown(&core, draft_id).await,
            [
                ("offer.pdf".to_owned(), "The offer.pdf file".to_owned()),
                ("plan.txt".to_owned(), "The plan.txt file".to_owned()),
            ]
        );
        assert_eq!(found(&core, "has:attachment").await, 1);
        assert_eq!(found(&core, "filename:plan").await, 1);
    }

    /// The list, the reader and the agent view give a file of a draft the same
    /// `id`, also when a synced attachment has the `id` of its row.
    #[tokio::test]
    async fn a_file_of_a_draft_has_one_id_in_the_app_and_the_agent_view() {
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        let draft_id = save(&core, draft(None, two_files(temp.path()))).await;
        let rows = core
            .db
            .write(move |conn| {
                let rows = repo::messages::staged_attachments(conn, draft_id)?
                    .into_iter()
                    .map(|file| file.id)
                    .collect::<Vec<_>>();
                let (_, received) =
                    testutil::seed_message(conn, "dana@partner.example", "Other", false);
                conn.execute(
                    "INSERT INTO attachments (id, message_id, filename, is_inline)
                     VALUES (?1, ?2, 'other.pdf', 0)",
                    [rows[0], received],
                )?;
                Ok(rows)
            })
            .await
            .unwrap();
        let expected = rows.into_iter().map(staged_file_id).collect::<Vec<_>>();

        let ids = |message: &MessageDetail| {
            let files = message.attachments.iter();
            files.map(|file| file.id).collect::<Vec<_>>()
        };
        let read = core.get_body(draft_id).await.unwrap();
        assert_eq!(ids(&read), expected);
        assert_eq!(ids(&core.stored_message(draft_id).await.unwrap()), expected);
        let thread = core.stored_thread_messages(read.thread_id).await.unwrap();
        let in_thread = thread.iter().find(|m| m.id == draft_id).unwrap();
        assert_eq!(ids(in_thread), expected);
        let listed = core
            .db
            .read(move |conn| repo::threads::get_message_summaries(conn, &[draft_id]))
            .await
            .unwrap();
        let first = listed[0].first_attachment.as_ref().unwrap();
        assert_eq!(first.id, expected[0]);

        let path = core.get_attachment(expected[0]).await.unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "The offer.pdf file");
    }

    #[tokio::test]
    async fn a_file_removed_in_the_composer_goes_from_the_list() {
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        let draft_id = save(&core, draft(None, two_files(temp.path()))).await;

        // The composer opens the draft, and the user removes the offer.
        let mut opened = core.get_draft(draft_id).await.unwrap();
        opened
            .attachments
            .retain(|file| file.filename == "plan.txt");
        save(&core, opened).await;
        let plan = Some("plan.txt text/plain".to_owned());
        assert_eq!(
            listed(&core).await,
            [(true, plan.clone(), 1), (true, plan, 1)]
        );
        assert_eq!(
            shown(&core, draft_id).await,
            [("plan.txt".to_owned(), "The plan.txt file".to_owned())]
        );
        assert_eq!(found(&core, "filename:offer").await, 0);

        // Then the user removes the plan too.
        let mut opened = core.get_draft(draft_id).await.unwrap();
        opened.attachments.clear();
        save(&core, opened).await;
        assert_eq!(listed(&core).await, [(false, None, 0), (false, None, 0)]);
        assert!(shown(&core, draft_id).await.is_empty());
        assert_eq!(found(&core, "has:attachment").await, 0);
    }

    /// A draft from another device has only files that sync stored. The user
    /// removes all of them in the composer, and none comes back.
    #[tokio::test]
    async fn the_synced_files_of_a_draft_stay_removed() {
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        let draft_id = save(&core, draft(None, Vec::new())).await;
        let folder = temp.path().to_path_buf();
        core.db
            .write(move |conn| {
                for (part, name) in ["offer.pdf", "plan.txt"].into_iter().enumerate() {
                    let path = folder.join(name);
                    std::fs::write(&path, format!("The {name} file"))?;
                    conn.execute(
                        "INSERT INTO attachments (message_id, part_id, filename, mime_type,
                             is_inline, file_path)
                         VALUES (?1, ?2, ?3, 'application/octet-stream', 0, ?4)",
                        rusqlite::params![
                            draft_id,
                            (part + 1).to_string(),
                            name,
                            path.to_string_lossy()
                        ],
                    )?;
                }
                conn.execute(
                    "UPDATE messages SET has_attachments = 1 WHERE id = ?1",
                    [draft_id],
                )?;
                let thread_id = repo::messages::get_row(conn, draft_id)?
                    .and_then(|row| row.thread_id)
                    .unwrap();
                repo::threads::recompute(conn, thread_id)
            })
            .await
            .unwrap();
        assert_eq!(shown(&core, draft_id).await.len(), 2);

        let mut opened = core.get_draft(draft_id).await.unwrap();
        assert_eq!(opened.attachments.len(), 2);
        opened.attachments.clear();
        save(&core, opened).await;

        assert_eq!(listed(&core).await, [(false, None, 0), (false, None, 0)]);
        assert!(shown(&core, draft_id).await.is_empty());
        assert_eq!(found(&core, "has:attachment").await, 0);
        assert_eq!(found(&core, "filename:offer").await, 0);
        let opened = core.get_draft(draft_id).await.unwrap();
        assert!(opened.attachments.is_empty());
    }

    /// A picture that the body of a draft shows stays in the reader. A file
    /// that sync stored for the draft gives way to the files of the composer.
    #[tokio::test]
    async fn a_picture_in_the_body_of_a_draft_stays() {
        const PNG: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00,
            0x00, 0x3a, 0x7e, 0x9b, 0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x60, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x48, 0xaf, 0xa4, 0x71, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        let draft_id = save(&core, draft(None, two_files(temp.path()))).await;
        let picture = temp.path().join("logo.png");
        std::fs::write(&picture, PNG).unwrap();
        let picture = picture.to_string_lossy().into_owned();
        core.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE message_bodies
                     SET html_body = '<p>The offer.</p><img src=\"cid:logo@test.example\">'
                     WHERE message_id = ?1",
                    [draft_id],
                )?;
                assert_eq!(changed, 1);
                conn.execute(
                    "INSERT INTO attachments (message_id, part_id, filename, mime_type, size,
                         content_id, is_inline, file_path)
                     VALUES (?1, '2', 'logo.png', 'image/png', ?2, 'logo@test.example', 1, ?3),
                            (?1, '3', 'old.pdf', 'application/pdf', 4, NULL, 0, NULL)",
                    rusqlite::params![draft_id, PNG.len() as i64, picture],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let message = core.get_body(draft_id).await.unwrap();
        let thread = core.get_thread(message.thread_id).await.unwrap();
        let in_thread = thread.messages.iter().find(|m| m.id == draft_id).unwrap();
        for files in [&message.attachments, &in_thread.attachments] {
            let files: Vec<_> = files
                .iter()
                .map(|file| (file.filename.clone().unwrap(), file.in_body))
                .collect();
            assert_eq!(
                files,
                [
                    ("logo.png".to_owned(), true),
                    ("offer.pdf".to_owned(), false),
                    ("plan.txt".to_owned(), false),
                ]
            );
        }

        // The list and the search agree with the reader.
        let first = Some("offer.pdf application/pdf".to_owned());
        assert_eq!(
            listed(&core).await,
            [(true, first.clone(), 2), (true, first, 2)]
        );
        assert_eq!(found(&core, "filename:offer").await, 1);
        assert_eq!(found(&core, "filename:old").await, 0);

        // Another mail app sends the draft. The staged files stay until the
        // next start, but the message shows its synced files.
        core.db
            .write(move |conn| {
                conn.execute("UPDATE messages SET is_draft = 0 WHERE id = ?1", [draft_id])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(found(&core, "filename:offer").await, 0);
        let threads = core.search("filename:old".into(), None, 10).await.unwrap();
        let [thread] = &threads[..] else {
            panic!("{} conversations", threads.len())
        };
        let first = thread.first_attachment.as_ref().unwrap();
        assert_eq!(first.filename.as_deref(), Some("old.pdf"));
        assert_eq!(thread.attachment_total, 1);
        let rows = core
            .db
            .read(move |conn| repo::threads::get_message_summaries(conn, &[draft_id]))
            .await
            .unwrap();
        let first = rows[0].first_attachment.as_ref().unwrap();
        assert_eq!(first.filename.as_deref(), Some("old.pdf"));
        assert_eq!(rows[0].attachment_total, 1);
    }

    /// A row of `draft_attachments` cannot make the reader open a file that is
    /// not in the staging area.
    #[tokio::test]
    async fn the_reader_opens_only_files_in_the_staging_area() {
        let temp = tempfile::tempdir().unwrap();
        let core = start(temp.path()).await;
        let draft_id = save(&core, draft(None, Vec::new())).await;
        let outside = temp.path().join("secret.txt");
        std::fs::write(&outside, "Secret").unwrap();
        let path = outside.to_string_lossy().into_owned();
        let row_id = core
            .db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO draft_attachments (draft_id, file_path, filename)
                     VALUES (?1, ?2, 'secret.txt')",
                    rusqlite::params![draft_id, path],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();

        let refused = core.get_attachment(staged_file_id(row_id)).await;
        assert!(refused.is_err(), "{refused:?}");
    }
}
