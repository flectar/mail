//! Which sidebar folders and sections the user left open.
//!
//! Nested folders start collapsed the first time they appear. Opening one is
//! remembered for the next launch, in `sidebar.json` beside the saved tabs.
//! The same file keeps account sections, labels, More, and the other rows
//! that fold the same way.

use super::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FILE_NAME: &str = "sidebar.json";
/// A save waits until expanding and collapsing have paused briefly.
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// A damaged file larger than this is ignored.
const MAX_FILE_BYTES: usize = 256 * 1024;

/// The expand and collapse state of the mail sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    /// Folders with children that the user, or the first-seen default, left
    /// closed.
    #[serde(default)]
    collapsed_folders: Vec<i64>,
    /// Folders with children already shown once, so a later launch does not
    /// collapse a folder the user opened.
    #[serde(default)]
    initialized_folders: Vec<i64>,
    /// Section keys such as `account:1` and `categories` that are closed.
    /// `None` is an older or partial file: keep the launch defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collapsed_sections: Option<Vec<String>>,
    /// Accounts whose labels and More rows have already been given their
    /// first-seen collapse.
    #[serde(default)]
    initialized_accounts: Vec<i64>,
}

impl Saved {
    fn from_state(state: &InboxState) -> Self {
        Self {
            collapsed_folders: sorted_i64(&state.collapsed_folder_ids),
            initialized_folders: sorted_i64(&state.initialized_sidebar_folders),
            collapsed_sections: Some(sorted_strings(&state.collapsed_sidebar_sections)),
            initialized_accounts: sorted_i64(&state.initialized_sidebar_accounts),
        }
    }

    fn apply(&self, state: &mut InboxState) {
        state.collapsed_folder_ids = self.collapsed_folders.iter().copied().collect();
        state.initialized_sidebar_folders = self.initialized_folders.iter().copied().collect();
        if let Some(sections) = &self.collapsed_sections {
            state.collapsed_sidebar_sections = sections.iter().cloned().collect();
        }
        state.initialized_sidebar_accounts = self.initialized_accounts.iter().copied().collect();
    }
}

fn sorted_i64(ids: &HashSet<i64>) -> Vec<i64> {
    let mut ids: Vec<_> = ids.iter().copied().collect();
    ids.sort_unstable();
    ids
}

fn sorted_strings(keys: &HashSet<String>) -> Vec<String> {
    let mut keys: Vec<_> = keys.iter().cloned().collect();
    keys.sort();
    keys
}

struct Store {
    path: PathBuf,
    runtime: tokio::runtime::Handle,
    saved: RefCell<Saved>,
    written: RefCell<Saved>,
    save_timer: slint::Timer,
    writes: Cell<u64>,
    newest_write: Arc<Mutex<u64>>,
}

thread_local! {
    static STORE: RefCell<Option<Rc<Store>>> = const { RefCell::new(None) };
}

fn store() -> Option<Rc<Store>> {
    STORE.with(|slot| slot.borrow().clone())
}

/// Read the saved sidebar. Call once, before the first mailbox rows arrive.
pub(crate) fn install(data_dir: &Path, runtime: &tokio::runtime::Handle) {
    let path = data_dir.join(FILE_NAME);
    let saved = read_file(&path).unwrap_or_default();
    STORE.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(Store {
            path,
            runtime: runtime.clone(),
            written: RefCell::new(saved.clone()),
            saved: RefCell::new(saved),
            save_timer: slint::Timer::default(),
            writes: Cell::new(0),
            newest_write: Arc::default(),
        }));
    });
}

/// Give the sidebar the folders and sections that were open last time.
pub(crate) fn restore(state: &mut InboxState) {
    let Some(store) = store() else {
        return;
    };
    store.saved.borrow().apply(state);
}

/// The sidebar's expand state changed. Save it once the rows settle, and
/// leave a drag's temporary opens out: a drag that is given up closes them
/// again.
pub(crate) fn changed(state: &InboxState) {
    let Some(store) = store() else {
        return;
    };
    if state.drag_opened_rows.dragging() {
        return;
    }
    let now = Saved::from_state(state);
    if *store.saved.borrow() == now {
        return;
    }
    *store.saved.borrow_mut() = now;
    let weak = Rc::downgrade(&store);
    store
        .save_timer
        .start(slint::TimerMode::SingleShot, SAVE_DELAY, move || {
            if let Some(store) = weak.upgrade() {
                store.save(false);
            }
        });
}

