//! Exchange accounts sign in, but their mail doesn't sync yet (#809). Their
//! worker answers what's asked of it without connecting.

use super::engine::{PriorityFetchCmd, SyncCmd};
use tokio::sync::mpsc;

pub(crate) async fn run(
    mut commands: mpsc::Receiver<SyncCmd>,
    mut reads: mpsc::Receiver<PriorityFetchCmd>,
) {
    let not_synced = || crate::exchange::mail_not_synced().to_string();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                None | Some(SyncCmd::Shutdown) => return,
                Some(SyncCmd::SyncNow { complete }) => {
                    if let Some(complete) = complete {
                        let _ = complete.send(Err(not_synced()));
                    }
                }
                // It has no mail to act on.
                Some(SyncCmd::RunActions | SyncCmd::FetchBody { .. }) => {}
            },
            read = reads.recv() => match read {
                None => return,
                Some(PriorityFetchCmd::Body(_)) => {}
                Some(PriorityFetchCmd::Attachment { complete, .. }) => {
                    let _ = complete.send(Err(not_synced()));
                }
                Some(PriorityFetchCmd::Search { complete, .. }) => {
                    let _ = complete.send(Err(not_synced()));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn every_request_is_answered_without_mail() {
        let (commands, command_rx) = mpsc::channel(4);
        let (reads, read_rx) = mpsc::channel(4);
        let worker = tokio::spawn(run(command_rx, read_rx));

        let (complete, done) = oneshot::channel();
        commands
            .send(SyncCmd::SyncNow {
                complete: Some(complete),
            })
            .await
            .unwrap();
        assert_eq!(
            done.await.unwrap(),
            Err("Flectar Mail doesn't sync Exchange mail yet".to_owned())
        );
        let (complete, done) = oneshot::channel();
        reads
            .send(PriorityFetchCmd::Attachment {
                attachment_id: 1,
                complete,
            })
            .await
            .unwrap();
        assert!(done.await.unwrap().is_err());

        commands.send(SyncCmd::Shutdown).await.unwrap();
        worker.await.unwrap();
    }
}
