//! The saved drafts that a composer or a call of an AI agent has open
//! (#1023). A save copies the draft's new files into the staging area and
//! replaces the files it had. Whoever still has the draft open may save the
//! files it opened, which copies them again, so the files a save replaced
//! stay until the last of them lets go of the draft.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::Core;

/// Who has which drafts open, and the files that saves replaced meanwhile.
#[derive(Default)]
pub(crate) struct OpenDrafts {
    drafts: Mutex<HashMap<i64, OpenDraft>>,
}

#[derive(Default)]
struct OpenDraft {
    /// The composers and agent calls that have the draft open.
    holds: usize,
    /// Those that only keep its files, for whom it isn't open.
    file_holds: usize,
    /// The staged files that saves replaced while the draft was open.
    replaced: Vec<String>,
    /// The Message-ID it had when a sync deleted it here.
    gone: Option<String>,
}

impl OpenDrafts {
    pub(crate) fn hold(self: &Arc<Self>, draft_id: i64, staging_root: PathBuf) -> DraftHold {
        self.lock().entry(draft_id).or_default().holds += 1;
        DraftHold {
            drafts: Arc::clone(self),
            draft_id,
            staging_root,
            files_only: false,
        }
    }

    pub(crate) fn hold_files(self: &Arc<Self>, draft_id: i64, staging_root: PathBuf) -> DraftHold {
        self.lock().entry(draft_id).or_default().file_holds += 1;
        DraftHold {
            drafts: Arc::clone(self),
            draft_id,
            staging_root,
            files_only: true,
        }
    }

    /// The files of `replaced` that can go now: all of them, unless someone
    /// has draft `draft_id` open or holds its files. Then they stay until the
    /// last hold on the draft is dropped.
    pub(crate) fn unless_open(&self, draft_id: i64, replaced: Vec<String>) -> Vec<String> {
        match self.lock().get_mut(&draft_id) {
            Some(open) => {
                open.replaced.extend(replaced);
                Vec::new()
            }
            None => replaced,
        }
    }

    /// Whether someone has draft `draft_id` open. A hold on its files alone
    /// doesn't count.
    pub(crate) fn is_open(&self, draft_id: i64) -> bool {
        self.lock()
            .get(&draft_id)
            .is_some_and(|draft| draft.holds > 0)
    }

    /// A sync deletes draft `draft_id`, which had this Message-ID.
    pub(crate) fn note_gone(&self, draft_id: i64, message_id: Option<String>) {
        if let Some(open) = self.lock().get_mut(&draft_id) {
            open.gone = message_id;
        }
    }

