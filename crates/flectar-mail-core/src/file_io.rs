//! Bounded reads for app-managed and user-selected files.

use crate::error::{CoreError, Result};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

/// What a read takes from a file at a time.
const CHUNK: usize = 16 * 1024;

/// Runs `work` on Tokio's blocking pool, all of it in one go. Tokio's own
/// files go there for every single read and write, and what is needed from one
/// to the next, above all the buffer, takes up memory in the task that waits
/// for them, for as long as that task exists.
async fn in_one_go<T: Send + 'static>(
    context: &'static str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    crate::tasks::spawn_blocking(work)
        .await
        .map_err(|error| CoreError::Other(format!("{context}: {error}")))?
}

fn failed(context: &'static str) -> impl Fn(std::io::Error) -> CoreError {
    move |error| CoreError::Other(format!("{context}: {error}"))
}

/// The file and its size, unless that is over the limit.
fn open_bounded(path: &Path, max_bytes: usize, context: &'static str) -> Result<(File, usize)> {
    let file = File::open(path).map_err(failed(context))?;
    let size = file.metadata().map_err(failed(context))?.len();
    match usize::try_from(size) {
        Ok(size) if size <= max_bytes => Ok((file, size)),
        _ => Err(too_large(context, max_bytes)),
    }
}

/// [`Read::read`], again after a signal interrupted it.
fn read_some(file: &mut File, chunk: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match file.read(chunk) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            read => return read,
        }
    }
}

pub(crate) async fn read(
    path: impl AsRef<Path>,
    max_bytes: usize,
    context: &'static str,
) -> Result<Vec<u8>> {
    let path = path.as_ref().to_owned();
    in_one_go(context, move || {
        let (mut file, size) = open_bounded(&path, max_bytes, context)?;
        let mut bytes = Vec::with_capacity(size);
        let mut chunk = vec![0; CHUNK];
        loop {
            let read = read_some(&mut file, &mut chunk).map_err(failed(context))?;
            if read == 0 {
                return Ok(bytes);
            }
            append_bounded(&mut bytes, &chunk[..read], max_bytes, context)?;
        }
    })
    .await
}

pub(crate) async fn copy(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    max_bytes: usize,
    context: &'static str,
) -> Result<usize> {
    copy_to(
        source.as_ref(),
        destination.as_ref(),
        max_bytes,
        context,
        false,
    )
    .await
}

/// [`copy`] for a file whose source may be gone later: the copy is on stable
/// storage when this returns.
pub(crate) async fn copy_durable(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    max_bytes: usize,
    context: &'static str,
) -> Result<usize> {
    copy_to(
        source.as_ref(),
        destination.as_ref(),
        max_bytes,
        context,
        true,
    )
    .await
}

async fn copy_to(
    source: &Path,
    destination: &Path,
    max_bytes: usize,
    context: &'static str,
    durable: bool,
) -> Result<usize> {
    let source = source.to_owned();
    let destination_path = destination.to_owned();
    in_one_go(context, move || {
        let (source, _) = open_bounded(&source, max_bytes, context)?;
        let mut destination = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&destination_path)
            .map_err(failed(context))?;
        // One byte more than allowed tells of a source that grew meanwhile.
        let mut source = source.take((max_bytes as u64).saturating_add(1));
        let result = match std::io::copy(&mut source, &mut destination) {
            Ok(written) => usize::try_from(written)
                .ok()
                .filter(|written| *written <= max_bytes)
                .ok_or_else(|| too_large(context, max_bytes)),
            Err(error) => Err(failed(context)(error)),
        };
        let result = result.and_then(|written| {
            if durable {
                destination.sync_all().map_err(failed(context))?;
                // As in `write_replacing`.
                #[cfg(unix)]
                if let Some(parent) = destination_path.parent() {
                    std::fs::File::open(parent)
                        .and_then(|parent| parent.sync_all())
                        .map_err(failed(context))?;
                }
            }
            Ok(written)
        });
        if result.is_err() {
            drop(destination);
            let _ = std::fs::remove_file(destination_path);
        }
        result
    })
    .await
}

