//! Start Flectar Mail when the user signs in.
//!
//! The operating system's startup list is the source of truth. Users can also
//! remove or disable the entry from their desktop settings, Task Manager or
//! Login Items, so the preference is read back from there instead of being
//! mirrored in the settings database, where it could disagree with what
//! actually happens at the next sign-in. Only the Flatpak sandbox, which cannot
//! read the host's autostart directory, keeps its own record of the request.
//!
//! macOS checks the whole app each time it is asked, which takes it a second
//! or two and slows the first start of a new version down. So the app keeps
//! the last answer there ([`last_answer`]). It only fills the switch until
//! macOS has answered, and spares a start the question.
//!
//! Entries launch the application with [`BACKGROUND_ARGUMENT`]. The window
//! stays hidden when the user chose to start in the background and can
//! bring the window back by opening the app again.
//!
//! In the Flatpak the same Background portal also decides whether the app may
//! keep running with its window closed, which is how it closes to the
//! background there: it has no tray icon.

use std::{
    io,
    path::{Path, PathBuf},
};

/// Marks a launch from the sign-in entry.
pub(crate) const BACKGROUND_ARGUMENT: &str = "--background";
/// Marks the start after an upgrade that ended the app in the tray. It goes
/// back there, whatever a sign-in launch does (platform/windows/installer.iss).
pub(crate) const TRAY_ARGUMENT: &str = "--in-tray";

/// The only argument of the agent macOS runs at sign-in. That process opens
/// the app with [`BACKGROUND_ARGUMENT`] and ends.
#[cfg(any(target_os = "macos", test))]
const SIGN_IN_ARGUMENT: &str = "--sign-in";

/// Run as macOS's sign-in agent when launched as one, and return its exit
/// code.
///
/// macOS ends the agent's process when the agent is unregistered, so the app
/// can't be that process: turning "Start automatically" off would close it.
///
/// Up to beta 2 it was. macOS keeps such an entry's arguments after an update
/// and starts the app itself, which then opens the app anew in the same way,
/// so that the entry can move to the agent's present name.
#[cfg(target_os = "macos")]
pub(crate) fn run_agent_if_requested() -> Option<i32> {
    let mut arguments = std::env::args_os().skip(1);
    let argument = arguments.next()?;
    let former = argument == BACKGROUND_ARGUMENT && imp::started_as_former_agent();
    if !(former || argument == SIGN_IN_ARGUMENT) || arguments.next().is_some() {
        return None;
    }
    match agent::open_app() {
        Ok(()) => Some(0),
        Err(error) => {
            agent::log(&format!("could not open Flectar Mail at sign-in: {error}"));
            // Started as the app, it can still be the app.
            (!former).then_some(1)
        }
    }
}

/// Whether this installation can register a sign-in entry.
pub(crate) fn supported() -> bool {
    imp::supported()
}

/// The outcome of a successful change.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Applied {
    Done,
    /// Only the user can allow the entry, in the settings page that has been
    /// opened for them: Login Items on macOS, or Startup apps on Windows when
    /// they turned off the Microsoft Store build's startup task.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    NeedsApproval,
}

/// How the app was started without the user opening it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackgroundLaunch {
    /// From the sign-in entry. The settings say whether the window shows.
    SignIn,
    /// After an upgrade that found the app in the tray.
    Upgrade,
}

pub(crate) fn launched_in_background() -> Option<BackgroundLaunch> {
    background_launch(std::env::args_os().skip(1))
}

fn background_launch(
    mut arguments: impl Iterator<Item = std::ffi::OsString>,
) -> Option<BackgroundLaunch> {
    arguments.find_map(|argument| {
        if argument == TRAY_ARGUMENT {
            Some(BackgroundLaunch::Upgrade)
        } else if argument == BACKGROUND_ARGUMENT {
            Some(BackgroundLaunch::SignIn)
        } else {
            None
        }
    })
}

/// A sign-in entry as the operating system currently records it.
#[cfg(not(target_os = "macos"))]
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    /// The executable the entry launches, when it was written by this module.
    executable: Option<PathBuf>,
    /// False when the user disabled the entry without removing it.
    enabled: bool,
}

/// Why the entry is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Occasion {
    /// The app started. Also [`repair`] the entry.
    Start,
    /// Settings opened.
    Settings,
    /// The user changed it.
    Changed,
}

/// Whether the app starts at sign-in. `None` if a start has no need to ask.
/// `cache` is the app's cache folder.
#[cfg(not(target_os = "macos"))]
pub(crate) fn read(occasion: Occasion, _cache: &Path) -> io::Result<Option<bool>> {
    if occasion == Occasion::Start
        && let Err(error) = repair()
    {
        eprintln!("could not update the sign-in entry: {error}");
    }
    Ok(Some(imp::read()?.is_some_and(|entry| entry.enabled)))
}

/// Whether the app starts at sign-in. `None` if a start has no need to ask,
/// as this copy of the app did before and nothing is left under the former
/// name. `cache` is the app's cache folder.
///
/// A start that asks also moves the entry to the agent's present name. And
/// the entry follows the copy that asks last, so a second copy in an ordinary
/// folder can take it over. One in a disk image doesn't ask.
#[cfg(target_os = "macos")]
pub(crate) fn read(occasion: Occasion, cache: &Path) -> io::Result<Option<bool>> {
    // Nothing starts at sign-in once that copy is gone. The installed app
    // asks later.
    if runs_from_a_passing_place()? {
        return Ok((occasion != Occasion::Start).then_some(false));
    }
    imp::read(occasion, &cache.join(last_answer::FILE_NAME))
}

/// What macOS answered when it was last asked, if it was.
#[cfg(target_os = "macos")]
pub(crate) fn last_answer(cache: &Path) -> Option<bool> {
    if runs_from_a_passing_place().unwrap_or(true) {
        return None;
    }
    last_answer::read(&cache.join(last_answer::FILE_NAME)).map(|answer| answer.enabled)
}

pub(crate) fn set_enabled(enabled: bool) -> io::Result<Applied> {
    if enabled {
        imp::write(&launch_executable()?)
    } else {
        imp::remove().map(|()| Applied::Done)
    }
}

/// Re-point an enabled entry whose executable no longer exists, such as an
/// AppImage replaced by a newer file name. An entry that still launches some
/// existing installation is left alone, so running a second copy of the app
/// never silently takes over the user's sign-in entry.
#[cfg(not(target_os = "macos"))]
fn repair() -> io::Result<()> {
    let Some(Entry {
        executable: Some(registered),
        enabled: true,
    }) = imp::read()?
    else {
        return Ok(());
    };
    if registered.exists() {
        return Ok(());
    }
    let current = launch_executable()?;
    if current == registered {
        return Ok(());
    }
    imp::write(&current).map(drop)
}

