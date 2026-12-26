//! Files on the user's computer that agents attach to their drafts. An agent
//! names a file, and the app reads it. Thus each file must pass all the checks
//! here before the draft changes.

use super::{
    Failure,
    save_attachment::{TIME_TO_SAVE, has_settings_name, in_hidden_folder, path_on_this_computer},
};
use crate::agents::{flatpak_id, protocol::ANSWER_TIMEOUT, sandbox};
use flectar_mail_core::{
    Core, MAX_DRAFT_ATTACHMENT_BYTES, MAX_DRAFT_ATTACHMENTS,
    mime::shown_attachment_name,
    models::{AgentAccess, DraftAttachmentIn},
};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ATTACHING_OFF: &str = "Attaching files is off. The user can turn on Attach files in \
Flectar Mail, in Settings, AI agents.";
const APP_DATA: &str = "Agents can't attach the files Flectar Mail keeps its own data in.";
/// The start of the name of each folder of copies.
const COPIES_PREFIX: &str = "agent-files-";

/// The start of the name of the folders of copies of this run of the app. The
/// token keeps them apart from the folders that an earlier run left. It holds
/// the start time and also the process id, because the process id alone can
/// occur again: the Flatpak gives the app the same process id at each start.
fn copies_of_this_run() -> &'static str {
    static THIS_RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    THIS_RUN.get_or_init(|| {
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("{COPIES_PREFIX}{}.{started}-", std::process::id())
    })
}

/// The files that one call attaches.
pub(super) struct Attached {
    /// Their names, as agents read them.
    pub(super) names: Vec<String>,
    /// The copies of the files, read at the call. The draft keeps copies of
    /// its own when it saves, and the folder goes with this value.
    _copies: Option<tempfile::TempDir>,
}

