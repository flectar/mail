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

/// The sections that start closed, before the user opens any.
pub(crate) fn sections_closed_at_first() -> HashSet<String> {
    HashSet::from([
        "categories".into(),
        "global-labels".into(),
        // The mailboxes under More wait there, as in Gmail.
        crate::sidebar_views::UNIFIED_MORE.into(),
    ])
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

/// Whether the sidebar's section `key` is closed, for a sidebar that has no
/// [`InboxState`] at hand.
pub(crate) fn is_closed(key: &str) -> bool {
    store().is_some_and(|store| {
        let saved = store.saved.borrow();
        let closed = saved.collapsed_sections.as_deref().unwrap_or_default();
        closed.iter().any(|section| section == key)
    })
}

/// An account is gone, and a later one can get its number: forget which of
/// its sections and folders were open.
pub(crate) fn forget_account(state: &mut InboxState, account_id: i64) {
    state.initialized_sidebar_accounts.remove(&account_id);
    for key in [
        format!("account:{account_id}"),
        format!("account-labels:{account_id}"),
        format!("account-labels-more:{account_id}"),
        crate::sidebar_views::account_more_key(account_id),
        format!("calendars-mine:{account_id}"),
        format!("calendars-other:{account_id}"),
    ] {
        state.collapsed_sidebar_sections.remove(&key);
    }
    let labels = format!("gmail-label:{account_id}:");
    state
        .collapsed_sidebar_sections
        .retain(|key| !key.starts_with(&labels));
    for row in &state.mailboxes {
        if row.account_id == account_id {
            state.collapsed_folder_ids.remove(&row.folder_id);
            state.initialized_sidebar_folders.remove(&row.folder_id);
        }
    }
}

/// Deleting local data also deletes the saved sidebar, which starts over as
/// on a new device. A pending save is cancelled so it cannot write the old
/// one back.
pub(crate) fn reset(state: &mut InboxState) {
    Saved {
        collapsed_sections: Some(sorted_strings(&sections_closed_at_first())),
        ..Saved::default()
    }
    .apply(state);
    let Some(store) = store() else {
        return;
    };
    store.save_timer.stop();
    let now = Saved::from_state(state);
    *store.saved.borrow_mut() = now.clone();
    *store.written.borrow_mut() = now;
    store.write(None, true);
}

/// Write the sidebar now, for an app that is about to exit or that the system
/// may end: timers stop with the event loop.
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
        self.write(Some(saved), blocking);
    }

    /// Write the file, or delete it for `None`. Writes run one at a time, and
    /// one that finds a newer write done skips, so an older sidebar can never
    /// replace a newer one.
    fn write(&self, saved: Option<Saved>, blocking: bool) {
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
            match saved {
                Some(saved) => {
                    if let Err(error) = write_file(&path, &saved) {
                        tracing::warn!(%error, "could not save sidebar state");
                    }
                }
                None => {
                    if let Err(error) = std::fs::remove_file(&path)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        tracing::warn!(%error, "could not delete sidebar state");
                    }
                }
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
    use crate::account_removal_tests::{Headless, account};
    use crate::sidebar_model::{collapse_new_account_sections, collapse_new_folder_sections};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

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

    /// The app as it starts with the sidebar saved in `dir`, and with
    /// `accounts`, each with a folder that holds others: folder 10 in
    /// account 1, folder 20 in account 2.
    fn start(
        app: &AppWindow,
        runtime: &tokio::runtime::Runtime,
        dir: &Path,
        accounts: &[i64],
    ) -> Rc<RefCell<InboxState>> {
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.join("warm.json")),
        );
        install(dir, runtime.handle());
        restore(&mut state);
        let _ = state.set_connected_accounts(accounts.iter().map(|id| account(*id)).collect());
        state.set_mailboxes(folders(accounts));
        let state = Rc::new(RefCell::new(state));
        refresh_sidebar(&state);
        state
    }

    fn folders(accounts: &[i64]) -> Vec<MailboxEntry> {
        let fixture = fixture_mailboxes(&fixture_messages());
        let heading = fixture.iter().find(|row| row.is_account).unwrap();
        let folder = fixture.iter().find(|row| !row.is_account).unwrap();
        accounts
            .iter()
            .flat_map(|account_id| {
                [
                    MailboxEntry {
                        account_id: *account_id,
                        ..heading.clone()
                    },
                    MailboxEntry {
                        account_id: *account_id,
                        folder_id: account_id * 10,
                        has_children: true,
                        ..folder.clone()
                    },
                ]
            })
            .collect()
    }

    fn app() -> (AppWindow, tokio::runtime::Runtime, tempfile::TempDir) {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        (
            AppWindow::new().unwrap(),
            runtime,
            tempfile::tempdir().unwrap(),
        )
    }

    /// Close account 1 and open its folder and its labels, as the user would.
    fn fold(state: &Rc<RefCell<InboxState>>) {
        {
            let mut state = state.borrow_mut();
            state.collapsed_sidebar_sections.insert("account:1".into());
            state.collapsed_sidebar_sections.remove("account-labels:1");
            state.collapsed_folder_ids.remove(&10);
        }
        refresh_sidebar(state);
    }

    #[test]
    fn a_collapsed_account_comes_back_after_a_restart() {
        let (app, runtime, dir) = app();
        fold(&start(&app, &runtime, dir.path(), &[1, 2]));
        flush();

        let state = start(&app, &runtime, dir.path(), &[1, 2]);
        let state = state.borrow();
        let open = |key: &str| !state.collapsed_sidebar_sections.contains(key);
        assert!(!open("account:1"));
        assert!(open("account-labels:1"));
        assert!(open("account:2"));
        assert!(!open("account-labels:2"));
        assert!(!state.collapsed_folder_ids.contains(&10));
        assert!(state.collapsed_folder_ids.contains(&20));
    }

    #[test]
    fn nothing_comes_back_after_local_data_was_deleted() {
        let (app, runtime, dir) = app();
        let state = start(&app, &runtime, dir.path(), &[1]);
        fold(&state);
        flush();
        assert!(dir.path().join(FILE_NAME).exists());
        // A change whose save still waits must not write the old one back.
        state
            .borrow_mut()
            .collapsed_sidebar_sections
            .remove("categories");
        refresh_sidebar(&state);

        {
            let mut state = state.borrow_mut();
            state.connected_accounts.clear();
            state.mailboxes.clear();
            reset(&mut state);
        }
        refresh_sidebar(&state);
        flush();
        assert!(!dir.path().join(FILE_NAME).exists());

        // The next account gets the same number, with or without a restart.
        {
            let mut state = state.borrow_mut();
            let _ = state.set_connected_accounts(vec![account(1)]);
            state.set_mailboxes(folders(&[1]));
        }
        refresh_sidebar(&state);
        for state in [state, start(&app, &runtime, dir.path(), &[1])] {
            let state = state.borrow();
            let open = |key: &str| !state.collapsed_sidebar_sections.contains(key);
            assert!(open("account:1"));
            assert!(!open("account-labels:1"));
            assert!(!open("categories"));
            assert!(state.collapsed_folder_ids.contains(&10));
        }
    }

    #[test]
    fn a_new_account_or_folder_does_not_take_over_what_a_gone_one_left() {
        let (app, runtime, dir) = app();
        let state = start(&app, &runtime, dir.path(), &[1, 2]);
        fold(&state);
        // A profile that hides account 1 leaves its folders out for a while.
        state.borrow_mut().set_mailboxes(folders(&[2]));
        state.borrow_mut().set_mailboxes(folders(&[1, 2]));
        refresh_sidebar(&state);
        assert!(!state.borrow().collapsed_folder_ids.contains(&10));

        // Folder 10 is deleted, and the next one gets its number.
        let mut without = folders(&[1, 2]);
        without.retain(|row| row.folder_id != 10);
        state.borrow_mut().set_mailboxes(without);
        state.borrow_mut().set_mailboxes(folders(&[1, 2]));
        refresh_sidebar(&state);
        assert!(state.borrow().collapsed_folder_ids.contains(&10));

        // So does the next account once account 1 is gone.
        for label in ["gmail-label:1:5", "gmail-label:12:5"] {
            state
                .borrow_mut()
                .collapsed_sidebar_sections
                .insert(label.into());
        }
        for accounts in [vec![account(2)], vec![account(1), account(2)]] {
            let _ = state.borrow_mut().set_connected_accounts(accounts);
            refresh_sidebar(&state);
        }
        let state = state.borrow();
        assert!(!state.collapsed_sidebar_sections.contains("account:1"));
        assert!(!state.collapsed_sidebar_sections.contains("gmail-label:1:5"));
        assert!(
            state
                .collapsed_sidebar_sections
                .contains("gmail-label:12:5")
        );
        assert!(
            state
                .collapsed_sidebar_sections
                .contains("account-labels:1")
        );
    }

    #[test]
    fn a_closed_calendar_list_comes_back_until_its_account_goes() {
        let (app, runtime, dir) = app();
        let state = start(&app, &runtime, dir.path(), &[1, 2]);
        for key in ["calendars-mine:1", "calendars-other:1", "calendars-other:12"] {
            state
                .borrow_mut()
                .collapsed_sidebar_sections
                .insert(key.into());
        }
        refresh_sidebar(&state);
        flush();

        let state = start(&app, &runtime, dir.path(), &[1, 2]);
        assert!(is_closed("calendars-mine:1"));
        assert!(is_closed("calendars-other:1"));
        assert!(!is_closed("calendars-mine:2"));
        forget_account(&mut state.borrow_mut(), 1);
        refresh_sidebar(&state);
        assert!(!is_closed("calendars-mine:1"));
        assert!(!is_closed("calendars-other:1"));
        assert!(is_closed("calendars-other:12"));
    }

    /// Accounts that couldn't be read come in as an empty list.
    #[test]
    fn accounts_that_could_not_be_read_keep_what_was_open() {
        let (app, runtime, dir) = app();
        let state = start(&app, &runtime, dir.path(), &[1, 2]);
        fold(&state);
        for accounts in [vec![], vec![account(1), account(2)]] {
            let _ = state.borrow_mut().set_connected_accounts(accounts);
            refresh_sidebar(&state);
        }
        let state = state.borrow();
        assert!(state.collapsed_sidebar_sections.contains("account:1"));
        assert!(
            !state
                .collapsed_sidebar_sections
                .contains("account-labels:1")
        );
    }

    #[test]
    fn removing_an_account_leaves_the_folders_a_profile_hides_as_they_were() {
        let (app, runtime, dir) = app();
        let state = start(&app, &runtime, dir.path(), &[1, 2, 3]);
        fold(&state);
        // The profile shows accounts 2 and 3, and account 3 is removed.
        state.borrow_mut().set_mailboxes(folders(&[2, 3]));
        crate::account_controller::reconcile_removed_account(&mut state.borrow_mut(), 3);
        let state = state.borrow();
        assert!(state.initialized_sidebar_folders.contains(&10));
        assert!(state.collapsed_folder_ids.contains(&20));
        assert!(!state.collapsed_folder_ids.contains(&30));
    }
}