fn launch_executable() -> io::Result<PathBuf> {
    // An AppImage runs from a temporary mount; the entry must start the image.
    #[cfg(linux_desktop)]
    if let Some(image) = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|image| image.is_absolute())
    {
        return Ok(image);
    }
    let executable = std::env::current_exe()?;
    #[cfg(target_os = "macos")]
    if runs_from_a_passing_place()? {
        return Err(io::Error::other(
            "move Flectar Mail to the Applications folder first",
        ));
    }
    Ok(executable)
}

/// Whether the app runs from where it won't stay: a disk image, or the
/// randomized read-only copy Gatekeeper makes of a quarantined app, which
/// disappears after the app quits.
#[cfg(target_os = "macos")]
fn runs_from_a_passing_place() -> io::Result<bool> {
    use std::os::unix::ffi::OsStringExt;
    let executable = std::env::current_exe()?;
    if executable
        .components()
        .any(|component| component.as_os_str() == "AppTranslocation")
    {
        return Ok(true);
    }
    let path = std::ffi::CString::new(executable.into_os_string().into_vec())?;
    let mut volume = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the path ends in a NUL, and the buffer has the size of the type.
    if unsafe { libc::statfs(path.as_ptr(), volume.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statfs succeeded, so it filled the buffer.
    let flags = unsafe { volume.assume_init() }.f_flags;
    Ok(flags & libc::MNT_RDONLY as u32 != 0)
}

/// Desktop entries are UTF-8 text.
#[cfg(all(linux_desktop, not(feature = "flatpak")))]
fn utf8(path: &std::path::Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the application path is not valid UTF-8",
        )
    })
}

#[cfg(all(linux_desktop, not(feature = "flatpak")))]
use xdg as imp;

/// XDG autostart entries, honored by GNOME, KDE Plasma, Xfce, Cinnamon and
/// other desktops that follow the Desktop Application Autostart
/// Specification.
#[cfg(all(linux_desktop, not(feature = "flatpak")))]
mod xdg {
    use super::{Applied, BACKGROUND_ARGUMENT, Entry, utf8};
    use std::{
        io::{self, Write},
        path::{Path, PathBuf},
    };

    const FILE_NAME: &str = "com.flectar.mail.desktop";
    /// Records the launched executable without parsing the quoted `Exec` line.
    const EXECUTABLE_KEY: &str = "X-Flectar-Executable";

    fn entry_path() -> io::Result<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .map(|home| home.join(".config"))
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "neither XDG_CONFIG_HOME nor HOME is set",
                )
            })?;
        Ok(config.join("autostart").join(FILE_NAME))
    }

    pub(super) fn supported() -> bool {
        true
    }

    pub(super) fn read() -> io::Result<Option<Entry>> {
        read_from(&entry_path()?)
    }

    pub(super) fn write(executable: &Path) -> io::Result<Applied> {
        write_to(&entry_path()?, executable)?;
        Ok(Applied::Done)
    }

    pub(super) fn remove() -> io::Result<()> {
        remove_from(&entry_path()?)
    }

    pub(super) fn read_from(path: &Path) -> io::Result<Option<Entry>> {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut in_main_group = false;
        let mut entry = Entry {
            executable: None,
            enabled: true,
        };
        for line in contents.lines().map(str::trim) {
            if line.starts_with('[') {
                in_main_group = line == "[Desktop Entry]";
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|_| in_main_group) else {
                continue;
            };
            match (key.trim_end(), value.trim_start()) {
                ("Hidden", "true") | ("X-GNOME-Autostart-enabled", "false") => {
                    entry.enabled = false;
                }
                (EXECUTABLE_KEY, value) => {
                    entry.executable = Some(PathBuf::from(unescape_string(value)));
                }
                _ => {}
            }
        }
        Ok(Some(entry))
    }

    pub(super) fn write_to(path: &Path, executable: &Path) -> io::Result<()> {
        let executable = utf8(executable)?;
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("the autostart path has no parent"))?;
        std::fs::create_dir_all(directory)?;
        let contents = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Flectar Mail\n\
             Comment=Start Flectar Mail when you sign in\n\
             Icon=com.flectar.mail\n\
             TryExec={try_exec}\n\
             Exec={exec} {BACKGROUND_ARGUMENT}\n\
             Terminal=false\n\
             X-GNOME-Autostart-enabled=true\n\
             {EXECUTABLE_KEY}={try_exec}\n",
            try_exec = escape_string(executable),
            exec = escape_string(&quote_exec_argument(executable)),
        );
        // Replace atomically so a crash never leaves a truncated entry that
        // the session manager would try to launch.
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(contents.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    pub(super) fn remove_from(path: &Path) -> io::Result<()> {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Quote one `Exec` argument. Reserved characters inside double quotes
    /// are backslash-escaped, and `%` is doubled so it is not read as a field
    /// code. The general string escaping is applied afterwards.
    fn quote_exec_argument(argument: &str) -> String {
        let mut quoted = String::with_capacity(argument.len() + 2);
        quoted.push('"');
        for character in argument.chars() {
            match character {
                '"' | '`' | '$' | '\\' => {
                    quoted.push('\\');
                    quoted.push(character);
                }
                '%' => quoted.push_str("%%"),
                _ => quoted.push(character),
            }
        }
        quoted.push('"');
        quoted
    }

    fn escape_string(value: &str) -> String {
        let mut escaped = String::with_capacity(value.len());
        for character in value.chars() {
            match character {
                '\\' => escaped.push_str("\\\\"),
                '\n' => escaped.push_str("\\n"),
                '\t' => escaped.push_str("\\t"),
                '\r' => escaped.push_str("\\r"),
                _ => escaped.push(character),
            }
        }
        escaped
    }

    fn unescape_string(value: &str) -> String {
        let mut unescaped = String::with_capacity(value.len());
        let mut characters = value.chars();
        while let Some(character) = characters.next() {
            if character != '\\' {
                unescaped.push(character);
                continue;
            }
            match characters.next() {
                Some('n') => unescaped.push('\n'),
                Some('t') => unescaped.push('\t'),
                Some('r') => unescaped.push('\r'),
                Some('s') => unescaped.push(' '),
                Some(other) => unescaped.push(other),
                None => unescaped.push('\\'),
            }
        }
        unescaped
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn entry_round_trips_paths_that_need_quoting() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("autostart").join(FILE_NAME);
            let executable = Path::new("/home/a b/50% \"$HOME\"\\Flectar.AppImage");

            assert_eq!(read_from(&path).unwrap(), None);
            write_to(&path, executable).unwrap();

            let contents = std::fs::read_to_string(&path).unwrap();
            assert!(contents.contains(
                "Exec=\"/home/a b/50%% \\\\\"\\\\$HOME\\\\\"\\\\\\\\Flectar.AppImage\" --background\n"
            ));
            assert_eq!(
                read_from(&path).unwrap(),
                Some(Entry {
                    executable: Some(executable.to_path_buf()),
                    enabled: true,
                })
            );

            remove_from(&path).unwrap();
            assert_eq!(read_from(&path).unwrap(), None);
            remove_from(&path).unwrap();
        }

        #[test]
        fn desktop_settings_can_disable_an_entry_without_removing_it() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join(FILE_NAME);
            for disabled in ["Hidden=true", "X-GNOME-Autostart-enabled=false"] {
                std::fs::write(
                    &path,
                    format!("[Desktop Entry]\nExec=flectar-mail\n{disabled}\n"),
                )
                .unwrap();
                let entry = read_from(&path).unwrap().unwrap();
                assert!(!entry.enabled, "{disabled}");
                assert_eq!(entry.executable, None);
            }

            // Keys outside the main group do not describe the entry.
            std::fs::write(
                &path,
                "[Desktop Entry]\nExec=flectar-mail\n[Desktop Action x]\nHidden=true\n",
            )
            .unwrap();
            assert!(read_from(&path).unwrap().unwrap().enabled);
        }
    }
}

