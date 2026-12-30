//! The folder for SQLite's temporary files: the copy that makes a store anew,
//! and what a large sort can't hold in memory. They have the text of mail in
//! them, so they stay beside the stores, on the same disk and with the same
//! rights, and not in the system's folder, which can be on a disk without
//! encryption or in memory.
//!
//! SQLite is told with its own setting for all of the process. The variable
//! `SQLITE_TMPDIR` would do on Unix alone, the programs this one starts would
//! inherit it, and a phone's app has threads before any of its own code runs.
//!
//! On Unix a temporary file has no name from the moment it is open. On
//! Windows it goes when it is closed, and only a power cut leaves one behind.

use rusqlite::{Connection, OptionalExtension};
use std::io;
use std::path::{Path, PathBuf};

const FOLDER: &str = "sqlite-temporary";
/// What SQLite's names for them begin with.
const PREFIX: &str = "etilqs_";

/// Has SQLite keep its temporary files in a folder in `directory`, where the
/// stores are, from now on. Where that can't be, they go where they went. For
/// the start of the app, before a store opens.
pub(crate) fn keep_beside_stores(directory: &Path) {
    // Writing them across a network would be slow.
    if is_on_network(directory) {
        return;
    }
    let folder = directory.join(FOLDER);
    if let Err(error) = prepare(&folder).and_then(|()| tell_sqlite(&folder)) {
        tracing::warn!(%error, "SQLite's temporary files stay in the system's folder");
    }
}

/// The folder in use, if SQLite was told of one.
pub(super) fn folder(conn: &Connection) -> rusqlite::Result<Option<PathBuf>> {
    let folder: Option<String> = conn
        .pragma_query_value(None, "temp_store_directory", |row| row.get(0))
        .optional()?;
    Ok(folder.map(PathBuf::from))
}

/// Whether this build of SQLite keeps all that is temporary in memory, as the
/// bundled one does on Android.
pub(super) fn are_in_memory(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT sqlite_compileoption_used('TEMP_STORE=3')",
        [],
        |row| row.get(0),
    )
}

/// Make the folder in use again if somebody cleared it away. On Windows SQLite
/// doesn't look for another one, and a large sort would fail.
pub(super) fn make_folder_again(conn: &Connection) -> rusqlite::Result<()> {
    if let Some(folder) = folder(conn)? {
        let _ = create(&folder);
    }
    Ok(())
}

/// Make the folder for this user alone.
#[cfg(unix)]
fn create(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(folder)
}

/// The folder has the rights of the one it is in, which is this user's.
#[cfg(not(unix))]
fn create(folder: &Path) -> io::Result<()> {
    std::fs::create_dir(folder)
}

/// Make the folder, or take the one that is there, and clear what a power cut
/// left.
fn prepare(folder: &Path) -> io::Result<()> {
    match create(folder) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        made => made?,
    }
    // Not one that a link stands for.
    if !std::fs::symlink_metadata(folder)?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    #[cfg(unix)]
    std::fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    for entry in std::fs::read_dir(folder)?.flatten() {
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| name.starts_with(PREFIX)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let probe = folder.join(format!("{PREFIX}probe"));
    std::fs::File::create_new(&probe)?;
    std::fs::remove_file(&probe)
}

fn tell_sqlite(folder: &Path) -> io::Result<()> {
    let name = folder.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
    // SQLite takes its lock for the name as it changes it, and copies it.
    let told = Connection::open_in_memory().and_then(|conn| {
        if are_in_memory(&conn)? {
            return Ok(());
        }
        conn.pragma_update(None, "temp_store_directory", name)
    });
    told.map_err(io::Error::other)
}

/// The file systems of Linux that are on another computer, by the numbers in
/// statfs(2).
#[cfg(target_os = "linux")]
const NETWORKS: [u32; 8] = [
    0x6969,      // NFS
    0x517B,      // SMB
    0xFF53_4D42, // CIFS
    0xFE53_4D42, // SMB 2
    0x5346_414F, // AFS
    0x7375_7245, // Coda
    0x00C3_6400, // Ceph
    0x0102_1997, // 9P
];

