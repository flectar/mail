//! Opening an attachment in the program the system has for it (#1593). The
//! program gets a copy, so the message's own file stays as it arrived.

use crate::documents::DocumentFuture;
use crate::ui_message::UiMessage;
use flectar_mail_core::new_file::Folder;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};

/// The endings of the files that open: documents, tables, slides, pictures,
/// film and sound. Files of any other kind can only be saved. That leaves out
/// programs and scripts, pages, archives, the Office kinds made for macros and
/// what this app reads itself.
const KINDS: &[&str] = &[
    // Documents.
    "pdf", "doc", "docx", "rtf", "odt", "pages", "txt", "md", "epub", //
    // Tables.
    "xls", "xlsx", "ods", "csv", "tsv", "numbers", //
    // Slides.
    "ppt", "pptx", "pps", "ppsx", "odp", "key", //
    // Pictures.
    "png", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff",
    "avif", //
    // Film and sound.
    "mp4", "m4v", "mov", "webm", "mkv", "avi", "mpg", "mpeg", "3gp", "mp3", "wav", "m4a", "aac",
    "flac", "ogg", "oga", "opus", "aif", "aiff", "amr",
];

/// How the names of the copies' folders start. The time of the copy follows.
const FOLDER: &str = "opened-";
/// How long a copy stays. People read a document for hours, and some programs
/// load it bit by bit.
const KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// How long to wait at most before looking for copies that are due.
const LOOK_AGAIN: Duration = Duration::from_secs(60 * 60);
/// The steps in which some drives keep the time of a file.
const TIME_STEP: Duration = Duration::from_secs(2);

/// Whether a file called `name` opens. It goes by the ending alone, and not by
/// the type a message gives the file. `name` is the one the file is saved under
/// ([`safe_name`](crate::documents::safe_name)). Linux desktops may look at what
/// a file holds as well, so there that has to be of a kind that opens too
/// (`contents`).
pub(crate) fn opens(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, ending)| {
        !stem.is_empty() && KINDS.iter().any(|kind| ending.eq_ignore_ascii_case(kind))
    })
}

/// A copy of `source` called `name`, in a new folder of its own in `temporary`.
/// Only its owner can read it, and nobody can write to it, so that a program
/// asks for another place to save changes in. On Windows it has the Mark of
/// the Web, and on macOS the system marks what the app writes.
pub(crate) fn copy(temporary: &Path, source: &Path, name: &str) -> io::Result<PathBuf> {
    if !opens(name) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "files of this kind don't open from a message",
        ));
    }
    fs::create_dir_all(temporary)?;
    let at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let folder = tempfile::Builder::new()
        .prefix(&format!("{FOLDER}{at}-"))
        .tempdir_in(temporary)?;
    // The Store's build keeps its files elsewhere than their paths say, and
    // another program needs the place where they are.
    let open = Folder::open(folder.path())?;
    open.save_new(OsStr::new(name), &mut File::open(source)?)?;
    let path = open.path().join(name);
    drop(open);
    // A later time means that somebody changed the copy.
    let copy = File::options().write(true).open(&path)?;
    copy.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(at))?;
    let mut permissions = copy.metadata()?.permissions();
    drop(copy);
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions)?;
    // It stays from here on.
    let _ = folder.keep();
    Ok(path)
}

/// Deletes the copies in `temporary` that are older than a day, also those of
/// an earlier run, and tells when the next one is due. A copy that a program
/// changed after all is never deleted, nor what else is in its folder.
fn clear(temporary: &Path, now: SystemTime) -> Option<Duration> {
    let mut next = None;
    for folder in fs::read_dir(temporary).into_iter().flatten().flatten() {
        let name = folder.file_name();
        let at = name
            .to_str()
            .and_then(|name| name.strip_prefix(FOLDER)?.split_once('-'))
            .and_then(|(at, _)| at.parse().ok())
            .and_then(|at| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(at)));
        let (Some(at), Ok(true)) = (at, folder.file_type().map(|kind| kind.is_dir())) else {
            continue;
        };
        // One from the future is as old as the clock was wrong.
        let left = KEPT_FOR.saturating_sub(now.duration_since(at).unwrap_or(KEPT_FOR));
        if !left.is_zero() {
            next = Some(next.map_or(left, |next: Duration| next.min(left)));
            continue;
        }
        for copy in fs::read_dir(folder.path()).into_iter().flatten().flatten() {
            let unchanged = copy.metadata().is_ok_and(|copy| {
                copy.is_file()
                    && copy
                        .modified()
                        .is_ok_and(|changed| changed <= at + TIME_STEP)
            });
            if unchanged {
                delete(&copy.path());
            }
        }
        // This deletes only an empty folder.
        let _ = fs::remove_dir(folder.path());
    }
    next
}