/// Write the sidebar now, for an app that is about to exit: timers stop with
/// the event loop.
pub(crate) fn flush() {
    if let Some(store) = store() {
        store.save_timer.stop();
        store.save(true);
    }
}

impl Store {
    fn save(&self, blocking: bool) {
        let saved = self.saved.borrow().clone();
        if *self.written.borrow() == saved {
            return;
        }
        *self.written.borrow_mut() = saved.clone();
        let number = self.writes.get() + 1;
        self.writes.set(number);
        let newest = Arc::clone(&self.newest_write);
        let path = self.path.clone();
        let write = move || {
            let mut newest = newest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *newest > number {
                return;
            }
            *newest = number;
            if let Err(error) = write_file(&path, &saved) {
                eprintln!("could not save sidebar state: {error}");
            }
        };
        if blocking {
            write();
        } else {
            self.runtime.spawn_blocking(write);
        }
    }
}

fn read_file(path: &Path) -> Option<Saved> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() > MAX_FILE_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn write_file(path: &Path, saved: &Saved) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path
        .parent()
        .ok_or("sidebar state has no parent directory")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, saved)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidebar_model::{collapse_new_account_sections, collapse_new_folder_sections};

    #[test]
    fn saved_sidebar_round_trip_and_recover_from_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert_eq!(read_file(&path), None);

        let saved = Saved {
            collapsed_folders: vec![20],
            initialized_folders: vec![10, 20],
            collapsed_sections: Some(vec!["account-labels:1".into(), "categories".into()]),
            initialized_accounts: vec![1],
        };
        write_file(&path, &saved).unwrap();
        assert_eq!(read_file(&path), Some(saved));

        std::fs::write(&path, b"{\"collapsedFolders\": \"wide\"}").unwrap();
        assert_eq!(read_file(&path), None);
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read_file(&path), None);
        // Fields a later version adds don't keep the rest from loading.
        std::fs::write(
            &path,
            br#"{"collapsedFolders":[7],"initializedFolders":[7,8],"monitor":"DP-1"}"#,
        )
        .unwrap();
        assert_eq!(
            read_file(&path),
            Some(Saved {
                collapsed_folders: vec![7],
                initialized_folders: vec![7, 8],
                collapsed_sections: None,
                initialized_accounts: vec![],
            })
        );
    }

    #[test]
    fn restored_expansion_survives_the_first_seen_collapse() {
        let mut initialized_folders = HashSet::new();
        let mut collapsed_folders = HashSet::new();
        let mut initialized_accounts = HashSet::new();
        let mut collapsed_sections = HashSet::from(["categories".into(), "global-labels".into()]);
        collapse_new_folder_sections([10, 20], &mut initialized_folders, &mut collapsed_folders);
        collapse_new_account_sections([1], &mut initialized_accounts, &mut collapsed_sections);
        assert!(collapsed_folders.contains(&10));
        collapsed_folders.remove(&10);
        collapsed_sections.remove("account-labels:1");
        collapsed_sections.remove("categories");

        let saved = Saved {
            collapsed_folders: sorted_i64(&collapsed_folders),
            initialized_folders: sorted_i64(&initialized_folders),
            collapsed_sections: Some(sorted_strings(&collapsed_sections)),
            initialized_accounts: sorted_i64(&initialized_accounts),
        };
        let mut collapsed_folders: HashSet<i64> = saved.collapsed_folders.iter().copied().collect();
        let mut initialized_folders: HashSet<i64> =
            saved.initialized_folders.iter().copied().collect();
        let mut collapsed_sections: HashSet<String> = saved
            .collapsed_sections
            .clone()
            .unwrap()
            .into_iter()
            .collect();
        let mut initialized_accounts: HashSet<i64> =
            saved.initialized_accounts.iter().copied().collect();
        collapse_new_folder_sections(
            [10, 20, 30],
            &mut initialized_folders,
            &mut collapsed_folders,
        );
        collapse_new_account_sections([1], &mut initialized_accounts, &mut collapsed_sections);

        assert!(
            !collapsed_folders.contains(&10),
            "a folder the user opened stays open after a restart"
        );
        assert!(collapsed_folders.contains(&20));
        assert!(
            collapsed_folders.contains(&30),
            "a folder that appears for the first time still starts collapsed"
        );
        assert!(!collapsed_sections.contains("account-labels:1"));
        assert!(!collapsed_sections.contains("categories"));
        assert!(collapsed_sections.contains("account-labels-more:1"));
    }
}