/// Write a complete app-managed file beside its destination and publish it
/// with one rename. A crash or short write can leave at most an unreferenced
/// temporary file, never a truncated path already referenced by SQLite.
pub(crate) async fn write_atomic(
    path: impl AsRef<Path>,
    bytes: &[u8],
    context: &'static str,
) -> Result<()> {
    write_replacing(path.as_ref(), bytes, context, false, None).await
}

/// [`write_atomic`] with the temporary file in `scratch`, a directory on the
/// destination's file system. What an interrupted write leaves is then found
/// there, without reading the destination's directory.
pub(crate) async fn write_atomic_via(
    scratch: &Path,
    path: impl AsRef<Path>,
    bytes: &[u8],
    context: &'static str,
) -> Result<()> {
    write_replacing(path.as_ref(), bytes, context, false, Some(scratch)).await
}

/// [`write_atomic`] for data that exists nowhere else: the file and its
/// directory entry are on stable storage when this returns, so a crash or
/// power loss right after can't lose it.
pub(crate) async fn write_durable(
    path: impl AsRef<Path>,
    bytes: &[u8],
    context: &'static str,
) -> Result<()> {
    write_replacing(path.as_ref(), bytes, context, true, None).await
}

/// [`write_durable`] with the temporary file in `scratch`, as
/// [`write_atomic_via`] keeps it.
pub(crate) async fn write_durable_via(
    scratch: &Path,
    path: impl AsRef<Path>,
    bytes: &[u8],
    context: &'static str,
) -> Result<()> {
    write_replacing(path.as_ref(), bytes, context, true, Some(scratch)).await
}

/// [`write_durable_via`] for a caller that has no runtime to wait on: a
/// start over of the mail store (`crate::start_over`), which runs before the
/// app has one for it.
pub(crate) fn write_durable_via_blocking(
    scratch: &Path,
    path: &Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the destination has no parent"))?;
    for directory in [parent, scratch] {
        std::fs::create_dir_all(directory)?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temporary = scratch.join(format!(".{name}.{:016x}.partial", rand::random::<u64>()));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        if std::fs::symlink_metadata(path).is_ok() {
            std::fs::remove_file(path)?;
        }
        std::fs::rename(&temporary, path)?;
        // As in `write_replacing`.
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// A new temporary file in `dir`, named as those of [`write_atomic`] are, for
/// content that comes in pieces. It goes when dropped, unless [`publish`]
/// makes it a file of its own.
pub(crate) fn partial_file(dir: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(".attachment.")
        .suffix(".partial")
        .make_in(dir, |path| {
            // With the permissions of every other file here. tempfile's own
            // are for the user alone.
            std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
        })
}

/// Makes the finished `file` the one at `path`, on the same file system, with
/// one rename.
pub(crate) async fn publish(
    file: tempfile::TempPath,
    path: &Path,
    context: &'static str,
) -> Result<()> {
    let path = path.to_owned();
    in_one_go(context, move || {
        file.persist(path)
            .map_err(|error| failed(context)(error.error))
    })
    .await
}

/// Whether [`write_durable_together`] is the way to write a group of files
/// here. Elsewhere its order has not been measured against several
/// [`write_durable_via`] at the same time.
pub(crate) const WRITES_TOGETHER: bool = cfg!(any(
    all(target_os = "linux", not(target_env = "ohos")),
    target_vendor = "apple"
));

/// [`write_durable_via`] for a group of new files in one `directory`, by name.
/// All of them and their names are on stable storage when this returns. After
/// an error some may be in place, for the caller to remove.
///
/// Every file is open until all are synced, so a group has to stay well below
/// the 256 files that macOS lets a process open.
pub(crate) async fn write_durable_together(
    scratch: &Path,
    directory: &Path,
    files: Vec<(String, Vec<u8>)>,
    context: &'static str,
) -> Result<()> {
    let (scratch, directory) = (scratch.to_owned(), directory.to_owned());
    in_one_go(context, move || {
        let mut temporaries = Vec::with_capacity(files.len());
        let written = put_together(&scratch, &directory, files, &mut temporaries);
        if written.is_err() {
            for temporary in temporaries {
                let _ = std::fs::remove_file(temporary);
            }
        }
        written.map_err(failed(context))
    })
    .await
}

fn put_together(
    scratch: &Path,
    directory: &Path,
    files: Vec<(String, Vec<u8>)>,
    temporaries: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    use std::io::Write;
    for needed in [directory, scratch] {
        std::fs::create_dir_all(needed)?;
    }
    let mut open = Vec::with_capacity(files.len());
    for (name, bytes) in files {
        let temporary = scratch.join(format!(".{name}.{:016x}.partial", rand::random::<u64>()));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        temporaries.push(temporary);
        file.write_all(&bytes)?;
        open.push((file, directory.join(name)));
    }
    // The disk gets all of the group at once, instead of one file for each
    // sync that waits for it.
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    for (file, _) in &open {
        start_writing_back(file);
    }
    for (file, _) in &open {
        sync_before_the_directory(file)?;
    }
    for ((file, path), temporary) in open.into_iter().zip(temporaries.iter()) {
        drop(file);
        std::fs::rename(temporary, path)?;
    }
    // As in `write_replacing`.
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}

/// Asks the kernel to start writing what `file` holds to the disk, without
/// waiting for it. It is only a hint, and the sync that follows reports what
/// goes wrong.
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
fn start_writing_back(file: &File) {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for as long as `file` is borrowed, and
    // the call takes no pointers.
    unsafe {
        libc::sync_file_range(file.as_raw_fd(), 0, 0, libc::SYNC_FILE_RANGE_WRITE);
    }
}

/// Syncs a file of a group whose directory is synced after it.
///
/// On Apple's systems `sync_all` also has the drive empty its own memory,
/// each time for everything in it. `fsync` hands the file to the drive, and
/// the directory's `sync_all` then empties that memory once for the group.
fn sync_before_the_directory(file: &File) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    return Ok(rustix::fs::fsync(file)?);
    #[cfg(not(target_vendor = "apple"))]
    file.sync_all()
}

/// Temporary files of interrupted [`write_atomic`] and [`write_durable`]
/// calls, which nothing references.
fn is_partial_write(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".partial")
}