/// Deletes one copy. Windows refuses that while a program has the file open,
/// and the app's next start tries again.
fn delete(copy: &Path) {
    #[cfg(windows)]
    let protect = |on: bool| {
        if let Ok(mut permissions) = fs::metadata(copy).map(|copy| copy.permissions()) {
            permissions.set_readonly(on);
            let _ = fs::set_permissions(copy, permissions);
        }
    };
    // Windows deletes no file that is read-only.
    #[cfg(windows)]
    protect(false);
    if let Err(error) = fs::remove_file(copy) {
        tracing::debug!(%error, "the copy of an opened attachment stays for now");
        #[cfg(windows)]
        protect(true);
    }
}

/// Deletes the copy at `path` that no program took.
fn delete_unopened(path: &Path) {
    delete(path);
    if let Some(folder) = path.parent() {
        let _ = fs::remove_dir(folder);
    }
}

/// Deletes each copy in `temporary` when its day is over. One call at a time
/// does so for all of them.
pub(crate) async fn clear_when_due(temporary: PathBuf) {
    static CLEARING: AtomicBool = AtomicBool::new(false);
    struct Clearing;
    impl Drop for Clearing {
        fn drop(&mut self) {
            CLEARING.store(false, Ordering::SeqCst);
        }
    }
    if CLEARING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _clearing = Clearing;
    loop {
        let folder = temporary.clone();
        let next = tokio::task::spawn_blocking(move || clear(&folder, SystemTime::now())).await;
        let Ok(Some(next)) = next else {
            return;
        };
        // This waits longer while the computer sleeps, so the clock is asked again.
        tokio::time::sleep(next.min(LOOK_AGAIN)).await;
    }
}

/// Why no program took a file.
#[derive(Debug, PartialEq)]
pub(crate) enum NotOpened {
    /// The system takes the file for a kind that its name doesn't tell of.
    #[cfg(linux_desktop)]
    OtherContents,
    /// The system has no answer to what kind of file it is.
    #[cfg(all(linux_desktop, not(feature = "flatpak")))]
    UnknownKind,
    /// What the system said.
    System(String),
}

impl From<String> for NotOpened {
    fn from(error: String) -> Self {
        Self::System(error)
    }
}

impl NotOpened {
    pub(crate) fn message(self) -> UiMessage {
        match self {
            #[cfg(linux_desktop)]
            Self::OtherContents => UiMessage::plain(
                "The file wasn't opened, because your system takes it for another kind of file.",
            ),
            #[cfg(all(linux_desktop, not(feature = "flatpak")))]
            Self::UnknownKind => UiMessage::plain(
                "The file wasn't opened, because your system can't tell what kind of file it is.",
            ),
            Self::System(error) => UiMessage::failed("Could not open the file: {}", error),
        }
    }
}

/// Has the system open a file.
type Opener = fn(&Path) -> Result<(), NotOpened>;

#[cfg(test)]
thread_local! {
    /// What a test has in place of the system.
    pub(crate) static SYSTEM: std::cell::Cell<Option<Opener>> =
        const { std::cell::Cell::new(None) };
}

/// Has the system open the copy at `path`, and ends once a program took it.
/// The person may have to choose one first, so this runs on a thread of its
/// own, which the app's end doesn't wait for.
pub(crate) fn hand_over(path: PathBuf) -> DocumentFuture<Result<(), NotOpened>> {
    let system: Opener = platform::open;
    #[cfg(not(test))]
    let open = system;
    // No test starts a program.
    #[cfg(test)]
    let open = {
        let _ = system;
        SYSTEM.get().unwrap_or(|_| Ok(()))
    };
    let (done, handed) = tokio::sync::oneshot::channel();
    let started = std::thread::Builder::new()
        .name("flectar-mail-open".into())
        .spawn(move || {
            let opened = open(&path);
            if opened.is_err() {
                delete_unopened(&path);
            }
            let _ = done.send(opened);
        });
    Box::pin(async move {
        started.map_err(|error| error.to_string())?;
        handed.await.map_err(|error| error.to_string())
    })
}

