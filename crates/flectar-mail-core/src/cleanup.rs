//! Trash and Junk emptied of mail that has sat there longer than the user
//! set (#238), as KMail expires folders and Fastmail purges them. Time counts
//! from when a message went into the folder, which the app keeps itself
//! (`messages.folder_since`, `message_folders.since`): the time a message
//! arrived stays the same through moves (RFC 9051 section 2.3.3, RFC 8621
//! `receivedAt`), and by it an old message would go as soon as it was
//! thrown away. In a folder that is made Trash or Junk, it counts from then
//! (`folders.role_since`). Starred mail stays, and so does the mail of shared
//! mailboxes, which others use too. The app empties the folders while it runs,
//! as no rule on a server can look at how long mail has sat anywhere.
//!
//! The same loop forgets finished actions past their undo history, for every
//! kind of account. The calendar store forgets its own after each sync
//! (`caldav::task`).

use crate::Core;
use crate::db::repo;
use crate::db::repo::accounts::IS_SHARED;
use crate::error::Result;
use crate::models::{ActionKind, now_ms, roles};
use crate::sync::engine::SyncCmd;
use rusqlite::{Connection, params};
use std::collections::BTreeSet;
use std::time::Duration;

/// How long after the app starts it first cleans up, so the first sync comes
/// first. An older store is made anew only later (`REST` in the app).
pub const FIRST_AFTER: Duration = Duration::from_secs(2 * 60);
/// How often it cleans up after that.
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The most messages one pass deletes, so a first pass over years of Trash
/// goes in parts.
const MOST: usize = 2000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The accounts whose server turned down deleting a message for good, as it
/// can't delete single ones. The refusals are forgotten with other finished
/// actions, so the server is asked again after a while.
pub(crate) fn keeps_old_mail(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT account_id FROM pending_actions
         WHERE kind = 'delete_permanently' AND state = 'failed' AND instr(last_error, ?1) > 0
         ORDER BY account_id",
    )?;
    let rows = stmt.query_map(params![crate::imap::NO_SAFE_DELETION], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

const REFUSED_BEFORE: &str = "SELECT EXISTS (
       SELECT 1 FROM pending_actions
       WHERE account_id = ?1 AND state = 'failed' AND kind = 'delete_permanently'
         AND instr(last_error, ?2) > 0)";

/// Whether [`keeps_old_mail`] names the account already. Each deletion that
/// is refused asks this, so it looks at that account's failures alone.
pub(crate) fn refused_before(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(REFUSED_BEFORE)?
        .query_row(params![account_id, crate::imap::NO_SAFE_DELETION], |row| {
            row.get(0)
        })?)
}

