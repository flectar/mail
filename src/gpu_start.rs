//! A GPU start that leaves no window.
//!
//! A graphics driver can end the process, or never return from a call. Neither
//! reaches the error handling in `renderer_preferences`, and the saved choice
//! stayed GPU, so every later launch ended the same way and the app could not
//! be opened at all (#738).
//!
//! Two things end that:
//!
//! - A guard file exists from before the driver is first called until a frame
//!   of the window is on screen and the painter for messages is built. A
//!   launch that finds it knows that the last GPU start did not finish, and
//!   puts the choice back to CPU (`renderer_preferences::recover`).
//! - A watchdog thread restarts the app in CPU mode when a call into the
//!   driver has not returned in time. The UI thread, stuck in that call,
//!   cannot do it.
//!
//! A start that the graphics stack refuses with an error is neither. The app
//! restarts in CPU mode for that run and tries the GPU again at the next
//! launch, as a refusal can pass: a remote session, a driver being updated.
//!
//! The driver is called at four points of a start, and the watchdog times
//! each of them:
//!
//! 1. Selecting the backend looks for a GPU, which loads the driver
//!    (`calling`, `returned`).
//! 2. Creating the window's component looks for one again.
//! 3. Showing the window only asks for it. The event loop creates the native
//!    window on its next turn, and the device with it (`showing`, `beat`).
//! 4. The first frame builds the window's pipelines, draws and presents
//!    (`frame`, `presented`).
//!
//! The pipelines that paint messages are built after that, on a thread of
//! their own (`gpu_build`). The window works without them, so the watchdog
//! only notes when that takes too long. The guard file then stays as the app
//! ends, and the next launch doesn't try that driver again.
//!
//! The window is shown more than once. Closed to the background it is
//! destroyed, and showing it again starts from the third point, so each
//! return is guarded as the first start is.

