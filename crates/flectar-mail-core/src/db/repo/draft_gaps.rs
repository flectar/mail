//! What a draft still lacks before it can be sent.

use crate::error::Result;
use crate::models::{MissingFile, UnfinishedRecipients};
use rusqlite::{Connection, OptionalExtension, params};

/// Keeps what was typed as a recipient of `draft_id` and is no address yet,
/// in place of what was kept before.
pub fn set_unfinished(
    conn: &Connection,
    draft_id: i64,
    unfinished: &UnfinishedRecipients,
) -> Result<()> {
    if unfinished.is_empty() {
        conn.execute(
            "DELETE FROM unfinished_recipients WHERE draft_id = ?1",
            params![draft_id],
        )?;
        return Ok(());
    }
    conn.execute(
        "INSERT OR REPLACE INTO unfinished_recipients (draft_id, to_json, cc_json, bcc_json)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            draft_id,
            serde_json::to_string(&unfinished.to)?,
            serde_json::to_string(&unfinished.cc)?,
            serde_json::to_string(&unfinished.bcc)?,
        ],
    )?;
    Ok(())
}

pub fn unfinished(conn: &Connection, draft_id: i64) -> Result<UnfinishedRecipients> {
    let stored = conn
        .query_row(
            "SELECT to_json, cc_json, bcc_json FROM unfinished_recipients WHERE draft_id = ?1",
            params![draft_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((to, cc, bcc)) = stored else {
        return Ok(UnfinishedRecipients::default());
    };
    Ok(UnfinishedRecipients {
        to: serde_json::from_str(&to)?,
        cc: serde_json::from_str(&cc)?,
        bcc: serde_json::from_str(&bcc)?,
    })
}

/// Keeps which files of the message it forwards `draft_id` was saved without,
/// in place of what was kept before. The message's Message-ID goes along, to
/// find it once it is stored again under another id.
pub fn set_missing_files(
    conn: &Connection,
    draft_id: i64,
    mut files: Vec<MissingFile>,
) -> Result<()> {
    if files.is_empty() {
        conn.execute(
            "DELETE FROM draft_missing_files WHERE draft_id = ?1",
            params![draft_id],
        )?;
        return Ok(());
    }
    for file in files.iter_mut().filter(|file| file.header_id.is_none()) {
        file.header_id = conn
            .query_row(
                "SELECT message_id FROM messages WHERE id = ?1",
                params![file.message_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
    }
    conn.execute(
        "INSERT OR REPLACE INTO draft_missing_files (draft_id, files_json) VALUES (?1, ?2)",
        params![draft_id, serde_json::to_string(&files)?],
    )?;
    Ok(())
}

pub fn missing_files(conn: &Connection, draft_id: i64) -> Result<Vec<MissingFile>> {
    let stored = conn
        .query_row(
            "SELECT files_json FROM draft_missing_files WHERE draft_id = ?1",
            params![draft_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(match stored {
        Some(files) => serde_json::from_str(&files)?,
        None => Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use crate::Core;
    use crate::config::Paths;
    use crate::db::testutil;
    use crate::models::{Address, QueueSendArgs, SaveDraftArgs, UnfinishedRecipients};

    fn draft(draft_id: Option<i64>) -> SaveDraftArgs {
        SaveDraftArgs {
            draft_id,
            account_id: 1,
            from: None,
            to: vec![Address {
                name: None,
                email: "ben@example.test".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Plans".into(),
            body_text: "See you there.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        }
    }

    /// Half a recipient is kept with the draft, apart from its addresses,
    /// and the draft goes to nobody until it is one or gone.
    #[tokio::test]
    async fn a_draft_with_an_unfinished_recipient_is_kept_and_not_sent() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let unfinished = UnfinishedRecipients {
            to: vec!["anna".into()],
            cc: Vec::new(),
            bcc: vec!["\"Doe, Ja".into(), "x".into()],
        };
        let id = core
            .save_incomplete_draft(draft(None), unfinished.clone(), Vec::new())
            .await
            .unwrap();
        assert_eq!(core.unfinished_recipients(id).await.unwrap(), unfinished);
        let stored = core.get_draft(id).await.unwrap();
        assert_eq!(stored.to.len(), 1);
        assert!(stored.cc.is_empty() && stored.bcc.is_empty());

        let send = || QueueSendArgs {
            draft_id: id,
            send_at: None,
            remind_at: None,
        };
        let refused = core.queue_send(send()).await.unwrap_err();
        assert!(refused.to_string().contains("anna"), "{refused}");
        let queued = core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM pending_actions WHERE kind = 'send'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(queued, 0);

        // Finished, it is a draft like any other.
        assert_eq!(core.save_draft(draft(Some(id))).await.unwrap(), id);
        assert!(core.unfinished_recipients(id).await.unwrap().is_empty());
        core.queue_send(send()).await.unwrap();
    }

    /// A sender the account no longer has doesn't cost the message.
    #[tokio::test]
    async fn a_draft_from_a_lost_sender_is_kept_from_the_default_one() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let lost = || SaveDraftArgs {
            from: Some(Address {
                name: None,
                email: "gone@example.test".into(),
            }),
            ..draft(None)
        };
        assert!(core.save_draft(lost()).await.is_err());
        let id = core
            .save_incomplete_draft(lost(), UnfinishedRecipients::default(), Vec::new())
            .await
            .unwrap();
        let from = core.get_draft(id).await.unwrap().from.unwrap();
        assert_ne!(from.email, "gone@example.test");
    }
}
