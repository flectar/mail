//! Mail kept on this device has nothing to download or send. Its worker
//! completes the actions queued on that mail, such as emptying its Trash.

use super::body_failures::{self, BodyFailure};
use super::engine::{PriorityFetchCmd, SyncCmd, SyncCtx};
use super::stored_body;
use crate::waiting::large_step;
use tokio::sync::mpsc;

pub(crate) async fn run(
    ctx: SyncCtx,
    account_id: i64,
    mut commands: mpsc::Receiver<SyncCmd>,
    mut reads: mpsc::Receiver<PriorityFetchCmd>,
) {
    loop {
        if let Err(error) = large_step(super::complete_device_actions(&ctx, account_id)).await {
            tracing::warn!(account_id, %error, "completing actions on local mail failed");
        }
        tokio::select! {
            command = commands.recv() => match command {
                None | Some(SyncCmd::Shutdown) => return,
                Some(SyncCmd::SyncNow { complete }) => {
                    if let Some(complete) = complete {
                        let _ = complete.send(Ok(()));
                    }
                }
                // Bodies are stored with each message.
                Some(SyncCmd::RunActions | SyncCmd::NetworkBack | SyncCmd::FetchBody { .. }) => {}
            },
            read = reads.recv() => match read {
                None => return,
                Some(PriorityFetchCmd::Body(message_id)) => {
                    if let Err(error) = large_step(stored_body::store(&ctx, message_id)).await {
                        tracing::warn!(account_id, message_id, %error, "a body of local mail could not be read");
                        let failure = BodyFailure::of(&error);
                        body_failures::release_all(&ctx, account_id, [message_id], failure).await;
                    }
                }
                Some(PriorityFetchCmd::Attachment { complete, .. }) => {
                    let _ = complete.send(Err(
                        "attachments of local mail are read from the stored message".into(),
                    ));
                }
                // Mail on this device has no server to search.
                Some(PriorityFetchCmd::Search { complete, .. }) => {
                    let _ = complete.send(Err("mail on this device has no server".into()));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::body_failures::testing;

    /// A message without a body is read from its original when the reader
    /// opens it. Without an original the reader says it couldn't be read
    /// (#1181).
    #[tokio::test]
    async fn an_opened_message_without_a_body_ends_with_it_or_a_failure() {
        for original in [true, false] {
            // The worker asks nothing of the account but its id.
            let mut account = testing::refused("imap", false).await;
            let (ctx, reads) = (account.ctx.clone(), account.request());
            let path = account._dir.path().join("kept.eml");
            if original {
                let raw = "From: a@test.dev\r\nSubject: Plans\r\n\r\nSee you on Monday\r\n";
                tokio::fs::write(&path, raw).await.unwrap();
            }
            let set = ctx.db.write(move |conn| {
                Ok(conn.execute(
                    "UPDATE messages SET raw_path = ?1 WHERE id = ?2",
                    rusqlite::params![path.to_str(), testing::MESSAGE],
                )?)
            });
            set.await.unwrap();
            let (_commands, commands) = mpsc::channel(1);
            // It ends with the requests.
            run(ctx.clone(), account.config.id, commands, reads).await;
            if !original {
                account.assert_failed(BodyFailure::Failed).await;
                continue;
            }
            let text = ctx.db.read(|conn| {
                Ok(conn.query_row(
                    "SELECT b.text_body FROM message_bodies b JOIN messages m ON m.id = b.message_id
                     WHERE m.id = ?1 AND m.body_state = 'cached'",
                    [testing::MESSAGE],
                    |row| row.get::<_, String>(0),
                )?)
            });
            assert!(text.await.unwrap().contains("See you on Monday"));
        }
    }
}
