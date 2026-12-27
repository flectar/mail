//! The guard of a start in the system's look.
//!
//! The system's look is the app built again. Should it end the app as it
//! starts, or never show its window, it would do so at every launch, and
//! Settings, where another look is chosen, could not be reached. So a start
//! in that look keeps a guard file from before its window exists until the
//! window has been in front of the user for a while. A launch that finds a
//! guard nobody holds knows that the last such start didn't get that far,
//! and goes back to Flectar Mail's own look: `super::went_back` in the
//! program, and FlectarApplication where the package's host picks the look.
//!
//! The guard stays behind whenever the app ends before that other than in
//! order: its process is ended or dies, it panics, or it gives up with an
//! error. It can't tell of a look that runs and shows a window nobody can
//! use, which only the person in front of it knows.
//!
//! The file is kept locked. The kernel releases the lock when the process
//! ends, however it ends, which is how a later launch tells a start that is
//! gone from one still under way, as it does for the profile's owner
//! (`single_instance`). The file has its name only while it is locked: it
//! gets the name once the lock is taken, and loses it before the lock goes.
//! A launch that looks while a start begins or finishes so never takes it
//! for one that is gone.
//!
//! One start that didn't finish is enough. Browsers wait for several in a
//! row before their safe mode, which takes a user's extensions and settings
//! away. Going back to Flectar Mail's own look takes nothing: Settings says
//! what happened, and choosing the look again tries it again.

use std::fs::File;
#[cfg(any(look_host, test))]
use std::fs::TryLockError;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Beside the saved choice at `choice`, `look.json`: `look.guard`.
pub(super) fn file(choice: &Path) -> PathBuf {
    choice.with_extension("guard")
}

/// The start of this process, when it is one in the system's look that the
/// saved choice asked for.
enum Start {
    /// Nothing to guard: another kind of start, or this one is over.
    Over,
    /// The window is on its way to the user, or hasn't been in front of them
    /// for long. The guard file is kept, and locked through `held`, which is
    /// `None` when the file couldn't be written.
    Guarded { path: PathBuf, held: Option<File> },
    /// Nothing of the look is in front of the user: the app started without
    /// showing its window, or it waits for the system to run it. The guard
    /// comes back for the first time the window shows.
    Hidden { path: PathBuf },
    /// The app is ending on an error or a panic before its start was over.
    /// The guard file stays for the next launch to find. It stays locked
    /// until the process is gone, so that only `starting_again` takes it
    /// away before then.
    #[cfg_attr(not(any(desktop, test)), allow(dead_code))]
    Failed { path: PathBuf, held: Option<File> },
}

static START: Mutex<Start> = Mutex::new(Start::Over);

fn start() -> MutexGuard<'static, Start> {
    START.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Write the guard file and lock it. It is locked under another name first,
/// so that no launch finds it before its lock. Where the folder's file
/// system has no locks, the file alone tells of the start.
fn hold(path: &Path) -> Option<File> {
    let held = (|| -> std::io::Result<File> {
        let folder = path.parent().ok_or(std::io::ErrorKind::NotFound)?;
        let file = tempfile::NamedTempFile::new_in(folder)?;
        if let Err(error) = file.as_file().try_lock() {
            tracing::warn!(%error, "the guard of the start in the system's look can't be locked");
        }
        Ok(file.persist(path)?)
    })();
    held.inspect_err(|error| {
        tracing::warn!(%error, "the start in the system's look can't be guarded");
    })
    .ok()
}

/// Take the guard file away. The lock goes after the file, with `held`, so
/// that no launch finds a guard nobody holds.
fn release(path: &Path, held: Option<File>) {
    if held.is_some()
        && let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "the guard of the start in the system's look can't be removed");
    }
}

/// The app starts in the system's look, as the saved choice asked: guard the
/// start with the file at `path`.
pub(super) fn begin(path: PathBuf) {
    let held = hold(&path);
    *start() = Start::Guarded { path, held };
}

/// Whether this start is guarded, now or once its window shows.
pub(super) fn watched() -> bool {
    matches!(*start(), Start::Guarded { .. } | Start::Hidden { .. })
}