impl Attached {
    /// Refuses the save when the files took so long to read, `elapsed` after
    /// the call came, that the bridge can stop its wait before the answer.
    /// Then the agent does not get "didn't answer in time" for a draft that
    /// saves, and makes no second draft when it tries again. The next call
    /// is usually fast, because the files are on the disk by then.
    pub(super) fn in_time(&self, elapsed: Duration) -> Result<(), Failure> {
        if !self.names.is_empty() && elapsed + TIME_TO_SAVE > ANSWER_TIMEOUT {
            return Err(Failure::Failed(
                "Reading the files took too long, so the draft wasn't saved. Try again.".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Adds the files at `paths` to the `attachments` of a draft. A file replaces
/// an attachment of the same name. Thus an agent can repeat its call, and a
/// name always identifies one attachment. All names here are names as agents
/// read them in the message: see `shown`. Keep the result until the draft is
/// saved: the new attachments are copies that go with it.
pub(super) async fn attach(
    core: &Core,
    access: &AgentAccess,
    attachments: &mut Vec<DraftAttachmentIn>,
    paths: &[&str],
) -> Result<Attached, Failure> {
    let mut attached = Attached {
        names: Vec::with_capacity(paths.len()),
        _copies: None,
    };
    if paths.is_empty() {
        return Ok(attached);
    }
    if !access.can_attach_files {
        return Err(Failure::Refused(ATTACHING_OFF.to_owned()));
    }
    let mut files: Vec<File> = Vec::with_capacity(paths.len());
    for path in paths {
        let file = open(core, path).await?;
        // The same file, with another spelling of its path.
        if files.iter().any(|other| other.resolved == file.resolved) {
            continue;
        }
        let name = shown(&file.name);
        if attached.names.contains(&name) {
            return Err(Failure::Failed(format!(
                "Two of the files are named {name}. Give one of them another name."
            )));
        }
        attachments.retain(|attachment| !is_named(attachment, &name));
        attached.names.push(name);
        files.push(file);
    }
    if attachments.len() + files.len() > MAX_DRAFT_ATTACHMENTS {
        return Err(Failure::Failed(format!(
            "A draft can hold {MAX_DRAFT_ATTACHMENTS} attachments at most."
        )));
    }
    let mut total = 0_u64;
    for attachment in attachments.iter() {
        let name = shown(&attachment.filename);
        let size = tokio::fs::metadata(&attachment.file_path)
            .await
            .map_err(|error| {
                Failure::Failed(format!(
                    "Flectar Mail can't read the attachment {name}: {error}"
                ))
            })?
            .len();
        total = add_size(total, size, &name)?;
    }
    let mut free = MAX_DRAFT_ATTACHMENT_BYTES as u64 - total;
    for file in &files {
        total = add_size(total, file.size, &shown(&file.name))?;
    }
    let copies = copies_folder(core).await?;
    for (index, mut file) in files.into_iter().enumerate() {
        let copy = copies.path().join(index.to_string());
        free -= file.copy_to(&copy, free).await?;
        attachments.push(DraftAttachmentIn {
            file_path: copy.to_string_lossy().into_owned(),
            filename: file.name,
            // The core finds the type from the name, as for the files of the user.
            mime_type: None,
        });
    }
    attached._copies = Some(copies);
    Ok(attached)
}

/// `total` with `size` added, while it fits in a draft.
fn add_size(total: u64, size: u64, name: &str) -> Result<u64, Failure> {
    let total = total.saturating_add(size);
    if total > MAX_DRAFT_ATTACHMENT_BYTES as u64 {
        return Err(too_large(name));
    }
    Ok(total)
}

fn too_large(name: &str) -> Failure {
    Failure::Failed(format!(
        "{name} doesn't fit. A draft's attachments can take {} MB in all.",
        MAX_DRAFT_ATTACHMENT_BYTES / (1024 * 1024)
    ))
}

/// A new folder of the app for the copies of the files of one call.
async fn copies_folder(core: &Core) -> Result<tempfile::TempDir, Failure> {
    let cant_copy = |error: std::io::Error| {
        Failure::Failed(format!("Flectar Mail can't copy the files: {error}"))
    };
    let folder = core.agent_file_copies_dir();
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(cant_copy)?;
    tempfile::Builder::new()
        .prefix(copies_of_this_run())
        .tempdir_in(&folder)
        .map_err(cant_copy)
}

/// Removes the folders of copies in `folder` that an earlier run of the app
/// did not remove, because it stopped before their drafts saved. The folders
/// of this run stay, thus the removal can run at any time.
pub(crate) fn remove_left_copies(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(COPIES_PREFIX)
            && !name.starts_with(copies_of_this_run())
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Removes the attachments with these `names` from a draft. The names are
/// names as agents read them: see `shown`.
pub(super) fn remove(
    attachments: &mut Vec<DraftAttachmentIn>,
    names: &[&str],
) -> Result<(), Failure> {
    for name in names {
        let before = attachments.len();
        attachments.retain(|attachment| !is_named(attachment, name));
        if attachments.len() == before {
            return Err(Failure::Failed(format!(
                "The draft has no attachment named {name}."
            )));
        }
    }
    Ok(())
}

/// The names of `attachments`, as `remove` takes them.
pub(super) fn names(attachments: &[DraftAttachmentIn]) -> Vec<String> {
    attachments
        .iter()
        .map(|attachment| shown(&attachment.filename))
        .collect()
}

/// The name of an attachment as `read_message` shows it to agents. Agents
/// give this name back, thus the names of the drafts compare in this form.
/// Apply it only to a stored name: a second pass can change a shown name.
fn shown(filename: &str) -> String {
    super::one_line(&shown_attachment_name(filename))
}

/// Whether an agent that reads the draft sees `attachment` as `name`.
fn is_named(attachment: &DraftAttachmentIn, name: &str) -> bool {
    shown(&attachment.filename) == name
}

/// A sentence such as " Attached plan.pdf.", or nothing without `names`.
pub(super) fn summary(what: &str, names: &[impl AsRef<str>]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let names = names.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    format!(" {what} {}.", names.join(", "))
}

/// A file that an agent attaches, open and checked.
struct File {
    /// The file, opened after the checks.
    handle: tokio::fs::File,
    /// The path that the agent gave.
    path: String,
    /// The path of the open file, with its links resolved.
    resolved: PathBuf,
    /// The name of the file, as the draft keeps it.
    name: String,
    size: u64,
}

impl File {
    /// Copies the file to `copy`, which must not exist, while it has `free`
    /// bytes at most. Returns its size.
    async fn copy_to(&mut self, copy: &Path, free: u64) -> Result<u64, Failure> {
        let path = &self.path;
        let cant_copy = |error: std::io::Error| {
            Failure::Failed(format!("Flectar Mail can't copy {path}: {error}"))
        };
        let mut to = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(copy)
            .await
            .map_err(cant_copy)?;
        // The file can grow after the size check.
        let mut from = (&mut self.handle).take(free.saturating_add(1));
        let size = tokio::io::copy(&mut from, &mut to)
            .await
            .map_err(cant_copy)?;
        to.flush().await.map_err(cant_copy)?;
        if size > free {
            return Err(too_large(&shown(&self.name)));
        }
        Ok(size)
    }
}

/// Opens the file at `path`. The checks of the place examine the path as the
/// agent gave it, the path with the links of its folder resolved, and then
/// the path of the open file, which the system finds from the handle. Thus
/// `..`, a link or another name of a folder doesn't get a closed file opened,
/// and a folder that changes to a link during the call cannot open one. On
/// Windows, the check of the hidden attribute of the folders does not get
/// this guarantee: see `in_hidden_folder`. A link at the end of the path is
/// refused: the draft shows the name of the file that it sends.
async fn open(core: &Core, path: &str) -> Result<File, Failure> {
    let given = path_on_this_computer(path)?;
    closed_place(core, path, given).await?;
    let unreadable =
        |error: std::io::Error| Failure::Failed(format!("Flectar Mail can't read {path}: {error}"));
    let missing = || Failure::Failed(no_file(path, flatpak_id().as_deref()));
    let not_regular = || Failure::Failed(format!("{path} isn't a regular file."));
    let link = || {
        Failure::Failed(format!(
            "{path} is a link. Give the path of the file that it links to."
        ))
    };
    // The checks of the names read only the text of the path. The app opens
    // no file before they pass on the path with its folder resolved too:
    // closing a handle of the database that the app has open would drop the
    // app's locks on it.
    let (Some(folder), Some(name)) = (given.parent(), given.file_name()) else {
        return Err(not_regular());
    };
    let folder = match tokio::fs::canonicalize(folder).await {
        Ok(folder) => folder,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(missing()),
        Err(error) => return Err(unreadable(error)),
    };
    let place = folder.join(name);
    closed_place(core, path, &place).await?;
    shared_place(path, &place).await?;
    match tokio::fs::symlink_metadata(&place).await {
        Ok(found) if found.file_type().is_symlink() => return Err(link()),
        // Do this check before the app opens the file. A pipe blocks until a
        // process writes to it.
        Ok(found) if !found.is_file() => return Err(not_regular()),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(missing()),
        Err(error) => return Err(unreadable(error)),
    }
    // The file can change after the checks. Thus the checks of the kind of
    // the file are done again on the open file.
    let handle = open_no_follow(&place).await.map_err(|error| {
        if is_link_error(&error) {
            link()
        } else if error.kind() == ErrorKind::NotFound {
            missing()
        } else {
            unreadable(error)
        }
    })?;
    let found = handle.metadata().await.map_err(unreadable)?;
    if found.file_type().is_symlink() {
        return Err(link());
    }
    if !found.is_file() {
        return Err(not_regular());
    }
    let resolved = path_of(&handle).map_err(unreadable)?;
    closed_place(core, path, &resolved).await?;
    shared_place(path, &resolved).await?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
        if found.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
            return Err(hidden(path));
        }
    }
    if in_hidden_folder(&resolved) {
        return Err(hidden(path));
    }
    let Some(name) = resolved
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.chars().any(char::is_control))
    else {
        return Err(Failure::Failed(format!(
            "{path} has characters in its name that an attachment can't have."
        )));
    };
    Ok(File {
        name: name.to_owned(),
        size: found.len(),
        handle,
        path: path.to_owned(),
        resolved,
    })
}

/// Opens `path` to read it. A link at the end of the path is not followed,
/// and a pipe or a device does not make the app wait.
async fn open_no_follow(path: &Path) -> std::io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY);
    // Windows then opens a link itself, which is not a regular file.
    #[cfg(windows)]
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    options.open(path).await
}

/// Tells if the open failed because the path ends in a link.
fn is_link_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

/// The path of the open file, as the system finds it from `handle`. Links
/// are resolved in it.
fn path_of(handle: &tokio::fs::File) -> std::io::Result<PathBuf> {
    #[cfg(linux_desktop)]
    {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", handle.as_raw_fd()))
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::{fd::AsRawFd, unix::ffi::OsStringExt};
        let mut path = vec![0_u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes PATH_MAX bytes at most, with the end NUL.
        if unsafe { libc::fcntl(handle.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        path.truncate(
            path.iter()
                .position(|&byte| byte == 0)
                .unwrap_or(path.len()),
        );
        Ok(PathBuf::from(std::ffi::OsString::from_vec(path)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
        };
        let mut path = vec![0_u16; 512];
        loop {
            // SAFETY: the call writes `path.len()` characters at most.
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    handle.as_raw_handle(),
                    path.as_mut_ptr(),
                    path.len() as u32,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            } as usize;
            if length == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // A length that does not fit is the length that the path needs.
            if length < path.len() {
                path.truncate(length);
                return Ok(PathBuf::from(std::ffi::OsString::from_wide(&path)));
            }
            path.resize(length, 0);
        }
    }
    #[cfg(not(any(linux_desktop, target_os = "macos", windows)))]
    {
        let _ = handle;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Refuses the places that are closed to agents: the folders of Flectar
/// Mail, the folders of the system for processes and devices, hidden files
/// and folders, and folders where apps keep their settings. The check of the
/// names reads only the text of `place`.
async fn closed_place(core: &Core, path: &str, place: &Path) -> Result<(), Failure> {
    if core.keeps_file(place).await {
        return Err(Failure::Refused(APP_DATA.to_owned()));
    }
    if ["/proc", "/sys", "/dev"]
        .iter()
        .any(|folder| place.starts_with(folder))
    {
        return Err(Failure::Refused(format!(
            "Agents can't attach {path}. The files in /proc, /sys and /dev are closed to them."
        )));
    }
    if has_settings_name(place) {
        return Err(hidden(path));
    }
    Ok(())
}

/// Refuses a place, with its links resolved, that the Flatpak doesn't share.
/// A file there exists only in the sandbox, or is a file of the app under
/// another path, so the user can't see it.
async fn shared_place(path: &str, place: &Path) -> Result<(), Failure> {
    let place = place.to_owned();
    let shared = flectar_mail_core::tasks::spawn_blocking(move || sandbox::shares(&place))
        .await
        .unwrap_or(false);
    if shared {
        Ok(())
    } else {
        Err(Failure::Failed(no_file(path, flatpak_id().as_deref())))
    }
}

fn hidden(path: &str) -> Failure {
    Failure::Refused(format!(
        "Agents can't attach {path}. Hidden files and folders, and folders where apps keep their \
         settings, are closed to them."
    ))
}

/// The error for a path where the app finds no file. The Flatpak, with the
/// app id `flatpak_id`, sees only the folders that the user shares with it.
fn no_file(path: &str, flatpak_id: Option<&str>) -> String {
    let Some(app_id) = flatpak_id else {
        return format!("There's no file at {path}.");
    };
    let folder = Path::new(path).parent().unwrap_or(Path::new(path));
    format!(
        "There's no file at {path} that Flectar Mail can see. It runs in a Flatpak, and sees \
         only the folders that the user shares with it. If the file is there, the user can \
         share its folder in Flatseal, or with the command {}, and then restart Flectar Mail.",
        sandbox::share_command(app_id, folder, true)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The limit applies to the bytes that the copy reads, also when the file
    /// grew after the size check.
    #[tokio::test]
    async fn a_file_that_grew_after_the_size_check_does_not_fit() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("plan.txt");
        std::fs::write(&path, "0123456789").unwrap();
        let open = || async {
            File {
                handle: tokio::fs::File::open(&path).await.unwrap(),
                path: path.to_string_lossy().into_owned(),
                resolved: path.clone(),
                name: "plan.txt".to_owned(),
                // The size at the check.
                size: 1,
            }
        };
        let Err(Failure::Failed(error)) = open().await.copy_to(&folder.path().join("0"), 5).await
        else {
            panic!("a file larger than the free space was copied");
        };
        assert!(error.contains("plan.txt doesn't fit"), "{error}");
        let size = open().await.copy_to(&folder.path().join("1"), 10).await;
        assert!(matches!(size, Ok(10)));
    }

    /// When the bridge can stop its wait before the answer, the draft does
    /// not save. Thus an agent that tries again makes no second draft.
    #[test]
    fn a_draft_with_files_read_too_slowly_does_not_save() {
        let attached = |names: &[&str]| Attached {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            _copies: None,
        };
        let last = ANSWER_TIMEOUT - TIME_TO_SAVE;
        assert!(attached(&["plan.pdf"]).in_time(last).is_ok());
        let late = last + Duration::from_millis(1);
        assert!(matches!(
            attached(&["plan.pdf"]).in_time(late),
            Err(Failure::Failed(error)) if error.contains("took too long")
        ));
        // A call that attaches no file reads none.
        assert!(attached(&[]).in_time(ANSWER_TIMEOUT).is_ok());
    }

    /// Only the folders of copies of an earlier run go. A copy that a draft
    /// keeps stays, and so does a folder that a call of this run uses.
    #[test]
    fn the_copies_that_a_stopped_app_left_go_at_the_next_start() {
        let folder = tempfile::tempdir().unwrap();
        // Earlier runs that had the process id of this run: one with an other
        // start time, and one with a name of the process id only. A marker of
        // the process id only keeps the second folder, thus this test fails.
        let pid = std::process::id();
        let left = [
            folder.path().join(format!("{COPIES_PREFIX}{pid}.0-x1")),
            folder.path().join(format!("{COPIES_PREFIX}{pid}-x1")),
        ];
        for left in &left {
            std::fs::create_dir(left).unwrap();
            std::fs::write(left.join("0"), "plan").unwrap();
        }
        let in_use = folder.path().join(format!("{}x3", copies_of_this_run()));
        std::fs::create_dir(&in_use).unwrap();
        std::fs::write(in_use.join("0"), "plan").unwrap();
        let opened = folder.path().join("opened-x2");
        std::fs::create_dir(&opened).unwrap();
        let file = folder.path().join(format!("{COPIES_PREFIX}file"));
        std::fs::write(&file, "plan").unwrap();
        remove_left_copies(folder.path());
        for left in &left {
            assert!(!left.exists(), "{}", left.display());
        }
        assert!(in_use.join("0").exists());
        assert!(opened.exists());
        assert!(file.exists());
    }

    #[test]
    fn the_flatpak_says_how_to_share_a_folder() {
        assert_eq!(
            no_file("/home/alex/Reports/plan.pdf", None),
            "There's no file at /home/alex/Reports/plan.pdf."
        );
        let error = no_file("/home/alex/Reports/plan.pdf", Some("com.flectar.mail"));
        assert!(error.contains("Flatpak"), "{error}");
        assert!(error.contains("Flatseal"), "{error}");
        // Attaching only reads, so the folder is shared read-only.
        assert!(
            error.contains(
                "flatpak override --user --filesystem=/home/alex/Reports:ro com.flectar.mail"
            ),
            "{error}"
        );
        // The folder is one word of the command.
        let error = no_file("/home/alex/Q3 report's/plan.pdf", Some("com.flectar.mail"));
        if !cfg!(windows) {
            assert!(
                error.contains(r"--filesystem='/home/alex/Q3 report'\''s':ro com.flectar.mail"),
                "{error}"
            );
        }
    }

    /// Settings saved before the switch existed do not let agents attach
    /// files.
    #[test]
    fn saved_settings_without_the_switch_keep_it_off() {
        let saved: AgentAccess = serde_json::from_value(json!({
            "enabled": true,
            "canWriteDrafts": true,
            "canSend": true,
        }))
        .unwrap();
        assert!(saved.can_write_drafts);
        assert!(!saved.can_attach_files);
        assert!(!AgentAccess::default().can_attach_files);
        let turned_on = AgentAccess {
            can_attach_files: true,
            ..saved
        };
        let stored = serde_json::to_value(&turned_on).unwrap();
        assert_eq!(stored["canAttachFiles"], true);
    }
}