#[cfg(target_os = "windows")]
use windows_startup as imp;

/// Windows keeps a packaged app's registry writes private to its package, so
/// the Microsoft Store build uses the startup task that its manifest
/// declares. The installer and portable builds use the `Run` key.
#[cfg(target_os = "windows")]
mod windows_startup {
    use super::{Applied, Entry, registry, startup_task};
    use std::{io, path::Path};

    pub(super) fn supported() -> bool {
        true
    }

    pub(super) fn read() -> io::Result<Option<Entry>> {
        if packaged() {
            startup_task::read().map(Some)
        } else {
            registry::read()
        }
    }

    pub(super) fn write(executable: &Path) -> io::Result<Applied> {
        if packaged() {
            startup_task::enable()
        } else {
            registry::write(executable)
        }
    }

    pub(super) fn remove() -> io::Result<()> {
        if packaged() {
            startup_task::disable()
        } else {
            registry::remove()
        }
    }

    /// Whether the process has package identity, as the Store build does.
    fn packaged() -> bool {
        use windows_sys::Win32::{
            Foundation::ERROR_INSUFFICIENT_BUFFER,
            Storage::Packaging::Appx::GetCurrentPackageFullName,
        };
        let mut length = 0;
        // SAFETY: a zero length with no buffer only asks for the name's size,
        // which an unpackaged process does not have.
        let status = unsafe { GetCurrentPackageFullName(&mut length, std::ptr::null_mut()) };
        status == ERROR_INSUFFICIENT_BUFFER
    }
}

/// The Microsoft Store package's startup task. Windows lists it under
/// Startup apps in Settings and Task Manager, and launches the packaged
/// executable with the task's `--background` parameter.
#[cfg(target_os = "windows")]
mod startup_task {
    use super::{Applied, Entry};
    use std::io;
    use windows::{
        ApplicationModel::{StartupTask, StartupTaskState},
        core::h,
    };

    fn task() -> io::Result<StartupTask> {
        // The TaskId that the Store package manifest declares.
        Ok(StartupTask::GetAsync(h!("FlectarMailStartup"))?.join()?)
    }

    pub(super) fn read() -> io::Result<Entry> {
        let state = task()?.State()?;
        Ok(Entry {
            // The package always launches its own executable.
            executable: None,
            enabled: matches!(
                state,
                StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy
            ),
        })
    }

    pub(super) fn enable() -> io::Result<Applied> {
        let task = task()?;
        let mut state = task.State()?;
        if state == StartupTaskState::Disabled {
            // Packaged desktop apps enable their task without a prompt.
            state = task.RequestEnableAsync()?.join()?;
        }
        match state {
            StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy => Ok(Applied::Done),
            // Apps cannot override a user who turned the task off; take them
            // to the switch instead.
            StartupTaskState::DisabledByUser => {
                open_startup_settings()?;
                Ok(Applied::NeedsApproval)
            }
            _ => Err(io::Error::other(
                "an administrator has turned off startup apps",
            )),
        }
    }

    pub(super) fn disable() -> io::Result<()> {
        Ok(task()?.Disable()?)
    }

    fn open_startup_settings() -> io::Result<()> {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let page: Vec<u16> = "ms-settings:startupapps\0".encode_utf16().collect();
        // SAFETY: `page` is a live, NUL-terminated UTF-16 string, and every
        // other pointer argument may be null.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                page.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 report success.
        if result as usize > 32 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// The per-user `Run` key, which Task Manager's Startup apps page lists and
/// can disable through the adjacent `StartupApproved` key.
#[cfg(target_os = "windows")]
mod registry {
    use super::{Applied, BACKGROUND_ARGUMENT, Entry};
    use crate::platform::windows_install::command_executable;
    use std::{
        ffi::{OsStr, OsString},
        io,
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::Path,
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR},
        System::Registry::{
            HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW,
            RegGetValueW, RegSetKeyValueW,
        },
    };

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED_KEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const VALUE_NAME: &str = "Flectar Mail";

    pub(super) fn read() -> io::Result<Option<Entry>> {
        let Some(command) = get_value(RUN_KEY, RRF_RT_REG_SZ)? else {
            return Ok(None);
        };
        // Task Manager stores an odd first byte for disabled entries.
        let enabled = get_value(APPROVED_KEY, RRF_RT_REG_BINARY)?
            .is_none_or(|flags| flags.first().is_none_or(|flags| flags & 1 == 0));
        let command = OsString::from_wide(
            &command
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&unit| u16::from_ne_bytes(unit))
                .take_while(|&unit| unit != 0)
                .collect::<Vec<_>>(),
        );
        Ok(Some(Entry {
            executable: command_executable(&command.to_string_lossy()),
            enabled,
        }))
    }

