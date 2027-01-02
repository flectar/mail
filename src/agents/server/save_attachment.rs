//! Attachments of received messages that agents save on the user's computer.
//! The same rules as for `read_message` decide which messages an agent can
//! use here.

use super::{
    Answer, Arguments, Changes, Failure, Scope, is_downloaded, listed_attachments,
    readable_message, turned_off,
};
use crate::agents::{flatpak_id, protocol::ANSWER_TIMEOUT, sandbox, tools::MAX_PATH_CHARS};
use crate::documents::without_shell_type;
use flectar_mail_core::{
    Core,
    agents::is_end_to_end_encrypted,
    files::validate_name,
    mime::without_bidi_controls,
    models::{AgentAccess, MessageDetail},
    new_file::{Entry, Folder},
};
use serde_json::json;
use std::{
    ffi::{OsStr, OsString},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

/// The time that the app keeps free to write the file and to answer. A draft
/// with new files gets the same time to save.
pub(super) const TIME_TO_SAVE: Duration = Duration::from_secs(10);

pub(super) async fn save_attachment(
    core: &Core,
    access: &AgentAccess,
    scope: &Scope,
    arguments: Arguments<'_>,
) -> Result<Answer, Failure> {
    // This writes on the user's computer, so it has a switch of its own.
    if !access.can_save_attachments {
        return Err(Failure::Refused(turned_off("Saving attachments")));
    }
    let started = Instant::now();
    let message_id = arguments.required_message("message_id")?;
    let attachment_id = arguments.required_integer("attachment_id")?;
    let path = arguments
        .string("path")?
        .ok_or_else(|| Failure::Failed("path is missing.".into()))?;
    let message_id = message_id.to_read(core, scope).await?;
    let (message, folder_ids) = readable_message(core, scope, message_id).await?;
    check_attachment(&message, attachment_id)?;
    let destination = new_file(core, path).await?;
    let _held = core.hold_attachment(attachment_id);
    let cached = core.get_attachment(attachment_id).await.map_err(|error| {
        Failure::Failed(format!("Flectar Mail can't get the attachment: {error}"))
    })?;
    // The bridge soon stops its wait for the answer, or already did. Then the
    // agent does not know of a file that appears. The next call is fast,
    // because the cache has the download.
    if started.elapsed() + TIME_TO_SAVE > ANSWER_TIMEOUT {
        return Err(Failure::Failed(
            "The download took too long, so nothing was saved. Try again.".to_owned(),
        ));
    }
    let mut source = tokio::fs::File::open(&cached)
        .await
        .map_err(|error| {
            Failure::Failed(format!("Flectar Mail can't get the attachment: {error}"))
        })?
        .into_std()
        .await;
    let Destination {
        folder,
        name,
        typed_folder,
        path,
        changes,
    } = destination;
    let saved = tokio::task::spawn_blocking(move || folder.save_new(&name, &mut source))
        .await
        .map_err(|error| {
            Failure::Failed(format!("Flectar Mail can't save the attachment: {error}"))
        })?;
    let size = match saved {
        Ok(size) => size,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err(already_there(&path));
        }
        Err(error) => {
            return Err(Failure::Failed(format!(
                "Flectar Mail can't save the attachment at {path}: {error}{}",
                sandbox_hint(error.kind(), &typed_folder)
            )));
        }
    };
    Ok(Answer {
        text: format!("Saved the attachment at {path} ({size} bytes).{changes}"),
        structured: json!({ "path": path, "size": size }),
        account_id: Some(message.account_id),
        folder_id: folder_ids.first().copied(),
        items: 1,
        changes: Changes::NONE,
    })
}

fn already_there(path: &str) -> Failure {
    Failure::Failed(format!(
        "There's already a file at {path}. Flectar Mail doesn't replace it."
    ))
}