/// Remove what interrupted writes left in `dir`, returning how many files.
/// Every other entry goes to `other` with its name, so a caller with more to
/// find there reads the directory once. Call it only while nothing writes
/// there.
pub(crate) async fn remove_partial_writes(
    dir: impl AsRef<Path>,
    mut other: impl FnMut(&str, &tokio::fs::DirEntry),
) -> Result<usize> {
    let mut entries = match tokio::fs::read_dir(dir.as_ref()).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let mut removed = 0;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_partial_write(name) {
            other(name, &entry);
        } else if entry.file_type().await?.is_file() {
            tokio::fs::remove_file(entry.path()).await?;
            removed += 1;
        }
    }
    Ok(removed)
}

async fn write_replacing(
    path: &Path,
    bytes: &[u8],
    context: &'static str,
    durable: bool,
    scratch: Option<&Path>,
) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::Other(format!("{context}: destination has no parent")))?;
    // The temporary file goes beside the destination unless the caller keeps
    // such files apart.
    let scratch = scratch.unwrap_or(parent);
    for directory in [parent, scratch] {
        tokio::fs::create_dir_all(directory)
            .await
            .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temporary = scratch.join(format!(".{name}.{:016x}.partial", rand::random::<u64>()));
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .await
        .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
    let result = async {
        file.write_all(bytes)
            .await
            .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
        file.flush()
            .await
            .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
        if durable {
            file.sync_all()
                .await
                .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
        }
        drop(file);
        #[cfg(windows)]
        if tokio::fs::symlink_metadata(path).await.is_ok() {
            tokio::fs::remove_file(path)
                .await
                .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
        }
        tokio::fs::rename(&temporary, path)
            .await
            .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
        // The rename is only durable once the directory is. Windows can't
        // open a directory for this, and NTFS journals the rename itself.
        #[cfg(unix)]
        if durable {
            let directory = tokio::fs::File::open(parent)
                .await
                .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
            directory
                .sync_all()
                .await
                .map_err(|error| CoreError::Other(format!("{context}: {error}")))?;
        }
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
    }
    result
}