#[cfg(windows)]
mod platform {
    use std::{ffi::OsStr, io, mem::size_of, os::windows::ffi::OsStrExt, path::Path};
    use windows_sys::Win32::UI::{
        Shell::{
            AssocIsDangerous, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHELLEXECUTEINFOW_0,
            ShellExecuteExW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    };

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    pub(super) fn open(path: &Path) -> Result<(), super::NotOpened> {
        let ending = path.extension().unwrap_or_default().to_string_lossy();
        let ending = wide(OsStr::new(&format!(".{ending}")));
        // SAFETY: `ending` ends with a null.
        if unsafe { AssocIsDangerous(ending.as_ptr()) } != 0 {
            return Err("Windows counts files of this kind as unsafe"
                .to_owned()
                .into());
        }
        let (verb, file) = (wide(OsStr::new("open")), wide(path.as_os_str()));
        // Programs may be started through COM, which this thread has not set
        // up yet. It ends with the thread.
        // SAFETY: the thread is new, and nothing else on it uses COM.
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            )
        };
        let mut start = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // The thread ends right after this.
            fMask: SEE_MASK_NOASYNC,
            hwnd: std::ptr::null_mut(),
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpParameters: std::ptr::null(),
            lpDirectory: std::ptr::null(),
            nShow: SW_SHOWNORMAL,
            hInstApp: std::ptr::null_mut(),
            lpIDList: std::ptr::null_mut(),
            lpClass: std::ptr::null(),
            hkeyClass: std::ptr::null_mut(),
            dwHotKey: 0,
            Anonymous: SHELLEXECUTEINFOW_0 {
                hIcon: std::ptr::null_mut(),
            },
            hProcess: std::ptr::null_mut(),
        };
        // SAFETY: the texts end with a null and outlive the call, and every
        // other pointer may be null.
        if unsafe { ShellExecuteExW(&mut start) } == 0 {
            return Err(io::Error::last_os_error().to_string().into());
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    use std::path::Path;

    pub(super) fn open(path: &Path) -> Result<(), super::NotOpened> {
        objc2::rc::autoreleasepool(|_| {
            let path = path
                .to_str()
                .ok_or_else(|| "the file's path isn't valid text".to_owned())?;
            let file = NSURL::fileURLWithPath(&NSString::from_str(path));
            if NSWorkspace::sharedWorkspace().openURL(&file) {
                Ok(())
            } else {
                Err("no app opens files of this kind".to_owned().into())
            }
        })
    }
}

#[cfg(all(linux_desktop, feature = "flatpak"))]
mod platform {
    use super::NotOpened;
    use std::{io::Read, path::Path};

    pub(super) fn open(path: &Path) -> Result<(), NotOpened> {
        // The portal takes a file that is open for reading alone.
        let open = || std::fs::File::open(path).map_err(|error| error.to_string());
        let mut start = Vec::new();
        open()?
            .take(16)
            .read_to_end(&mut start)
            .map_err(|error| error.to_string())?;
        if !super::contents::start_fits(path, &start) {
            return Err(NotOpened::OtherContents);
        }
        crate::browser::open_page(&open()?).map(drop)?;
        Ok(())
    }
}

#[cfg(all(linux_desktop, not(feature = "flatpak")))]
mod platform {
    use super::{NotOpened, contents};
    use crate::browser::{launch, quiet_command};
    use std::path::Path;

    /// Both ways to open a file start with asking which type it has, by the
    /// question that the way itself asks.
    pub(super) fn open(path: &Path) -> Result<(), NotOpened> {
        let start = |program: &str, first: &[&str], kind: &str| {
            let shared = super::snap::shared(path, kind)?;
            let mut command = quiet_command(program);
            command.args(first).arg(shared.as_deref().unwrap_or(path));
            launch(command)
        };
        let failed = match contents::by_xdg_mime(path) {
            Some(kind) if !contents::fits(path, &kind) => return Err(NotOpened::OtherContents),
            Some(kind) => match start("xdg-open", &[], &kind) {
                Ok(()) => return Ok(()),
                Err(error) => error.into(),
            },
            None => NotOpened::UnknownKind,
        };
        match contents::by_gio(path) {
            Some(kind) if !contents::fits(path, &kind) => Err(NotOpened::OtherContents),
            Some(kind) => start("gio", &["open"], &kind).map_err(|_| failed),
            None => Err(failed),
        }
    }
}

/// Which program a Linux desktop starts can depend on what a file holds and
/// not on its name.
///
/// `xdg-open` starts the desktop's own opener on those it knows. On any other
/// it asks `xdg-mime query filetype`, which asks `mimetype` or `file`, and
/// `file` looks at the contents alone. `gio open` and the portal use GLib's
/// answer. That is by the name if one type fits it, and by the contents if
/// several do or none, as `g_content_type_guess` says.
#[cfg(linux_desktop)]
mod contents {
    use std::path::Path;

