//! The look of the system the app runs on, beside Flectar Mail's own.
//!
//! A build has one look (docs/design-system.md, Looks), so that Flectar
//! Mail's own pays nothing for the others. The system's look is therefore the
//! same app built again in that look, and it ships beside the program as a
//! library. The program reads which look to start in before anything else
//! and, when it is the system's, hands the whole start to the library.
//! Otherwise the library is never opened, and all Flectar Mail's own look
//! pays is the check for one small file.
//!
//! Where the system starts the app from a library, the package holds one for
//! each look, and its host loads the one to start in before any of the app
//! runs (platform/android). The app then only hears what the host found.
//!
//! The choice is this device's and must be known before the window and the
//! databases exist, so it has a small file of its own, as the renderer has
//! (`renderer_preferences`). It takes effect at the next start.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The look of the system this build runs on, as the saved choice and
/// Settings name it. `None` where the system has no look of its own.
pub(crate) const SYSTEM: Option<&str> = if cfg!(system_look_windows) {
    Some("windows")
} else if cfg!(system_look_apple) {
    Some("apple")
} else if cfg!(system_look_material) {
    Some("material")
} else {
    None
};

/// The look this build is drawn in.
pub(crate) const SHOWN: &str = if cfg!(feature = "look-windows") {
    "windows"
} else if cfg!(feature = "look-material") {
    "material"
} else if cfg!(feature = "look-apple") {
    "apple"
} else {
    "flectar"
};

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Choice {
    #[serde(default)]
    look: String,
}

/// Where the look to start in is saved.
pub(crate) fn choice_file(data_dir: &Path) -> PathBuf {
    data_dir.join("look.json")
}

/// The saved look to start in. Flectar Mail's own without a readable choice,
/// and when the choice is another system's, as after the data moved here.
pub(crate) fn load(path: &Path) -> String {
    let result = (|| -> Result<Choice, Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(4097)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 4096 {
            return Err("the saved look is too large".into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    })();
    match result {
        Ok(choice) if Some(choice.look.as_str()) == SYSTEM => choice.look,
        Ok(_) => "flectar".into(),
        Err(error) => {
            if path.exists() {
                eprintln!("the saved look can't be read; starting in Flectar Mail's own: {error}");
            }
            "flectar".into()
        }
    }
}

/// The look this start asks for: `FLECTAR_LOOK` when it names one, which a
/// test or a shortcut sets, and the saved one otherwise.
#[cfg(look_host)]
fn requested(path: &Path) -> String {
    match std::env::var("FLECTAR_LOOK") {
        Ok(look) if look == "flectar" || Some(look.as_str()) == SYSTEM => look,
        Ok(_) => {
            eprintln!("invalid FLECTAR_LOOK; using the saved look");
            load(path)
        }
        Err(_) => load(path),
    }
}

fn save(path: &Path, look: &str) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path.parent().ok_or("the saved look has no folder")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, &Choice { look: look.into() })?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// The program and its look library run as one app over one set of data, so
/// they must come from one build. The program hands this to the library,
/// which refuses another's.
#[cfg(any(look_host, look_library))]
const BUILD: &std::ffi::CStr = match std::ffi::CStr::from_bytes_with_nul(
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes(),
) {
    Ok(build) => build,
    Err(_) => panic!("the version holds a NUL"),
};

/// What the library's entry answers to a program of another build.
#[cfg(any(look_host, look_library))]
const OTHER_BUILD: i32 = -1;

/// Whether the package holds the app in its other look as well. The library
/// learns it from being started by a program, which has a look of its own,
/// and the app that a package's host loaded, from that host.
#[cfg(not(look_host))]
static OTHER_LOOK_PACKAGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether the package's host couldn't load the library of the system's
/// look when the saved choice named it, so that the app runs in Flectar
/// Mail's own.
#[cfg(look_package)]
static SYSTEM_LOOK_FAILED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// What the package's host found as it loaded the app: whether the package
/// holds the app in the system's look as well, and whether that look's
/// library failed to load for the saved choice.
#[cfg(look_package)]
pub fn packaged(system_look: bool, system_look_failed: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    OTHER_LOOK_PACKAGED.store(system_look, Relaxed);
    SYSTEM_LOOK_FAILED.store(system_look_failed, Relaxed);
}