/// `path`, when it is the absolute path of a place on this computer. On
/// Windows, only a drive path: see `is_drive_path`.
pub(super) fn path_on_this_computer(path: &str) -> Result<&Path, Failure> {
    let given = Path::new(path);
    if !given.is_absolute() || (cfg!(windows) && !is_drive_path(path)) {
        let example = if cfg!(windows) {
            " Give a path that starts with a drive, such as C:\\."
        } else {
            ""
        };
        return Err(Failure::Failed(format!(
            "{path} isn't the absolute path of a file on this computer.{example}"
        )));
    }
    Ok(given)
}

/// Tells if `path` is a drive path of Windows, such as C:\Users\alex\plan.pdf.
/// The check reads only the text, thus nothing touches the disk before it.
/// Windows opens a path that starts with two slashes on a server, where it
/// can sign in as the user, or opens a device. C:plan.pdf is in the current
/// folder of drive C, a colon after the drive names a stream of a file, and
/// names such as NUL or COM1 are devices in each folder.
fn is_drive_path(path: &str) -> bool {
    let [letter, b':', separator, rest @ ..] = path.as_bytes() else {
        return false;
    };
    letter.is_ascii_alphabetic()
        && matches!(separator, b'\\' | b'/')
        && !rest.contains(&b':')
        && !path[3..].split(['\\', '/']).any(is_device_name)
}

/// Tells if Windows opens a device for a file or folder named `name`, in any
/// folder and with any extension.
fn is_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return true;
    }
    ["COM", "LPT"].iter().any(|port| {
        stem.strip_prefix(port).is_some_and(|number| {
            matches!(number, "¹" | "²" | "³")
                || (number.len() == 1 && number.as_bytes()[0].is_ascii_digit())
        })
    })
}

/// Tells if an agent that can read `message` can save this attachment of it.
fn check_attachment(message: &MessageDetail, attachment_id: i64) -> Result<(), Failure> {
    if is_end_to_end_encrypted(message) {
        return Err(Failure::Refused(
            "This message is end-to-end encrypted, so its attachments are withheld. The user can \
             open it in Flectar Mail."
                .to_owned(),
        ));
    }
    // #604 left the files of drafts out of scope.
    if message.is_draft {
        return Err(Failure::Failed(
            "This message is a draft. Agents can save only the attachments of other messages."
                .to_owned(),
        ));
    }
    // Only the text tells if some messages are encrypted.
    if !is_downloaded(message) {
        return Err(Failure::Failed(
            "The message is still downloading. Try again in a moment.".to_owned(),
        ));
    }
    if !listed_attachments(message).any(|attachment| attachment.id == attachment_id) {
        return Err(Failure::Failed(format!(
            "The message has no attachment with id {attachment_id}. Use read_message to find it."
        )));
    }
    Ok(())
}

/// Where a new file goes: its folder, open, and its name.
struct Destination {
    folder: Folder,
    name: OsString,
    /// The folder as the agent typed it.
    typed_folder: PathBuf,
    /// The path of the new file, as the agent typed it, with `name`.
    path: String,
    /// What changed in the name that the agent gave, as sentences for the
    /// answer: see `saved_name`.
    changes: String,
}