    /// The Message-ID of draft `draft_id`, if a sync deleted it while it was
    /// open.
    pub(crate) fn gone(&self, draft_id: i64) -> Option<String> {
        self.lock().get(&draft_id)?.gone.clone()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<i64, OpenDraft>> {
        // Each change to the map is whole, so one a panic interrupted can't
        // leave it half done.
        self.drafts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A saved draft that a composer or an agent's call has open, or whose files
/// are kept, until this is dropped.
#[must_use = "the draft is held only while its hold lives"]
pub struct DraftHold {
    drafts: Arc<OpenDrafts>,
    draft_id: i64,
    staging_root: PathBuf,
    files_only: bool,
}

impl Drop for DraftHold {
    fn drop(&mut self) {
        let replaced = {
            let mut drafts = self.drafts.lock();
            let Some(open) = drafts.get_mut(&self.draft_id) else {
                return;
            };
            if self.files_only {
                open.file_holds -= 1;
            } else {
                open.holds -= 1;
            }
            if open.holds > 0 || open.file_holds > 0 {
                return;
            }
            drafts
                .remove(&self.draft_id)
                .map(|open| open.replaced)
                .unwrap_or_default()
        };
        for path in replaced {
            crate::remove_staged_file(&self.staging_root, Path::new(&path));
        }
    }
}

impl Core {
    /// Keeps draft `draft_id` open for a composer or an agent's call until
    /// the hold is dropped. The files that saves replace meanwhile stay
    /// until then, since a save from whoever holds the draft copies the files
    /// it opened again.
    pub fn hold_draft(&self, draft_id: i64) -> DraftHold {
        self.open_drafts
            .hold(draft_id, self.paths.draft_attachments_dir())
    }

    /// Keeps the files that saves replace in draft `draft_id` until the hold
    /// is dropped, as Undo gives them back. The draft doesn't count as open,
    /// so its send can end meanwhile.
    pub fn hold_draft_files(&self, draft_id: i64) -> DraftHold {
        self.open_drafts
            .hold_files(draft_id, self.paths.draft_attachments_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A staged file in a folder of its own, as a save makes them.
    fn staged(root: &Path, name: &str) -> String {
        let folder = root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(format!("{name}.txt"));
        std::fs::write(&path, name).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn replaced_files_stay_until_the_last_hold_is_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let drafts = Arc::new(OpenDrafts::default());
        let (first, second) = (staged(&root, "first"), staged(&root, "second"));

        let composer = drafts.hold(7, root.clone());
        let agent = drafts.hold(7, root.clone());
        assert!(drafts.unless_open(7, vec![first.clone()]).is_empty());
        drop(agent);
        assert!(drafts.unless_open(7, vec![second.clone()]).is_empty());
        assert!(Path::new(&first).exists() && Path::new(&second).exists());

        drop(composer);
        assert!(!Path::new(&first).exists() && !Path::new(&second).exists());
        // Their folders go with them, and the staging area stays.
        assert!(!root.join("first").exists() && !root.join("second").exists());
        assert!(root.exists());
        // The draft is no longer open, so the next files go at once.
        let third = staged(&root, "third");
        assert_eq!(drafts.unless_open(7, vec![third.clone()]), [third]);
    }

    #[test]
    fn a_hold_on_the_files_keeps_them_without_opening_the_draft() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        for files_go_last in [true, false] {
            let drafts = Arc::new(OpenDrafts::default());
            let replaced = staged(&root, "replaced");
            let composer = drafts.hold(7, root.clone());
            let files = drafts.hold_files(7, root.clone());
            assert!(drafts.is_open(7));
            assert!(drafts.unless_open(7, vec![replaced.clone()]).is_empty());
            let last = if files_go_last {
                drop(composer);
                files
            } else {
                drop(files);
                composer
            };
            assert_eq!(drafts.is_open(7), !files_go_last);
            assert!(Path::new(&replaced).exists());
            drop(last);
            assert!(!drafts.is_open(7));
            assert!(!Path::new(&replaced).exists());
        }
        // With nobody else there, files replaced from then on stay too.
        let drafts = Arc::new(OpenDrafts::default());
        let replaced = staged(&root, "replaced");
        let _files = drafts.hold_files(7, root.clone());
        assert!(!drafts.is_open(7));
        assert!(drafts.unless_open(7, vec![replaced.clone()]).is_empty());
        assert!(Path::new(&replaced).exists());
    }

    #[test]
    fn a_hold_keeps_only_the_files_of_its_own_draft() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let drafts = Arc::new(OpenDrafts::default());
        let (first, second) = (staged(&root, "first"), staged(&root, "second"));

        let other = drafts.hold(8, root.clone());
        assert_eq!(drafts.unless_open(7, vec![first.clone()]), [first]);
        assert!(drafts.unless_open(8, vec![second.clone()]).is_empty());
        let again = drafts.hold(8, root.clone());
        drop(other);
        assert!(Path::new(&second).exists());
        drop(again);
        assert!(!Path::new(&second).exists());
    }

    #[test]
    fn a_dropped_hold_leaves_files_outside_the_staging_area() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("draft_attachments");
        std::fs::create_dir_all(&root).unwrap();
        let drafts = Arc::new(OpenDrafts::default());
        let outside = staged(temp.path(), "outside");

        let hold = drafts.hold(7, root.clone());
        assert!(drafts.unless_open(7, vec![outside.clone()]).is_empty());
        drop(hold);
        assert!(Path::new(&outside).exists());
    }
}
