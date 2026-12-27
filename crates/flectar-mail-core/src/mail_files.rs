//! The folders that keep each account's mail as files, and what an
//! interrupted write leaves in them.
//!
//! A file is written under another name and renamed once it is whole. Those
//! temporary files go in a small folder inside the account's, its scratch
//! folder. An original, the only copy of a message, is in place before the
//! transaction that refers to it commits. Its writer leaves a note in the
//! scratch folder first, and takes it away once every original it wrote is
//! committed or removed.
//!
//! Launch then reads the scratch folders alone. It reads through an
//! account's mail only where a note says a writer was interrupted, and once
//! for a folder last written without a scratch folder (#870).

use crate::config::Paths;
use crate::error::Result;
use futures::StreamExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The scratch folder's name in an account's mail folder.
const SCRATCH: &str = "tmp";
/// In a scratch folder once launch has been through the account's mail: what
/// a version without scratch folders left there is gone.
const SWEPT: &str = "swept";
/// How the names of the notes of originals being written end.
const NOTE_SUFFIX: &str = ".originals";
/// Originals written at the same time where a group is not written in one go.
const PARALLEL_WRITES: usize = 8;

/// The scratch folder of the account's mail folder at `directory`.
pub(crate) fn scratch_of(directory: &Path) -> PathBuf {
    directory.join(SCRATCH)
}

/// Write `bytes` as `name` in an account's mail folder, whole or not at all,
/// and return the file's path.
pub(crate) async fn write(
    paths: &Paths,
    account_id: i64,
    name: &str,
    bytes: &[u8],
    context: &'static str,
) -> Result<PathBuf> {
    let directory = paths.mail_dir(account_id);
    let path = directory.join(name);
    crate::file_io::write_atomic_via(&directory.join(SCRATCH), &path, bytes, context).await?;
    Ok(path)
}

/// The originals a download or an import writes to an account's mail folder
/// ahead of the transactions that refer to them.
///
/// Dropping it leaves the note in place, as a writer that is stopped
/// midway does. Launch then reads the folder for originals nothing refers
/// to.
pub(crate) struct Originals {
    directory: PathBuf,
    note: tokio::sync::OnceCell<PathBuf>,
    unsettled: AtomicBool,
}

impl Originals {
    pub(crate) fn of(paths: &Paths, account_id: i64) -> Self {
        Self {
            directory: paths.mail_dir(account_id),
            note: tokio::sync::OnceCell::new(),
            unsettled: AtomicBool::new(false),
        }
    }

    /// Write an original to stable storage under `name`, which no file has
    /// yet, and return its path. The first one leaves the note, which is on
    /// stable storage before any original is.
    pub(crate) async fn write(
        &self,
        name: &str,
        bytes: &[u8],
        context: &'static str,
    ) -> Result<PathBuf> {
        let scratch = self.directory.join(SCRATCH);
        self.note.get_or_try_init(|| leave_note(&scratch)).await?;
        let path = self.directory.join(name);
        if let Err(error) = crate::file_io::write_durable_via(&scratch, &path, bytes, context).await
        {
            // The file may be in place all the same.
            self.discard(&path).await;
            return Err(error);
        }
        Ok(path)
    }

    /// [`Self::write`] for the originals of one transaction, by name, and
    /// their paths in the same order. Either all of them are on stable storage
    /// or none stays. The bytes are taken, so they are gone from memory by the
    /// time the transaction runs. See [`crate::file_io::write_durable_together`]
    /// for how large a group may be.
    pub(crate) async fn write_all(
        &self,
        files: Vec<(String, Vec<u8>)>,
        context: &'static str,
    ) -> Result<Vec<PathBuf>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let paths = files
            .iter()
            .map(|(name, _)| self.directory.join(name))
            .collect::<Vec<_>>();
        let written = if crate::file_io::WRITES_TOGETHER {
            let scratch = self.directory.join(SCRATCH);
            self.note.get_or_try_init(|| leave_note(&scratch)).await?;
            crate::file_io::write_durable_together(&scratch, &self.directory, files, context).await
        } else {
            // All of them are waited for, also after one failed, so that none
            // comes into place once they were removed.
            futures::stream::iter(files)
                .map(|(name, bytes)| async move { self.write(&name, &bytes, context).await })
                .buffer_unordered(PARALLEL_WRITES)
                .fold(Ok(()), |all, one| async move { all.and(one.map(drop)) })
                .await
        };
        if let Err(error) = written {
            for path in &paths {
                self.discard(path).await;
            }
            return Err(error);
        }
        Ok(paths)
    }

    /// Remove an original no message refers to: its transaction did not
    /// commit, or found the message stored already. One that can't be
    /// removed stays for launch to find.
    pub(crate) async fn discard(&self, path: &Path) {
        match tokio::fs::remove_file(path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => self.unsettled.store(true, Ordering::Relaxed),
        }
    }

    /// Every original written is committed or discarded, so the note goes.
    pub(crate) async fn settle(self) {
        if !self.unsettled.into_inner()
            && let Some(note) = self.note.into_inner()
        {
            let _ = tokio::fs::remove_file(note).await;
        }
    }
}

