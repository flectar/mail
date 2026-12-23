//! New files in a folder of the user, with no risk to the files there. The
//! folder opens one time, and each later step works from the open folder, not
//! from its path. Thus a folder that becomes a link after the checks cannot
//! send the file to a different place.

use std::{
    ffi::OsStr,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

/// A folder, open for new files.
pub struct Folder {
    #[cfg(rename_noreplace)]
    handle: std::os::fd::OwnedFd,
    /// Windows does not let other programs move or delete the folder while
    /// this handle is open, so its path stays correct.
    #[cfg(windows)]
    _handle: std::fs::File,
    path: PathBuf,
}

/// What a folder has at a name. A link is not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Nothing,
    Folder,
    /// A file, a link or another item.
    Other,
}

impl Folder {
    /// Opens the folder at `path`. Resolve the links in `path` before: the
    /// last part must not be a link, and this fails if it is one.
    pub fn open(path: &Path) -> io::Result<Self> {
        platform::open(path)
    }

    /// The path of the open folder, as the system gives it for the handle.
    /// Do the checks of the folder on this path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What the folder has at `name`.
    pub fn entry(&self, name: &OsStr) -> io::Result<Entry> {
        platform::entry(self, one_name(name)?)
    }

    /// Writes all of `source` to the new file `name` in the folder, and
    /// returns the number of bytes. The bytes go to a temporary file first,
    /// which then gets the name in one step that never replaces an item. If
    /// the folder has an item with that name, this fails with
    /// [`io::ErrorKind::AlreadyExists`]. The new file can be read and written
    /// only by the user, and it never has permission to run. On Windows, it
    /// has the Mark of the Web from the start.
    pub fn save_new(&self, name: &OsStr, source: &mut dyn Read) -> io::Result<u64> {
        platform::save_new(self, one_name(name)?, source)
    }
}

/// `name`, if it is the name of one item in a folder.
fn one_name(name: &OsStr) -> io::Result<&OsStr> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(only)), None) if only == name => Ok(name),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the name of a new file must not hold a folder",
        )),
    }
}

/// A hidden name for the temporary file, which no other file has.
fn temporary_name() -> String {
    format!(".flectar-{:016x}.partial", rand::random::<u64>())
}

/// Marks a saved file as downloaded from the internet, the way browsers mark
/// their downloads, so Windows warns before it runs a program from a message
/// and Office opens its documents in Protected View. Drives without
/// alternate data streams, such as most USB sticks, keep files unmarked.
#[cfg(windows)]
pub fn mark_of_the_web(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    // Zone 3 is the internet.
    if let Err(error) = std::fs::write(&stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
        tracing::debug!(%error, "saved file left without a mark of the web");
    }
}

