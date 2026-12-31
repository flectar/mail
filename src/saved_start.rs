//! What the window shows first is from the last run: its settings, which
//! decide how the window looks, and the list of mail. A thread reads both from
//! the disk while the app starts, so that they are there when the window needs
//! them, and the first picture has the list in it.
//!
//! The thread begins before the app knows whether another process has the
//! profile. So it changes nothing, and what it read counts only if the files
//! are the same once this process is the one to use them.

use crate::Scope;
use crate::startup::{SavedList, WarmStartSnapshot, clear_warm_start_snapshot, read_saved_list};
use flectar_mail_core::{
    config::Paths,
    models::{MailGrouping, StartupPresentation},
};
use std::{
    path::Path,
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    time::{Duration, SystemTime},
};
use tokio::sync::oneshot;

/// How long the window waits for the list where the thread isn't done yet. A
/// disk that takes longer shows the list in a second picture.
pub(crate) const LONGEST_WAIT: Duration = Duration::from_millis(5);

/// When the files a start reads were last written, and how large they are.
#[derive(PartialEq, Eq)]
struct Written([Option<(SystemTime, u64)>; 3]);

impl Written {
    fn now(paths: &Paths) -> Self {
        let written = |path: &Path| {
            let file = std::fs::metadata(path).ok()?;
            // Reading a database can leave an empty log beside it.
            (file.len() > 0).then_some((file.modified().ok()?, file.len()))
        };
        let settings = paths.db_file();
        let mut log = settings.clone().into_os_string();
        log.push("-wal");
        Self([
            written(&settings),
            written(log.as_ref()),
            written(&paths.warm_start_file()),
        ])
    }
}

pub(crate) struct SavedStart {
    paths: Paths,
    settings: Receiver<(Written, StartupPresentation)>,
    list: Receiver<SavedList>,
}

impl SavedStart {
    /// Starts to read. Where there is no thread to be had, the settings are
    /// read when they are asked for, and the list isn't shown.
    pub(crate) fn read(paths: &Paths) -> Self {
        let (settings_tx, settings) = channel();
        let (list_tx, list) = channel();
        let from = paths.clone();
        let _ = std::thread::Builder::new()
            .name("saved-start".into())
            .spawn(move || {
                let written = Written::now(&from);
                let saved = flectar_mail_core::startup_presentation(&from);
                let grouping = saved.grouping;
                // A retry only asks for the list.
                let _ = settings_tx.send((written, saved));
                let _ = list_tx.send(read_list(&from, grouping));
            });
        Self {
            paths: paths.clone(),
            settings,
            list,
        }
    }

    /// The saved settings. Ask for them once this process is the one to use
    /// the profile: one that was closing may have written until then, or kept
    /// the thread from reading them. A first start has no store and looks twice.
    pub(crate) fn settings(&mut self) -> StartupPresentation {
        if let Ok((written, saved)) = self.settings.recv()
            && saved.read
            && written == Written::now(&self.paths)
        {
            return saved;
        }
        let saved = flectar_mail_core::startup_presentation(&self.paths);
        let (list_tx, list) = channel();
        let (from, grouping) = (self.paths.clone(), saved.grouping);
        let _ = std::thread::Builder::new()
            .name("saved-start".into())
            .spawn(move || list_tx.send(read_list(&from, grouping)));
        self.list = list;
        saved
    }

    /// The saved list, if it is there within `wait`.
    pub(crate) fn list(self, wait: Duration) -> List {
        match self.list.recv_timeout(wait) {
            Ok(list) => List::Read(list),
            Err(RecvTimeoutError::Timeout) => List::Coming(self.list),
            Err(RecvTimeoutError::Disconnected) => List::Read(SavedList::default()),
        }
    }
}

/// Rows saved in the other grouping would be replaced at once.
fn read_list(paths: &Paths, grouping: MailGrouping) -> SavedList {
    let mut list = read_saved_list(&paths.warm_start_file());
    list.snapshot = list
        .snapshot
        .filter(|snapshot| snapshot.grouping == grouping);
    list
}

/// What a load of the store knows of the list saved before it.
pub(crate) enum FirstList {
    /// The window's first picture has it, and `painted` tells when that was
    /// on the screen.
    Shown {
        scope: Scope,
        painted: oneshot::Receiver<()>,
    },
    NotYet(List),
}

pub(crate) enum List {
    Read(SavedList),
    Coming(Receiver<SavedList>),
}

