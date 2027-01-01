//! Bodies of mail whose original this device keeps, read from it when the
//! reader asks (#1181). Such mail is stored with its body, but one can be
//! missing it, as when it was released for another try.

use super::engine::SyncCtx;
use super::ingest;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;

/// Where the message's original is, `None` when this device doesn't have it.
async fn original(ctx: &SyncCtx, message_id: i64) -> Result<Option<String>> {
    let path = ctx
        .db
        .read(move |conn| {
            Ok(repo::messages::get_row(conn, message_id)?.and_then(|row| row.raw_path))
        })
        .await?;
    match path {
        Some(path) if tokio::fs::try_exists(&path).await? => Ok(Some(path)),
        _ => Ok(None),
    }
}

/// Whether this device has the message's original.
pub(crate) async fn has_original(ctx: &SyncCtx, message_id: i64) -> Result<bool> {
    Ok(original(ctx, message_id).await?.is_some())
}

/// Store the message's body from its original, and tell the reader.
pub(crate) async fn store(ctx: &SyncCtx, message_id: i64) -> Result<()> {
    let path = original(ctx, message_id)
        .await?
        .ok_or_else(|| CoreError::NotFound("the original of this message".into()))?;
    let raw =
        crate::file_io::read(&path, crate::MAX_CACHED_MESSAGE_BYTES, "cached message").await?;
    // Parsing a large message takes a while.
    let parsed = crate::tasks::spawn_blocking(move || ingest::parse_or_text(&raw))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?;
    let thread_ids = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // The message may have gone while its original was read.
            let Some(message) = repo::messages::get_row(&tx, message_id)? else {
                return Ok(Vec::new());
            };
            if message.raw_path.as_ref() != Some(&path) {
                return Err(CoreError::Other(
                    "the original of this message changed while it was read".into(),
                ));
            }
            let mut thread_ids = ingest::store_body(&tx, message_id, &path, &parsed)?;
            if let Some(thread_id) = message.thread_id {
                repo::threads::recompute(&tx, thread_id)?;
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            tx.commit()?;
            Ok(thread_ids)
        })
        .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    Ok(())
}