    pub(super) fn write(executable: &Path) -> io::Result<Applied> {
        let command = command_line(executable);
        let data = wide(&command);
        // SAFETY: every pointer refers to a live, NUL-terminated UTF-16
        // buffer, and the byte count covers `data` including its terminator.
        check(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                wide(OsStr::new(RUN_KEY)).as_ptr(),
                wide(OsStr::new(VALUE_NAME)).as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                u32::try_from(data.len() * 2).map_err(io::Error::other)?,
            )
        })?;
        // Re-enabling from the app must also clear a Task Manager override.
        delete_value(APPROVED_KEY)?;
        Ok(Applied::Done)
    }

    pub(super) fn remove() -> io::Result<()> {
        delete_value(RUN_KEY)?;
        delete_value(APPROVED_KEY)
    }

    fn command_line(executable: &Path) -> OsString {
        // Windows paths cannot contain quotes, so quoting is unambiguous.
        let mut command = OsString::from("\"");
        command.push(executable);
        command.push("\" ");
        command.push(BACKGROUND_ARGUMENT);
        command
    }

    fn get_value(subkey: &str, kind: u32) -> io::Result<Option<Vec<u8>>> {
        let subkey = wide(OsStr::new(subkey));
        let name = wide(OsStr::new(VALUE_NAME));
        loop {
            let mut size = 0_u32;
            // SAFETY: a null data pointer asks only for the required size.
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    name.as_ptr(),
                    kind,
                    null_mut(),
                    null_mut(),
                    &mut size,
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            check(status)?;
            let mut data = vec![0_u8; size as usize];
            // SAFETY: `data` is writable for `size` bytes, as passed.
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    name.as_ptr(),
                    kind,
                    null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            match status {
                ERROR_FILE_NOT_FOUND => return Ok(None),
                // The value grew between the two calls; ask again.
                windows_sys::Win32::Foundation::ERROR_MORE_DATA => continue,
                status => check(status)?,
            }
            data.truncate(size as usize);
            return Ok(Some(data));
        }
    }

    fn delete_value(subkey: &str) -> io::Result<()> {
        // SAFETY: both strings are live, NUL-terminated UTF-16 buffers.
        let status = unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                wide(OsStr::new(subkey)).as_ptr(),
                wide(OsStr::new(VALUE_NAME)).as_ptr(),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        check(status)
    }

    fn check(status: WIN32_ERROR) -> io::Result<()> {
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(status as i32))
        }
    }

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn command_line_round_trips_the_executable() {
            let executable = Path::new(r"C:\Users\A B\AppData\Local\Programs\Flectar Mail\flectar-mail.exe");
            let command = command_line(executable);
            assert_eq!(
                command.to_str().unwrap(),
                format!("\"{}\" --background", executable.display())
            );
            assert_eq!(
                command_executable(command.to_str().unwrap()).as_deref(),
                Some(executable)
            );
            assert_eq!(
                command_executable(r"C:\flectar.exe --background").as_deref(),
                Some(Path::new(r"C:\flectar.exe"))
            );
            assert_eq!(command_executable("\"unterminated"), None);
        }
    }
}

/// The sign-in agent's two names. macOS keeps the code requirement of the
/// first build that registered a name, and nothing an app can do renews it.
/// For a build without a Developer ID, such as beta 1, that is the hash of
/// that one build: macOS then refuses to start any other build under the name,
/// while it still reports the agent as enabled (#1903). So the agent has a new
/// name, and an entry under the former one moves there once.
#[cfg(any(target_os = "macos", test))]
mod names {
    use std::io;

    /// The agent's label, and the name of its property list in the bundle's
    /// Contents/Library/LaunchAgents directory. macOS reads that file when the
    /// agent is registered, so a change to it needs a new registration.
    pub(super) const PRESENT: &str = "com.flectar.mail.start";
    /// The name up to beta 2. Its property list stays in the bundle, as macOS
    /// neither reads nor removes an entry without one.
    pub(super) const FORMER: &str = "com.flectar.mail.login";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Status {
        /// Never registered, or unregistered by the app.
        Off,
        Enabled,
        /// Registered, but the user has to allow it or turned it off in System
        /// Settings.
        NotAllowed,
    }

    pub(super) trait Agent {
        fn status(&self) -> Status;
        fn register(&self) -> io::Result<()>;
        fn unregister(&self) -> io::Result<()>;
    }

    /// What the agents said, each asked once.
    #[derive(Debug)]
    pub(super) struct Answer {
        pub(super) former: Status,
        pub(super) present: Status,
        /// Why an enabled entry could not move to the present name.
        pub(super) failed: Option<io::Error>,
    }

    impl Answer {
        pub(super) fn enabled(&self) -> bool {
            [self.former, self.present].contains(&Status::Enabled)
        }
    }

    /// Ask the agents for their status. With `moves`, an enabled entry moves
    /// from the former name to the present one. An entry that is off or not
    /// allowed stays as the user left it.
    pub(super) fn ask(former: &impl Agent, present: &impl Agent, moves: bool) -> Answer {
        let mut answer = Answer {
            former: former.status(),
            present: present.status(),
            failed: None,
        };
        if moves && answer.former == Status::Enabled {
            answer.failed = move_entry(former, present, &mut answer).err();
        }
        answer
    }

    /// Register the agent. What counts is its status afterwards, as macOS can
    /// refuse a registration and still keep an entry, such as one the user
    /// turned off in System Settings.
    pub(super) fn turn_on(agent: &impl Agent) -> io::Result<Status> {
        let registered = agent.register();
        match agent.status() {
            Status::Off => Err(registered
                .err()
                .unwrap_or_else(|| io::Error::other("the sign-in entry is still off"))),
            status => Ok(status),
        }
    }

    /// The former entry goes only once the present one is enabled, so a
    /// failure never leaves the user without a sign-in entry.
    fn move_entry(
        former: &impl Agent,
        present: &impl Agent,
        answer: &mut Answer,
    ) -> io::Result<()> {
        if answer.present == Status::Off {
            answer.present = turn_on(present)?;
        }
        if answer.present == Status::Enabled {
            former.unregister()?;
            answer.former = Status::Off;
        }
        Ok(())
    }

    /// Remove the entry under both names.
    pub(super) fn remove(former: &impl Agent, present: &impl Agent) -> io::Result<()> {
        let removed = |agent: &dyn Agent| match agent.status() {
            Status::Off => Ok(()),
            Status::Enabled | Status::NotAllowed => agent.unregister(),
        };
        // Try both, even if one fails.
        let former = removed(former);
        removed(present).and(former)
    }

    #[cfg(test)]
    pub(super) mod tests {
        use super::{Status::*, *};
        use std::cell::{Cell, RefCell};

        pub(in super::super) struct Fake {
            pub(in super::super) status: Cell<Status>,
            pub(in super::super) asked: Cell<usize>,
            /// The status after registering.
            pub(in super::super) registered: Status,
            /// Whether registering gives an error.
            pub(in super::super) refuses: bool,
            removable: bool,
            pub(in super::super) calls: RefCell<Vec<&'static str>>,
        }

        impl Fake {
            pub(in super::super) fn new(status: Status) -> Self {
                Self {
                    status: Cell::new(status),
                    asked: Cell::default(),
                    registered: Enabled,
                    refuses: false,
                    removable: true,
                    calls: RefCell::default(),
                }
            }
        }