#[cfg(rename_noreplace)]
mod platform {
    use super::{Entry, Folder, temporary_name};
    use rustix::{
        fd::{AsFd, BorrowedFd},
        fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags},
        io::Errno,
    };
    use std::{
        ffi::OsStr,
        io::{self, Read},
        path::{Path, PathBuf},
    };

    pub(super) fn open(path: &Path) -> io::Result<Folder> {
        let handle = fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let path = handle_path(handle.as_fd())?;
        Ok(Folder { handle, path })
    }

    // Linux and Android show the path of each open file in /proc.
    #[cfg(not(target_vendor = "apple"))]
    fn handle_path(handle: BorrowedFd<'_>) -> io::Result<PathBuf> {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", handle.as_raw_fd()))
    }

    #[cfg(target_vendor = "apple")]
    fn handle_path(handle: BorrowedFd<'_>) -> io::Result<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let path = fs::getpath(handle)?;
        Ok(std::ffi::OsString::from_vec(path.into_bytes()).into())
    }

    pub(super) fn entry(folder: &Folder, name: &OsStr) -> io::Result<Entry> {
        match fs::statat(&folder.handle, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Directory => {
                Ok(Entry::Folder)
            }
            Ok(_) => Ok(Entry::Other),
            Err(Errno::NOENT) => Ok(Entry::Nothing),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn save_new(
        folder: &Folder,
        name: &OsStr,
        source: &mut dyn Read,
    ) -> io::Result<u64> {
        let folder = folder.handle.as_fd();
        let temporary = temporary_name();
        // The umask can only remove permissions from this mode.
        let file = fs::openat(
            folder,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        let mut file = std::fs::File::from(file);
        let written = io::copy(source, &mut file)
            .and_then(|size| file.sync_all().map(|()| size))
            .and_then(|size| {
                publish(folder, temporary.as_ref(), name, rename_no_replace).map(|()| size)
            });
        match written {
            Ok(size) => {
                // The new name is on the disk only after this. The file is
                // there in either case, so an error does not change the result.
                let _ = fs::fsync(folder);
                Ok(size)
            }
            Err(error) => {
                let _ = fs::unlinkat(folder, temporary.as_str(), AtFlags::empty());
                Err(error)
            }
        }
    }

    /// Renames `from` to `to` in one step, and fails if `to` exists:
    /// `renameat2` with `RENAME_NOREPLACE` on Linux and Android, and
    /// `renameatx_np` with `RENAME_EXCL` on Apple systems.
    fn rename_no_replace(
        folder: BorrowedFd<'_>,
        from: &OsStr,
        to: &OsStr,
    ) -> rustix::io::Result<()> {
        fs::renameat_with(folder, from, folder, to, RenameFlags::NOREPLACE)
    }

    /// Gives the temporary file `temporary` the name `name` with `rename`.
    /// Where the file system cannot rename with no replace, a hard link makes
    /// the name, which also fails if the name exists.
    pub(super) fn publish(
        folder: BorrowedFd<'_>,
        temporary: &OsStr,
        name: &OsStr,
        rename: impl FnOnce(BorrowedFd<'_>, &OsStr, &OsStr) -> rustix::io::Result<()>,
    ) -> io::Result<()> {
        match rename(folder, temporary, name) {
            Err(errno)
                if [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS]
                    .contains(&errno) =>
            {
                fs::linkat(folder, temporary, folder, name, AtFlags::empty())?;
                // The new file is in place. A temporary file that stays is
                // only an extra name of it.
                let _ = fs::unlinkat(folder, temporary, AtFlags::empty());
                Ok(())
            }
            result => result.map_err(Into::into),
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{Entry, Folder, mark_of_the_web, temporary_name};
    use std::{
        ffi::{OsStr, OsString},
        io::{self, Read},
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
            io::AsRawHandle,
        },
        path::{Component, Path, PathBuf, Prefix},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, MOVEFILE_WRITE_THROUGH,
        MoveFileExW, VOLUME_NAME_DOS,
    };

    pub(super) fn open(path: &Path) -> io::Result<Folder> {
        // Without FILE_SHARE_DELETE, no program can move, delete or replace
        // the folder while the handle is open. A junction or a link in the
        // place of the folder opens as itself, and is refused below.
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        // On Windows, `is_dir` is false for a reparse point whose tag is a
        // name surrogate (`IsReparseTagNameSurrogate`): links and junctions.
        // The folders of OneDrive and of other Cloud Files services have a
        // reparse tag without this bit, thus they are folders. std reads the
        // tag only for a reparse point. Thus FAT and exFAT, which do not
        // supply the tag, also work.
        if !handle.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "the path does not name a folder",
            ));
        }
        let path = handle_path(&handle)?;
        Ok(Folder {
            _handle: handle,
            path,
        })
    }

    fn handle_path(handle: &std::fs::File) -> io::Result<PathBuf> {
        let mut buffer = vec![0_u16; 512];
        loop {
            let capacity = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
            // SAFETY: the handle is open, and the buffer holds `capacity`
            // characters.
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    handle.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    capacity,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            } as usize;
            if length == 0 {
                return Err(io::Error::last_os_error());
            }
            if length < buffer.len() {
                buffer.truncate(length);
                return Ok(usual_form(OsString::from_wide(&buffer).into()));
            }
            // Too small: `length` counts the terminating null too.
            buffer.resize(length, 0);
        }
    }

    /// `path` without the `\\?\` prefix. The usual form lets Windows check
    /// the names in it, as it does for paths that programs type.
    fn usual_form(path: PathBuf) -> PathBuf {
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return path;
        };
        let mut start = match prefix.kind() {
            Prefix::VerbatimDisk(disk) => OsString::from(format!("{}:", char::from(disk))),
            Prefix::VerbatimUNC(server, share) => {
                let mut start = OsString::from(r"\\");
                start.push(server);
                start.push(r"\");
                start.push(share);
                start
            }
            _ => return path,
        };
        start.push(components.as_path().as_os_str());
        start.into()
    }

    pub(super) fn entry(folder: &Folder, name: &OsStr) -> io::Result<Entry> {
        match std::fs::symlink_metadata(folder.path.join(name)) {
            Ok(metadata) if metadata.is_dir() => Ok(Entry::Folder),
            Ok(_) => Ok(Entry::Other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Entry::Nothing),
            Err(error) => Err(error),
        }
    }

    pub(super) fn save_new(
        folder: &Folder,
        name: &OsStr,
        source: &mut dyn Read,
    ) -> io::Result<u64> {
        let temporary = folder.path.join(temporary_name());
        let target = folder.path.join(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&temporary)?;
        let written = io::copy(source, &mut file).and_then(|size| file.sync_all().map(|()| size));
        // Windows renames only a closed file.
        drop(file);
        // The stream moves with the file, so the file never has its name
        // without the mark.
        if written.is_ok() {
            mark_of_the_web(&temporary);
        }
        match written.and_then(|size| move_no_replace(&temporary, &target).map(|()| size)) {
            Ok(size) => Ok(size),
            Err(error) => {
                let _ = std::fs::remove_file(&temporary);
                Err(error)
            }
        }
    }

    /// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` fails if `to`
    /// exists, also if it is a link.
    fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (long_path(from)?, long_path(to)?);
        // SAFETY: both paths end with a null.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// `path` as a call of Windows takes it, with a null at the end. The app
    /// doesn't declare long paths, so Windows takes a path of 260 characters
    /// or more only with the prefix `\\?\`. Windows doesn't check the names
    /// in a path with the prefix, so the path is made whole first. The
    /// standard library does the same for its own calls, thus the file gets
    /// the name that it gets in a short path.
    fn long_path(path: &Path) -> io::Result<Vec<u16>> {
        // The limit of some calls is 248, and the standard library uses it.
        const LONG: usize = 248;
        let mut wide = path.as_os_str().encode_wide().collect::<Vec<u16>>();
        if wide.len() + 1 >= LONG {
            let whole = std::path::absolute(path)?;
            let text = whole.as_os_str().encode_wide();
            wide = match whole.components().next() {
                Some(Component::Prefix(prefix)) => match prefix.kind() {
                    Prefix::Disk(_) => r"\\?\".encode_utf16().chain(text).collect(),
                    // \\server\share becomes \\?\UNC\server\share.
                    Prefix::UNC(..) => r"\\?\UNC".encode_utf16().chain(text.skip(1)).collect(),
                    _ => text.collect(),
                },
                _ => text.collect(),
            };
        }
        wide.push(0);
        Ok(wide)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn handle_paths_lose_the_verbatim_prefix() {
            assert_eq!(
                usual_form(r"\\?\C:\Users\alex\Documents".into()),
                PathBuf::from(r"C:\Users\alex\Documents")
            );
            assert_eq!(
                usual_form(r"\\?\UNC\files.example\share\bills".into()),
                PathBuf::from(r"\\files.example\share\bills")
            );
            assert_eq!(usual_form(r"D:\bills".into()), PathBuf::from(r"D:\bills"));
        }

        /// The app saves a file whose path has more than 260 characters.
        #[test]
        fn new_files_save_in_long_paths() {
            let dir = tempfile::tempdir().unwrap();
            let mut deep = dir.path().to_path_buf();
            while deep.as_os_str().len() < 300 {
                deep.push("a folder with a long name");
            }
            std::fs::create_dir_all(&deep).unwrap();
            let folder = Folder::open(&deep).unwrap();
            let name = OsStr::new("invoice.pdf");
            folder.save_new(name, &mut &b"%PDF-1.7"[..]).unwrap();
            assert_eq!(std::fs::read(deep.join(name)).unwrap(), b"%PDF-1.7");
            let short = long_path(Path::new(r"C:\Users\alex\invoice.pdf")).unwrap();
            assert_eq!(
                String::from_utf16_lossy(&short),
                "C:\\Users\\alex\\invoice.pdf\0"
            );
            let server = format!(r"\\files.example\share\{}\invoice.pdf", "a".repeat(250));
            let long = long_path(Path::new(&server)).unwrap();
            assert_eq!(
                String::from_utf16_lossy(&long),
                format!(
                    r"\\?\UNC\files.example\share\{}\invoice.pdf",
                    "a".repeat(250)
                ) + "\0"
            );
        }

        #[test]
        fn new_files_have_the_mark_of_the_web() {
            let dir = tempfile::tempdir().unwrap();
            let folder = Folder::open(dir.path()).unwrap();
            let name = OsStr::new("invoice.pdf");
            folder.save_new(name, &mut &b"%PDF-1.7"[..]).unwrap();
            let mut stream = folder.path().join(name).into_os_string();
            stream.push(":Zone.Identifier");
            assert_eq!(
                std::fs::read_to_string(stream).unwrap(),
                "[ZoneTransfer]\r\nZoneId=3\r\n"
            );
        }
    }
}