use slint::ComponentHandle;
use std::{
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Beside `renderer.json` in the data directory.
const GUARD_FILE: &str = "renderer.guard";

/// How long one call into the driver may take. The slowest start measured
/// took 11 seconds, on a CI runner whose shaders went through the compiler
/// Windows ships (#772). Browsers give their GPU process 15 to 30 seconds
/// before they end it.
const LIMIT: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_secs(1);

struct State {
    /// Set in GPU mode. Without it every call here does nothing.
    guard: Option<PathBuf>,
    /// A start is under way, with its guard file: the driver was called and
    /// no frame of the window it is showing has been presented yet.
    unfinished: bool,
    /// How many builds of the painter for messages are inside the driver.
    builds: usize,
    /// How long they have been there, as the watchdog counts it.
    build_waited: Duration,
    /// That was longer than any driver takes that returns at all.
    build_stuck: bool,
    /// The guard file was written, and not yet removed.
    guarded: bool,
    /// The start did not finish and never will: its guard file stays.
    failed: bool,
    /// Counts the calls into the driver that were watched.
    call: u64,
    /// The call the watchdog is timing, while it runs.
    watched: Option<u64>,
    /// Why the app is leaving GPU mode, for `run` to return.
    error: Option<String>,
}

/// The starts of one process. The app has one; a test has its own.
struct Starts {
    state: Mutex<State>,
    wake: Condvar,
    /// `State::unfinished`, for the question every frame asks.
    unfinished: AtomicBool,
}

static STARTS: Starts = Starts::new();

pub(crate) fn guard_path(data_dir: &Path) -> PathBuf {
    data_dir.join(GUARD_FILE)
}

/// This process draws with the GPU: guard its starts with the file at `path`.
pub(crate) fn guard(path: PathBuf) -> Session {
    STARTS.guard(path);
    if let Err(error) = std::thread::Builder::new()
        .name("gpu-start-watchdog".into())
        .spawn(watchdog)
    {
        eprintln!("could not watch the GPU start: {error}");
    }
    Session(())
}

/// Lives as long as the app runs. An app that ends in order takes its guard
/// file with it, even before a frame was presented. A panic that ends it
/// before then is a failed start.
pub(crate) struct Session(());

impl Drop for Session {
    fn drop(&mut self) {
        STARTS.end(std::thread::panicking());
    }
}

/// A step of the start that looks for a GPU is about to run: selecting the
/// backend, or creating the window's component.
pub(crate) fn calling() {
    STARTS.begin();
}

/// The step is over. The guard stays until a frame is presented.
pub(crate) fn returned() {
    STARTS.returned();
}

/// The window was asked to show while it has no native window. The event
/// loop creates one on its next turn, and the device the window draws with.
pub(crate) fn showing(app: &crate::AppWindow) {
    if let Some(call) = STARTS.begin() {
        beat(app.as_weak(), call);
    }
}

/// Runs on the UI thread every second from when the window is asked for
/// until it exists. A beat says that the thread is not inside the driver,
/// so what it waited until then does not count.
fn beat(app: slint::Weak<crate::AppWindow>, call: u64) {
    slint::Timer::single_shot(TICK, move || {
        use slint::winit_030::WinitWindowAccessor;
        if app
            .upgrade()
            .is_none_or(|app| app.window().has_winit_window())
        {
            STARTS.returned();
        } else if let Some(call) = STARTS.alive(call) {
            // The event loop has not come to it yet.
            beat(app, call);
        }
    });
}

/// A frame is about to be drawn and presented. Returns whether it is the
/// first of a start, for the caller to report once it is on screen.
#[cfg_attr(not(feature = "gpu-renderer"), allow(dead_code))]
pub(crate) fn frame() -> bool {
    STARTS.frame()
}

/// A frame of the window is on screen: this start is over.
#[cfg_attr(not(feature = "gpu-renderer"), allow(dead_code))]
pub(crate) fn presented() {
    STARTS.finish();
}

/// Whether a start is under way: the driver was called, and no frame of the
/// window is on screen yet.
pub(crate) fn under_way() -> bool {
    STARTS.unfinished.load(Ordering::Relaxed)
}

/// The window is hidden, or stays hidden, before a frame of it was presented.
/// It starts again when it is shown.
pub(crate) fn abandoned() {
    STARTS.finish();
}

/// The painter for messages is about to be built, until what this returns is
/// dropped.
#[cfg_attr(not(feature = "gpu-renderer"), allow(dead_code))]
pub(crate) fn building() -> Building {
    STARTS.building();
    Building(())
}

pub(crate) struct Building(());

impl Drop for Building {
    fn drop(&mut self) {
        STARTS.built();
    }
}

/// The app ends in order, and takes its guard file with it. The system may end
/// the process right after this, without a [`Session`] being dropped.
pub(crate) fn ended() {
    STARTS.end(false);
}

/// The app has ended in order and only the process is left. While a build is
/// inside the driver, a usual exit would unload the driver under it.
pub(crate) fn end_during_build() {
    if STARTS.state().builds > 0 {
        end_process(0);
    }
}

/// The graphics stack refused to show the window, or left it blank. Ends the
/// app in order: `run` returns the error, and a CPU process takes over for
/// this run.
pub(crate) fn refused(error: String) {
    if STARTS.refuse(error) {
        let _ = slint::quit_event_loop();
    }
}

/// Why the event loop was ended, if `refused` ended it.
pub(crate) fn take_error() -> Option<String> {
    STARTS.state().error.take()
}

/// The start failed in a way that keeps its guard file.
pub(crate) fn failed() -> bool {
    STARTS.state().failed
}

impl Starts {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                guard: None,
                unfinished: false,
                builds: 0,
                build_waited: Duration::ZERO,
                build_stuck: false,
                guarded: false,
                failed: false,
                call: 0,
                watched: None,
                error: None,
            }),
            wake: Condvar::new(),
            unfinished: AtomicBool::new(false),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn guard(&self, path: PathBuf) {
        self.state().guard = Some(path);
    }

    /// A call into the driver is about to be made. Returns the number the
    /// watchdog times it under, if this process draws with the GPU and so
    /// has a start to guard.
    fn begin(&self) -> Option<u64> {
        let mut state = self.state();
        state.guard.as_ref()?;
        put_guard(&mut state);
        state.unfinished = true;
        self.unfinished.store(true, Ordering::Relaxed);
        Some(self.watch(&mut state))
    }

    fn building(&self) {
        let mut state = self.state();
        put_guard(&mut state);
        if state.builds == 0 {
            state.build_waited = Duration::ZERO;
        }
        state.builds += 1;
        self.wake.notify_all();
    }

    fn built(&self) {
        let mut state = self.state();
        state.builds -= 1;
        if state.builds == 0 {
            state.build_stuck = false;
        }
        remove_guard(&mut state);
    }

    fn returned(&self) {
        self.state().watched = None;
    }

    /// The UI thread runs while the call it announced as `call` is still to
    /// come: the wait starts anew, under the number returned. `None` once
    /// that call is no longer the one being timed.
    fn alive(&self, call: u64) -> Option<u64> {
        let mut state = self.state();
        (state.watched == Some(call)).then(|| self.watch(&mut state))
    }

    fn frame(&self) -> bool {
        // Asked for every frame.
        if !self.unfinished.load(Ordering::Relaxed) {
            return false;
        }
        let mut state = self.state();
        if state.unfinished {
            self.watch(&mut state);
        }
        state.unfinished
    }

    fn finish(&self) {
        let mut state = self.state();
        state.watched = None;
        self.over(&mut state);
        remove_guard(&mut state);
    }

    /// A failed start is never over.
    fn over(&self, state: &mut State) {
        if !state.failed {
            state.unfinished = false;
            self.unfinished.store(false, Ordering::Relaxed);
        }
    }

    /// Returns whether this process draws with the GPU, and so has a start
    /// to give up.
    fn refuse(&self, error: String) -> bool {
        let mut state = self.state();
        if state.guard.is_none() {
            return false;
        }
        state.watched = None;
        state.error.get_or_insert(error);
        true
    }

    fn end(&self, panicking: bool) {
        let mut state = self.state();
        state.watched = None;
        state.failed |= panicking && state.unfinished;
        self.over(&mut state);
        // A build that is still under way did not end the app. One that never
        // returns keeps the file.
        if !state.build_stuck {
            let builds = std::mem::take(&mut state.builds);
            remove_guard(&mut state);
            state.builds = builds;
        }
        state.guard = None;
    }

    fn watch(&self, state: &mut State) -> u64 {
        state.call += 1;
        state.watched = Some(state.call);
        self.wake.notify_all();
        state.call
    }

    /// Returns once a call into the driver has taken longer than `limit`,
    /// which fails the start. Run by the watchdog thread.
    fn overdue(&self, limit: Duration, tick: Duration) {
        let mut state = self.state();
        let mut call = None;
        let mut waited = Duration::ZERO;
        loop {
            if state.watched != call {
                call = state.watched;
                waited = Duration::ZERO;
            }
            if call.is_none() && (state.builds == 0 || state.build_stuck) {
                state = self
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let started = Instant::now();
            state = self
                .wake
                .wait_timeout(state, tick)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            let passed = counted(started.elapsed(), tick);
            waited += passed;
            if call.is_some() && state.watched == call && waited >= limit {
                // The guard stays: the CPU process keeps GPU mode off.
                state.failed = true;
                return;
            }
            if state.builds > 0 {
                state.build_waited += passed;
                state.build_stuck = state.build_waited >= limit;
            }
        }
    }
}