        impl Agent for Fake {
            fn status(&self) -> Status {
                self.asked.set(self.asked.get() + 1);
                self.status.get()
            }
            fn register(&self) -> io::Result<()> {
                self.calls.borrow_mut().push("register");
                self.status.set(self.registered);
                if self.refuses {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            }
            fn unregister(&self) -> io::Result<()> {
                self.calls.borrow_mut().push("unregister");
                if !self.removable {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                self.status.set(Off);
                Ok(())
            }
        }

        /// Ask both and move the entry. The answer is what they say after it.
        fn moved(former: &Fake, present: &Fake) {
            let answer = ask(former, present, true);
            assert!(answer.failed.is_none());
            assert_eq!(
                (answer.former, answer.present),
                (former.status(), present.status())
            );
        }

        #[test]
        fn the_property_lists_start_the_agent_under_its_names() {
            for (name, file, list) in [
                (
                    PRESENT,
                    "com.flectar.mail.start.plist",
                    include_str!("../platform/macos/com.flectar.mail.start.plist"),
                ),
                (
                    FORMER,
                    "com.flectar.mail.login.plist",
                    include_str!("../platform/macos/com.flectar.mail.login.plist"),
                ),
            ] {
                assert_eq!(format!("{name}.plist"), file);
                let list: String = list.split_whitespace().collect();
                let argument = super::super::SIGN_IN_ARGUMENT;
                for entry in [
                    format!("<key>Label</key><string>{name}</string>"),
                    "<key>BundleProgram</key><string>Contents/MacOS/flectar-mail</string>".into(),
                    format!(
                        "<key>ProgramArguments</key><array><string>flectar-mail</string>\
                         <string>{argument}</string></array>"
                    ),
                ] {
                    assert!(list.contains(&entry), "{file} has no {entry}");
                }
            }
        }

        #[test]
        fn an_enabled_entry_moves_to_the_present_name_once() {
            let (former, present) = (Fake::new(Enabled), Fake::new(Off));
            for _ in 0..2 {
                moved(&former, &present);
                assert_eq!((former.status(), present.status()), (Off, Enabled));
            }
            assert_eq!(*former.calls.borrow(), ["unregister"]);
            assert_eq!(*present.calls.borrow(), ["register"]);
        }

        #[test]
        fn an_entry_the_user_turned_off_or_has_to_allow_stays_as_it_is() {
            for status in [Off, NotAllowed] {
                for other in [Off, Enabled, NotAllowed] {
                    let (former, present) = (Fake::new(status), Fake::new(other));
                    moved(&former, &present);
                    assert_eq!((former.status(), present.status()), (status, other));
                    assert!(former.calls.borrow().is_empty());
                    assert!(present.calls.borrow().is_empty());
                }
            }
        }

        #[test]
        fn going_back_to_a_former_version_and_forward_leaves_one_entry() {
            // The former version turned its own entry on beside the present one.
            let (former, present) = (Fake::new(Enabled), Fake::new(Enabled));
            moved(&former, &present);
            assert_eq!((former.status(), present.status()), (Off, Enabled));
            assert!(present.calls.borrow().is_empty());
        }

        #[test]
        fn the_former_entry_stays_until_the_present_one_is_enabled() {
            let former = Fake::new(Enabled);
            let waiting = Fake {
                registered: NotAllowed,
                ..Fake::new(Off)
            };
            // The second start must not register it again.
            for _ in 0..2 {
                moved(&former, &waiting);
                assert_eq!((former.status(), waiting.status()), (Enabled, NotAllowed));
            }
            assert_eq!(*waiting.calls.borrow(), ["register"]);
            assert!(former.calls.borrow().is_empty());
        }

        /// Each answer to a registration, with the status it leaves.
        fn answers() -> [Fake; 4] {
            [
                (true, NotAllowed),
                (true, Enabled),
                (true, Off),
                (false, Off),
            ]
            .map(|(refuses, registered)| Fake {
                registered,
                refuses,
                ..Fake::new(Off)
            })
        }

        #[test]
        fn the_status_decides_whether_it_was_turned_on() {
            let said = answers().map(|agent| turn_on(&agent).map_err(|error| error.kind()));
            assert_eq!(
                said,
                [
                    Ok(NotAllowed),
                    Ok(Enabled),
                    Err(io::ErrorKind::PermissionDenied),
                    Err(io::ErrorKind::Other),
                ]
            );
        }

        #[test]
        fn the_status_decides_whether_the_entry_moves() {
            let said = answers().map(|present| {
                let former = Fake::new(Enabled);
                let answer = ask(&former, &present, true);
                assert!(answer.enabled());
                assert_eq!(
                    (answer.former, answer.present),
                    (former.status(), present.status())
                );
                let failed = answer.failed.map(|error| error.kind());
                (answer.former, answer.present, failed)
            });
            assert_eq!(
                said,
                [
                    (Enabled, NotAllowed, None),
                    (Off, Enabled, None),
                    (Enabled, Off, Some(io::ErrorKind::PermissionDenied)),
                    (Enabled, Off, Some(io::ErrorKind::Other)),
                ]
            );
        }

        #[test]
        fn turning_it_off_removes_both_names_even_if_one_fails() {
            for (first, second) in [(Enabled, Enabled), (NotAllowed, Enabled), (Off, NotAllowed)] {
                let (former, present) = (Fake::new(first), Fake::new(second));
                remove(&former, &present).unwrap();
                assert_eq!((former.status(), present.status()), (Off, Off));
            }
            let stuck = Fake {
                removable: false,
                ..Fake::new(Enabled)
            };
            let present = Fake::new(Enabled);
            assert!(remove(&stuck, &present).is_err());
            assert_eq!(present.status(), Off);
        }
    }
}

/// What macOS last said about the sign-in entry, and which copy of the app
/// asked. It lies in the cache folder, as losing it only means that the next
/// start asks again.
///
/// A new or moved copy has to ask once: that points the entry to it.
#[cfg(any(target_os = "macos", test))]
mod last_answer {
    use super::{
        Occasion,
        names::{self, Agent, Status},
    };
    use serde::{Deserialize, Serialize};
    use std::{
        io,
        path::{Path, PathBuf},
        time::SystemTime,
    };

    pub(super) const FILE_NAME: &str = "sign-in-entry.json";

    /// One copy of the app, by its program's place and file.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub(super) struct Copy {
        program: PathBuf,
        size: u64,
        modified: SystemTime,
        /// Another copy of the same build in the same place differs in this.
        inode: u64,
    }

    impl Copy {
        #[cfg(target_os = "macos")]
        pub(super) fn running() -> io::Result<Self> {
            Self::of(std::env::current_exe()?)
        }

