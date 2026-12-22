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
//!
//! A start in the system's look that doesn't finish takes the choice back to
//! Flectar Mail's own look, so that no look can keep the app from opening
//! (`guard`).

mod guard;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    /// The system's look, when a start in it didn't finish and the app went
    /// back to its own (`went_back`). Settings says so until a look is
    /// chosen there again.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    stopped: String,
}

impl Choice {
    /// The look to start in: the system's when the choice names it, and
    /// Flectar Mail's own for anything else, as after the data moved here
    /// from another system.
    fn start(&self) -> &'static str {
        match SYSTEM {
            Some(system) if self.look == system => system,
            _ => "flectar",
        }
    }
}

/// Where the look to start in is saved.
pub(crate) fn choice_file(data_dir: &Path) -> PathBuf {
    data_dir.join("look.json")
}

/// The saved choice. Empty, which starts Flectar Mail's own look, without a
/// readable one.
fn read(path: &Path) -> Choice {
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
    result.unwrap_or_else(|error| {
        if path.exists() {
            eprintln!("the saved look can't be read; starting in Flectar Mail's own: {error}");
        }
        Choice::default()
    })
}

/// The look `FLECTAR_LOOK` names for this start, which a test or a shortcut
/// sets. It comes before the saved one.
#[cfg(any(look_host, look_library))]
fn named() -> Option<String> {
    let look = std::env::var("FLECTAR_LOOK").ok()?;
    (look == "flectar" || Some(look.as_str()) == SYSTEM).then_some(look)
}

/// The look this start asks for: the one `FLECTAR_LOOK` names, and the saved
/// one otherwise.
#[cfg(look_host)]
fn requested(path: &Path) -> String {
    named().unwrap_or_else(|| {
        if std::env::var_os("FLECTAR_LOOK").is_some() {
            eprintln!("invalid FLECTAR_LOOK; using the saved look");
        }
        read(path).start().into()
    })
}

/// Save the look to start in. `stopped` is empty for a choice Settings
/// makes, and names the system's look when a start in it didn't finish.
fn save(path: &Path, look: &str, stopped: &str) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path.parent().ok_or("the saved look has no folder")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let choice = Choice {
        look: look.into(),
        stopped: stopped.into(),
    };
    serde_json::to_writer(&mut file, &choice)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Whether the choice is back at Flectar Mail's own look because the last
/// start in `system`, the system's look, didn't finish: it left its guard
/// behind (`guard`). The choice then says so, for Settings to tell.
#[cfg(any(look_host, test))]
fn went_back(choice: &Path, guard_file: &Path, system: &str) -> bool {
    if guard::left_behind(guard_file) {
        // A choice that can't be saved keeps its guard, and the next launch
        // comes here again.
        match save(choice, "flectar", system) {
            Ok(()) => guard::clear(guard_file),
            Err(error) => eprintln!("the look to start in can't be saved: {error}"),
        }
        return true;
    }
    // A launch beside this one may have gone back just now. It saves the
    // choice before it takes the guard away, so a guard that is gone leaves
    // the choice to read.
    read(choice).look != system
}

/// The program and its look library run as one app over one set of data, so
/// they must be of one version, as the two files of a download are. The
/// program hands its own to the library, which refuses another's.
#[cfg(any(look_host, look_library))]
const VERSION: &std::ffi::CStr = match std::ffi::CStr::from_bytes_with_nul(
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes(),
) {
    Ok(version) => version,
    Err(_) => panic!("the version holds a NUL"),
};