/// Leave a note in `scratch` that originals are being written, on stable
/// storage when this returns.
async fn leave_note(scratch: &Path) -> Result<PathBuf> {
    tokio::fs::create_dir_all(scratch).await?;
    let note = scratch.join(format!("{:016x}{NOTE_SUFFIX}", rand::random::<u64>()));
    let file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&note)
        .await?;
    file.sync_all().await?;
    drop(file);
    // The note's name is only on stable storage once its directory is.
    // Windows can't open a directory for this, and NTFS journals the name.
    #[cfg(unix)]
    tokio::fs::File::open(scratch).await?.sync_all().await?;
    Ok(note)
}

/// What interrupted writes left in the mail folders, as launch finds it.
#[derive(Default)]
pub(crate) struct Interrupted {
    /// How many temporary files went.
    pub removed: usize,
    /// The originals in the folders that had to be read. Those no message
    /// refers to are from a write that never committed.
    pub originals: Vec<PathBuf>,
    /// The notes that had those folders read.
    notes: Vec<PathBuf>,
    /// The scratch folders of the ones read for the first time.
    unswept: Vec<PathBuf>,
}

impl Interrupted {
    /// The originals are dealt with: the notes go, and the folders read for
    /// the first time are marked. Until then launch reads them again.
    pub(crate) async fn settled(self) {
        for note in self.notes {
            let _ = tokio::fs::remove_file(note).await;
        }
        for scratch in self.unswept {
            if tokio::fs::create_dir_all(&scratch).await.is_ok() {
                let _ = tokio::fs::write(scratch.join(SWEPT), b"").await;
            }
        }
    }
}