        pub(super) fn of(program: PathBuf) -> io::Result<Self> {
            let file = std::fs::metadata(&program)?;
            Ok(Self {
                size: file.len(),
                modified: file.modified()?,
                #[cfg(unix)]
                inode: std::os::unix::fs::MetadataExt::ino(&file),
                #[cfg(not(unix))]
                inode: 0,
                program,
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub(super) struct LastAnswer {
        copy: Copy,
        pub(super) enabled: bool,
        /// An entry under the former name is still there. The user turned it
        /// off or has to allow it, and can do so at any time. So starts keep
        /// asking, to move it then.
        former: bool,
    }

    pub(super) fn read(file: &Path) -> Option<LastAnswer> {
        serde_json::from_slice(&std::fs::read(file).ok()?).ok()
    }

    fn write(file: &Path, answer: &LastAnswer) -> io::Result<()> {
        let folder = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(folder)?;
        let mut new = tempfile::NamedTempFile::new_in(folder)?;
        serde_json::to_writer(&mut new, answer)?;
        new.persist(file)?;
        Ok(())
    }

    /// Ask the agents if there is a need to, and keep the answer. `None` at a
    /// start of a copy that asked before and found nothing under the former
    /// name. Settings asks for both names all the same, as a former version in
    /// another folder can turn its own entry on again.
    pub(super) fn ask(
        file: &Path,
        copy: Copy,
        occasion: Occasion,
        moves: bool,
        former: &impl Agent,
        present: &impl Agent,
    ) -> io::Result<Option<bool>> {
        let last = read(file).filter(|last| last.copy == copy);
        if occasion == Occasion::Start && last.as_ref().is_some_and(|last| !last.former) {
            return Ok(None);
        }
        let answer = names::ask(former, present, moves);
        if let Some(error) = &answer.failed {
            eprintln!("could not update the sign-in entry: {error}");
        }
        let enabled = answer.enabled();
        let kept = if answer.former == Status::Enabled {
            // It still has to move, so the next start asks again.
            last.map_or(Ok(()), |_| std::fs::remove_file(file))
        } else {
            let answer = LastAnswer {
                copy,
                enabled,
                former: answer.former != Status::Off,
            };
            if last.as_ref() == Some(&answer) {
                Ok(())
            } else {
                write(file, &answer)
            }
        };
        if let Err(error) = kept {
            eprintln!("could not keep the state of the sign-in entry: {error}");
        }
        Ok(Some(enabled))
    }

    #[cfg(test)]
    mod tests {
        use super::{
            super::names::tests::Fake,
            Occasion::{Changed, Settings, Start},
            Status::{Enabled, NotAllowed, Off},
            *,
        };

        /// A Mac with the app in a folder, and the two agents.
        struct Mac {
            folder: tempfile::TempDir,
            program: PathBuf,
            former: Fake,
            present: Fake,
        }

        impl Mac {
            fn new(former: Status, present: Status) -> Self {
                let folder = tempfile::tempdir().unwrap();
                let program = folder.path().join("flectar-mail");
                std::fs::write(&program, "one build").unwrap();
                Self {
                    folder,
                    program,
                    former: Fake::new(former),
                    present: Fake::new(present),
                }
            }

            fn file(&self) -> PathBuf {
                self.folder.path().join("cache").join(FILE_NAME)
            }

            /// The answer, and how often each agent was asked for it.
            fn ask(&self, occasion: Occasion) -> (Option<bool>, usize, usize) {
                let before = (self.former.asked.get(), self.present.asked.get());
                let answer = ask(
                    &self.file(),
                    Copy::of(self.program.clone()).unwrap(),
                    occasion,
                    occasion == Start,
                    &self.former,
                    &self.present,
                )
                .unwrap();
                (
                    answer,
                    self.former.asked.get() - before.0,
                    self.present.asked.get() - before.1,
                )
            }

            fn kept(&self) -> Option<bool> {
                read(&self.file()).map(|answer| answer.enabled)
            }
        }

        #[test]
        fn only_the_first_start_of_a_copy_asks() {
            for (status, enabled) in [(Off, false), (NotAllowed, false), (Enabled, true)] {
                let mac = Mac::new(Off, status);
                assert_eq!(mac.ask(Start), (Some(enabled), 1, 1));
                assert_eq!(mac.kept(), Some(enabled));
                assert_eq!(mac.ask(Start), (None, 0, 0));
                assert_eq!(mac.present.status.get(), status);
                assert!(mac.present.calls.borrow().is_empty());
            }
        }

        #[test]
        fn a_copy_that_was_moved_or_updated_asks_once() {
            let mut mac = Mac::new(Off, Enabled);
            mac.ask(Start);

            let moved = mac.folder.path().join("moved");
            std::fs::rename(&mac.program, &moved).unwrap();
            mac.program = moved;
            assert_eq!(mac.ask(Start), (Some(true), 1, 1));
            assert_eq!(mac.ask(Start), (None, 0, 0));

            std::fs::write(&mac.program, "another build").unwrap();
            assert_eq!(mac.ask(Start), (Some(true), 1, 1));
            assert_eq!(mac.ask(Start), (None, 0, 0));
        }

        #[cfg(unix)]
        #[test]
        fn the_same_build_installed_again_asks_once() {
            let mac = Mac::new(Off, Enabled);
            mac.ask(Start);
            let modified = std::fs::metadata(&mac.program).unwrap().modified().unwrap();
            let again = mac.folder.path().join("again");
            std::fs::copy(&mac.program, &again).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&again)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            std::fs::rename(&again, &mac.program).unwrap();
            assert_eq!(mac.ask(Start), (Some(true), 1, 1));
            assert_eq!(mac.ask(Start), (None, 0, 0));
        }

        #[test]
        fn a_former_entry_moves_at_a_start_and_is_not_asked_for_again() {
            let mac = Mac::new(Enabled, Off);
            // Settings opened first. It changes nothing, so the start still
            // has to ask.
            assert_eq!(mac.ask(Settings), (Some(true), 1, 1));
            assert_eq!(mac.kept(), None);
            assert!(mac.present.calls.borrow().is_empty());

            assert_eq!(mac.ask(Start), (Some(true), 1, 2));
            assert_eq!(
                (mac.former.status.get(), mac.present.status.get()),
                (Off, Enabled)
            );
            assert_eq!(mac.ask(Start), (None, 0, 0));
            assert_eq!(mac.ask(Settings), (Some(true), 1, 1));
        }

        #[test]
        fn a_former_entry_that_is_allowed_later_moves_at_the_next_start() {
            let mac = Mac::new(NotAllowed, Off);
            for _ in 0..2 {
                assert_eq!(mac.ask(Start), (Some(false), 1, 1));
                assert_eq!(mac.kept(), Some(false));
            }
            assert!(mac.former.calls.borrow().is_empty());
            assert!(mac.present.calls.borrow().is_empty());

            mac.former.status.set(Enabled);
            assert_eq!(mac.ask(Start), (Some(true), 1, 2));
            assert_eq!(mac.former.status.get(), Off);
            assert_eq!(mac.ask(Start), (None, 0, 0));
        }

        #[test]
        fn a_former_version_that_turns_its_entry_on_again_is_noticed_in_settings() {
            let mac = Mac::new(Off, Off);
            mac.ask(Start);
            mac.former.status.set(Enabled);
            assert_eq!(mac.ask(Start), (None, 0, 0));
            assert_eq!(mac.ask(Settings), (Some(true), 1, 1));
            assert_eq!(mac.kept(), None);
            assert_eq!(mac.ask(Start), (Some(true), 1, 2));
            assert_eq!(
                (mac.former.status.get(), mac.present.status.get()),
                (Off, Enabled)
            );
            assert_eq!(mac.ask(Start), (None, 0, 0));
        }

        #[test]
        fn a_failure_keeps_no_answer() {
            let mut mac = Mac::new(Enabled, Off);
            mac.present.registered = Off;
            mac.present.refuses = true;
            for _ in 0..2 {
                assert_eq!(mac.ask(Start), (Some(true), 1, 2));
                assert_eq!(mac.kept(), None);
            }
            assert_eq!(mac.former.status.get(), Enabled);
        }

        #[test]
        fn settings_and_the_switch_correct_the_last_answer() {
            let mac = Mac::new(Off, Enabled);
            mac.ask(Start);
            // Turned off in System Settings.
            mac.present.status.set(NotAllowed);
            assert_eq!(mac.kept(), Some(true));
            assert_eq!(mac.ask(Settings), (Some(false), 1, 1));
            assert_eq!(mac.kept(), Some(false));
            // Turned on in the app.
            mac.present.status.set(Enabled);
            assert_eq!(mac.ask(Changed), (Some(true), 1, 1));
            assert_eq!(mac.kept(), Some(true));
        }

        #[test]
        fn a_damaged_file_counts_as_none() {
            let mac = Mac::new(Off, Off);
            mac.ask(Start);
            std::fs::write(mac.file(), "{").unwrap();
            assert_eq!(mac.ask(Start), (Some(false), 1, 1));
            assert_eq!(mac.ask(Start), (None, 0, 0));
        }
    }
}

/// The process macOS runs at sign-in.
#[cfg(target_os = "macos")]
mod agent {
    use super::BACKGROUND_ARGUMENT;
    use block2::RcBlock;
    use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSBundle, NSError, NSString};
    use std::{io, sync::mpsc, time::Duration};

    /// How long macOS may take to say whether the app opened. The agent ends
    /// then, whatever became of the app.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// Nobody sees what the agent prints, so its reason goes to the system's
    /// log.
    pub(super) fn log(message: &str) {
        if let Ok(message) = std::ffi::CString::new(message) {
            // SAFETY: both strings end in a NUL, and the format takes one.
            unsafe { libc::syslog(libc::LOG_ERR, c"%s".as_ptr(), message.as_ptr()) };
        }
    }

    /// Open the app this process belongs to as macOS opens any other. A
    /// running app stays as it is: registering the agent runs it at once,
    /// while the user has Settings open.
    pub(super) fn open_app() -> io::Result<()> {
        let bundle = NSBundle::mainBundle();
        let identifier = bundle
            .bundleIdentifier()
            .ok_or_else(|| io::Error::other("the program is not in an app"))?;
        let own = NSRunningApplication::currentApplication();
        if NSRunningApplication::runningApplicationsWithBundleIdentifier(&identifier)
            .iter()
            .any(|app| app != own)
        {
            return Ok(());
        }
        let configuration = NSWorkspaceOpenConfiguration::configuration();
        configuration.setArguments(&NSArray::from_retained_slice(&[NSString::from_str(
            BACKGROUND_ARGUMENT,
        )]));
        // The app comes to the front by itself if it shows its window.
        configuration.setActivates(false);
        configuration.setAddsToRecentItems(false);
        configuration.setPromptsUserIfNeeded(false);
        // Without this, macOS could take this process for the app and open
        // nothing.
        configuration.setCreatesNewApplicationInstance(true);
        let (sender, opened) = mpsc::channel();
        let finished = RcBlock::new(
            move |_app: *mut NSRunningApplication, error: *mut NSError| {
                // SAFETY: AppKit passes a valid error or null.
                let error = unsafe { error.as_ref() };
                let _ = sender.send(match error {
                    Some(error) => Err(error.localizedDescription().to_string()),
                    None => Ok(()),
                });
            },
        );
        NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
            &bundle.bundleURL(),
            &configuration,
            Some(&finished),
        );
        // The block runs on a queue of AppKit's, not on this thread.
        opened
            .recv_timeout(PATIENCE)
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
            .map_err(io::Error::other)
    }
}

#[cfg(target_os = "macos")]
use login_item as imp;

/// A launch agent inside the application bundle, registered through
/// `SMAppService`. macOS lists it under Login Items attributed to Flectar
/// Mail, may ask the user to approve it, and reports when the user turns it
/// off there. `scripts/package-macos.sh` installs
/// `platform/macos/com.flectar.mail.start.plist` into
/// `Contents/Library/LaunchAgents`, so it can only be registered from a
/// bundle.
#[cfg(target_os = "macos")]
mod login_item {
    use super::{
        Applied, Occasion, last_answer,
        names::{self, Agent, Status},
    };
    use objc2::rc::Retained;
    use objc2_foundation::NSString;
    use objc2_service_management::{SMAppService, SMAppServiceStatus};
    use std::{io, path::Path};

