//! The end of a send that may have gone out, once a copy of its message in Sent
//! or the Inbox proves that it did (#1621). A draft that was changed since, or
//! that is open, stays.

use super::{Taken, file_taken};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::now_ms;
use crate::sync::engine::SyncCtx;

/// What goes with the drafts that a copy in Sent replaces.
#[derive(Default)]
struct Replaced {
    ended: Vec<i64>,
    thread_ids: Vec<i64>,
    staged_paths: Vec<String>,
    originals: Vec<String>,
}

/// Ends the account's sends whose message arrived. Returns them. What fails is
/// tried again when the next message arrives.
pub(crate) async fn end_sends(ctx: &SyncCtx, account_id: i64) -> Vec<i64> {
    match try_end_sends(ctx, account_id).await {
        Ok(ended) => ended,
        Err(error) => {
            tracing::warn!(account_id, %error, "could not end the sends whose message arrived");
            Vec::new()
        }
    }
}

async fn try_end_sends(ctx: &SyncCtx, account_id: i64) -> Result<Vec<i64>> {
    // Most accounts have none, so a look comes before the write.
    if ctx
        .db
        .read(move |conn| repo::sent_drafts::arrived(conn, account_id))
        .await?
        .is_empty()
    {
        return Ok(Vec::new());
    }
    let open_drafts = ctx.open_drafts.clone();
    let (replaced, unfiled) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut replaced = Replaced::default();
            let mut unfiled = Vec::new();
            for send in repo::sent_drafts::arrived(&tx, account_id)? {
                if open_drafts.is_open(send.draft_id) {
                    continue;
                }
                if send.filed {
                    replace_draft(&tx, account_id, &send, &mut replaced)?;
                } else {
                    repo::actions::claim_to_file(&tx, send.action_id)?;
                    unfiled.push(send);
                }
            }
            tx.commit()?;
            Ok((replaced, unfiled))
        })
        .await?;
    for path in replaced.staged_paths {
        crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
    }
    for path in replaced.originals {
        if let Err(error) = tokio::fs::remove_file(&path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(account_id, %error, "could not remove the original of a sent draft");
        }
    }
    let mut ended = replaced.ended;
    for send in unfiled {
        let action_id = send.action_id;
        match file_draft(ctx, account_id, send).await {
            Ok(()) => ended.push(action_id),
            Err(error) => {
                let message = error.to_string();
                tracing::warn!(account_id, action_id, error = %message, "could not file a sent message");
                ctx.db
                    .write(move |conn| repo::actions::fail_uncertain(conn, action_id, &message))
                    .await?;
            }
        }
    }
    if !replaced.thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: replaced.thread_ids,
        });
    }
    for &action_id in &ended {
        ctx.bus.emit(CoreEvent::ActionState {
            action_id,
            state: "done".into(),
            error: None,
        });
    }
    Ok(ended)
}

/// The copy is a message of its own, which stays in Sent for the draft.
fn replace_draft(
    conn: &rusqlite::Connection,
    account_id: i64,
    send: &repo::sent_drafts::Arrived,
    replaced: &mut Replaced,
) -> Result<()> {
    let draft_id = send.draft_id;
    let Some(draft) = repo::messages::get_row(conn, draft_id)? else {
        return Ok(());
    };
    repo::contacts::record_sent_recipients(conn, account_id, draft_id, send.ended_at)?;
    // The server's own copy of the draft, as after any send.
    if let Some(server_draft) = &send.server_draft.id {
        repo::actions::enqueue(
            conn,
            account_id,
            "delete_permanently",
            None,
            None,
            &serde_json::json!({
                "ewsId": server_draft,
                "version": send.server_draft.version,
                "size": send.server_draft.size,
            }),
            None,
        )?;
    }
    if let Some(imap_draft) = &send.imap_draft {
        repo::actions::enqueue(
            conn,
            account_id,
            "delete_draft",
            None,
            None,
            imap_draft,
            None,
        )?;
    }
    replaced
        .staged_paths
        .extend(repo::messages::take_draft_attachment_paths(conn, draft_id)?);
    replaced.originals.extend(draft.raw_path);
    repo::actions::set_state(conn, send.action_id, "done", None)?;
    repo::messages::delete(conn, draft_id)?;
    if let Some(thread_id) = draft.thread_id {
        repo::threads::recompute(conn, thread_id)?;
        replaced.thread_ids.push(thread_id);
    }
    replaced.ended.push(send.action_id);
    Ok(())
}

/// The draft becomes the sent message, as with a confirmation: the copy came in
/// the Inbox, or during the send, when the draft was linked to it.
async fn file_draft(
    ctx: &SyncCtx,
    account_id: i64,
    send: repo::sent_drafts::Arrived,
) -> Result<()> {
    let draft_id = send.draft_id;
    let (row, in_sent) = ctx
        .db
        .read(move |conn| {
            let row = repo::messages::get_row(conn, draft_id)?;
            let in_sent: bool = conn.query_row(
                "SELECT m.uid IS NOT NULL
                          AND EXISTS (SELECT 1 FROM folders f
                                      WHERE f.id = m.folder_id AND f.role = 'sent')
                 FROM messages m WHERE m.id = ?1",
                [draft_id],
                |row| row.get(0),
            )?;
            Ok((row, in_sent))
        })
        .await?;
    let (Some(message_id), Some(raw_path)) =
        row.map_or((None, None), |row| (row.message_id, row.raw_path))
    else {
        return Err(CoreError::NotFound("the message that was sent".into()));
    };
    let raw = crate::file_io::read(
        &raw_path,
        crate::MAX_CACHED_MESSAGE_BYTES,
        "outgoing MIME snapshot",
    )
    .await?;
    let taken = Taken {
        action_id: send.action_id,
        draft_id,
        message_id,
        raw,
        raw_path,
        appends_copy: !in_sent,
        server_draft: send.server_draft.id,
        imap_draft: send.imap_draft,
        uploaded: None,
        transport: "sync",
        sent_at: send.ended_at.min(now_ms()),
    };
    file_taken(ctx, account_id, taken).await
}