/// The file to make at `path`, checked. Nothing is there, and its folder
/// exists. The checks examine the open folder, and the save writes in it. Thus
/// a folder that changes to a link after the checks gets no file.
async fn new_file(core: &Core, path: &str) -> Result<Destination, Failure> {
    if path.chars().count() > MAX_PATH_CHARS {
        return Err(Failure::Failed(format!(
            "path can hold {MAX_PATH_CHARS} characters at most."
        )));
    }
    let given = path_on_this_computer(path)?;
    let unusable =
        |error: std::io::Error| Failure::Failed(format!("Flectar Mail can't use {path}: {error}"));
    let names_folder = || {
        Failure::Failed(format!(
            "{path} is a folder. Add the name of the new file to it."
        ))
    };
    let (Some(folder), Some(typed_name), false) = (
        given.parent(),
        given.file_name(),
        path.ends_with(std::path::is_separator),
    ) else {
        return Err(names_folder());
    };
    let pathext = cfg!(windows).then(|| std::env::var("PATHEXT").unwrap_or_default());
    let (name, changes) = saved_name(typed_name, pathext.as_deref())?;
    let path = if name != typed_name {
        folder.join(&name).to_string_lossy().into_owned()
    } else {
        path.to_owned()
    };
    let path = path.as_str();
    let no_folder = |kind: ErrorKind| {
        Failure::Failed(format!(
            "There's no folder at {}.{}",
            folder.display(),
            sandbox_hint(kind, folder)
        ))
    };
    let resolved = match tokio::fs::canonicalize(folder).await {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(no_folder(error.kind())),
        Err(error) => return Err(unusable(error)),
    };
    let opened = {
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            let folder = Folder::open(&resolved)?;
            let entry = folder.entry(&name)?;
            let shared = sandbox::shares(folder.path());
            Ok::<_, std::io::Error>((
                folder,
                entry,
                shared,
                program_folders(|name: &str| std::env::var_os(name)),
            ))
        })
        .await
        .map_err(|error| Failure::Failed(format!("Flectar Mail can't use {path}: {error}")))?
    };
    let (opened, entry, shared, programs) = match opened {
        Ok(opened) => opened,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Err(no_folder(error.kind()));
        }
        Err(error) => {
            return Err(Failure::Failed(format!(
                "Flectar Mail can't use {path}: {error}{}",
                sandbox_hint(error.kind(), folder)
            )));
        }
    };
    if core.keeps_file(opened.path()).await {
        return Err(Failure::Refused(
            "Agents can't save files in the folders Flectar Mail keeps its own data in.".to_owned(),
        ));
    }
    // A file there would exist only in the sandbox, or in a folder of the
    // app, so the user would never see it.
    if !shared {
        return Err(Failure::Failed(format!(
            "Nothing was saved at {path}.{}",
            sandbox_hint(ErrorKind::PermissionDenied, folder)
        )));
    }
    // The sender controls the file. Programs read their settings, and the
    // system finds what it starts, in these places. The path as typed and the
    // path of the open folder must both pass.
    if holds_settings(&opened.path().join(&name)) || holds_settings(given) {
        return Err(Failure::Refused(format!(
            "Agents can't save files at {path}. Hidden files and folders, and folders where apps \
             keep their settings, are closed to them."
        )));
    }
    if runs_programs(&programs, folder, opened.path()) {
        return Err(Failure::Refused(format!(
            "Agents can't save files at {path}. The system runs programs from folders on PATH and \
             from autostart folders, so these are closed to them."
        )));
    }
    // A link is not followed. A link to a missing file is also in the way.
    match entry {
        Entry::Nothing => Ok(Destination {
            folder: opened,
            name,
            typed_folder: folder.to_owned(),
            path: path.to_owned(),
            changes,
        }),
        Entry::Folder => Err(names_folder()),
        Entry::Other => Err(already_there(path)),
    }
}

/// The folders where the system finds programs to run: each folder on `PATH`,
/// and the folders of the programs that start when the user signs in. `var`
/// reads an environment variable. Each folder is there as given, and with its
/// links resolved.
fn program_folders(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut folders = var("PATH")
        .map(|list| std::env::split_paths(&list).collect::<Vec<_>>())
        .unwrap_or_default();
    #[cfg(linux_desktop)]
    {
        let config_home = var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".config")));
        folders.extend(config_home.map(|folder| folder.join("autostart")));
        let config_dirs = var("XDG_CONFIG_DIRS")
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| "/etc/xdg".into());
        folders.extend(std::env::split_paths(&config_dirs).map(|folder| folder.join("autostart")));
        folders.push("/etc/xdg/autostart".into());
    }
    #[cfg(target_os = "macos")]
    {
        folders.extend(var("HOME").map(|home| PathBuf::from(home).join("Library/LaunchAgents")));
        folders.push("/Library/LaunchAgents".into());
    }
    #[cfg(windows)]
    {
        const STARTUP: &str = r"Microsoft\Windows\Start Menu\Programs\Startup";
        for base in ["APPDATA", "ProgramData"] {
            folders.extend(var(base).map(|folder| PathBuf::from(folder).join(STARTUP)));
        }
    }
    folders.retain(|folder| folder.is_absolute());
    let resolved = folders
        .iter()
        .filter_map(|folder| std::fs::canonicalize(folder).ok())
        .collect::<Vec<_>>();
    folders.extend(resolved);
    folders
}

