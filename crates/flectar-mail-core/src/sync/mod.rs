pub mod body_failures;
pub mod engine;
pub(crate) mod exchange;
pub(crate) mod exchange_actions;
pub mod folder_map;
pub mod gmail;
pub(crate) mod ingest;
pub(crate) mod local;
#[cfg(test)]
pub(crate) mod outage;
pub mod pacing;
pub(crate) mod pop3;
pub(crate) mod progress;
pub(crate) mod rest;
pub(crate) mod server_wait;
pub(crate) mod stored_body;
pub mod threading;

use crate::{
    db::{Db, repo},
    error::{CoreError, Result},
    events::CoreEvent,
    models::{MailProtocol, now_ms},
};
use engine::SyncCtx;
use rusqlite::{OptionalExtension, params};
use std::{collections::HashSet, sync::Arc};

/// Complete every due action of an account whose mail exists only on this
/// device.
pub(crate) async fn complete_device_actions(ctx: &SyncCtx, account_id: i64) -> Result<()> {
    while crate::queue::execute_due_on_device(ctx, account_id)
        .await?
        .due_remaining
    {}
    Ok(())
}

/// Only a draft made here (`drafts_meta`), by the composer or kept from
/// another device's cancelled send, with no provider identity can be moved
/// or removed locally once nothing can still create it remotely. A synced draft
/// whose UID was invalidated waits to be matched with its copy on the server,
/// while IMAP moves retain their source UID in the action log; neither can be
/// mistaken for a local-only draft.
pub(crate) async fn is_local_only_draft(ctx: &SyncCtx, message_id: i64) -> Result<bool> {
    ctx.db
        .read(move |conn| {
            let identity = conn
                .query_row(
                    "SELECT m.is_draft, m.uid, m.gm_msgid, m.gmail_draft_id,
                            m.jmap_id, a.mail_protocol, m.ews_id, m.relink_pending
                     FROM messages m JOIN accounts a ON a.id = m.account_id
                     WHERE m.id = ?1",
                    params![message_id],
                    |row| {
                        Ok((
                            row.get::<_, bool>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, MailProtocol>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, bool>(7)?,
                        ))
                    },
                )
                .optional()?;
            let Some((
                is_draft,
                uid,
                gm_msgid,
                gmail_draft_id,
                jmap_id,
                protocol,
                ews_id,
                waits_for_copy,
            )) = identity
            else {
                return Ok(false);
            };
            let locally_created: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM drafts_meta WHERE message_id = ?1)",
                params![message_id],
                |row| row.get(0),
            )?;
            if !is_draft || !locally_created {
                return Ok(false);
            }
            let creating = || repo::actions::has_pending_remote_creation(conn, message_id);
            match protocol {
                MailProtocol::Gmail => {
                    Ok(gm_msgid.is_none() && gmail_draft_id.is_none() && !creating()?)
                }
                MailProtocol::Jmap => Ok(jmap_id.is_none() && !creating()?),
                // An IMAP account never uploads a draft, and its send only
                // removes one that the server has.
                MailProtocol::Imap => {
                    if uid.is_some() || waits_for_copy {
                        return Ok(false);
                    }
                    let moved_from_server: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pending_actions
                         WHERE message_id = ?1
                           AND kind IN ('archive','unarchive','trash','spam','not_spam','move')
                           AND json_extract(payload, '$.srcUid') IS NOT NULL)",
                        params![message_id],
                        |row| row.get(0),
                    )?;
                    Ok(!moved_from_server)
                }
                // Drafts never leave the device.
                MailProtocol::Pop3 | MailProtocol::Local => Ok(!creating()?),
                // Nor do those written for an Exchange account, as for IMAP,
                // but one from the server is there.
                MailProtocol::Exchange | MailProtocol::Graph => {
                    Ok(ews_id.is_none() && !creating()?)
                }
            }
        })
        .await
}

/// Drop the save of an agent whose draft was changed or thrown away in another
/// app. The agent loses the draft, its saves not uploaded yet go too, and the
/// text here waits for the one on the server. Whether the draft was still the
/// agent's: a save of the user here since stands.
pub(crate) async fn drop_agent_save(ctx: &SyncCtx, draft_id: i64) -> Result<bool> {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let agents = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM agent_drafts WHERE draft_id = ?1)",
                params![draft_id],
                |row| row.get(0),
            )?;
            if agents {
                repo::agent_drafts::forget(&tx, draft_id)?;
                // The upload that drops the save is one of them, so storing
                // the draft as Gmail has it doesn't skip it. They count as
                // done: the draft's text is the server's from now on.
                tx.execute(
                    "UPDATE pending_actions SET state = 'done', finished_at = ?2
                     WHERE message_id = ?1 AND kind = 'save_draft'
                       AND state IN ('pending', 'inflight')",
                    params![draft_id, now_ms()],
                )?;
                tx.execute(
                    "DELETE FROM message_bodies WHERE message_id = ?1",
                    params![draft_id],
                )?;
                tx.execute(
                    "UPDATE messages SET body_state = 'none' WHERE id = ?1",
                    params![draft_id],
                )?;
                repo::search::index_message(&tx, draft_id)?;
            }
            tx.commit()?;
            Ok(agents)
        })
        .await
}