#[cfg(unix)]
fn is_on_network(directory: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(name) = std::ffi::CString::new(directory.as_os_str().as_bytes()) else {
        return false;
    };
    let mut disk = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: The name ends with a zero, and the call fills in what it is
    // given when it returns 0.
    let disk = unsafe {
        if libc::statfs(name.as_ptr(), disk.as_mut_ptr()) != 0 {
            return false;
        }
        disk.assume_init()
    };
    #[cfg(target_os = "linux")]
    let far = NETWORKS.contains(&(disk.f_type as u32));
    #[cfg(target_vendor = "apple")]
    let far = disk.f_flags & libc::MNT_LOCAL as u32 == 0;
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    let far = {
        let _ = disk;
        false
    };
    far
}

#[cfg(windows)]
fn is_on_network(directory: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    /// `DRIVE_REMOTE` of winbase.h.
    const REMOTE: u32 = 4;
    let name: Vec<u16> = directory.as_os_str().encode_wide().chain([0]).collect();
    // The disk's name is part of the folder's, but for a last backslash.
    let mut disk = vec![0; name.len() + 1];
    // SAFETY: Both names end with a zero, and the call is told how long the
    // one is that it writes.
    unsafe {
        GetVolumePathNameW(name.as_ptr(), disk.as_mut_ptr(), disk.len() as u32) != 0
            && GetDriveTypeW(disk.as_ptr()) == REMOTE
    }
}

/// The folder is one for the whole process, and tests can share one.
#[cfg(test)]
pub(super) struct FolderOfATest(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

/// For a test that sets the folder or counts on it. Until this is dropped no
/// other one does, and then there is none again.
#[cfg(test)]
pub(super) fn folder_of_a_test() -> FolderOfATest {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    FolderOfATest(
        ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

#[cfg(test)]
impl Drop for FolderOfATest {
    fn drop(&mut self) {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "temp_store_directory", "")
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_files_go_beside_the_stores() {
        let _alone = folder_of_a_test();
        let directory = tempfile::tempdir().unwrap();
        let own = directory.path().join(FOLDER);
        std::fs::create_dir(&own).unwrap();
        for name in ["etilqs_left", "something else"] {
            std::fs::write(own.join(name), b"text of a message").unwrap();
        }
        keep_beside_stores(directory.path());
        let left: Vec<_> = std::fs::read_dir(&own)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["something else"], "what a power cut left goes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&own).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        let conn = Connection::open(directory.path().join("mail.db")).unwrap();
        assert_eq!(folder(&conn).unwrap().as_ref(), Some(&own));
        // Enough to leave the page cache for a file.
        conn.execute_batch(
            "PRAGMA temp_store = FILE;
             CREATE TEMP TABLE large(body BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
             INSERT INTO large SELECT randomblob(4000) FROM n;",
        )
        .unwrap();
        // The open files of this process, with names or without.
        #[cfg(target_os = "linux")]
        assert!(
            std::fs::read_dir("/proc/self/fd")
                .unwrap()
                .filter_map(|file| std::fs::read_link(file.unwrap().path()).ok())
                .any(|file| file.starts_with(&own)),
            "a temporary file is open there"
        );
        drop(conn);
        assert_eq!(std::fs::read_dir(&own).unwrap().count(), 1);
    }

    #[test]
    fn temporary_files_stay_where_they_were_without_a_folder() {
        let _alone = folder_of_a_test();
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join(FOLDER), b"in the way").unwrap();
        keep_beside_stores(directory.path());
        keep_beside_stores(&directory.path().join("missing"));
        let conn = Connection::open_in_memory().unwrap();
        assert_eq!(folder(&conn).unwrap(), None);
        assert!(!are_in_memory(&conn).unwrap());
        assert!(!is_on_network(directory.path()));
    }
}