/// Remove the temporary files that interrupted writes left in the mail
/// folders, and list the originals of the folders that have to be read: those
/// with a note from a writer that never settled, and those not marked as
/// read once. `is_original` tells an original by its name.
///
/// Call it before anything writes mail, so that all it finds is from an
/// earlier run.
pub(crate) async fn interrupted(
    paths: &Paths,
    is_original: impl Fn(&str) -> bool,
) -> Result<Interrupted> {
    let mut found = Interrupted::default();
    let mut accounts = match tokio::fs::read_dir(paths.mail_root()).await {
        Ok(accounts) => accounts,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error.into()),
    };
    while let Some(account) = accounts.next_entry().await? {
        if !account.file_type().await?.is_dir() {
            continue;
        }
        let scratch = account.path().join(SCRATCH);
        let mut swept = false;
        let mut notes = Vec::new();
        found.removed += crate::file_io::remove_partial_writes(&scratch, |name, file| {
            if name == SWEPT {
                swept = true;
            } else if name.ends_with(NOTE_SUFFIX) {
                notes.push(file.path());
            }
        })
        .await?;
        if swept && notes.is_empty() {
            continue;
        }
        let originals = &mut found.originals;
        found.removed += crate::file_io::remove_partial_writes(account.path(), |name, file| {
            if is_original(name) {
                originals.push(file.path());
            }
        })
        .await?;
        found.notes.append(&mut notes);
        if !swept {
            found.unswept.push(scratch);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &str = ".pop3.eml";

    fn is_original(name: &str) -> bool {
        name.ends_with(ORIGINAL)
    }

    fn names(directory: &Path) -> Vec<String> {
        let mut names = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    #[tokio::test]
    async fn launch_reads_a_mail_folder_once_and_then_its_scratch_folder_alone() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        assert_eq!(interrupted(&paths, is_original).await.unwrap().removed, 0);

        // A folder as a version without scratch folders left it, with the
        // temporary file and the original of writes that never finished.
        let mail = paths.mail_dir(1);
        std::fs::create_dir_all(&mail).unwrap();
        for name in ["1.eml", ".1.eml.00ab.partial", "a.pop3.eml"] {
            std::fs::write(mail.join(name), b"x").unwrap();
        }
        let found = interrupted(&paths, is_original).await.unwrap();
        assert_eq!(found.removed, 1);
        assert_eq!(found.originals, [mail.join("a.pop3.eml")]);
        assert_eq!(names(&mail), ["1.eml", "a.pop3.eml"]);

        // Until its originals are dealt with, the next launch reads it again.
        drop(found);
        let found = interrupted(&paths, is_original).await.unwrap();
        assert_eq!((found.removed, found.originals.len()), (0, 1));
        found.settled().await;
        assert_eq!(names(&mail), ["1.eml", "a.pop3.eml", "tmp"]);
        assert_eq!(names(&mail.join(SCRATCH)), [SWEPT]);

        // From then on launch leaves the mail alone, whatever is in it, and
        // removes what a write left in the scratch folder.
        std::fs::write(mail.join(".2.eml.00cd.partial"), b"x").unwrap();
        std::fs::write(mail.join(SCRATCH).join(".2.eml.00cd.partial"), b"x").unwrap();
        let found = interrupted(&paths, is_original).await.unwrap();
        assert_eq!(found.removed, 1);
        assert!(found.originals.is_empty());
        found.settled().await;
        assert_eq!(
            names(&mail),
            [".2.eml.00cd.partial", "1.eml", "a.pop3.eml", "tmp"]
        );
        assert_eq!(names(&mail.join(SCRATCH)), [SWEPT]);
    }

    #[tokio::test]
    async fn files_are_written_through_the_scratch_folder() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let path = write(&paths, 7, "1.eml", b"mail", "test write")
            .await
            .unwrap();
        assert_eq!(path, paths.mail_dir(7).join("1.eml"));
        assert_eq!(std::fs::read(&path).unwrap(), b"mail");
        assert_eq!(names(&paths.mail_dir(7)), ["1.eml", "tmp"]);
        assert!(names(&paths.mail_dir(7).join(SCRATCH)).is_empty());
    }

    #[tokio::test]
    async fn a_note_stays_while_originals_are_written_and_until_they_are_settled() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let mail = paths.mail_dir(1);
        let scratch = mail.join(SCRATCH);
        // Launch has been through the folder.
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join(SWEPT), b"").unwrap();

        // Nothing is noted before an original is written.
        let originals = Originals::of(&paths, 1);
        assert_eq!(names(&scratch), [SWEPT]);
        let kept = originals.write("a.pop3.eml", b"a", "test").await.unwrap();
        let dropped = originals.write("b.pop3.eml", b"b", "test").await.unwrap();
        let notes = names(&scratch);
        assert_eq!(notes.len(), 2);
        assert!(notes[0].ends_with(NOTE_SUFFIX));
        originals.discard(&dropped).await;
        originals.settle().await;
        assert_eq!(names(&scratch), [SWEPT]);
        assert_eq!(names(&mail), ["a.pop3.eml", "tmp"]);
        assert_eq!(std::fs::read(&kept).unwrap(), b"a");
        assert!(
            interrupted(&paths, is_original)
                .await
                .unwrap()
                .originals
                .is_empty()
        );

        // A writer stopped midway leaves its note, and launch reads the
        // folder for what it wrote.
        let originals = Originals::of(&paths, 1);
        let stray = originals.write("c.pop3.eml", b"c", "test").await.unwrap();
        drop(originals);
        let found = interrupted(&paths, is_original).await.unwrap();
        assert_eq!(found.originals.len(), 2);
        assert!(found.originals.contains(&stray));
        found.settled().await;
        assert_eq!(names(&scratch), [SWEPT]);

        // So does one whose original could not be removed: here a folder
        // took its place.
        let originals = Originals::of(&paths, 1);
        let stuck = originals.write("d.pop3.eml", b"d", "test").await.unwrap();
        std::fs::remove_file(&stuck).unwrap();
        std::fs::create_dir(&stuck).unwrap();
        std::fs::write(stuck.join("kept"), b"x").unwrap();
        originals.discard(&stuck).await;
        originals.settle().await;
        assert_eq!(names(&scratch).len(), 2);
    }

    #[tokio::test]
    async fn a_group_of_originals_is_written_whole_or_not_at_all() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let mail = paths.mail_dir(1);
        let scratch = mail.join(SCRATCH);
        let group = |names: &[&str]| {
            names
                .iter()
                .map(|name| ((*name).to_owned(), name.as_bytes().to_vec()))
                .collect::<Vec<_>>()
        };

        let originals = Originals::of(&paths, 1);
        assert!(
            originals
                .write_all(vec![], "test")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!mail.exists());
        let written = originals
            .write_all(group(&["b.pop3.eml", "a.pop3.eml"]), "test")
            .await
            .unwrap();
        assert_eq!(written, [mail.join("b.pop3.eml"), mail.join("a.pop3.eml")]);
        assert_eq!(std::fs::read(&written[0]).unwrap(), b"b.pop3.eml");
        assert_eq!(names(&scratch).len(), 1);

        // One can't be written: its name is in a folder that doesn't exist.
        assert!(
            originals
                .write_all(
                    group(&["c.pop3.eml", "none/d.pop3.eml", "e.pop3.eml"]),
                    "test"
                )
                .await
                .is_err()
        );
        assert_eq!(names(&mail), ["a.pop3.eml", "b.pop3.eml", "tmp"]);
        assert_eq!(names(&scratch).len(), 1);
        originals.settle().await;
        assert!(names(&scratch).is_empty());

        // One can't be put in place, after another was: a folder has its
        // name. That is no original to remove, so launch looks again.
        std::fs::create_dir(mail.join("g.pop3.eml")).unwrap();
        std::fs::write(mail.join("g.pop3.eml").join("kept"), b"x").unwrap();
        let originals = Originals::of(&paths, 1);
        assert!(
            originals
                .write_all(group(&["f.pop3.eml", "g.pop3.eml", "h.pop3.eml"]), "test")
                .await
                .is_err()
        );
        assert_eq!(
            names(&mail),
            ["a.pop3.eml", "b.pop3.eml", "g.pop3.eml", "tmp"]
        );
        originals.settle().await;
        let left = names(&scratch);
        assert_eq!(left.len(), 1);
        assert!(left[0].ends_with(NOTE_SUFFIX));
    }
}