/// Remove the cache entry only after the provider confirms permanent deletion.
/// Keeping it until then lets a failed queued action be retried safely.
pub(crate) async fn finish_permanent_delete(ctx: &SyncCtx, message_id: Option<i64>) -> Result<()> {
    finish_permanent_deletes(ctx, Vec::from_iter(message_id)).await
}

/// [`finish_permanent_delete`] for each of `message_ids`.
pub(crate) async fn finish_permanent_deletes(ctx: &SyncCtx, message_ids: Vec<i64>) -> Result<()> {
    remove_but(ctx, message_ids, |_, _| Ok(false)).await
}

/// Remove `message_ids` from the cache, but for each that `stays`, which is
/// asked as it would go.
pub(crate) async fn remove_but(
    ctx: &SyncCtx,
    message_ids: Vec<i64>,
    stays: impl Fn(&rusqlite::Transaction<'_>, i64) -> Result<bool> + Clone + Send + 'static,
) -> Result<()> {
    for some in message_ids.chunks(crate::CHANGES_AT_ONCE) {
        let some = some.to_vec();
        let stays = stays.clone();
        let (changed, raw_paths, staged_paths) = ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut changed = std::collections::BTreeSet::new();
                let (mut raw_paths, mut staged_paths) = (Vec::new(), Vec::new());
                for message_id in some {
                    let Some(row) = repo::messages::get_row(&tx, message_id)? else {
                        continue;
                    };
                    if stays(&tx, message_id)? {
                        continue;
                    }
                    raw_paths.extend(row.raw_path);
                    staged_paths.extend(repo::messages::take_draft_attachment_paths(
                        &tx, message_id,
                    )?);
                    repo::messages::delete(&tx, message_id)?;
                    changed.extend(row.thread_id);
                }
                for thread_id in &changed {
                    repo::threads::recompute(&tx, *thread_id)?;
                }
                tx.commit()?;
                Ok((changed, raw_paths, staged_paths))
            })
            .await?;
        for path in raw_paths {
            let _ = tokio::fs::remove_file(path).await;
        }
        for path in staged_paths {
            crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
        }
        if !changed.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated {
                thread_ids: Vec::from_iter(changed),
            });
        }
    }
    Ok(())
}

/// Capture local Trash rows before provider I/O. A sync may insert new mail
/// while the purge is running, and that mail was not necessarily deleted by
/// the provider-side operation. Mail whose move into Trash still waits isn't
/// there on the server yet, so it stays for that move.
pub(crate) async fn snapshot_trash_ids(
    ctx: &SyncCtx,
    account_id: i64,
) -> Result<std::collections::HashSet<i64>> {
    ctx.db
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT m.id FROM messages m WHERE m.account_id = ?1 AND (
                   EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'trash')
                   OR EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                              WHERE mf.message_id = m.id AND f.role = 'trash')
                 ) AND NOT EXISTS (
                   SELECT 1 FROM pending_actions pa
                   JOIN folders f ON f.id = json_extract(pa.payload, '$.targetFolderId')
                   WHERE pa.message_id = m.id AND pa.state = 'pending' AND f.role = 'trash'
                     AND pa.kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move',
                                     'copy')
                 )",
            )?;
            Ok(stmt
                .query_map(params![account_id], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?)
        })
        .await
}

pub(crate) async fn finish_empty_trash(
    ctx: &SyncCtx,
    account_id: i64,
    snapshot_ids: std::collections::HashSet<i64>,
) -> Result<()> {
    let (thread_ids, paths, staged_paths) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut stmt = tx.prepare(
                "SELECT m.id, m.thread_id, m.raw_path FROM messages m
             WHERE m.account_id = ?1 AND (
               EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'trash')
               OR EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                          WHERE mf.message_id = m.id AND f.role = 'trash')
             )",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![account_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            let mut thread_ids = std::collections::HashSet::new();
            let mut paths = Vec::new();
            let mut staged_paths = Vec::new();
            for (id, thread_id, path) in rows {
                if !snapshot_ids.contains(&id) {
                    continue;
                }
                staged_paths.extend(repo::messages::take_draft_attachment_paths(&tx, id)?);
                repo::messages::delete(&tx, id)?;
                if let Some(thread_id) = thread_id {
                    thread_ids.insert(thread_id);
                }
                if let Some(path) = path {
                    paths.push(path);
                }
            }
            for &thread_id in &thread_ids {
                repo::threads::recompute(&tx, thread_id)?;
            }
            tx.commit()?;
            Ok((
                thread_ids.into_iter().collect::<Vec<_>>(),
                paths,
                staged_paths,
            ))
        })
        .await?;
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
    for path in staged_paths {
        crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
    }
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    Ok(())
}