/// The app started without showing its window, or waits for the system to
/// run it. The guard goes, and comes back when the window first shows
/// (`showing`).
pub(super) fn hidden() {
    let mut start = start();
    match std::mem::replace(&mut *start, Start::Over) {
        Start::Guarded { path, held } => {
            release(&path, held);
            *start = Start::Hidden { path };
        }
        other => *start = other,
    }
}

/// The window shows. Returns whether that is the first time after a start
/// without it or a wait for the system, which is guarded from here on, for
/// the caller to time.
pub(super) fn showing() -> bool {
    let mut start = start();
    match std::mem::replace(&mut *start, Start::Over) {
        Start::Hidden { path } => {
            let held = hold(&path);
            *start = Start::Guarded { path, held };
            true
        }
        other => {
            *start = other;
            false
        }
    }
}

/// The start is over: the window was in front of the user for long enough,
/// the user chose a look in Settings, or the app ends in order.
pub(super) fn over() {
    let mut start = start();
    match std::mem::replace(&mut *start, Start::Over) {
        Start::Guarded { path, held } => release(&path, held),
        // A start that failed stays one.
        failed @ Start::Failed { .. } => *start = failed,
        Start::Hidden { .. } | Start::Over => {}
    }
}

/// The window is no longer in front of the user, who went on to another
/// app. A start that was guarded is over, as the system may end the app
/// from here on. One that still waits for its window goes on waiting.
#[cfg(any(background_checks, test))]
pub(super) fn out_of_sight() {
    let mut start = start();
    match std::mem::replace(&mut *start, Start::Over) {
        Start::Guarded { path, held } => release(&path, held),
        other => *start = other,
    }
}

/// The app is ending on an error or a panic. A start that isn't over has
/// failed, and its guard file stays for the next launch to find.
pub(super) fn failed() {
    let mut start = start();
    match std::mem::replace(&mut *start, Start::Over) {
        Start::Guarded { path, held } => *start = Start::Failed { path, held },
        failed @ Start::Failed { .. } => *start = failed,
        // Nothing of the look was in front of the user, or the start was
        // over.
        Start::Hidden { .. } | Start::Over => {}
    }
}

/// Something other than the look ends the start, and the app starts again
/// in the same look, as after a GPU that didn't start. The guard goes, and
/// the new start keeps one of its own. The start has failed by then where
/// the app got to end on an error. It is still under way where the window's
/// thread never came back from the graphics driver and another thread ends
/// the process.
#[cfg(any(desktop, test))]
pub(super) fn starting_again() {
    let mut start = start();
    match std::mem::replace(&mut *start, Start::Over) {
        Start::Failed { path, held } | Start::Guarded { path, held } => release(&path, held),
        other => *start = other,
    }
}

/// Whether a start left its guard at `path` behind: the file is there and
/// nothing holds it.
#[cfg(any(look_host, test))]
pub(super) fn left_behind(path: &Path) -> bool {
    // No guard, as after every start that finished.
    File::open(path).is_ok_and(|file| abandoned(&file, path))
}

/// Whether nothing holds the guard `file`, which was opened at `path`.
#[cfg(any(look_host, test))]
fn abandoned(file: &File, path: &Path) -> bool {
    // Shared, so that launches that look at the same moment all find the
    // same. Where locks don't work, the file alone tells.
    if matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return false;
    }
    // A start that finished since the file was opened took it away before
    // it let go of it.
    path.exists()
}

