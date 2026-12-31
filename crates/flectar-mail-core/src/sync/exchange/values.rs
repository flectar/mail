//! Which folders of an Exchange mailbox changed since the last check, asked
//! with one request instead of one for each folder.
//!
//! A folder has the time its mail last changed and how many messages were
//! ever deleted from it, and "a client can monitor these aggregated
//! properties on a folder" to tell whether to synchronize what is in it
//! ([MS-OXCFXICS], Identifying Objects and Maintaining Change Numbers). A
//! message marked read or unread gets a change number apart from its own
//! (3.2.5.6), so that time needn't move then, and the counts of all and of
//! unread messages are compared too. One message marked read and another
//! unread at once show in none of them. The server's events name that folder,
//! and every now and then a check asks about each folder as before.
//!
//! How often the values miss a change, and which servers give all four, isn't
//! in the documents. This was tried with Stalwart 1.3, which leaves out how
//! many messages were deleted, and with the made-up mailbox of the tests, but
//! never with Microsoft's own Exchange. So a check of every folder also tells
//! whether the values can be trusted.

use crate::db::repo::ews::SyncedFolder;
use crate::error::{CoreError, Result};
use crate::exchange::Client;
use crate::exchange::mail::FolderValues;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The most folders one request asks about. Each answer is a few numbers.
const FOLDERS: usize = 100;

/// The values of folders by their ids here.
pub(super) type Now = HashMap<i64, FolderValues>;

/// What the folders' values were when their changes were last read. They go
/// with the connection, so a check after a break asks about every folder.
#[derive(Default)]
pub(super) struct Values {
    known: HashMap<i64, Known>,
    /// The server's values don't tell of every change, or it leaves some out.
    /// Every check asks about each folder until the app starts again.
    unreliable: Arc<AtomicBool>,
}

struct Known {
    values: FolderValues,
    /// They were the same at two checks. The time is in whole seconds, so
    /// another change in the second of the last one could go unseen.
    settled: bool,
}

impl Values {
    pub(super) fn new(unreliable: Arc<AtomicBool>) -> Self {
        Self {
            known: HashMap::new(),
            unreliable,
        }
    }

    /// The values of `folders` now. Those missing are asked about.
    pub(super) async fn read(&self, client: &Client, folders: &[SyncedFolder]) -> Result<Now> {
        let mut now = Now::new();
        if self.unreliable.load(Ordering::Relaxed) {
            return Ok(now);
        }
        for batch in folders.chunks(FOLDERS) {
            let ids = batch
                .iter()
                .map(|folder| folder.ews_id.clone())
                .collect::<Vec<_>>();
            let answers = match client.folder_values(&ids).await {
                Ok(answers) => answers,
                Err(
                    error @ (CoreError::Auth(_)
                    | CoreError::NeedsReauth
                    | CoreError::RateLimited { .. }),
                ) => return Err(error),
                // Something on the way may not like this one request. If the
                // server is away, the next question tells.
                Err(error) => {
                    tracing::debug!(%error, "Exchange: the folders' values couldn't be read; asking about each folder");
                    return Ok(Now::new());
                }
            };
            for (folder, answer) in batch.iter().zip(answers) {
                match answer {
                    Ok(Some(values)) => {
                        now.insert(folder.id, values);
                    }
                    Err(problem) if problem.code() == super::FOLDER_NOT_FOUND => {}
                    Ok(None) | Err(_) => {
                        self.distrust();
                        return Ok(Now::new());
                    }
                }
            }
        }
        Ok(now)
    }

    /// Whether nothing changed in the folder since its changes were read.
    pub(super) fn same(&self, folder_id: i64, now: &Now) -> bool {
        self.known
            .get(&folder_id)
            .is_some_and(|known| known.settled && now.get(&folder_id) == Some(&known.values))
    }

    /// Keeps the folder's values `now` from before its changes were read. If
    /// they weren't read, the next check asks about it.
    pub(super) fn keep(&mut self, folder_id: i64, now: &Now) {
        let Some(values) = now.get(&folder_id) else {
            self.known.remove(&folder_id);
            return;
        };
        let settled = self
            .known
            .get(&folder_id)
            .is_some_and(|known| known.values == *values);
        let values = values.clone();
        self.known.insert(folder_id, Known { values, settled });
    }

    pub(super) fn forget(&mut self, folder_id: i64) {
        self.known.remove(&folder_id);
    }

    /// `folders` had news though their values were the same. If they still
    /// are, the news didn't come during the check, and the values don't tell
    /// of everything.
    pub(super) async fn check(&self, client: &Client, folders: &[SyncedFolder]) -> Result<()> {
        if folders.is_empty() {
            return Ok(());
        }
        let now = self.read(client, folders).await?;
        if folders.iter().any(|folder| self.same(folder.id, &now)) {
            self.distrust();
        }
        Ok(())
    }

    fn distrust(&self) {
        if !self.unreliable.swap(true, Ordering::Relaxed) {
            tracing::info!(
                "Exchange: the folders' values don't tell of every change; asking about each folder from now on"
            );
        }
    }
}