    /// The types of the kinds that open, under the names that desktops and
    /// `file` have for them.
    #[cfg(any(test, not(feature = "flatpak")))]
    const TYPES: &[&str] = &[
        // Documents.
        "application/pdf",
        "application/x-pdf",
        "application/msword",
        "application/vnd.ms-word",
        "application/x-msword",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/rtf",
        "text/rtf",
        "application/vnd.oasis.opendocument.text",
        "application/vnd.apple.pages",
        "application/x-iwork-pages-sffpages",
        "application/epub+zip",
        // Tables.
        "application/vnd.ms-excel",
        "application/msexcel",
        "application/x-msexcel",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "application/vnd.oasis.opendocument.spreadsheet",
        "application/vnd.apple.numbers",
        "application/x-iwork-numbers-sffnumbers",
        // Slides.
        "application/vnd.ms-powerpoint",
        "application/mspowerpoint",
        "application/x-mspowerpoint",
        "application/powerpoint",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "application/vnd.openxmlformats-officedocument.presentationml.slideshow",
        "application/vnd.oasis.opendocument.presentation",
        "application/vnd.apple.keynote",
        "application/x-iwork-keynote-sffkey",
        // Pictures.
        "image/png",
        "image/apng",
        "image/vnd.mozilla.apng",
        "image/jpeg",
        "image/pjpeg",
        "image/gif",
        "image/webp",
        "image/heic",
        "image/heic-sequence",
        "image/heif",
        "image/heif-sequence",
        "image/avif",
        "image/avif-sequence",
        "image/bmp",
        "image/x-bmp",
        "image/x-ms-bmp",
        "image/tiff",
        // Film and sound.
        "video/mp4",
        "video/x-m4v",
        "video/quicktime",
        "video/webm",
        "video/x-matroska",
        "video/matroska",
        "video/vnd.avi",
        "video/avi",
        "video/x-avi",
        "video/msvideo",
        "video/x-msvideo",
        "video/mpeg",
        "video/x-mpeg",
        "video/3gpp",
        "video/3gpp2",
        "video/ogg",
        "video/x-theora+ogg",
        "application/ogg",
        "audio/mpeg",
        "audio/mp3",
        "audio/x-mp3",
        "audio/mp4",
        "audio/m4a",
        "audio/x-m4a",
        "audio/aac",
        "audio/x-aac",
        "audio/x-hx-aac-adif",
        "audio/x-hx-aac-adts",
        "audio/flac",
        "audio/x-flac",
        "audio/ogg",
        "audio/x-vorbis+ogg",
        "audio/x-opus+ogg",
        "audio/x-flac+ogg",
        "audio/x-speex+ogg",
        "audio/opus",
        "audio/wav",
        "audio/x-wav",
        "audio/vnd.wave",
        "audio/aiff",
        "audio/x-aiff",
        "audio/3gpp",
        "audio/amr",
        "audio/amr-wb",
        "audio/x-matroska",
        "audio/webm",
    ];
    /// What the Office, OpenDocument, Apple and EPUB formats are inside, which
    /// is all that some answers tell of them.
    #[cfg(any(test, not(feature = "flatpak")))]
    const WRAPPERS: &[&str] = &[
        "application/zip",
        "application/x-zip",
        "application/x-zip-compressed",
        "application/x-ole-storage",
        "application/cdfv2",
        "application/vnd.ms-office",
    ];
    #[cfg(any(test, not(feature = "flatpak")))]
    const WRAPPED: &[&str] = &[
        "doc", "docx", "odt", "pages", "epub", "xls", "xlsx", "ods", "numbers", "ppt", "pptx",
        "pps", "ppsx", "odp", "key",
    ];
    #[cfg(any(test, not(feature = "flatpak")))]
    const TEXTS: &[&str] = &[
        "text/plain",
        "text/markdown",
        "text/x-markdown",
        "text/csv",
        "text/x-csv",
        "application/csv",
        "text/x-comma-separated-values",
        "text/tab-separated-values",
        // What a text can be about. These show as text everywhere, and `file`
        // tells them from the words in a text.
        "application/json",
        "application/x-ndjson",
        "text/x-c",
        "text/x-csrc",
        "text/x-chdr",
        "text/x-c++",
        "text/x-c++src",
        "text/x-c++hdr",
        "text/x-java",
        "text/x-java-source",
        "text/x-python",
        "text/x-python3",
        "text/x-script.python",
        "text/x-tex",
        "text/x-diff",
        "text/x-patch",
    ];
    #[cfg(any(test, not(feature = "flatpak")))]
    const TEXT_ENDINGS: &[&str] = &["txt", "md", "csv", "tsv", "xls"];