/// Up to `limit` messages that have sat in a folder with role `role` since
/// before `before` (milliseconds since the epoch), unstarred and not on
/// their way out already, for good or to another account, with their thread. A
/// folder keeps all its mail if it has had the role for less long, or if it
/// lets no mail out, and so do shared mailboxes and accounts whose server
/// can't delete single messages, whose mail would else come first each time.
pub(crate) fn old_mail(
    conn: &Connection,
    role: &str,
    before: i64,
    limit: usize,
) -> Result<Vec<(i64, i64)>> {
    let kept = serde_json::to_string(&keeps_old_mail(conn)?)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT m.id, m.thread_id FROM messages m
         WHERE m.thread_id IS NOT NULL AND m.is_starred = 0
           AND m.account_id NOT IN (SELECT a.id FROM accounts a WHERE {IS_SHARED})
           AND m.account_id NOT IN (SELECT value FROM json_each(?4))
           AND ((EXISTS (SELECT 1 FROM folders f
                         WHERE f.id = m.folder_id AND f.role = ?1 AND f.can_remove_mail = 1
                           AND COALESCE(f.role_since, 0) < ?2)
                 AND m.folder_since < ?2)
                OR EXISTS (SELECT 1 FROM message_folders mf
                           JOIN folders f ON f.id = mf.folder_id
                           WHERE mf.message_id = m.id AND f.role = ?1 AND f.can_remove_mail = 1
                             AND COALESCE(f.role_since, 0) < ?2 AND mf.since < ?2))
           AND NOT EXISTS (SELECT 1 FROM pending_actions a
                           WHERE a.message_id = m.id AND a.kind = 'delete_permanently'
                             AND a.state IN ('pending', 'inflight'))
           AND NOT EXISTS (SELECT 1 FROM mail_transfers t
                           WHERE t.source_message_id = m.id AND t.stage IN ('fetch', 'upload'))
         ORDER BY m.id
         LIMIT ?3"
    ))?;
    let rows = stmt.query_map(
        params![role, before, i64::try_from(limit).unwrap_or(i64::MAX), kept],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

impl Core {
    /// Cleans up soon after the app starts, then every few hours.
    pub(crate) async fn cleanup_loop(&self) {
        tokio::time::sleep(FIRST_AFTER).await;
        loop {
            self.clean_up().await;
            tokio::time::sleep(EVERY).await;
        }
    }

    /// Empties Trash and Junk of old mail, then forgets finished actions.
    async fn clean_up(&self) {
        if let Err(error) = self.empty_old_mail().await {
            tracing::warn!(%error, "emptying Trash and Junk failed");
        }
        if let Err(error) = self.forget_finished_actions().await {
            tracing::warn!(%error, "forgetting finished actions failed");
        }
    }

    /// Forgets the actions of every account that finished too long ago to
    /// undo.
    pub(crate) async fn forget_finished_actions(&self) -> Result<()> {
        let before = now_ms() - repo::actions::KEEP_FINISHED_MS;
        // Each part is a write of its own, so others get their turn between.
        while self
            .db
            .write(move |conn| repo::actions::gc(conn, before))
            .await?
        {}
        Ok(())
    }

    /// Deletes for good the mail that has sat in Trash or Junk for longer
    /// than the settings keep it, up to a pass's worth. How many messages
    /// go.
    pub async fn empty_old_mail(&self) -> Result<usize> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let folders = [
            (roles::TRASH, settings.empty_trash_after_days),
            (roles::SPAM, settings.empty_junk_after_days),
        ];
        let now = now_ms();
        let (deleted, accounts) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                // Roles that the server alone gives are noted nowhere else.
                repo::folders::note_roles(&tx)?;
                let mut deleted = 0;
                let mut accounts = BTreeSet::new();
                for (role, days) in folders {
                    if days == 0 {
                        continue;
                    }
                    let before = now.saturating_sub(i64::from(days).saturating_mul(DAY_MS));
                    for (message_id, thread_id) in old_mail(&tx, role, before, MOST - deleted)? {
                        let queued = crate::apply_thread_action_in(
                            &tx,
                            thread_id,
                            Some(&[message_id]),
                            ActionKind::DeletePermanently,
                            None,
                        )?;
                        repo::actions::note_automatic(&tx, &queued.ids())?;
                        let queued = queued.actions;
                        deleted += usize::from(!queued.is_empty());
                        accounts.extend(queued.into_iter().map(|(_, account_id)| account_id));
                    }
                }
                tx.commit()?;
                Ok((deleted, accounts))
            })
            .await?;
        if deleted > 0 {
            tracing::info!(deleted, "emptied Trash and Junk of old mail");
        }
        for account_id in accounts {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(deleted)
    }

    /// The accounts whose old mail stays in Trash and Junk, as their server
    /// can't delete single messages.
    pub async fn keeps_old_mail(&self) -> Result<Vec<i64>> {
        self.db.read(|conn| keeps_old_mail(conn)).await
    }

    /// Keeps mail in Trash for `trash_days` and in Junk for `junk_days`
    /// before deleting it for good, 0 for ever, and empties them now.
    pub async fn set_folder_cleanup(&self, trash_days: u32, junk_days: u32) -> Result<()> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                settings.empty_trash_after_days = trash_days;
                settings.empty_junk_after_days = junk_days;
                repo::settings::set(conn, &settings)
            })
            .await?;
        self.empty_old_mail().await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
