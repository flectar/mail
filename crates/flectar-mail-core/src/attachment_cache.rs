//! The folders of the files taken out of messages, one for each attachment
//! ([`attachments_dir`]). An attachment's folder goes once its row is gone,
//! with its message or alone, whatever deleted it: the mail store tells of
//! each such row after its deletion is committed. A message that moves, or
//! waits in Trash, keeps its rows and so its files.
//!
//! A file that is being saved or belongs to a message being written is held
//! ([`Core::hold_attachment`]) and goes once nothing holds it. What an
//! interrupted run or an older version left goes in the background, some time
//! after a start.
//!
//! Only folders named by a number are looked at. The files of drafts
//! ([`draft_cache_dir`]) and of searches on a server have folders of other
//! names, and rules of their own.
//!
//! [`attachments_dir`]: crate::config::Paths::attachments_dir
//! [`draft_cache_dir`]: crate::config::Paths::draft_cache_dir

use crate::Core;
use crate::error::{CoreError, Result};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long after the accounts have started the folders are looked through,
/// so the first sync comes first.
const LOOK_AFTER: Duration = Duration::from_secs(2 * 60);
/// Where a file goes whose place is taken by one still in use. No attachment
/// is stored under a name that begins with a dot.
const NEXT_FOLDER: &str = ".new";
/// How many attachments are looked up at once.
const AT_ONCE: usize = 200;

/// What the folders of attachments are used for right now.
#[derive(Default)]
pub(crate) struct AttachmentCache {
    /// Shared by those who write a file and tell its row of it, and taken
    /// alone to remove folders. A row deleted a moment ago can give its number
    /// to a new one, so no file may arrive between the look for a row and the
    /// removal of its folder.
    changing: tokio::sync::RwLock<()>,
    held: Mutex<Held>,
    /// Wakes the loop for the attachments in [`Held::gone`].
    wake: tokio::sync::Notify,
}

#[derive(Default)]
struct Held {
    /// How often each attachment is held.
    by: HashMap<i64, usize>,
    /// The held ones whose folders wait to go.
    waiting: HashSet<i64>,
    /// Those whose folders are to be looked at.
    gone: Vec<i64>,
}

impl AttachmentCache {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Taken while a file is written to an attachment's folder and its row is
    /// told of it.
    pub(crate) async fn writing(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.changing.read().await
    }

    /// The folder for a file of attachment `id` named `name`, `folder` as a
    /// rule. While the attachment is held, a file of that name there can be
    /// one of a deleted attachment that had the same number, and is in use:
    /// the new one goes to a folder of its own below. Called while
    /// [`writing`](Self::writing).
    pub(crate) async fn folder_for(
        &self,
        id: i64,
        mut folder: PathBuf,
        name: &str,
    ) -> std::io::Result<PathBuf> {
        let is_held = self.held().by.contains_key(&id);
        if is_held {
            while tokio::fs::try_exists(folder.join(name)).await? {
                folder.push(NEXT_FOLDER);
            }
        }
        Ok(folder)
    }

    /// Keeps the file of attachment `id` until the hold is dropped.
    pub(crate) fn hold(self: &Arc<Self>, id: i64) -> AttachmentHold {
        *self.held().by.entry(id).or_default() += 1;
        AttachmentHold {
            cache: self.clone(),
            id,
        }
    }

    /// Has the folder of attachment `id` removed if its row is gone.
    pub(crate) fn look_at(&self, id: i64) {
        self.held().gone.push(id);
        self.wake.notify_one();
    }
}

/// Keeps the file of an attachment on this device until it is dropped, also
/// when its message is deleted meanwhile.
pub struct AttachmentHold {
    cache: Arc<AttachmentCache>,
    id: i64,
}

impl Drop for AttachmentHold {
    fn drop(&mut self) {
        let mut held = self.cache.held();
        let Some(count) = held.by.get_mut(&self.id) else {
            return;
        };
        *count -= 1;
        if *count > 0 {
            return;
        }
        held.by.remove(&self.id);
        if held.waiting.remove(&self.id) {
            held.gone.push(self.id);
            drop(held);
            self.cache.wake.notify_one();
        }
    }
}

impl Core {
    /// Keeps the file of attachment `id` where [`Core::get_attachment`] finds
    /// it, until the hold is dropped. Taken before the file is asked for, it
    /// leaves no moment in which the file can go.
    pub fn hold_attachment(&self, id: i64) -> AttachmentHold {
        self.attachment_cache.hold(id)
    }