/// A hidden working directory beside `destination`, for building a
/// directory that [`publish_directory`] then puts in place whole.
pub(crate) fn staging_directory(destination: &Path) -> Result<std::path::PathBuf> {
    let parent = destination
        .parent()
        .ok_or_else(|| CoreError::Other("the destination has no parent directory".into()))?;
    let name = destination
        .file_name()
        .ok_or_else(|| CoreError::Other("the destination has no directory name".into()))?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| CoreError::Other(format!("system clock before Unix epoch: {error}")))?
        .as_nanos();
    Ok(parent.join(format!(
        ".{}.partial-{}-{nonce}",
        name.to_string_lossy(),
        std::process::id()
    )))
}

/// Move a finished staging directory to `destination`, which must not exist,
/// so an export never replaces an earlier one.
pub(crate) fn publish_directory(staging: &Path, destination: &Path) -> Result<()> {
    #[cfg(rename_noreplace)]
    {
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            staging,
            rustix::fs::CWD,
            destination,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from)?;
    }
    #[cfg(not(rename_noreplace))]
    {
        // Windows directory rename fails if the destination already exists.
        std::fs::rename(staging, destination)?;
    }
    Ok(())
}

/// Limit a directory and the listed files in it to their owner.
#[cfg(unix)]
pub(crate) fn restrict_permissions(directory: &Path, files: &[&Path]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    for file in files {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn restrict_permissions(_directory: &Path, _files: &[&Path]) -> Result<()> {
    Ok(())
}

/// Read only the RFC-style header prefix of a potentially large cached file.
pub(crate) async fn read_headers(
    path: impl AsRef<Path>,
    max_bytes: usize,
    context: &'static str,
) -> Result<Vec<u8>> {
    let path = path.as_ref().to_owned();
    in_one_go(context, move || {
        let mut file = File::open(path).map_err(failed(context))?;
        let mut bytes = Vec::with_capacity(CHUNK.min(max_bytes));
        let mut chunk = vec![0; CHUNK];
        while bytes.len() < max_bytes {
            let read_capacity = (max_bytes - bytes.len()).min(chunk.len());
            let read =
                read_some(&mut file, &mut chunk[..read_capacity]).map_err(failed(context))?;
            if read == 0 {
                break;
            }
            append_bounded(&mut bytes, &chunk[..read], max_bytes, context)?;
            if let Some(end) = header_end(&bytes) {
                bytes.truncate(end);
                break;
            }
        }
        Ok(bytes)
    })
    .await
}

// A file may grow after metadata is sampled. Keep buffer growth within the
// caller's ceiling instead of Vec's implicit capacity doubling.
fn append_bounded(
    bytes: &mut Vec<u8>,
    chunk: &[u8],
    max_bytes: usize,
    context: &'static str,
) -> Result<()> {
    if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
        return Err(too_large(context, max_bytes));
    }
    let required = bytes.len() + chunk.len();
    if required > bytes.capacity() {
        let target = required
            .max(bytes.capacity().saturating_mul(2))
            .min(max_bytes);
        bytes.reserve_exact(target - bytes.len());
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

fn header_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
        .or_else(|| {
            bytes
                .windows(2)
                .position(|window| window == b"\n\n")
                .map(|position| position + 2)
        })
}

fn too_large(context: &'static str, max_bytes: usize) -> CoreError {
    CoreError::Other(format!(
        "{context} exceeded the {max_bytes}-byte file limit"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growing_file_buffers_stay_within_the_ceiling() {
        let mut bytes = Vec::with_capacity(12);
        append_bounded(&mut bytes, &[1; 12], 20, "growing file").unwrap();
        append_bounded(&mut bytes, &[2; 6], 20, "growing file").unwrap();
        assert_eq!(bytes.len(), 18);
        assert_eq!(bytes.capacity(), 20);
        assert!(append_bounded(&mut bytes, &[3; 3], 20, "growing file").is_err());
        assert_eq!(bytes.len(), 18);
        assert!(bytes.capacity() <= 20);
    }

    #[tokio::test]
    async fn file_read_stops_at_the_hard_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bounded.bin");
        tokio::fs::write(&path, [1, 2, 3, 4]).await.unwrap();
        assert_eq!(read(&path, 4, "test file").await.unwrap(), [1, 2, 3, 4]);
        assert!(read(&path, 3, "test file").await.is_err());
    }

    #[tokio::test]
    async fn file_copy_removes_an_over_limit_partial() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bin");
        let destination = dir.path().join("destination.bin");
        tokio::fs::write(&source, [1, 2, 3, 4]).await.unwrap();
        assert!(copy(&source, &destination, 3, "test copy").await.is_err());
        assert!(!destination.exists());

        assert_eq!(
            copy(&source, &destination, 4, "test copy").await.unwrap(),
            4
        );
        assert_eq!(tokio::fs::read(destination).await.unwrap(), [1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn durable_writes_replace_whole_files_and_leave_no_partials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail").join("message.eml");
        write_durable(&path, b"first", "test write").await.unwrap();
        write_durable(&path, b"second", "test write").await.unwrap();
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"second");
        let mut names = Vec::new();
        let mut entries = tokio::fs::read_dir(path.parent().unwrap()).await.unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            names.push(entry.file_name().into_string().unwrap());
        }
        assert_eq!(names, ["message.eml"]);
    }

    #[tokio::test]
    async fn writes_through_a_scratch_directory_leave_their_partials_there() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("mail").join("tmp");
        let path = dir.path().join("mail").join("message.eml");
        write_durable_via(&scratch, &path, b"first", "test write")
            .await
            .unwrap();
        write_atomic_via(&scratch, &path, b"second", "test write")
            .await
            .unwrap();
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"second");
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            2
        );

        // A write that can't finish leaves nothing behind either. Its
        // destination is a directory here.
        let taken = dir.path().join("mail").join("folder");
        tokio::fs::create_dir(&taken).await.unwrap();
        tokio::fs::write(taken.join("kept"), b"x").await.unwrap();
        assert!(
            write_durable_via(&scratch, &taken, b"third", "test write")
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        assert!(taken.join("kept").exists());
    }

    #[tokio::test]
    async fn interrupted_writes_are_swept_without_touching_real_files() {
        let dir = tempfile::tempdir().unwrap();
        let kept = ["message.eml", ".hidden", "notes.partial"];
        for name in kept {
            tokio::fs::write(dir.path().join(name), b"x").await.unwrap();
        }
        tokio::fs::write(dir.path().join(".message.eml.00ab.partial"), b"x")
            .await
            .unwrap();
        tokio::fs::create_dir(dir.path().join(".folder.partial"))
            .await
            .unwrap();
        let mut others = Vec::new();
        let removed = remove_partial_writes(dir.path(), |name, _| others.push(name.to_owned()))
            .await
            .unwrap();
        assert_eq!(removed, 1);
        for name in kept.iter().chain([&".folder.partial"]) {
            assert!(dir.path().join(name).exists(), "{name}");
        }
        assert!(!dir.path().join(".message.eml.00ab.partial").exists());
        others.sort();
        assert_eq!(others, [".hidden", "message.eml", "notes.partial"]);
        assert_eq!(
            remove_partial_writes(dir.path().join("missing"), |_, _| {})
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn small_header_limits_also_bound_initial_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("message.eml");
        tokio::fs::write(&path, b"X: a\n\nbody").await.unwrap();
        for limit in [0, 1, 7, 1024, 16 * 1024] {
            let bytes = read_headers(&path, limit, "small header").await.unwrap();
            assert!(bytes.len() <= limit);
            assert!(bytes.capacity() <= limit);
        }
    }

    #[tokio::test]
    async fn header_read_does_not_load_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("message.eml");
        tokio::fs::write(&path, b"Subject: hello\r\nX-Test: yes\r\n\r\nlarge body")
            .await
            .unwrap();
        assert_eq!(
            read_headers(&path, 1024, "test headers").await.unwrap(),
            b"Subject: hello\r\nX-Test: yes\r\n\r\n"
        );
    }

    #[tokio::test]
    async fn atomic_write_replaces_only_with_complete_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.bin");
        write_atomic(&path, b"first", "test atomic write")
            .await
            .unwrap();
        write_atomic(&path, b"second", "test atomic write")
            .await
            .unwrap();
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"second");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