/// The system's look as a library, where the package puts it: beside the
/// program on Windows, and with the app's other libraries on Apple's
/// systems. A Mac app keeps those in the folder beside the program's, and
/// an iOS app as frameworks in a folder beside the program.
#[cfg(look_host)]
fn library() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    #[cfg(system_look_windows)]
    let library = program.with_file_name("flectar-mail-look.dll");
    #[cfg(all(system_look_apple, desktop))]
    let library = program
        .parent()?
        .parent()?
        .join("Frameworks/libflectar-mail-look.dylib");
    #[cfg(all(system_look_apple, mobile))]
    let library = program
        .parent()?
        .join("Frameworks/FlectarMailLook.framework/FlectarMailLook");
    library.is_file().then_some(library)
}

/// The folder that holds the choice, which the program must find before it
/// starts the app.
#[cfg(look_host)]
fn data_dir() -> Option<PathBuf> {
    #[cfg(desktop)]
    let paths = flectar_mail_core::config::Paths::default_dirs();
    #[cfg(mobile)]
    let paths = crate::platform::sandbox_paths();
    Some(paths.ok()?.data_dir)
}

/// Start the app in the system's look when this start asks for it. The
/// answer is the app's exit code. `None` goes on in Flectar Mail's own look:
/// nothing asks for the system's, or its library is missing or didn't start.
///
/// # Safety
/// The program calls this before it starts the app: no other thread runs,
/// and nothing of the app has started.
#[cfg(look_host)]
pub unsafe fn run_if_chosen() -> Option<i32> {
    if requested(&choice_file(&data_dir()?)) == "flectar" {
        return None;
    }
    let library = library()?;
    // SAFETY: forwarded from the caller.
    match unsafe { host::run(&library) } {
        Ok(code) => Some(code),
        Err(error) => {
            eprintln!("the system's look didn't start; starting in Flectar Mail's own: {error}");
            None
        }
    }
}

#[cfg(all(look_host, target_os = "windows"))]
mod host {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };

    /// The library's entry, `flectar_mail_look_main`.
    type Entry = unsafe extern "C" fn(*const std::ffi::c_char) -> i32;

    /// Load the library and run the app from it.
    ///
    /// # Safety
    /// As `run_if_chosen`.
    pub(super) unsafe fn run(library: &std::path::Path) -> Result<i32, String> {
        let wide: Vec<u16> = library.as_os_str().encode_wide().chain([0]).collect();
        // The full path, so nothing but this file can be found. Its own
        // imports resolve from its folder first.
        // SAFETY: `wide` is a NUL-terminated path that outlives the call.
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        };
        if module.is_null() {
            return Err(format!(
                "{} can't be loaded: {}",
                library.display(),
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: `module` is loaded and the name is NUL-terminated.
        let entry = unsafe { GetProcAddress(module, c"flectar_mail_look_main".as_ptr().cast()) }
            .ok_or_else(|| format!("{} has no entry", library.display()))?;
        // SAFETY: the library declares its entry with this signature.
        let entry =
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Entry>(entry) };
        // SAFETY: `BUILD` is a NUL-terminated string that lives forever, and
        // the caller's promise is the entry's.
        match unsafe { entry(super::BUILD.as_ptr()) } {
            super::OTHER_BUILD => Err(format!("{} is of another build", library.display())),
            code => Ok(code),
        }
    }
}

#[cfg(all(look_host, unix))]
mod host {
    use std::os::unix::ffi::OsStrExt;

    /// The library's entry, `flectar_mail_look_main`.
    type Entry = unsafe extern "C" fn(*const std::ffi::c_char) -> i32;