    /// Keeps the file of attachment `id` until the app ends, for a caller that
    /// can't say when it is done with it.
    pub(crate) fn keep_attachment(&self, id: i64) {
        std::mem::forget(self.hold_attachment(id));
    }

    /// Long-lived loop: removes the folders of attachments whose rows went,
    /// and once, some time after the accounts have started, those that no
    /// longer have one.
    pub(crate) async fn attachment_cache_loop(&self) {
        let Some(mut deleted) = self.db.deleted_attachments() else {
            return;
        };
        let look = async {
            let mut started = self.accounts_started.subscribe();
            let _ = started.wait_for(|started| *started).await;
            tokio::time::sleep(LOOK_AFTER).await;
        };
        tokio::pin!(look);
        let mut looked = false;
        loop {
            let ids = tokio::select! {
                ids = deleted.recv() => {
                    let Some(mut ids) = ids else { return };
                    while let Ok(more) = deleted.try_recv() {
                        ids.extend(more);
                    }
                    ids
                }
                () = self.attachment_cache.wake.notified() => {
                    std::mem::take(&mut self.attachment_cache.held().gone)
                }
                () = &mut look, if !looked => {
                    looked = true;
                    self.attachments_with_folders().await
                }
            };
            self.remove_attachment_folders(ids).await;
        }
    }

    /// The numbers of all attachments that have a folder.
    async fn attachments_with_folders(&self) -> Vec<i64> {
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || {
            let mut ids = Vec::new();
            for account in numbered_folders(&paths.attachments_root()) {
                ids.extend(numbered_folders(&paths.attachments_dir(account)));
            }
            ids
        })
        .await
        .unwrap_or_default()
    }

    /// Removes the folders of those of `ids` that no attachment has a file
    /// in. One that is held waits for its last hold.
    async fn remove_attachment_folders(&self, ids: Vec<i64>) {
        if ids.is_empty() {
            return;
        }
        let root = self.paths.attachments_root();
        let accounts = tokio::task::spawn_blocking(move || numbered_folders(&root))
            .await
            .unwrap_or_default();
        for ids in ids.chunks(AT_ONCE) {
            if let Err(error) = self.remove_some_attachment_folders(ids, &accounts).await {
                tracing::warn!(%error, "files of deleted attachments stay for now");
            }
        }
    }

    async fn remove_some_attachment_folders(&self, ids: &[i64], accounts: &[i64]) -> Result<()> {
        let _alone = self.attachment_cache.changing.write().await;
        let asked = serde_json::to_string(ids)?;
        let used = self
            .db
            .read(move |conn| {
                let mut statement = conn.prepare_cached(
                    "SELECT a.id FROM json_each(?1) AS asked
                     CROSS JOIN attachments a ON a.id = asked.value
                     WHERE a.file_path IS NOT NULL",
                )?;
                Ok(statement
                    .query_map([asked], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<HashSet<_>>>()?)
            })
            .await?;
        let unused: Vec<i64> = {
            // Whoever holds an attachment did so before asking for its file,
            // so a hold taken from here on finds no row, or fetches the file
            // anew.
            let mut held = self.attachment_cache.held();
            let mut unused = Vec::new();
            for id in ids.iter().copied().filter(|id| !used.contains(id)) {
                if held.by.contains_key(&id) {
                    held.waiting.insert(id);
                } else {
                    unused.push(id);
                }
            }
            unused
        };
        if unused.is_empty() {
            return Ok(());
        }
        let folders: Vec<PathBuf> = accounts
            .iter()
            .map(|account| self.paths.attachments_dir(*account))
            .collect();
        tokio::task::spawn_blocking(move || remove_folders(&folders, &unused))
            .await
            .map_err(|error| CoreError::Other(error.to_string()))
    }
}

/// The folders in `directory` that are named by a number.
fn numbered_folders(directory: &Path) -> Vec<i64> {
    let entries = std::fs::read_dir(directory).into_iter().flatten().flatten();
    entries
        // Not one that a link stands for.
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = name.to_str()?.parse::<i64>().ok()?;
            (number.to_string().as_str() == name.to_str()?).then_some(number)
        })
        .collect()
}

/// A folder that can't go, as another program has its file open, is left for
/// the look after the next start.
fn remove_folders(accounts: &[PathBuf], ids: &[i64]) {
    for folder in accounts {
        for id in ids {
            if let Err(error) = std::fs::remove_dir_all(folder.join(id.to_string()))
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::debug!(%error, "the file of a deleted attachment stays for now");
            }
        }
    }
}

#[cfg(test)]
#[path = "attachment_cache_tests.rs"]
mod tests;
