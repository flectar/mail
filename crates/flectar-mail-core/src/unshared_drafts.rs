//! What someone wrote in a shared mailbox that its server no longer shares
//! (#1494). The mailbox goes with its mail, but not text that is only on this
//! device, or a message that hasn't gone out yet: they move to the account
//! that opened the mailbox, as drafts there, and nothing sends them by
//! itself, as they would go out from another address.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::Core;
use crate::db::repo::{self, actions::SEND_TAKEN};
use crate::device_sync::{self, GroupView};
use crate::error::{CoreError, Result};
use crate::models::{AccountConfig, MailProtocol, MissingFile, now_ms, roles};
use crate::sync::engine::SyncCmd;

/// The setting that keeps what the user has yet to hear of.
const UNTOLD: &str = "unshared-drafts";

/// Unsent messages of a mailbox that is no longer shared are drafts of the
/// account that opened it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovedDrafts {
    /// The mailbox's address.
    pub mailbox: String,
    /// One of them was on its way out, so it may have been sent.
    pub may_be_sent: bool,
}

/// SQL over a draft `m`: what is written in it is on this device and hasn't
/// gone out. Its text is here, and the server doesn't have it as it is now,
/// or it waits to be sent or failed to. `?2` says whether the account keeps
/// drafts off its server, and `?3` names this device to the user's others.
/// What one of those scheduled is that device's to keep. An account of
/// another kind links a draft to its server by another id, and `?4` says that
/// it uploads no draft saved here.
fn unsent_sql() -> String {
    format!(
        "m.is_draft = 1 AND m.body_state = 'cached'
         AND NOT EXISTS (SELECT 1 FROM pending_actions
                         WHERE message_id = m.id AND kind = 'send' AND {SEND_TAKEN})
         AND (COALESCE(m.jmap_id, m.gm_msgid, m.ews_id, m.uid) IS NULL
              OR (?2 AND m.internal_date IS NOT m.date)
              OR (?4 AND EXISTS (SELECT 1 FROM drafts_meta w WHERE w.message_id = m.id))
              OR (SELECT a.state FROM pending_actions a
                  WHERE a.message_id = m.id AND a.kind = 'save_draft'
                  ORDER BY a.id DESC LIMIT 1) IN ('pending', 'inflight', 'failed', 'cancelled')
              OR EXISTS (SELECT 1 FROM pending_actions a
                         WHERE a.message_id = m.id AND a.kind = 'send'
                           AND a.state IN ('pending', 'inflight', 'failed')
                           AND (json_extract(a.payload, '$.jmapHeld.submissionId') IS NULL
                                OR json_extract(a.payload, '$.serverHold') IS 1)
                           AND NOT EXISTS (SELECT 1 FROM synced_sends s
                                           WHERE s.action_id = a.id AND s.origin <> ?3))
              OR EXISTS (SELECT 1 FROM unfinished_recipients u WHERE u.draft_id = m.id)
              OR EXISTS (SELECT 1 FROM draft_missing_files f WHERE f.draft_id = m.id))"
    )
}

/// The drafts of the account that are lost with it, or move once it is a
/// mailbox that is no longer shared.
fn unsent(conn: &Connection, account: &AccountConfig, me: Option<&str>) -> Result<Vec<i64>> {
    let jmap = account.mail_protocol == MailProtocol::Jmap;
    let uploads = jmap || account.mail_protocol == MailProtocol::Gmail;
    let protected = jmap && account.settings.security.enabled();
    let mut statement = conn.prepare(&format!(
        "SELECT m.id FROM messages m WHERE m.account_id = ?1 AND {} ORDER BY m.id",
        unsent_sql()
    ))?;
    let drafts = statement.query_map(params![account.id, protected, me, !uploads], |row| {
        row.get(0)
    })?;
    Ok(drafts.collect::<rusqlite::Result<_>>()?)
}