/// Tells if the folder of a new file, as typed or as opened, is one of
/// `programs`.
fn runs_programs(programs: &[PathBuf], typed: &Path, opened: &Path) -> bool {
    let (typed, opened) = (folder_key(typed), folder_key(opened));
    programs
        .iter()
        .map(|folder| folder_key(folder))
        .any(|key| key == typed || key == opened)
}

/// A form of `folder` to compare. The folders of Windows and macOS do not
/// tell capitals from small letters.
fn folder_key(folder: &Path) -> String {
    let folder = folder.components().collect::<PathBuf>();
    let key = folder.to_string_lossy();
    if cfg!(windows) {
        let key = key.replace('/', "\\");
        let key = match (key.strip_prefix(r"\\?\UNC\"), key.strip_prefix(r"\\?\")) {
            (Some(share), _) => format!(r"\\{share}"),
            (None, Some(path)) => path.to_owned(),
            (None, None) => key,
        };
        key.trim_end_matches('\\').to_lowercase()
    } else if cfg!(target_os = "macos") {
        key.to_lowercase()
    } else {
        key.into_owned()
    }
}

/// What the error of the Flatpak adds when the sandbox can be the cause: how
/// the user shares `folder` with the app.
fn sandbox_hint(kind: ErrorKind, folder: &Path) -> String {
    share_hint(flatpak_id().as_deref(), kind, folder)
}

/// The hint for the Flatpak with the app id `flatpak_id`. Outside the
/// Flatpak, there is no hint.
fn share_hint(flatpak_id: Option<&str>, kind: ErrorKind, folder: &Path) -> String {
    let Some(app_id) = flatpak_id else {
        return String::new();
    };
    if !matches!(
        kind,
        ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
    ) {
        return String::new();
    }
    format!(
        " Flectar Mail runs in a Flatpak sandbox, and can save files only in the folders that the \
         user shares with it. To share this folder, the user can run {} and restart Flectar Mail, \
         or use Flatseal.",
        sandbox::share_command(app_id, folder, false)
    )
}

/// The name of the new file for the name that the agent typed, and what
/// changed in it, as sentences for the answer. The characters that change the
/// direction of text go, so that a name such as
/// `invoice\u{202E}fdp.exe` doesn't read as a PDF. On Windows, a shell file,
/// such as a `.lnk` or a `.library-ms`, gets `.download` added: see
/// `without_shell_type`. So does a program, unlike in the files that the user
/// saves: see `runs_by_name`. `windows` holds `PATHEXT` on Windows. A name
/// that no file can have is refused, as the agent can give another.
fn saved_name(typed: &OsStr, windows: Option<&str>) -> Result<(OsString, String), Failure> {
    let typed = typed.to_string_lossy();
    let name = without_bidi_controls(&typed);
    if validate_name(&name).is_err() {
        return Err(Failure::Failed(format!(
            "{typed:?} can't be the name of a file. Give a name of 1 to 255 bytes without control \
             characters or slashes."
        )));
    }
    let mut changes = String::new();
    if name != typed {
        changes.push_str(
            " Flectar Mail took out the characters that change the direction of text, so that the \
             name shows what the file is.",
        );
    }
    let mut saved = name.to_string();
    if let Some(pathext) = windows {
        saved = without_shell_type(&name);
        if saved != name {
            changes.push_str(
                " Flectar Mail added .download to the name, because Windows reads files of this \
                 type when it shows their folder.",
            );
        } else if runs_by_name(&name, pathext) {
            saved = format!("{}.download", name.trim_end_matches(['.', ' ']));
            changes.push_str(
                " Flectar Mail added .download to the name, because Windows runs files of this \
                 type as programs.",
            );
        }
    }
    Ok((saved.into(), changes))
}

/// Tells if Windows runs a file named `name` as a program. cmd.exe runs a
/// file of a type in `pathext` from the folder where the user types its name,
/// before the folders on PATH. On other systems, the files of an agent have
/// no execute bit. The types of the default PATHEXT count too, so a short
/// PATHEXT doesn't let a program through.
fn runs_by_name(name: &str, pathext: &str) -> bool {
    const DEFAULT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC";
    // Windows drops the dots and spaces at the end of a name.
    let Some((_, extension)) = name.trim_end_matches(['.', ' ']).rsplit_once('.') else {
        return false;
    };
    DEFAULT
        .split(';')
        .chain(pathext.split(';'))
        .filter_map(|known| known.trim().strip_prefix('.'))
        .any(|known| !known.is_empty() && known.eq_ignore_ascii_case(extension))
}

/// Tells if `file`, in a resolved folder, is hidden or in a folder where apps
/// keep their settings.
fn holds_settings(file: &Path) -> bool {
    in_hidden_folder(file) || has_settings_name(file)
}

/// Tells if a folder of `file` has the hidden attribute of Windows. The check
/// reads each folder by its path again. Thus a folder that changes to a
/// junction after the caller resolved `file` can pass it.
pub(super) fn in_hidden_folder(file: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
        // Windows also marks the root of a drive as hidden.
        let mut folders = file
            .ancestors()
            .skip(1)
            .filter(|folder| folder.file_name().is_some());
        folders.any(|folder| {
            folder.metadata().map_or(true, |folder| {
                folder.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
            })
        })
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        false
    }
}