    fn ending(path: &Path) -> String {
        let ending = path.extension().unwrap_or_default();
        ending.to_string_lossy().to_ascii_lowercase()
    }

    /// Whether a file of the type `kind` may be called as `path` is. Any type
    /// that opens will do, as a picture with another picture's ending does no
    /// harm.
    #[cfg(any(test, not(feature = "flatpak")))]
    pub(super) fn fits(path: &Path, kind: &str) -> bool {
        let ending = ending(path);
        let is = |types: &[&str]| types.iter().any(|known| known.eq_ignore_ascii_case(kind));
        is(TYPES)
            || is(WRAPPERS) && WRAPPED.contains(&&*ending)
            || is(TEXTS) && TEXT_ENDINGS.contains(&&*ending)
    }

    #[cfg(not(feature = "flatpak"))]
    fn answer(program: &str, first: &[&str], path: &Path) -> Option<String> {
        let answer = std::process::Command::new(program)
            .args(first)
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        String::from_utf8(answer.stdout).ok()
    }

    /// The type in an answer, without what may follow it. None if the answer
    /// is that the type isn't known.
    #[cfg(any(test, not(feature = "flatpak")))]
    pub(super) fn known(answer: &str) -> Option<String> {
        let kind = answer.split(';').next().unwrap_or_default().trim();
        let unknown = [
            "",
            "application/octet-stream",
            "application/x-zerosize",
            "inode/x-empty",
        ];
        (!unknown.contains(&kind)).then(|| kind.to_owned())
    }

    /// The type by which `xdg-open` finds the program.
    #[cfg(not(feature = "flatpak"))]
    pub(super) fn by_xdg_mime(path: &Path) -> Option<String> {
        known(&answer("xdg-mime", &["query", "filetype"], path)?)
    }

    /// The type by which `gio open` finds the program.
    #[cfg(not(feature = "flatpak"))]
    pub(super) fn by_gio(path: &Path) -> Option<String> {
        let answer = answer("gio", &["info", "-a", "standard::content-type"], path)?;
        let mut lines = answer.lines();
        known(lines.find_map(|line| line.trim().strip_prefix("standard::content-type:"))?)
    }

    /// Whether a file that starts with `start` may be called as `path` is. A
    /// Flatpak can't ask the desktop for the type, so this is for the endings
    /// that GLib has several types for, and those too new for some systems.
    /// For the others the name decides.
    #[cfg(any(test, feature = "flatpak"))]
    pub(super) fn start_fits(path: &Path, start: &[u8]) -> bool {
        let with = |at: usize, mark: &[u8]| start.get(at..).is_some_and(|s| s.starts_with(mark));
        match &*ending(path) {
            "png" | "webp" | "heic" | "heif" | "avif" => {
                with(0, b"\x89PNG\r\n\x1a\n")
                    || with(0, b"\xff\xd8\xff")
                    || with(0, b"GIF8")
                    || with(0, b"RIFF") && with(8, b"WEBP")
                    || with(4, b"ftyp")
            }
            "ogg" | "oga" | "opus" => with(0, b"OggS"),
            "key" | "pages" | "numbers" => with(0, b"PK\x03\x04"),
            _ => true,
        }
    }
}

/// Programs from the Snap Store can't read hidden folders, and the copies are
/// in one. The desktop's document portal can hand such a program a single
/// file, which it then finds at a path of its own.
#[cfg(all(linux_desktop, not(feature = "flatpak")))]
mod snap {
    use std::path::{Path, PathBuf};

    /// Where snapd puts the desktop entries of the programs it installs.
    const PROGRAMS: &str = "/var/lib/snapd/desktop/applications";