/// Take the folders an account showing only subscribed folders no longer
/// lists off this device with their mail, which the server keeps: each is
/// (folder, whether the folder itself goes, not only its mail). One that
/// queued work involves waits for the next folder list.
pub(crate) async fn forget_unlisted_folders(
    ctx: &SyncCtx,
    account_id: i64,
    folders: Vec<(i64, bool)>,
) -> Result<()> {
    let (thread_ids, paths, staged_paths, changed) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut thread_ids = std::collections::HashSet::new();
            let mut paths = Vec::new();
            let mut staged_paths = Vec::new();
            let mut changed = false;
            for (folder_id, remove_folder) in folders {
                if repo::folders::has_queued_work(&tx, account_id, folder_id)? {
                    continue;
                }
                for message in repo::folders::messages_in(&tx, folder_id)? {
                    staged_paths.extend(repo::messages::take_draft_attachment_paths(
                        &tx, message.id,
                    )?);
                    repo::messages::delete(&tx, message.id)?;
                    thread_ids.extend(message.thread_id);
                    paths.extend(message.raw_path);
                    changed = true;
                }
                if remove_folder {
                    tx.execute("DELETE FROM folders WHERE id = ?1", params![folder_id])?;
                    changed = true;
                }
            }
            for &thread_id in &thread_ids {
                repo::threads::recompute(&tx, thread_id)?;
            }
            tx.commit()?;
            Ok((
                thread_ids.into_iter().collect::<Vec<_>>(),
                paths,
                staged_paths,
                changed,
            ))
        })
        .await?;
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
    for path in staged_paths {
        crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
    }
    if changed {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    Ok(())
}

pub(crate) enum FolderTree {
    Path {
        account_id: i64,
        path: String,
        delimiter: String,
    },
    Server(repo::folders::ServerTree),
}

/// Refuses while mail is still on its way out of `folders` of the account (see
/// [`repo::actions::mail_is_leaving`]). It is asked right before each request
/// that deletes one of them, as a move can start while the app signs in or
/// waits for the server.
pub(crate) async fn no_mail_is_leaving(
    db: &Db,
    account_id: i64,
    folders: &Arc<HashSet<i64>>,
) -> Result<()> {
    let folders = folders.clone();
    let leaving = db.read(move |conn| repo::actions::mail_is_leaving(conn, account_id, &folders));
    if leaving.await? {
        return Err(CoreError::MailIsLeaving);
    }
    Ok(())
}

/// Delete a folder and its subfolders from this device together with the
/// messages they hold, including each message's search entry and files. For
/// server folders this follows their deletion on the server. Mail that was
/// still on its way there isn't gone from the server with them, and is put back
/// first (see [`crate::queue::take_back_moves_into`]).
pub(crate) async fn delete_folder_tree(ctx: &SyncCtx, mut tree: FolderTree) -> Result<()> {
    let (thread_ids, paths, staged_paths) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let folders = match &mut tree {
                FolderTree::Path {
                    account_id,
                    path,
                    delimiter,
                } => repo::folders::ids_in_tree(&tx, *account_id, path, delimiter)?,
                FolderTree::Server(tree) => tree.prepare_removal(&tx)?,
            };
            let mut thread_ids = std::collections::HashSet::new();
            for &folder_id in &folders {
                thread_ids.extend(crate::queue::take_back_moves_into(&tx, folder_id)?);
            }
            let mut rows = Vec::new();
            for folder_id in folders {
                rows.extend(repo::folders::messages_in(&tx, folder_id)?);
            }
            let mut paths = Vec::new();
            let mut staged_paths = Vec::new();
            for message in rows {
                staged_paths.extend(repo::messages::take_draft_attachment_paths(
                    &tx, message.id,
                )?);
                repo::messages::delete(&tx, message.id)?;
                thread_ids.extend(message.thread_id);
                paths.extend(message.raw_path);
            }
            match tree {
                FolderTree::Path {
                    account_id,
                    path,
                    delimiter,
                } => repo::folders::delete_tree(&tx, account_id, &path, &delimiter)?,
                FolderTree::Server(tree) => tree.remove(&tx)?,
            }
            for &thread_id in &thread_ids {
                repo::threads::recompute(&tx, thread_id)?;
            }
            tx.commit()?;
            Ok((
                thread_ids.into_iter().collect::<Vec<_>>(),
                paths,
                staged_paths,
            ))
        })
        .await?;
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
    for path in staged_paths {
        crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
    }
    ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    Ok(())
}