impl List {
    /// The list, for a window that doesn't show it yet. Only the process that
    /// uses the profile asks, so it also deletes a file that can't be read.
    pub(crate) async fn into_shown(self, paths: &Paths) -> Option<Box<WarmStartSnapshot>> {
        let list = match self {
            Self::Read(list) => list,
            Self::Coming(coming) => tokio::task::spawn_blocking(move || coming.recv())
                .await
                .ok()?
                .ok()?,
        };
        if list.broken {
            let _ = clear_warm_start_snapshot(&paths.warm_start_file());
        }
        list.snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::startup::warm_start_tests::write_saved_list;

    const NO_WAIT: Duration = Duration::ZERO;
    /// Longer than any disk takes here.
    const LONG: Duration = Duration::from_secs(60);

    fn profile() -> (tempfile::TempDir, Paths) {
        let folder = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(folder.path());
        std::fs::create_dir_all(paths.warm_start_file().parent().unwrap()).unwrap();
        (folder, paths)
    }

    fn list(list: List) -> SavedList {
        match list {
            List::Read(list) => list,
            _ => panic!("the list isn't there"),
        }
    }

    #[test]
    fn the_list_is_there_for_the_first_picture() {
        let (_folder, paths) = profile();
        write_saved_list(&paths, MailGrouping::Conversations);
        let mut start = SavedStart::read(&paths);
        assert_eq!(start.settings().grouping, MailGrouping::Conversations);
        let list = list(start.list(LONG));
        assert_eq!(list.snapshot.unwrap().messages.len(), 1);
        assert!(!list.broken);
    }

    #[test]
    fn a_list_in_the_other_grouping_is_not_shown() {
        let (_folder, paths) = profile();
        write_saved_list(&paths, MailGrouping::Messages);
        let mut start = SavedStart::read(&paths);
        start.settings();
        let list = list(start.list(LONG));
        assert!(list.snapshot.is_none() && !list.broken);
        assert!(
            paths.warm_start_file().exists(),
            "the next save replaces it"
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_stays_until_the_profile_is_ours() {
        let (_folder, paths) = profile();
        let too_large = vec![b' '; 2 * 1024 * 1024 + 1];
        for broken in [&br#"{"format_version":999}"#[..], b"{", &too_large] {
            std::fs::write(paths.warm_start_file(), broken).unwrap();
            let mut start = SavedStart::read(&paths);
            start.settings();
            let list = start.list(LONG);
            assert!(paths.warm_start_file().exists());
            assert!(list.into_shown(&paths).await.is_none());
            assert!(!paths.warm_start_file().exists());
        }
        // A first start has no file.
        let mut start = SavedStart::read(&paths);
        start.settings();
        assert!(!list(start.list(LONG)).broken);
    }

    #[tokio::test]
    async fn a_list_that_comes_late_still_comes() {
        let (_folder, paths) = profile();
        write_saved_list(&paths, MailGrouping::Conversations);
        let (list_tx, coming) = channel();
        let start = SavedStart {
            paths: paths.clone(),
            settings: channel().1,
            list: coming,
        };
        let list = start.list(NO_WAIT);
        assert!(matches!(list, List::Coming(_)));
        list_tx
            .send(read_list(&paths, MailGrouping::Conversations))
            .unwrap();
        assert!(list.into_shown(&paths).await.is_some());
    }

    /// A process that was closing saves its list after this one began to read.
    #[test]
    fn what_another_process_wrote_meanwhile_is_read_again() {
        let (_folder, paths) = profile();
        let (settings_tx, settings) = channel();
        let (list_tx, old_list) = channel();
        settings_tx
            .send((
                Written::now(&paths),
                StartupPresentation {
                    window_frame: Some("integrated".into()),
                    read: true,
                    ..Default::default()
                },
            ))
            .unwrap();
        list_tx.send(SavedList::default()).unwrap();
        let mut start = SavedStart {
            paths: paths.clone(),
            settings,
            list: old_list,
        };
        write_saved_list(&paths, MailGrouping::Conversations);
        assert_eq!(start.settings().window_frame, None);
        assert!(list(start.list(LONG)).snapshot.is_some());
    }

    /// A process that is closing can hold the database for a moment without
    /// writing to it. The defaults read then are not what the user chose.
    #[test]
    fn settings_that_could_not_be_read_are_read_again() {
        let (_folder, paths) = profile();
        write_saved_list(&paths, MailGrouping::Conversations);
        let (settings_tx, settings) = channel();
        let (list_tx, old_list) = channel();
        let unread = StartupPresentation {
            grouping: MailGrouping::Messages,
            ..Default::default()
        };
        settings_tx.send((Written::now(&paths), unread)).unwrap();
        list_tx.send(SavedList::default()).unwrap();
        let mut start = SavedStart {
            paths,
            settings,
            list: old_list,
        };
        assert_eq!(start.settings().grouping, MailGrouping::Conversations);
        assert!(list(start.list(LONG)).snapshot.is_some());
    }

    /// The store has no settings until somebody changes one, which is nothing
    /// to look for twice.
    #[test]
    fn a_store_without_settings_is_read_once() {
        let (_folder, paths) = profile();
        write_saved_list(&paths, MailGrouping::Conversations);
        let (settings_tx, settings) = channel();
        let unset = StartupPresentation {
            read: true,
            ..Default::default()
        };
        settings_tx.send((Written::now(&paths), unset)).unwrap();
        let (list_tx, first_list) = channel();
        let marked = SavedList {
            broken: true,
            ..Default::default()
        };
        list_tx.send(marked).unwrap();
        let mut start = SavedStart {
            paths,
            settings,
            list: first_list,
        };
        start.settings();
        assert!(list(start.list(LONG)).broken, "the list read first");
    }

    #[test]
    fn a_start_without_the_thread_still_has_its_settings() {
        let (_folder, paths) = profile();
        let start = SavedStart {
            paths: paths.clone(),
            settings: channel().1,
            list: channel().1,
        };
        assert!(list(start.list(NO_WAIT)).snapshot.is_none());
        let mut start = SavedStart {
            paths,
            settings: channel().1,
            list: channel().1,
        };
        assert_eq!(start.settings().grouping, MailGrouping::Conversations);
    }
}