    /// Load the library and run the app from it.
    ///
    /// # Safety
    /// As `run_if_chosen`.
    pub(super) unsafe fn run(library: &std::path::Path) -> Result<i32, String> {
        let path = std::ffi::CString::new(library.as_os_str().as_bytes())
            .map_err(|_| format!("{} is no path to load", library.display()))?;
        // The full path, so nothing but this file can be found. Every symbol
        // binds now, so a library that can't run fails here, while the
        // program can still start in its own look.
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!(
                "{} can't be loaded: {}",
                library.display(),
                last_error()
            ));
        }
        // SAFETY: `handle` is loaded and the name is NUL-terminated.
        let entry = unsafe { libc::dlsym(handle, c"flectar_mail_look_main".as_ptr()) };
        if entry.is_null() {
            return Err(format!("{} has no entry", library.display()));
        }
        // SAFETY: the library declares its entry with this signature.
        let entry = unsafe { std::mem::transmute::<*mut std::ffi::c_void, Entry>(entry) };
        // SAFETY: `BUILD` is a NUL-terminated string that lives forever, and
        // the caller's promise is the entry's.
        match unsafe { entry(super::BUILD.as_ptr()) } {
            super::OTHER_BUILD => Err(format!("{} is of another build", library.display())),
            code => Ok(code),
        }
    }

    /// Why the last `dlopen` failed.
    fn last_error() -> String {
        // SAFETY: `dlerror` returns null or a NUL-terminated string that
        // stays valid until this thread's next call into the loader.
        let message = unsafe { libc::dlerror() };
        if message.is_null() {
            return "no reason given".into();
        }
        // SAFETY: as above.
        unsafe { std::ffi::CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    }
}

/// The library's entry: starts the app for the program, which gives its
/// build. The program has set its process up as its own start needs
/// (src/desktop.rs), so what is left is the app.
///
/// # Safety
/// `build` is null or a NUL-terminated string. The program calls this in
/// place of starting the app itself: no other thread runs, and nothing of
/// the app has started.
#[cfg(look_library)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flectar_mail_look_main(build: *const std::ffi::c_char) -> i32 {
    // SAFETY: the caller's promise.
    if build.is_null() || unsafe { std::ffi::CStr::from_ptr(build) } != BUILD {
        return OTHER_BUILD;
    }
    OTHER_LOOK_PACKAGED.store(true, std::sync::atomic::Ordering::Relaxed);
    // Nothing may unwind into the program, which is other code.
    let run = || crate::run_desktop(crate::platform::launch_context()?);
    match std::panic::catch_unwind(run) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            eprintln!("Error: {error}");
            1
        }
        Err(_) => 101,
    }
}

/// Whether Settings offers the choice: the package holds the app in both
/// looks.
fn offered() -> bool {
    #[cfg(look_host)]
    {
        library().is_some()
    }
    #[cfg(not(look_host))]
    {
        OTHER_LOOK_PACKAGED.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Show the choice in Settings and save what it chooses to `path`.
pub(crate) fn register(app: &crate::AppWindow, path: PathBuf) {
    use slint::ComponentHandle;
    let Some(system) = SYSTEM.filter(|_| offered()) else {
        return;
    };
    let settings = app.global::<crate::LookSettings>();
    settings.set_system_look(system.into());
    settings.set_shown_look(SHOWN.into());
    let start = load(&path);
    // The program runs the app itself only in its own look. When this start
    // asked for the system's, its library didn't start.
    #[cfg(look_host)]
    settings.set_system_look_failed(requested(&path) == system);
    // The host's answer is of the process, which may have shown a window
    // before this one, where Settings chose anew.
    #[cfg(look_package)]
    settings.set_system_look_failed(
        start == system && SYSTEM_LOOK_FAILED.load(std::sync::atomic::Ordering::Relaxed),
    );
    settings.set_start_look(start.into());
    let weak = app.as_weak();
    settings.on_choose_start(move |look| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let look = if look == system { system } else { "flectar" };
        let settings = app.global::<crate::LookSettings>();
        match save(&path, look) {
            Ok(()) => {
                settings.set_start_look(look.into());
                settings.set_system_look_failed(false);
            }
            Err(error) => eprintln!("the look to start in can't be saved: {error}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_saved_look_starts_only_where_the_system_has_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = choice_file(folder.path());
        assert_eq!(load(&path), "flectar");
        if let Some(system) = SYSTEM {
            save(&path, system).unwrap();
            assert_eq!(load(&path), system);
        }
        // Another system's look, as after the data moved here, and anything
        // unreadable start Flectar Mail's own.
        save(&path, "another").unwrap();
        assert_eq!(load(&path), "flectar");
        std::fs::write(&path, b"{").unwrap();
        assert_eq!(load(&path), "flectar");
        std::fs::write(&path, vec![b' '; 5000]).unwrap();
        assert_eq!(load(&path), "flectar");
    }
}