/// Remove a guard that was left behind.
pub(super) fn clear(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the process's one start.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn one_at_a_time() -> MutexGuard<'static, ()> {
        ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The process is gone: the kernel lets go of what it held, and its
    /// files stay.
    fn process_ends() {
        *start() = Start::Over;
    }

    #[test]
    fn a_start_keeps_its_guard_until_it_is_over() {
        let _one = one_at_a_time();
        let folder = tempfile::tempdir().unwrap();
        let path = file(&folder.path().join("look.json"));
        assert_eq!(path, folder.path().join("look.guard"));
        assert!(!watched());
        assert!(!left_behind(&path), "no start, no guard");

        begin(path.clone());
        assert!(watched());
        assert!(path.exists());
        // The guard is the only file a start writes.
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
        assert!(!left_behind(&path), "a start under way holds its guard");
        // Already guarded: nothing new to time.
        assert!(!showing());
        assert!(path.exists());
        // A launch that looks just as the start finishes.
        let seen = File::open(&path).unwrap();
        assert!(!abandoned(&seen, &path));

        over();
        assert!(!watched());
        assert!(!path.exists());
        assert!(!left_behind(&path));
        assert!(!abandoned(&seen, &path), "a guard that was taken away");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
        // Over stays over.
        assert!(!showing());
        hidden();
        out_of_sight();
        assert!(!watched());
    }

    #[test]
    fn a_start_that_failed_leaves_its_guard_behind() {
        let _one = one_at_a_time();
        let folder = tempfile::tempdir().unwrap();
        let path = file(&folder.path().join("look.json"));
        begin(path.clone());
        // As an error or a panic that ends the app does.
        failed();
        assert!(!watched());
        assert!(path.exists());
        assert!(!left_behind(&path), "its process is still there");
        // Nothing that follows in the process takes the guard away, or
        // lets go of it.
        over();
        out_of_sight();
        hidden();
        assert!(!showing());
        failed();
        assert!(path.exists());
        assert!(!left_behind(&path));
        process_ends();
        assert!(left_behind(&path));
        // Every launch that looks finds the same.
        assert!(left_behind(&path));

        // The next start in the look guards itself anew.
        begin(path.clone());
        assert!(!left_behind(&path));
        over();
        assert!(!path.exists());

        std::fs::write(&path, b"").unwrap();
        clear(&path);
        assert!(!path.exists());
        clear(&path);
    }

    #[test]
    fn a_start_that_begins_again_for_another_reason_takes_its_guard_along() {
        let _one = one_at_a_time();
        let folder = tempfile::tempdir().unwrap();
        let path = file(&folder.path().join("look.json"));
        begin(path.clone());
        // The GPU didn't start, which ends the app on an error, and the app
        // starts again without it.
        failed();
        assert!(path.exists());
        starting_again();
        assert!(!path.exists());
        assert!(!watched());
        assert!(!left_behind(&path));

        // The graphics driver never returns, and the app ends its process
        // from another thread while the start is under way.
        begin(path.clone());
        assert!(path.exists());
        std::thread::spawn(starting_again).join().unwrap();
        assert!(!path.exists());
        assert!(!watched());
        process_ends();
        assert!(!left_behind(&path));

        // A start that is over, or whose window is yet to show, has no
        // guard to take along.
        begin(path.clone());
        over();
        starting_again();
        assert!(!path.exists());
        begin(path.clone());
        hidden();
        starting_again();
        assert!(watched());
        assert!(!path.exists());
        process_ends();
    }

    #[test]
    fn a_start_without_its_window_guards_the_first_showing() {
        let _one = one_at_a_time();
        let folder = tempfile::tempdir().unwrap();
        let path = file(&folder.path().join("look.json"));
        begin(path.clone());
        hidden();
        assert!(watched());
        assert!(!path.exists(), "nothing of the look was drawn");
        // Out of sight it was from the start.
        out_of_sight();
        assert!(watched());

        assert!(showing(), "the first showing is timed");
        assert!(path.exists());
        assert!(!left_behind(&path));
        assert!(!showing(), "and only the first");
        over();
        assert!(!path.exists());
        assert!(!showing());

        // An app that ends before its window ever showed leaves nothing.
        begin(path.clone());
        hidden();
        over();
        assert!(!watched());
        assert!(!path.exists());
        // And so does a panic then.
        begin(path.clone());
        hidden();
        failed();
        assert!(!watched());
        assert!(!path.exists());
    }

    #[test]
    fn going_on_to_another_app_ends_a_guarded_start() {
        let _one = one_at_a_time();
        let folder = tempfile::tempdir().unwrap();
        let path = file(&folder.path().join("look.json"));
        begin(path.clone());
        out_of_sight();
        assert!(!watched());
        assert!(!path.exists());
        assert!(!showing(), "coming back is no start");
    }

    #[test]
    fn a_guard_that_cannot_be_written_guards_nothing() {
        let _one = one_at_a_time();
        let folder = tempfile::tempdir().unwrap();
        let path = file(&folder.path().join("missing/look.json"));
        begin(path.clone());
        assert!(watched());
        assert!(!left_behind(&path));
        hidden();
        assert!(showing());
        over();
        assert!(!watched());
        assert!(!path.exists());
    }
}