/// Tells if a name in `path` is hidden, or is a folder where apps keep their
/// settings. The check reads only the text of `path`.
pub(super) fn has_settings_name(path: &Path) -> bool {
    let mut names = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy()),
            _ => None,
        })
        .peekable();
    while let Some(name) = names.next() {
        // The user can make these folders of Windows visible.
        if name.starts_with('.')
            || (cfg!(windows)
                && (name.eq_ignore_ascii_case("AppData")
                    || name.eq_ignore_ascii_case("ProgramData")))
        {
            return true;
        }
        // The folders of OneDrive, iCloud Drive and other file services are
        // in Library too.
        if cfg!(target_os = "macos")
            && name.eq_ignore_ascii_case("Library")
            && !names.peek().is_some_and(|next| {
                next.eq_ignore_ascii_case("CloudStorage")
                    || next.eq_ignore_ascii_case("Mobile Documents")
            })
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::models::AttachmentMeta;

    /// The rules of Windows read only the text, thus they work on each
    /// system.
    #[test]
    fn windows_takes_only_drive_paths() {
        for path in [
            r"C:\Users\alex\plan.pdf",
            r"d:\Reports\Q3 plan.pdf",
            "C:/Users/alex/plan.pdf",
            r"C:\Users\alex\..\sam\notes.txt",
            r"C:\Users\alex\console.txt",
            r"C:\Users\alex\COM10.txt",
            r"C:\Users\alex\nul-report.txt",
        ] {
            assert!(is_drive_path(path), "{path}");
        }
        for path in [
            // Servers and devices.
            r"\\server.example\share\plan.pdf",
            "//server.example/share/plan.pdf",
            r"\/server.example\share\plan.pdf",
            r"\\?\C:\Users\alex\plan.pdf",
            r"\\?\UNC\server.example\share\plan.pdf",
            r"\\.\C:\Users\alex\plan.pdf",
            r"\\.\pipe\agent",
            r"\??\C:\Users\alex\plan.pdf",
            // Relative to the current folder of a drive, or of the app.
            "C:plan.pdf",
            r"C:..\plan.pdf",
            r"\Users\alex\plan.pdf",
            "plan.pdf",
            "",
            "C:",
            r"1:\plan.pdf",
            // A stream of a file.
            r"C:\Users\alex\plan.pdf:hidden",
            r"C:\Users\alex\plan.pdf::$DATA",
            // Devices in each folder.
            r"C:\Users\alex\NUL",
            r"C:\Users\alex\nul.txt",
            r"C:\Users\alex\CON .txt",
            r"C:\Users\alex\com1",
            r"C:\Users\alex\LPT9.pdf",
            r"C:\Users\alex\COM¹.txt",
            r"C:\Users\alex\CONIN$",
            r"C:\AUX\plan.pdf",
        ] {
            assert!(!is_drive_path(path), "{path}");
        }
    }

    /// An environment with these variables only.
    fn environment(variables: &[(&str, &Path)]) -> impl Fn(&str) -> Option<OsString> {
        let variables = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.as_os_str().to_owned()))
            .collect::<Vec<_>>();
        move |name| {
            variables
                .iter()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn folders_on_path_are_closed_as_typed_and_as_resolved() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let tools = root.join("tools");
        let documents = root.join("documents");
        std::fs::create_dir(&tools).unwrap();
        std::fs::create_dir(&documents).unwrap();
        let list = std::env::join_paths([&tools, &root.join("missing")]).unwrap();
        let programs = program_folders(environment(&[("PATH", Path::new(&list))]));
        assert!(runs_programs(&programs, &tools, &tools));
        // Another spelling of the same folder.
        assert!(runs_programs(
            &programs,
            &tools.join(".").join(""),
            &documents
        ));
        assert!(!runs_programs(&programs, &documents, &documents));
        // A sub-folder runs no programs.
        assert!(!runs_programs(
            &programs,
            &tools.join("bills"),
            &tools.join("bills")
        ));

        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&tools, &link).unwrap();
            // Typed through a link, the open folder is the folder on PATH.
            assert!(runs_programs(&programs, &link, &tools));
            // PATH names the link, and the folder is typed as it is.
            let list = std::env::join_paths([&link]).unwrap();
            let programs = program_folders(environment(&[("PATH", Path::new(&list))]));
            assert!(runs_programs(&programs, &tools, &tools));
            assert!(!runs_programs(&programs, &documents, &documents));
        }
    }

    // Only these hosts add autostart folders in `program_folders`.
    #[cfg(any(linux_desktop, target_os = "macos", windows))]
    #[test]
    fn autostart_folders_are_closed() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let closed: Vec<PathBuf>;
        #[cfg(linux_desktop)]
        {
            let config = root.join("config");
            let programs = program_folders(environment(&[("XDG_CONFIG_HOME", &config)]));
            closed = vec![config.join("autostart"), "/etc/xdg/autostart".into()];
            assert!(!runs_programs(&programs, &config, &config));
            let programs = program_folders(environment(&[("HOME", &root)]));
            assert!(runs_programs(
                &programs,
                &root.join(".config/autostart"),
                &root.join(".config/autostart")
            ));
            let programs = program_folders(environment(&[("XDG_CONFIG_HOME", &config)]));
            for folder in &closed {
                assert!(runs_programs(&programs, folder, folder), "{folder:?}");
            }
        }
        #[cfg(target_os = "macos")]
        {
            let programs = program_folders(environment(&[("HOME", &root)]));
            closed = vec![
                root.join("Library/LaunchAgents"),
                "/Library/LaunchAgents".into(),
            ];
            for folder in &closed {
                assert!(runs_programs(&programs, folder, folder), "{folder:?}");
            }
            assert!(runs_programs(
                &programs,
                &root.join("library/launchagents"),
                &root.join("library/launchagents")
            ));
        }
        #[cfg(windows)]
        {
            let programs = program_folders(environment(&[
                ("APPDATA", &root.join("Roaming")),
                ("ProgramData", &root.join("ProgramData")),
            ]));
            let startup = r"Microsoft\Windows\Start Menu\Programs\Startup";
            closed = vec![
                root.join("Roaming").join(startup),
                root.join("ProgramData").join(startup),
            ];
            for folder in &closed {
                assert!(runs_programs(&programs, folder, folder), "{folder:?}");
            }
        }
        assert!(!closed.is_empty());
        let documents = root.join("documents");
        let programs = program_folders(environment(&[]));
        assert!(!runs_programs(&programs, &documents, &documents));
    }

    #[test]
    fn the_flatpak_says_how_to_share_a_folder() {
        let flatpak = Some("com.flectar.mail");
        let folder = Path::new("/home/alex/Bills");
        let hint = share_hint(flatpak, ErrorKind::PermissionDenied, folder);
        assert!(
            hint.contains("flatpak override --user --filesystem=/home/alex/Bills com.flectar.mail"),
            "{hint}"
        );
        assert!(hint.contains("Flatseal"), "{hint}");
        for kind in [ErrorKind::NotFound, ErrorKind::ReadOnlyFilesystem] {
            assert_eq!(share_hint(flatpak, kind, folder), hint);
        }
        assert!(share_hint(flatpak, ErrorKind::StorageFull, folder).is_empty());
        assert!(share_hint(None, ErrorKind::PermissionDenied, folder).is_empty());

        // A quote, a `$` or a backtick in the folder does not break the
        // command that the user pastes.
        let folder = Path::new("/home/alex/Alex's \"$HOME\" `date` 2026");
        let hint = share_hint(flatpak, ErrorKind::PermissionDenied, folder);
        if !cfg!(windows) {
            assert!(
                hint.contains(
                    r#"--filesystem='/home/alex/Alex'\''s "$HOME" `date` 2026' com.flectar.mail"#
                ),
                "{hint}"
            );
        }
    }

    /// Windows reads a shell file when it shows the folder of the file. A
    /// shell file can make Windows sign in to another computer as the user
    /// (CVE-2025-24054). Thus an agent saves one as an ordinary file there.
    #[test]
    fn shell_files_save_as_ordinary_files_on_windows() {
        let saved =
            |typed: &str, windows: Option<&str>| match saved_name(OsStr::new(typed), windows) {
                Ok(saved) => saved,
                Err(_) => panic!("{typed} was refused"),
            };
        for (typed, renamed) in [
            ("Q4 report.library-ms", "Q4 report.library-ms.download"),
            ("Shortcut.LNK", "Shortcut.LNK.download"),
            ("Invoice.url. .", "Invoice.url.download"),
        ] {
            let (name, changes) = saved(typed, Some(""));
            assert_eq!(name, renamed);
            assert!(changes.contains("when it shows their folder"), "{changes}");
        }
        assert_eq!(
            saved("invoice.pdf", Some("")),
            ("invoice.pdf".into(), String::new())
        );
        assert_eq!(
            saved("Shortcut.lnk", None),
            ("Shortcut.lnk".into(), String::new())
        );
    }

    /// cmd.exe runs a program from the folder where the user types its name.
    /// Thus a program that an agent saves on Windows gets `.download`.
    #[test]
    fn programs_save_as_ordinary_files_on_windows() {
        let saved =
            |typed: &str, windows: Option<&str>| match saved_name(OsStr::new(typed), windows) {
                Ok(saved) => saved,
                Err(_) => panic!("{typed} was refused"),
            };
        for (typed, renamed) in [
            ("setup.exe", "setup.exe.download"),
            ("git.BAT", "git.BAT.download"),
            ("build.cmd. ", "build.cmd.download"),
            ("report.js", "report.js.download"),
        ] {
            let (name, changes) = saved(typed, Some(""));
            assert_eq!(name, renamed);
            assert!(changes.contains("runs files of this type"), "{changes}");
        }
        // The types that the user's PATHEXT adds, and those of the default.
        assert_eq!(
            saved("tool.py", Some(".COM;.EXE;.PY")).0,
            "tool.py.download"
        );
        assert_eq!(saved("setup.exe", Some(".PY")).0, "setup.exe.download");
        assert_eq!(saved("notes.txt", Some(".COM;.EXE")).0, "notes.txt");
        assert_eq!(saved("exe", Some("")).0, "exe");
        assert_eq!(
            saved("setup.exe", None),
            ("setup.exe".into(), String::new())
        );
    }

    /// The rules of the files that the user saves apply: the name reads as
    /// what the file is, and a name that no file can have is refused.
    #[test]
    fn names_read_as_what_the_file_is() {
        let Ok((name, changes)) = saved_name(OsStr::new("invoice\u{202E}fdp.exe"), None) else {
            panic!("the name was refused");
        };
        assert_eq!(name, "invoicefdp.exe");
        assert!(changes.contains("direction of text"), "{changes}");
        // The controls go before the check of the type, so the name that is
        // saved gets .download when it names a shell file.
        let Ok((name, _)) = saved_name(OsStr::new("Shortcut.l\u{200E}nk"), Some("")) else {
            panic!("the name was refused");
        };
        assert_eq!(name, "Shortcut.lnk.download");
        for typed in [
            "bill\u{1b}[2J.pdf",
            "line\nbreak.pdf",
            "back\\slash.pdf",
            "\u{202E}",
        ] {
            assert!(
                matches!(
                    saved_name(OsStr::new(typed), None),
                    Err(Failure::Failed(error)) if error.contains("can't be the name of a file")
                ),
                "{typed:?}"
            );
        }
        let long = "a".repeat(252) + ".pdf";
        assert!(saved_name(OsStr::new(&long), None).is_err());
        assert!(saved_name(OsStr::new(&long[1..]), None).is_ok());
    }

    #[test]
    fn only_listed_attachments_of_downloaded_messages_are_saved() {
        let mut message = super::super::tests::message("Hello.");
        let attachment = |id, filename: Option<&str>, is_inline, in_body| AttachmentMeta {
            id,
            filename: filename.map(Into::into),
            mime_type: Some("application/pdf".into()),
            size: Some(10),
            is_inline,
            in_body,
            holds_files: false,
            inside_message: false,
        };
        // Some apps send a file with a name as an inline part. The body shows
        // only the part that it links to.
        message.attachments = vec![
            attachment(1, Some("invoice.pdf"), false, false),
            attachment(2, None, true, true),
            attachment(4, Some("act.pdf"), true, false),
        ];
        message.body_state = "cached".into();
        assert!(check_attachment(&message, 1).is_ok());
        assert!(check_attachment(&message, 2).is_err());
        assert!(check_attachment(&message, 3).is_err());
        assert!(check_attachment(&message, 4).is_ok());
        let read = super::super::render_message(&message, &[], 100).structured;
        assert_eq!(read["attachments"][0]["id"], 1);
        assert_eq!(read["attachments"][1]["id"], 4);
        assert_eq!(read["attachments"].as_array().unwrap().len(), 2);

        // Before the text is here, the app cannot tell if it is encrypted.
        for state in ["none", "fetching"] {
            message.body_state = state.into();
            assert!(matches!(
                check_attachment(&message, 1),
                Err(Failure::Failed(text)) if text.contains("still downloading")
            ));
        }
        message.body_state = "cached".into();
        message.is_draft = true;
        assert!(check_attachment(&message, 1).is_err());
    }
}