/// Other systems have no rename that keeps files.
#[cfg(not(any(rename_noreplace, windows)))]
mod platform {
    use super::{Entry, Folder};
    use std::{
        ffi::OsStr,
        io::{self, Read},
        path::Path,
    };

    pub(super) fn open(_path: &Path) -> io::Result<Folder> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn entry(_folder: &Folder, _name: &OsStr) -> io::Result<Entry> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn save_new(
        _folder: &Folder,
        _name: &OsStr,
        _source: &mut dyn Read,
    ) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names_in(folder: &Path) -> Vec<String> {
        let mut names = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    #[test]
    fn new_files_get_all_bytes_and_no_permission_to_run() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = resolved(dir.path());
        let folder = Folder::open(&resolved).unwrap();
        assert_eq!(folder.path(), resolved);
        let name = OsStr::new("invoice.pdf");
        assert_eq!(folder.entry(name).unwrap(), Entry::Nothing);
        let size = folder.save_new(name, &mut &b"%PDF-1.7\r\n"[..]).unwrap();
        assert_eq!(size, 10);
        assert_eq!(
            std::fs::read(dir.path().join(name)).unwrap(),
            b"%PDF-1.7\r\n"
        );
        assert_eq!(folder.entry(name).unwrap(), Entry::Other);
        assert_eq!(names_in(dir.path()), ["invoice.pdf"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn an_item_with_the_name_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::open(&resolved(dir.path())).unwrap();
        std::fs::write(dir.path().join("notes.txt"), "the user's notes").unwrap();
        std::fs::create_dir(dir.path().join("2026")).unwrap();
        assert_eq!(folder.entry(OsStr::new("2026")).unwrap(), Entry::Folder);
        // No check before the save: the rename itself refuses.
        let error = folder
            .save_new(OsStr::new("notes.txt"), &mut &b"invoice"[..])
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            folder
                .save_new(OsStr::new("2026"), &mut &b"invoice"[..])
                .is_err()
        );
        assert_eq!(
            std::fs::read(dir.path().join("notes.txt")).unwrap(),
            b"the user's notes"
        );
        assert_eq!(names_in(dir.path()), ["2026", "notes.txt"]);
        assert!(names_in(&dir.path().join("2026")).is_empty());
    }

    #[test]
    fn names_with_folders_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("2026")).unwrap();
        let folder = Folder::open(&resolved(dir.path())).unwrap();
        for name in ["", ".", "..", "2026/invoice.pdf", "../invoice.pdf"] {
            let error = folder
                .save_new(OsStr::new(name), &mut &b"invoice"[..])
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name}");
        }
        assert_eq!(names_in(dir.path()), ["2026"]);
        assert!(names_in(&dir.path().join("2026")).is_empty());
    }

    /// The path of a temporary folder with its links resolved, as callers
    /// give it to [`Folder::open`].
    fn resolved(path: &Path) -> PathBuf {
        let resolved = std::fs::canonicalize(path).unwrap();
        #[cfg(windows)]
        let resolved = {
            let folder = Folder::open(&resolved).unwrap();
            folder.path().to_owned()
        };
        resolved
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_name_stays_and_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::open(&resolved(dir.path())).unwrap();
        std::os::unix::fs::symlink(dir.path().join("target.pdf"), dir.path().join("link.pdf"))
            .unwrap();
        assert_eq!(folder.entry(OsStr::new("link.pdf")).unwrap(), Entry::Other);
        let error = folder
            .save_new(OsStr::new("link.pdf"), &mut &b"invoice"[..])
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(names_in(dir.path()), ["link.pdf"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_place_of_the_folder_does_not_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = resolved(dir.path());
        std::fs::create_dir(root.join("bills")).unwrap();
        std::os::unix::fs::symlink(root.join("bills"), root.join("link")).unwrap();
        assert!(Folder::open(&root.join("link")).is_err());
        assert!(Folder::open(&root.join("bills")).is_ok());
    }

    /// The checks examine the folder that is open. If its path then changes
    /// to a link to a different folder, the file still goes in the folder
    /// that was examined.
    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_after_the_checks_gets_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = resolved(dir.path());
        let bills = root.join("bills");
        let other = root.join("other");
        std::fs::create_dir(&bills).unwrap();
        std::fs::create_dir(&other).unwrap();
        let folder = Folder::open(&bills).unwrap();
        assert_eq!(folder.path(), bills);

        std::fs::rename(&bills, root.join("moved")).unwrap();
        std::os::unix::fs::symlink(&other, &bills).unwrap();
        folder
            .save_new(OsStr::new("invoice.pdf"), &mut &b"invoice"[..])
            .unwrap();
        assert!(names_in(&other).is_empty());
        assert_eq!(names_in(&root.join("moved")), ["invoice.pdf"]);
    }

    #[cfg(rename_noreplace)]
    mod hard_links {
        use super::*;
        use rustix::{fd::AsFd, io::Errno};

        fn unsupported(
            _: rustix::fd::BorrowedFd<'_>,
            _: &OsStr,
            _: &OsStr,
        ) -> rustix::io::Result<()> {
            Err(Errno::INVAL)
        }

        /// File systems with no rename that keeps files get a hard link.
        #[test]
        fn without_a_rename_that_keeps_files_a_hard_link_makes_the_name() {
            let dir = tempfile::tempdir().unwrap();
            let folder = Folder::open(&resolved(dir.path())).unwrap();
            std::fs::write(dir.path().join(".partial"), "invoice").unwrap();
            std::fs::write(dir.path().join("notes.txt"), "the user's notes").unwrap();

            let handle = folder.handle.as_fd();
            let new = OsStr::new("invoice.pdf");
            platform::publish(handle, OsStr::new(".partial"), new, unsupported).unwrap();
            assert_eq!(std::fs::read(dir.path().join(new)).unwrap(), b"invoice");
            assert_eq!(names_in(dir.path()), ["invoice.pdf", "notes.txt"]);

            std::fs::write(dir.path().join(".partial"), "invoice").unwrap();
            let there = OsStr::new("notes.txt");
            let error =
                platform::publish(handle, OsStr::new(".partial"), there, unsupported).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(
                std::fs::read(dir.path().join(there)).unwrap(),
                b"the user's notes"
            );
        }

        /// Other errors of the rename are not a reason to use a link.
        #[test]
        fn other_rename_errors_stop_the_save() {
            let dir = tempfile::tempdir().unwrap();
            let folder = Folder::open(&resolved(dir.path())).unwrap();
            std::fs::write(dir.path().join(".partial"), "invoice").unwrap();
            let error = platform::publish(
                folder.handle.as_fd(),
                OsStr::new(".partial"),
                OsStr::new("invoice.pdf"),
                |_, _, _| Err(Errno::ACCESS),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(names_in(dir.path()), [".partial"]);
        }
    }
}