/// What the library's entry answers to a program of another version.
#[cfg(any(look_host, look_library))]
const OTHER_VERSION: i32 = -1;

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
/// nothing asks for the system's, its last start didn't finish, or its
/// library is missing or didn't start.
///
/// # Safety
/// The program calls this before it starts the app: no other thread runs,
/// and nothing of the app has started.
#[cfg(look_host)]
pub unsafe fn run_if_chosen() -> Option<i32> {
    let choice = choice_file(&data_dir()?);
    if requested(&choice) == "flectar" {
        return None;
    }
    // A look named for this start is tried whatever became of the last one.
    if named().is_none() && went_back(&choice, &guard::file(&choice), SYSTEM?) {
        eprintln!(
            "the last start in the system's look didn't finish; starting in Flectar Mail's own"
        );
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
        // SAFETY: `VERSION` is a NUL-terminated string that lives forever,
        // and the caller's promise is the entry's.
        match unsafe { entry(super::VERSION.as_ptr()) } {
            super::OTHER_VERSION => Err(format!("{} is of another version", library.display())),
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
        // SAFETY: `VERSION` is a NUL-terminated string that lives forever,
        // and the caller's promise is the entry's.
        match unsafe { entry(super::VERSION.as_ptr()) } {
            super::OTHER_VERSION => Err(format!("{} is of another version", library.display())),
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
/// version. The program has set its process up as its own start needs
/// (src/desktop.rs), so what is left is the app.
///
/// # Safety
/// `version` is null or a NUL-terminated string. The program calls this in
/// place of starting the app itself: no other thread runs, and nothing of
/// the app has started.
#[cfg(look_library)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flectar_mail_look_main(version: *const std::ffi::c_char) -> i32 {
    // SAFETY: the caller's promise.
    if version.is_null() || unsafe { std::ffi::CStr::from_ptr(version) } != VERSION {
        return OTHER_VERSION;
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

/// Whether the app runs in the system's look because the saved choice asked
/// the package for it. A look that `FLECTAR_LOOK` names for one start says
/// nothing of the saved one, and a build in that look may run by itself.
fn started_by_choice() -> bool {
    #[cfg(look_host)]
    {
        false
    }
    #[cfg(not(look_host))]
    {
        #[cfg(look_library)]
        if named().is_some() {
            return false;
        }
        Some(SHOWN) == SYSTEM && OTHER_LOOK_PACKAGED.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Lives as long as the app runs (`starting`), and hears how it ends.
pub(crate) struct Start(());

impl Start {
    /// The app ends in order, and takes the guard of its start along,
    /// however early.
    pub(crate) fn ended(self) {
        guard::over();
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        // Without `ended` before it, an error or a panic ends the app.
        // Before its start is over, that is a start that failed. After
        // `ended` nothing is left to do.
        guard::failed();
    }
}

/// The app starts for the profile in `data_dir`. In the system's look, as
/// the saved choice asked, the start is guarded from here until the window
/// has been in front of the user for a while (`guard`). Call it before
/// anything of the window exists, keep the answer until the app ends, and
/// tell it when the app ends in order (`Start::ended`).
pub(crate) fn starting(data_dir: &Path) -> Start {
    if started_by_choice() {
        guard::begin(guard::file(&choice_file(data_dir)));
    }
    Start(())
}

/// Something other than the look ends the start, and the app starts again
/// in the same look: a GPU that didn't start, after which the app runs once
/// more without it. That start keeps a guard of its own. Any thread may say
/// so, as the one that ends a process stuck in the graphics driver does
/// (`gpu_start`).
#[cfg(desktop)]
pub(crate) fn starting_again() {
    guard::starting_again();
}

/// How long the window is in front of the user before a start counts as
/// over. Firefox takes 30 seconds from when its windows are up, and goes to
/// its safe mode after several starts that didn't get there. Here one such
/// start is enough, so the time is shorter: too short to reach the choice in
/// Settings in, and long enough for the first frames with the mailbox in
/// them.
const SHOWN_FOR: Duration = Duration::from_secs(10);

/// Follow a guarded start from the event loop's first turn until it is over.
fn watch(app: &crate::AppWindow) {
    use slint::ComponentHandle;
    #[cfg(all(look_library, target_os = "macos"))]
    macos::end_with_the_app();
    let weak = app.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if in_front(&app) {
            // Where the app waited for the system to run it, the guard was
            // put down (`entering_event_loop`), and is back from here on.
            #[cfg(all(mobile, background_checks, not(background_engine)))]
            guard::showing();
            time();
        } else {
            guard::hidden();
            #[cfg(desktop)]
            crate::window_controller::when_first_shown(&app, shown);
        }
    });
}

/// The app hands its start to the system's event loop. iOS may start an app
/// ahead of its use and keep the process waiting at this point for as long
/// as it likes, or end it there: prewarming, which Apple documented for
/// iOS 15 as running a start up to this call. Nothing is guarded while the
/// app waits. The guard comes back on the loop's first turn (`watch`) or
/// when the app comes to the front, whichever is first.
pub(crate) fn entering_event_loop() {
    #[cfg(all(mobile, background_checks, not(background_engine)))]
    guard::hidden();
}

/// Whether the window is in front of the user as the event loop starts.
fn in_front(app: &crate::AppWindow) -> bool {
    // A start in the background leaves the window hidden.
    #[cfg(desktop)]
    {
        use slint::ComponentHandle;
        app.window().is_visible()
    }
    // Woken for a check for mail, a system with no engine apart from the
    // window's starts all of the app, with nobody to see it.
    #[cfg(all(mobile, background_checks, not(background_engine)))]
    {
        let _ = app;
        !crate::platform::in_background()
    }
    // The window starts on a thread of its own, and the user may have gone
    // on to another app before it got here.
    #[cfg(background_engine)]
    {
        let _ = app;
        crate::platform::app_is_active()
    }
    #[cfg(all(mobile, not(background_checks)))]
    {
        let _ = app;
        true
    }
}

/// The window shows. The first time after a start without it is timed,
/// where a system starts the app that way.
#[cfg_attr(not(any(desktop, background_checks)), allow(dead_code))]
fn shown() {
    if guard::showing() {
        time();
    }
}

/// The start is over once the window has been in front for `SHOWN_FOR`.
fn time() {
    slint::Timer::single_shot(SHOWN_FOR, guard::over);
}

/// The app came to the front of the user.
#[cfg(background_checks)]
pub(crate) fn came_to_front() {
    if guard::watched() {
        // Timers belong to the event loop's thread.
        let _ = slint::invoke_from_event_loop(shown);
    }
}

/// The user went on to another app. The system may end this one at any time
/// from here on, which is no start that failed.
#[cfg(background_checks)]
pub(crate) fn left_the_front() {
    // Where the system says so on a thread of its own, the guard goes from
    // the window's. A window that is stuck then keeps it, and the launch
    // after the user gave up on it goes back to Flectar Mail's own look.
    #[cfg(background_engine)]
    if guard::watched() {
        let _ = slint::invoke_from_event_loop(guard::out_of_sight);
    }
    #[cfg(not(background_engine))]
    guard::out_of_sight();
}

#[cfg(all(look_library, target_os = "macos"))]
mod macos {
    use block2::RcBlock;
    use objc2_app_kit::NSApplicationWillTerminateNotification;
    use objc2_foundation::{NSNotification, NSNotificationCenter};
    use std::ptr::NonNull;

    /// Quit from the menu or the Dock ends the app inside AppKit, which
    /// never returns to the event loop's caller, so the end of `run` isn't
    /// reached. AppKit says so first, and a start that is quit is over as
    /// one that ends in order is.
    pub(super) fn end_with_the_app() {
        let block = RcBlock::new(|_: NonNull<NSNotification>| super::guard::over());
        // SAFETY: the name is AppKit's own constant, and the block only
        // takes the guard away, which any thread may do.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillTerminateNotification),
                None,
                None,
                &block,
            )
        };
        // The observer lasts as long as the app.
        std::mem::forget(observer);
    }
}

/// Show the choice in Settings and save what it chooses to `path`.
pub(crate) fn register(app: &crate::AppWindow, path: PathBuf) {
    use slint::ComponentHandle;
    let Some(system) = SYSTEM.filter(|_| offered()) else {
        return;
    };
    if guard::watched() {
        watch(app);
    }
    let settings = app.global::<crate::LookSettings>();
    settings.set_system_look(system.into());
    settings.set_shown_look(SHOWN.into());
    let saved = read(&path);
    settings.set_system_look_stopped(saved.stopped == system);
    let start = saved.start();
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
        match save(&path, look, "") {
            Ok(()) => {
                // A start that got as far as this choice is over, and a
                // guard left behind would take the choice back at the next
                // launch.
                guard::over();
                guard::clear(&guard::file(&path));
                settings.set_start_look(look.into());
                settings.set_system_look_failed(false);
                settings.set_system_look_stopped(false);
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
        assert_eq!(read(&path).start(), "flectar");
        if let Some(system) = SYSTEM {
            save(&path, system, "").unwrap();
            assert_eq!(read(&path).start(), system);
        }
        // Another system's look, as after the data moved here, and anything
        // unreadable start Flectar Mail's own.
        save(&path, "another", "").unwrap();
        assert_eq!(read(&path).start(), "flectar");
        std::fs::write(&path, b"{").unwrap();
        assert_eq!(read(&path).start(), "flectar");
        std::fs::write(&path, vec![b' '; 5000]).unwrap();
        assert_eq!(read(&path).start(), "flectar");
    }

    #[test]
    fn a_start_that_left_its_guard_takes_the_choice_back() {
        let folder = tempfile::tempdir().unwrap();
        let choice = choice_file(folder.path());
        let guard_file = guard::file(&choice);
        save(&choice, "windows", "").unwrap();
        // No guard: the last start finished.
        assert!(!went_back(&choice, &guard_file, "windows"));
        assert_eq!(
            std::fs::read_to_string(&choice).unwrap(),
            "{\"look\":\"windows\"}\n"
        );

        // A guard nobody holds: the last start didn't.
        std::fs::write(&guard_file, b"").unwrap();
        assert!(went_back(&choice, &guard_file, "windows"));
        assert!(!guard_file.exists());
        // As FlectarApplication writes it too.
        assert_eq!(
            std::fs::read_to_string(&choice).unwrap(),
            "{\"look\":\"flectar\",\"stopped\":\"windows\"}\n"
        );
        let saved = read(&choice);
        assert_eq!(saved.start(), "flectar");
        assert_eq!(saved.stopped, "windows");
        // A launch that read the choice before this one took it back finds
        // the guard gone and the choice changed.
        assert!(went_back(&choice, &guard_file, "windows"));

        // Choosing the look again in Settings tries it again.
        save(&choice, "windows", "").unwrap();
        assert_eq!(read(&choice).stopped, "");
        assert!(!went_back(&choice, &guard_file, "windows"));
    }

    #[test]
    fn a_start_under_way_keeps_the_choice() {
        let folder = tempfile::tempdir().unwrap();
        let choice = choice_file(folder.path());
        let guard_file = guard::file(&choice);
        save(&choice, "windows", "").unwrap();
        // As the app holds its guard while it starts.
        let held = std::fs::File::create(&guard_file).unwrap();
        held.try_lock().unwrap();
        assert!(!went_back(&choice, &guard_file, "windows"));
        assert!(guard_file.exists());
        assert_eq!(read(&choice).look, "windows");
        // Its process is gone before the start was over.
        drop(held);
        assert!(went_back(&choice, &guard_file, "windows"));
        assert_eq!(read(&choice).stopped, "windows");
    }

    #[test]
    fn a_choice_that_cannot_be_saved_keeps_its_guard() {
        let folder = tempfile::tempdir().unwrap();
        // A file where the choice's folder would be.
        std::fs::write(folder.path().join("data"), b"").unwrap();
        let choice = choice_file(&folder.path().join("data"));
        let guard_file = folder.path().join("look.guard");
        std::fs::write(&guard_file, b"").unwrap();
        // Flectar Mail's own look starts all the same, and the next launch
        // tries to save again.
        assert!(went_back(&choice, &guard_file, "windows"));
        assert!(guard_file.exists());
        assert!(went_back(&choice, &guard_file, "windows"));
    }
}