/// Without its file a start is still timed.
fn put_guard(state: &mut State) {
    if let Some(path) = &state.guard
        && !state.guarded
    {
        if let Err(error) = write_guard(path) {
            eprintln!("could not guard the GPU start: {error}");
        }
        state.guarded = true;
    }
}

/// The guard file goes once the start is over and nothing is being built. A
/// failed start keeps it, whatever comes after.
fn remove_guard(state: &mut State) {
    if state.failed || state.unfinished || state.builds > 0 {
        return;
    }
    if let Some(path) = &state.guard
        && std::mem::take(&mut state.guarded)
        && let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("could not remove the GPU start guard: {error}");
    }
}

/// The part of a wait that counts towards the limit. A tick that took far
/// longer than asked means the computer slept or the process got no time,
/// and neither says that the driver hangs.
fn counted(elapsed: Duration, tick: Duration) -> Duration {
    elapsed.min(tick * 2)
}

/// The watchdog thread: idle until a call into the driver is announced, and
/// the end of this process once one takes too long.
fn watchdog() {
    STARTS.overdue(LIMIT, TICK);
    give_up();
}

/// The UI thread is stuck inside the driver, so nothing orderly can run:
/// replace this process with one in CPU mode.
fn give_up() -> ! {
    eprintln!(
        "FLECTAR_RENDERER {}",
        serde_json::json!({ "event": "gpu_start_timeout", "seconds": LIMIT.as_secs() })
    );
    let error = crate::renderer_preferences::GpuStartupError(format!(
        "the graphics driver did not return within {} seconds",
        LIMIT.as_secs()
    ));
    // This process cannot end in order, and owns the profile until it does.
    crate::single_instance::release();
    // The GPU failed, not the look the app started in: the process that
    // takes over starts in that look again, with a guard of its own.
    crate::system_look::starting_again();
    if let Err(error) = crate::renderer_preferences::restart_cpu(&error) {
        eprintln!("could not restart in CPU / Low Memory mode: {error}");
    }
    end_process(1)
}