    /// An agent by its label.
    struct Bundled(&'static str);

    const PRESENT: Bundled = Bundled(names::PRESENT);
    const FORMER: Bundled = Bundled(names::FORMER);

    impl Bundled {
        fn file(&self) -> String {
            format!("{}.plist", self.0)
        }

        fn service(&self) -> Retained<SMAppService> {
            // SAFETY: the name refers to a property list in the bundle.
            unsafe { SMAppService::agentServiceWithPlistName(&NSString::from_str(&self.file())) }
        }
    }

    impl Agent for Bundled {
        fn status(&self) -> Status {
            // SAFETY: a status query on a valid service object.
            match unsafe { self.service().status() } {
                SMAppServiceStatus::Enabled => Status::Enabled,
                SMAppServiceStatus::RequiresApproval => Status::NotAllowed,
                _ => Status::Off,
            }
        }

        fn register(&self) -> io::Result<()> {
            // SAFETY: registration of a valid service object; failures are
            // returned as NSError.
            unsafe { self.service().registerAndReturnError() }.map_err(error)
        }

        fn unregister(&self) -> io::Result<()> {
            // SAFETY: unregistration of a valid service object; failures are
            // returned as NSError.
            unsafe { self.service().unregisterAndReturnError() }.map_err(error)
        }
    }

    pub(super) fn supported() -> bool {
        let Ok(executable) = std::env::current_exe() else {
            return false;
        };
        executable
            .parent()
            .filter(|macos| macos.ends_with("Contents/MacOS"))
            .and_then(Path::parent)
            .is_some_and(|contents| {
                contents
                    .join("Library/LaunchAgents")
                    .join(PRESENT.file())
                    .is_file()
            })
    }

    /// Whether launchd started this process as the agent under its former
    /// name. It names the agent in the environment.
    pub(super) fn started_as_former_agent() -> bool {
        std::env::var_os("XPC_SERVICE_NAME").is_some_and(|name| name == FORMER.0)
    }

    pub(super) fn read(occasion: Occasion, file: &Path) -> io::Result<Option<bool>> {
        // macOS ends the process of an agent that is unregistered. This one is
        // the app only if it could not be opened anew.
        let moves = occasion == Occasion::Start && !started_as_former_agent();
        let copy = last_answer::Copy::running()?;
        last_answer::ask(file, copy, occasion, moves, &FORMER, &PRESENT)
    }

    pub(super) fn write(_executable: &Path) -> io::Result<Applied> {
        if names::turn_on(&PRESENT)? == Status::NotAllowed {
            // SAFETY: opens System Settings; no arguments.
            unsafe { SMAppService::openSystemSettingsLoginItems() };
            return Ok(Applied::NeedsApproval);
        }
        Ok(Applied::Done)
    }

    pub(super) fn remove() -> io::Result<()> {
        // The entry belongs to the installed app.
        if super::runs_from_a_passing_place()? {
            return Ok(());
        }
        names::remove(&FORMER, &PRESENT)
    }

    fn error(error: Retained<objc2_foundation::NSError>) -> io::Error {
        io::Error::other(error.localizedDescription().to_string())
    }
}

#[cfg(all(linux_desktop, feature = "flatpak"))]
use portal as imp;

/// Whether the desktop lets the Flatpak keep running with its window closed.
/// Called on the blocking pool; the sign-in entry stays as it is.
#[cfg(all(linux_desktop, feature = "flatpak"))]
pub(crate) fn allow_background() -> io::Result<bool> {
    portal::allow_background()
}

/// Tell the desktop what the Flatpak does while its window is closed. GNOME
/// shows it under the app in Background Apps.
#[cfg(all(linux_desktop, feature = "flatpak"))]
pub(crate) async fn set_background_status(message: String) {
    portal::set_status(message).await;
}

/// The Background portal writes the host's autostart entry on the sandbox's
/// behalf. It offers no way to read that entry back, so the last granted
/// request is recorded in the data directory.
#[cfg(all(linux_desktop, feature = "flatpak"))]
mod portal {
    use super::{Applied, BACKGROUND_ARGUMENT, Entry};
    use ashpd::desktop::{
        ResponseError,
        background::{Background, BackgroundProxy},
    };
    use std::{
        io,
        path::{Path, PathBuf},
        sync::{Mutex, PoisonError},
    };