    /// The path to open instead of `path`, if a snap opens files of the type
    /// `kind`.
    pub(super) fn shared(path: &Path, kind: &str) -> Result<Option<PathBuf>, String> {
        let programs = Path::new(PROGRAMS);
        if !programs.is_dir() {
            return Ok(None);
        }
        let program = std::process::Command::new("xdg-mime")
            .args(["query", "default", kind])
            .output()
            .ok()
            .and_then(|answer| String::from_utf8(answer.stdout).ok());
        let Some(snap) = program.and_then(|program| snap_of(programs, program.trim())) else {
            return Ok(None);
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?
            .block_on(share(path, &snap))
            .map(Some)
            .map_err(|error| error.to_string())
    }

    /// The snap that the desktop entry `program` belongs to.
    pub(super) fn snap_of(programs: &Path, program: &str) -> Option<String> {
        if program.contains('/') {
            return None;
        }
        let entry = std::fs::read_to_string(programs.join(program)).ok()?;
        entry
            .lines()
            .find_map(|line| line.strip_prefix("X-SnapInstanceName="))
            .map(|name| name.trim().to_owned())
    }

    /// Lets `snap` read the file at `path`, until the person logs out.
    async fn share(path: &Path, snap: &str) -> ashpd::Result<PathBuf> {
        use ashpd::documents::{DocumentFlags, Documents, Permission};
        let app: ashpd::AppID = format!("snap.{snap}").parse()?;
        let file = std::fs::File::open(path)?;
        let portal = Documents::new().await?;
        let folder = portal.mount_point().await?;
        // Without a document the snap can read the file where it is.
        let flags = DocumentFlags::AsNeededByApp.into();
        let (documents, _) = portal
            .add_full(&[file], flags, Some(&app), &[Permission::Read])
            .await?;
        let name = path.file_name().unwrap_or_default();
        Ok(match documents.first() {
            Some(id) if !id.as_ref().is_empty() => {
                AsRef::<Path>::as_ref(&folder).join(id.as_ref()).join(name)
            }
            _ => path.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::safe_name;

    #[test]
    fn the_ending_of_the_shown_name_decides_what_opens() {
        for (name, media, open) in [
            ("report.pdf", None, true),
            ("REPORT.PDF", None, true),
            ("Photo.JpEg", None, true),
            ("minutes.2026.docx", None, true),
            // Of two endings the last one counts.
            ("invoice.pdf.exe", None, false),
            ("setup.exe.pdf", None, true),
            // Windows drops dots and spaces at the end of a name.
            ("setup.exe.", None, false),
            ("setup.exe ", None, false),
            ("setup.exe. . ", None, false),
            ("report.pdf.", None, true),
            ("report.pdf ", None, true),
            // The type a message gives the file changes nothing.
            ("setup.exe", Some("application/pdf"), false),
            ("report.pdf", Some("application/x-msdownload"), true),
            ("page.html", Some("image/png"), false),
            // A name without an ending gets the one of its type.
            ("scan", Some("application/pdf"), true),
            ("scan", Some("text/html"), false),
            ("scan", None, false),
            ("", None, false),
            (".pdf", None, false),
            // Marks for the direction of writing are no part of an ending.
            ("invoice\u{202E}exe.docx", None, true),
            ("invoice\u{202E}xcod.exe", None, false),
        ] {
            let saved = safe_name(name, media);
            assert_eq!(opens(&saved), open, "{name:?} is saved as {saved:?}");
        }
    }

    /// What can run a program, start a macro or change a setting, and what
    /// people work inside of, is saved and not opened.
    #[test]
    fn files_of_other_kinds_do_not_open() {
        for kind in [
            "exe",
            "com",
            "scr",
            "msi",
            "msix",
            "bat",
            "cmd",
            "ps1",
            "vbs",
            "js",
            "jse",
            "wsf",
            "hta",
            "lnk",
            "url",
            "reg",
            "chm",
            "cpl",
            "dll",
            "iso",
            "img",
            "vhd",
            "vhdx",
            "jar",
            "jnlp",
            "app",
            "pkg",
            "dmg",
            "command",
            "terminal",
            "webloc",
            "inetloc",
            "fileloc",
            "sh",
            "run",
            "deb",
            "rpm",
            "desktop",
            "AppImage",
            "flatpakref",
            "py",
            "docm",
            "dotm",
            "xlsm",
            "xltm",
            "xlam",
            "xll",
            "pptm",
            "ppsm",
            "potm",
            "slk",
            "iqy",
            "one",
            "zip",
            "rar",
            "7z",
            "tar",
            "gz",
            "html",
            "htm",
            "xhtml",
            "mht",
            "svg",
            "xml",
            "eml",
            "msg",
            "ics",
            "vcf",
            "apk",
            "ipa",
            "library-ms",
            "search-ms",
            "theme",
        ] {
            assert!(!opens(&format!("file.{kind}")), "{kind}");
        }
    }

    fn source(folder: &Path) -> PathBuf {
        let source = folder.join("cached");
        fs::write(&source, "text").unwrap();
        source
    }

    fn day_later() -> SystemTime {
        SystemTime::now() + KEPT_FOR + TIME_STEP
    }

    #[test]
    fn a_copy_is_read_only_and_goes_after_a_day() {
        let here = tempfile::tempdir().unwrap();
        let temporary = here.path().join("tmp");
        let source = source(here.path());
        let paths = [(); 2].map(|()| copy(&temporary, &source, "Notes from Monday.txt").unwrap());
        assert_ne!(paths[0], paths[1], "each opening has a copy of its own");
        for path in &paths {
            assert_eq!(path.file_name().unwrap(), "Notes from Monday.txt");
            assert_eq!(fs::read_to_string(path).unwrap(), "text");
            assert!(fs::metadata(path).unwrap().permissions().readonly());
        }
        fs::write(temporary.join("other.txt"), "of something else").unwrap();

        let next = clear(&temporary, SystemTime::now()).unwrap();
        assert!(next <= KEPT_FOR && next > KEPT_FOR - Duration::from_secs(60));
        assert!(paths.iter().all(|path| path.exists()));

        assert_eq!(clear(&temporary, day_later()), None);
        let left = fs::read_dir(&temporary).unwrap().flatten();
        let left: Vec<_> = left.map(|entry| entry.file_name()).collect();
        assert_eq!(left, ["other.txt"]);
    }

    #[test]
    fn a_copy_that_was_changed_is_never_deleted() {
        let here = tempfile::tempdir().unwrap();
        let source = source(here.path());
        let [over, replaced, beside] =
            [(); 3].map(|()| copy(here.path(), &source, "Notes.txt").unwrap());
        // A program that writes over the file all the same, one that puts a
        // new file in its place, and one that saves next to it.
        #[expect(clippy::permissions_set_readonly_false, reason = "as a program may do")]
        let writable = |path: &Path| {
            let mut permissions = fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions).unwrap();
        };
        let later = SystemTime::now() + Duration::from_secs(60);
        let save = |path: &Path| {
            fs::write(path, "changed").unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(later).unwrap();
        };
        writable(&over);
        save(&over);
        let new = replaced.with_file_name("Notes.new");
        save(&new);
        writable(&replaced);
        fs::rename(&new, &replaced).unwrap();
        let second = beside.with_file_name("Notes 2.txt");
        save(&second);

        clear(here.path(), day_later() + Duration::from_secs(60));

        for path in [&over, &replaced, &second] {
            assert_eq!(fs::read_to_string(path).unwrap(), "changed");
        }
        assert!(!beside.exists());
    }

    #[test]
    fn a_file_of_another_kind_is_refused_and_leaves_nothing() {
        let here = tempfile::tempdir().unwrap();
        let temporary = here.path().join("tmp");
        let refused = copy(&temporary, &source(here.path()), "setup.exe");
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert!(!temporary.exists());
        // Nor does a copy that could not be made.
        copy(&temporary, &here.path().join("gone"), "report.pdf").unwrap_err();
        assert_eq!(fs::read_dir(&temporary).unwrap().count(), 0);
    }

    /// The program goes by what the file holds on some desktops, so that has to
    /// be of a kind that opens as well.
    #[cfg(linux_desktop)]
    #[test]
    fn what_a_file_holds_has_to_open_too() {
        use contents::{fits, known};
        let word = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
        for (name, kind, open) in [
            ("report.pdf", "application/pdf", true),
            ("photo.png", "image/jpeg", true),
            ("clip.ogg", "audio/x-vorbis+ogg", true),
            ("voice.amr", "audio/AMR", true),
            ("Plan.DOCX", word, true),
            ("plan.docx", "application/zip", true),
            ("plan.doc", "application/CDFV2", true),
            ("slides.key", "application/zip", true),
            ("notes.md", "text/plain", true),
            ("table.csv", "application/csv", true),
            ("notes.txt", "text/x-c", true),
            ("notes.txt", "application/json", true),
            ("notes.md", "text/x-script.python", true),
            ("report.pdf", "application/java-archive", false),
            ("report.pdf", "text/html", false),
            ("report.pdf", "application/zip", false),
            ("report.pdf", "text/plain", false),
            ("photo.png", "image/svg+xml", false),
            ("photo.png", "application/x-ole-storage", false),
            ("plan.docx", "application/java-archive", false),
            ("plan.docx", "text/plain", false),
            ("notes.txt", "text/html", false),
            ("notes.txt", "application/x-desktop", false),
            ("notes.txt", "text/x-shellscript", false),
            ("notes.txt", "message/rfc822", false),
            ("report.pdf", "text/x-c", false),
            ("clip.mp3", "audio/x-mpegurl", false),
        ] {
            assert_eq!(fits(Path::new(name), kind), open, "{name} as {kind}");
        }
        assert_eq!(known("text/plain; charset=utf-8\n").unwrap(), "text/plain");
        for unknown in ["", "\n", "application/octet-stream\n", "inode/x-empty"] {
            assert_eq!(known(unknown), None, "{unknown:?}");
        }
    }

    /// The type that `file` has for a file at `path` that holds `held`.
    #[cfg(linux_desktop)]
    fn kind_of(path: &Path, held: &[u8]) -> Option<String> {
        fs::write(path, held).unwrap();
        let file = std::process::Command::new("file")
            .args(["--brief", "--mime-type"])
            .arg(path)
            .output();
        contents::known(&String::from_utf8(file.ok()?.stdout).ok()?)
    }

    /// The same with files, asked of the system. A machine without the tools
    /// has no answer, which opens nothing either.
    #[cfg(linux_desktop)]
    #[test]
    fn a_page_and_an_archive_with_another_name_do_not_open() {
        let here = tempfile::tempdir().unwrap();
        let mut archive = b"PK\x03\x04\x0a\0\0\0\0\0\0\0\0\0".to_vec();
        // An empty folder META-INF/ with the mark of a Java archive.
        archive.extend([0; 12]);
        archive.extend(b"\x09\0\x04\0META-INF/\xfe\xca\0\0");
        let page = b"<!DOCTYPE html>\n<html><body>Hello</body></html>\n".to_vec();
        for (name, held) in [("archive.pdf", archive), ("page.pdf", page)] {
            let path = here.path().join(name);
            let kind = kind_of(&path, &held).unwrap_or_default();
            assert!(!contents::fits(&path, &kind), "{name} as {kind}");
        }
    }

    /// A text file opens whatever it is about, unless it is a script.
    #[cfg(linux_desktop)]
    #[test]
    fn a_text_with_code_opens_and_a_script_does_not() {
        let here = tempfile::tempdir().unwrap();
        let path = here.path().join("notes.txt");
        let code = b"#include <stdio.h>\n\nint main(void)\n{\n\treturn 0;\n}\n";
        if let Some(kind) = kind_of(&path, code) {
            assert!(contents::fits(&path, &kind), "code as {kind}");
        }
        let kind = kind_of(&path, b"#!/bin/sh\necho Hello\n").unwrap_or_default();
        assert!(!contents::fits(&path, &kind), "a script as {kind}");
    }

    #[cfg(linux_desktop)]
    #[test]
    fn the_first_bytes_have_to_fit_where_the_name_does_not_decide() {
        use contents::start_fits;
        let cases: &[(&str, &[u8], bool)] = &[
            ("photo.png", b"\x89PNG\r\n\x1a\n\0\0", true),
            ("photo.png", b"\xff\xd8\xff\xe0", true),
            ("photo.webp", b"RIFF\x10\0\0\0WEBPVP8 ", true),
            ("photo.HEIC", b"\0\0\0\x18ftypheic", true),
            ("voice.opus", b"OggS\0\x02", true),
            ("slides.key", b"PK\x03\x04\x14", true),
            ("photo.png", b"MZ\x90\0", false),
            ("photo.png", b"<svg xmlns", false),
            ("photo.webp", b"RIFF\x10\0\0\0WAVEfmt ", false),
            ("voice.ogg", b"", false),
            ("slides.key", b"-----BEGIN", false),
            // The name decides.
            ("report.pdf", b"anything", true),
        ];
        for (name, start, open) in cases {
            assert_eq!(start_fits(Path::new(name), start), *open, "{name}");
        }
    }

    #[cfg(all(linux_desktop, not(feature = "flatpak")))]
    #[test]
    fn a_desktop_entry_names_its_snap() {
        let programs = tempfile::tempdir().unwrap();
        let entry = "[Desktop Entry]\nX-SnapInstanceName=libreoffice\nName=Writer\n";
        fs::write(programs.path().join("libreoffice_writer.desktop"), entry).unwrap();
        fs::write(programs.path().join("other.desktop"), "[Desktop Entry]\n").unwrap();
        let snap = |program: &str| snap::snap_of(programs.path(), program);
        assert_eq!(snap("libreoffice_writer.desktop").unwrap(), "libreoffice");
        for program in [
            "other.desktop",
            "org.gnome.Evince.desktop",
            "",
            "../x.desktop",
        ] {
            assert_eq!(snap(program), None, "{program}");
        }
    }
}