/// Stop what waits to send or save the draft. Whether the message may have
/// gone out all the same.
fn stop_sends(conn: &Connection, draft_id: i64, group: &GroupView) -> Result<bool> {
    let sends = conn
        .prepare(
            "SELECT id, state = 'inflight'
                    OR json_extract(payload, '$.uncertain') IS 1
                    OR json_extract(payload, '$.jmapHeld.submissionId') IS NOT NULL
             FROM pending_actions
             WHERE message_id = ?1 AND kind = 'send'
               AND state IN ('pending', 'inflight', 'failed')",
        )?
        .query_map([draft_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, bool)>>>()?;
    let mut may_be_sent = false;
    for (send, uncertain) in sends {
        // Cancelled on every device that hears of it.
        let shared = device_sync::stop_shared_send(conn, send, group, now_ms())?;
        may_be_sent |= uncertain || shared == Some(true);
    }
    conn.execute(
        "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
         WHERE message_id = ?1 AND state IN ('pending', 'inflight', 'failed')",
        params![draft_id, now_ms()],
    )?;
    Ok(may_be_sent)
}

/// Make the draft of `mailbox` one of account `owner`. It stays the same
/// message here, so a composer that has it open goes on with it.
fn move_draft(
    conn: &Connection,
    draft_id: i64,
    mailbox: &AccountConfig,
    owner: &AccountConfig,
    folder: i64,
) -> Result<()> {
    // What it answers goes with the mailbox, and its Message-ID stays. Those
    // of the messages before that one went with it, so an app that lacks what
    // it answers may show the reply on its own.
    let (_, answers) = repo::messages::draft_reply_headers(conn, draft_id)?;
    // The files are staged for the draft. Those that only the server's
    // version had can't be read any more, and the draft says so.
    let lost = conn
        .prepare(
            "SELECT COALESCE(filename, '') FROM attachments
             WHERE message_id = ?1 AND is_inline = 0
               AND NOT EXISTS (SELECT 1 FROM draft_attachments WHERE draft_id = ?1)
             ORDER BY id",
        )?
        .query_map([draft_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !lost.is_empty() {
        let mut missing = repo::draft_gaps::missing_files(conn, draft_id)?;
        missing.extend(lost.into_iter().map(|name| MissingFile {
            message_id: draft_id,
            header_id: None,
            attachment_id: None,
            filename: Some(name),
            size: None,
        }));
        repo::draft_gaps::set_missing_files(conn, draft_id, missing)?;
    }
    for of_the_mailbox in [
        "DELETE FROM attachments WHERE message_id = ?1",
        "DELETE FROM message_labels WHERE message_id = ?1",
        "DELETE FROM message_folders WHERE message_id = ?1",
        "DELETE FROM message_refs WHERE message_id = ?1",
        "DELETE FROM agent_drafts WHERE draft_id = ?1",
        "INSERT OR IGNORE INTO drafts_meta (message_id) VALUES (?1)",
    ] {
        conn.execute(of_the_mailbox, [draft_id])?;
    }
    conn.execute(
        "UPDATE drafts_meta SET in_reply_to_message_id = NULL, in_reply_to_header = ?2
         WHERE message_id = ?1",
        params![draft_id, answers],
    )?;
    let sender = repo::sender_identities::resolve_default(conn, owner)?.address();
    let subject: String = conn.query_row(
        "SELECT subject FROM messages WHERE id = ?1",
        [draft_id],
        |row| row.get(0),
    )?;
    let subject = crate::mime::base_subject(&subject);
    let thread = repo::threads::create(conn, owner.id, None, &subject)?;
    conn.execute(
        "UPDATE messages SET account_id = ?2, folder_id = ?3, thread_id = ?4, from_name = ?5,
                from_addr = ?6, receipt_to = IIF(receipt_to IS NULL, NULL, ?7),
                is_outgoing = 1, uid = NULL, message_id = NULL, internal_date = NULL,
                raw_path = NULL, jmap_id = NULL, jmap_blob_id = NULL,
                jmap_attachments_blob_id = NULL, relink_pending = 0, reply_to = NULL,
                sender_addr = NULL, folder_since = NULL
         WHERE id = ?1",
        params![
            draft_id,
            owner.id,
            folder,
            thread,
            sender.name,
            sender.email,
            serde_json::to_string(&[&sender])?,
        ],
    )?;
    conn.execute(
        "UPDATE messages SET has_attachments =
             EXISTS (SELECT 1 FROM draft_attachments WHERE draft_id = ?1)
         WHERE id = ?1",
        [draft_id],
    )?;
    repo::threads::recompute(conn, thread)?;
    repo::search::index_message(conn, draft_id)?;
    // It goes up to the account's Drafts as one saved there does. One that
    // was to be signed or encrypted never went up, and stays here still.
    if !mailbox.settings.security.enabled()
        && !owner.settings.security.enabled()
        && repo::draft_gaps::missing_files(conn, draft_id)?.is_empty()
    {
        let payload = serde_json::json!({ "draftId": draft_id });
        let (id, kind) = (Some(draft_id), "save_draft");
        repo::actions::enqueue(conn, owner.id, kind, id, Some(thread), &payload, None)?;
    }
    Ok(())
}

/// Move the unsent messages of `mailbox`, which is to go, to `owner`, in the
/// caller's transaction. How many moved. The removal isn't noted yet: the next
/// start would end it, and what is only here of the mailbox's calendars has
/// yet to be kept. After a stop of the app before that, the mailbox is still
/// there without them, and goes with the next Session.
pub(crate) fn move_unsent(
    conn: &Connection,
    mailbox: &AccountConfig,
    owner: &AccountConfig,
    group: &GroupView,
) -> Result<usize> {
    let drafts = unsent(conn, mailbox, group.me())?;
    let mut may_be_sent = false;
    if !drafts.is_empty() {
        let folder = match repo::folders::by_role(conn, owner.id, roles::DRAFTS)? {
            Some(folder) => folder.id,
            None => {
                let role = Some(roles::DRAFTS);
                repo::folders::upsert(conn, owner.id, "Drafts", Some("/"), role)?
            }
        };
        for &draft in &drafts {
            repo::reply_reminders::forget_draft(conn, draft)?;
            may_be_sent |= stop_sends(conn, draft, group)?;
            move_draft(conn, draft, mailbox, owner, folder)?;
        }
        let mut told = untold(conn)?;
        // The notice of an earlier move may still be there to close.
        may_be_sent |= told
            .iter()
            .any(|moved| moved.mailbox == mailbox.email && moved.may_be_sent);
        told.retain(|moved| moved.mailbox != mailbox.email);
        told.push(MovedDrafts {
            mailbox: mailbox.email.clone(),
            may_be_sent,
        });
        keep_untold(conn, &told)?;
    }
    // What a composer holds and hasn't saved yet.
    conn.execute(
        "UPDATE open_messages SET account_id = ?2,
                message_json = json_set(message_json, '$.draft.accountId', ?2)
         WHERE account_id = ?1",
        params![mailbox.id, owner.id],
    )?;
    // What the user's other devices scheduled in it is theirs to keep. The
    // mailbox syncs no more from here on, so a run until it is gone doesn't
    // take those on again. If the removal stops here and the mailbox is shared
    // again before the next Session is read, it stays and syncs no more: one
    // without an id may also be one that the user removed on another device,
    // so it can't simply get a new one.
    device_sync::forget_sends_of_others(conn, mailbox.id)?;
    conn.execute(
        "UPDATE accounts SET sync_id = NULL WHERE id = ?1",
        [mailbox.id],
    )?;
    Ok(drafts.len())
}

fn untold(conn: &Connection) -> Result<Vec<MovedDrafts>> {
    let kept: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            [UNTOLD],
            |row| row.get(0),
        )
        .optional()?;
    Ok(kept
        .and_then(|kept| serde_json::from_str(&kept).ok())
        .unwrap_or_default())
}

fn keep_untold(conn: &Connection, moved: &[MovedDrafts]) -> Result<()> {
    if moved.is_empty() {
        conn.execute("DELETE FROM app_settings WHERE key = ?1", [UNTOLD])?;
    } else {
        conn.execute(
            "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?1, ?2)",
            params![UNTOLD, serde_json::to_string(moved)?],
        )?;
    }
    Ok(())
}

impl Core {
    /// Before the shared mailbox `account_id` goes as its server no longer
    /// shares it, move what is unsent in it to the account that opened it.
    pub(crate) async fn keep_unsent(&self, mailbox: &AccountConfig, owner_id: i64) -> Result<()> {
        let account_id = mailbox.id;
        // Its worker could still save or send one, and store that.
        self.stop_actor(account_id).await;
        let group = self.group_view().await;
        let moved = self
            .db
            .write_durable(move |tx| {
                let mailbox = repo::accounts::get_config(tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                let owner = repo::accounts::get_config(tx, owner_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {owner_id}")))?;
                move_unsent(tx, &mailbox, &owner, &group)
            })
            .await;
        let moved = match moved {
            Ok(moved) => moved,
            Err(error) => {
                // The mailbox stays for now, and so does its worker.
                self.restart_actor(account_id).await;
                return Err(error);
            }
        };
        if moved > 0 {
            self.nudge(Some(owner_id), || SyncCmd::RunActions).await;
            self.device_sync_now();
        }
        Ok(())
    }

    /// Whether removing the account, and the shared mailboxes it opens, would
    /// delete a draft that is only on this device or a message that waits to
    /// be sent.
    pub async fn has_unsent(&self, account_id: i64) -> Result<bool> {
        let mut accounts = self.mailboxes_opened_by(account_id).await?;
        let group = self.group_view().await;
        self.db
            .read(move |conn| {
                accounts.extend(repo::accounts::get_config(conn, account_id)?);
                for account in &accounts {
                    if !unsent(conn, account, group.me())?.is_empty() {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .await
    }

    /// The mailboxes no longer shared whose unsent messages moved, that the
    /// user hasn't been told of yet.
    pub async fn moved_drafts(&self) -> Result<Vec<MovedDrafts>> {
        self.db.read(|conn| untold(conn)).await
    }

    /// The user has closed the notice of `moved`.
    pub async fn told_of_moved_drafts(&self, moved: MovedDrafts) -> Result<()> {
        self.db
            .write_durable(move |tx| {
                let mut left = untold(tx)?;
                left.retain(|other| *other != moved);
                keep_untold(tx, &left)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    /// An IMAP or POP3 account uploads no draft written here, so removing it
    /// deletes one, however it is linked. A draft its server has comes back.
    #[test]
    fn a_draft_written_here_is_unsent_in_an_account_that_uploads_none() {
        for protocol in ["imap", "pop3"] {
            let conn = testutil::conn();
            testutil::seed_account(&conn);
            conn.execute("UPDATE accounts SET mail_protocol = ?1", [protocol])
                .unwrap();
            conn.execute_batch(
                "INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                 VALUES (5, 1, 'plans', 1);
                 INSERT INTO messages (id, thread_id, account_id, folder_id, uid, message_id,
                                       subject, from_addr, date, is_read, is_draft, body_state)
                 VALUES (7, 5, 1, 1, 70, 'a@example.com', 'Plans', 'me@test.dev', 1, 1, 1, 'cached'),
                        (8, 5, 1, 1, 80, 'b@example.com', 'Plans', 'me@test.dev', 1, 1, 1, 'cached');",
            )
            .unwrap();
            let account = repo::accounts::get_config(&conn, 1).unwrap().unwrap();
            let found = || unsent(&conn, &account, None).unwrap();
            assert!(found().is_empty(), "{protocol}");
            conn.execute("INSERT INTO drafts_meta (message_id) VALUES (8)", [])
                .unwrap();
            assert_eq!(found(), [8], "{protocol}");
        }
    }
}