    const SIGN_IN_REASON: &str = "Start Flectar Mail when you sign in";
    const BACKGROUND_REASON: &str = "Check for new mail while the window is closed";

    /// Every request also rewrites the sign-in entry from the record, so one
    /// must not run between another's reading and writing it.
    static REQUESTS: Mutex<()> = Mutex::new(());

    fn record() -> io::Result<PathBuf> {
        let paths = flectar_mail_core::config::Paths::default_dirs()
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(paths.data_dir.join("launch-at-login"))
    }

    pub(super) fn supported() -> bool {
        true
    }

    pub(super) fn read() -> io::Result<Option<Entry>> {
        Ok(record()?.is_file().then_some(Entry {
            executable: None,
            enabled: true,
        }))
    }

    /// Ask to run in the background, starting at sign-in or not; `None` when
    /// the desktop refuses. Called on the blocking pool, outside any async
    /// task.
    fn request(reason: &str, auto_start: bool) -> io::Result<Option<Background>> {
        let request = Background::request()
            .reason(reason)
            .auto_start(auto_start)
            .command(["flectar-mail", BACKGROUND_ARGUMENT])
            .dbus_activatable(false);
        let response =
            tokio::runtime::Handle::current().block_on(async { request.send().await?.response() });
        match response {
            Ok(background) => Ok(Some(background)),
            // The user, or a permission they set earlier, said no.
            Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(None),
            Err(error) => Err(io::Error::other(error.to_string())),
        }
    }

    pub(super) fn allow_background() -> io::Result<bool> {
        let _requests = REQUESTS.lock().unwrap_or_else(PoisonError::into_inner);
        let auto_start = read()?.is_some();
        Ok(request(BACKGROUND_REASON, auto_start)?
            .is_some_and(|background| background.run_in_background()))
    }

    /// Portals before version 2 have no status; the desktop then lists the
    /// app by its name alone.
    pub(super) async fn set_status(message: String) {
        if let Ok(proxy) = BackgroundProxy::new().await {
            let _ = proxy.set_status(&message).await;
        }
    }

    pub(super) fn write(_executable: &Path) -> io::Result<Applied> {
        let _requests = REQUESTS.lock().unwrap_or_else(PoisonError::into_inner);
        if !request(SIGN_IN_REASON, true)?.is_some_and(|background| background.auto_start()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the desktop did not allow starting at sign-in",
            ));
        }
        let record = record()?;
        if let Some(directory) = record.parent() {
            std::fs::create_dir_all(directory)?;
        }
        std::fs::write(record, b"")?;
        Ok(Applied::Done)
    }

    pub(super) fn remove() -> io::Result<()> {
        let _requests = REQUESTS.lock().unwrap_or_else(PoisonError::into_inner);
        // A refused request leaves the entry in place.
        if request(SIGN_IN_REASON, false)?.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the desktop did not allow changing the sign-in entry",
            ));
        }
        match std::fs::remove_file(record()?) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

#[cfg(not(any(linux_desktop, target_os = "windows", target_os = "macos")))]
mod imp {
    use super::{Applied, Entry};
    use std::{io, path::Path};

    pub(super) fn supported() -> bool {
        false
    }

    pub(super) fn read() -> io::Result<Option<Entry>> {
        Ok(None)
    }

    pub(super) fn write(_executable: &Path) -> io::Result<Applied> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn remove() -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_arguments_request_a_hidden_start() {
        let launch =
            |arguments: &[&str]| background_launch(arguments.iter().map(std::ffi::OsString::from));
        assert_eq!(launch(&["--background"]), Some(BackgroundLaunch::SignIn));
        assert_eq!(
            launch(&["--verbose", "--background"]),
            Some(BackgroundLaunch::SignIn)
        );
        assert_eq!(launch(&["--in-tray"]), Some(BackgroundLaunch::Upgrade));
        assert_eq!(launch(&[]), None);
        assert_eq!(
            launch(&["--background=1", "background", "--in-tray=1"]),
            None
        );
    }
}