/// An orderly exit waits for the stuck thread and unloads the driver it is
/// in, and could hang as well.
#[cfg(target_os = "windows")]
fn end_process(code: u8) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: ends this process; nothing of it runs afterwards.
    unsafe { TerminateProcess(GetCurrentProcess(), code.into()) };
    loop {
        std::thread::park();
    }
}

#[cfg(unix)]
fn end_process(code: u8) -> ! {
    // SAFETY: ends this process; nothing of it runs afterwards.
    unsafe { libc::_exit(code.into()) }
}

/// Written through to the disk before the driver is called, as far as the
/// file system allows: a driver fault can take the whole system down.
fn write_guard(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::File::create(path)?;
    let _ = file.sync_all();
    #[cfg(unix)]
    if let Some(parent) = path
        .parent()
        .and_then(|parent| std::fs::File::open(parent).ok())
    {
        let _ = parent.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn starts(path: &Path) -> Starts {
        let starts = Starts::new();
        starts.guard(path.to_path_buf());
        starts
    }

    #[test]
    fn the_guard_file_is_there_from_the_first_driver_call_to_the_first_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = starts(&path);
        assert!(!starts.frame());
        assert!(!path.exists());

        starts.begin();
        assert!(path.exists());
        starts.returned();
        assert!(path.exists(), "the driver returning is not a frame");
        assert!(starts.frame(), "the first frame of the start");
        assert!(path.exists(), "drawn is not presented");
        starts.finish();
        assert!(!path.exists());
        assert!(!starts.frame(), "later frames belong to no start");

        // Shown again from the background, and hidden before its first frame.
        starts.begin();
        starts.returned();
        assert!(path.exists());
        starts.finish();
        assert!(!path.exists());
    }

    #[test]
    fn the_guard_file_stays_until_the_painter_for_messages_is_built() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = starts(&path);
        starts.begin();
        starts.frame();
        starts.building();
        starts.finish();
        assert!(path.exists(), "the driver can still end the process");
        // The window works, so nothing times the build or waits for it.
        assert_eq!(starts.state().watched, None);
        assert!(!starts.frame());

        // Hidden and shown again meanwhile: that start is guarded as well.
        starts.begin();
        starts.built();
        assert!(path.exists());
        starts.finish();
        assert!(!path.exists());

        // One that begins later writes the file again.
        starts.building();
        assert!(path.exists());
        starts.built();
        assert!(!path.exists());
    }

    #[test]
    fn an_app_that_ends_during_a_build_takes_its_guard_file_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        for panicking in [false, true] {
            let starts = starts(&path);
            starts.begin();
            starts.building();
            starts.finish();
            starts.end(panicking);
            assert!(!path.exists());
            assert_eq!(starts.state().builds, 1, "the process ends at once");
            starts.built();
            assert!(!path.exists());
        }
    }

    #[test]
    fn a_build_that_never_returns_keeps_the_guard_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = starts(&path);
        let (limit, tick) = (Duration::from_millis(60), Duration::from_millis(10));
        std::thread::scope(|scope| {
            let watchdog = scope.spawn(|| starts.overdue(limit, tick));
            let stuck = || {
                while !starts.state().build_stuck {
                    std::thread::sleep(tick);
                }
            };
            starts.begin();
            starts.building();
            starts.finish();
            stuck();
            assert!(!starts.state().failed, "the window works, so the app stays");

            // It was only slow.
            starts.built();
            assert!(!path.exists());

            starts.building();
            assert!(!starts.state().build_stuck);
            stuck();
            starts.end(false);
            assert!(path.exists());

            // Ends the watchdog of this test.
            starts.guard(path.clone());
            starts.begin();
            watchdog.join().unwrap();
        });
    }

    #[test]
    fn cpu_mode_writes_no_guard_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = Starts::new();
        assert_eq!(starts.begin(), None);
        assert!(!starts.frame());
        assert!(!starts.refuse("no window".into()));
        starts.end(false);
        assert!(!path.exists());
        assert!(starts.state().watched.is_none());
    }

    #[test]
    fn only_the_calls_into_the_driver_are_watched() {
        let dir = tempfile::tempdir().unwrap();
        let starts = starts(&guard_path(dir.path()));
        assert_eq!(starts.state().watched, None);
        let asked = starts.begin().unwrap();
        assert_eq!(starts.state().watched, Some(asked));
        // The event loop has not created the window yet, and the UI thread
        // shows that it runs: the wait starts anew.
        let waiting = starts.alive(asked).unwrap();
        assert_ne!(waiting, asked);
        assert_eq!(starts.state().watched, Some(waiting));
        // A beat of an earlier request changes nothing.
        assert_eq!(starts.alive(asked), None);
        assert_eq!(starts.state().watched, Some(waiting));
        starts.returned();
        // Between the window and its first frame the app can wait for as
        // long as the window is covered.
        assert_eq!(starts.state().watched, None);
        assert_eq!(starts.alive(waiting), None);
        assert_eq!(starts.state().watched, None);
        assert!(starts.frame());
        let drawn = starts.state().watched;
        assert!(drawn.is_some() && drawn != Some(waiting));
        starts.finish();
        assert_eq!(starts.state().watched, None);
    }

    #[test]
    fn an_app_that_ends_in_order_takes_its_guard_file_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = starts(&path);
        starts.begin();
        starts.returned();
        starts.end(false);
        assert!(!path.exists());
        assert!(!starts.state().failed);
    }

    #[test]
    fn a_panic_before_the_first_frame_is_a_failed_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = starts(&path);
        starts.begin();
        starts.end(true);
        assert!(path.exists());
        assert!(starts.state().failed);

        // After the first frame it is the app's own, and says nothing about
        // the GPU.
        let later = self::starts(&path);
        later.begin();
        assert!(later.frame());
        later.finish();
        later.end(true);
        assert!(!path.exists());
        assert!(!later.state().failed);
    }

    #[test]
    fn a_call_that_does_not_return_in_time_is_a_failed_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = starts(&path);
        let limit = Duration::from_millis(60);
        let started = Instant::now();
        std::thread::scope(|scope| {
            let watchdog = scope.spawn(|| starts.overdue(limit, Duration::from_millis(10)));
            starts.begin();
            watchdog.join().unwrap();
        });
        assert!(started.elapsed() >= limit);
        assert!(starts.state().failed);
        // The stuck call returning late changes nothing: the guard file is
        // there for the next launch.
        starts.returned();
        starts.finish();
        starts.end(false);
        assert!(path.exists());
    }

    #[test]
    fn a_refused_start_is_not_a_failed_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = guard_path(dir.path());
        let starts = starts(&path);
        starts.begin();
        assert!(starts.refuse("no adapter".into()));
        assert!(starts.refuse("later".into()));
        assert_eq!(starts.state().error.as_deref(), Some("no adapter"));
        starts.end(false);
        assert!(!path.exists(), "the next launch tries the GPU again");
    }

    #[test]
    fn a_sleeping_computer_does_not_count_as_a_hung_driver() {
        assert_eq!(counted(Duration::from_millis(1000), TICK), TICK);
        assert_eq!(
            counted(Duration::from_millis(1003), TICK),
            Duration::from_millis(1003)
        );
        assert_eq!(counted(Duration::from_secs(8 * 3600), TICK), TICK * 2);
    }
}
