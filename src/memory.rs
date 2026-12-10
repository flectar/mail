//! Hand freed memory back to the operating system.
//!
//! Allocators keep freed pages for later allocations, so resident memory stays
//! at the peak of the last burst of work. The app returns those pages only at
//! explicit idle boundaries (a finished sync, the window going still after
//! input or painting, leaving a product, the window going to the tray) and
//! when the operating system reports memory pressure, never on a periodic
//! timer.

use std::{
    cell::RefCell,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

#[cfg(linux_desktop)]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// How hard the operating system asks for memory back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MemoryPressure {
    /// Free what is cheap to rebuild: caches and pixels that are off screen.
    Moderate,
    /// Free everything that isn't on screen, and purge the allocator as far
    /// as it goes.
    Critical,
}

/// Repeats at the same level within this time are merged. Systems repeat a
/// signal while pressure lasts (low-memory-monitor and GLib every 15 s), and
/// some report several levels for one event.
const REPEAT_INTERVAL: Duration = Duration::from_secs(15);

/// How long overscan stays off after a signal. Linux, Android and iOS never
/// report that pressure is over.
pub(crate) const PRESSURE_WINDOW: Duration = Duration::from_secs(20);

static LAST_SIGNAL: Mutex<Option<(Instant, MemoryPressure)>> = Mutex::new(None);

/// What the UI thread frees under pressure.
type PressureRelease = Box<dyn Fn(MemoryPressure)>;

thread_local! {
    static RELEASE: RefCell<Option<PressureRelease>> = const { RefCell::new(None) };
}

/// Handle a signal unless the same or a stronger one was handled recently.
fn should_handle(
    last: Option<(Instant, MemoryPressure)>,
    now: Instant,
    level: MemoryPressure,
) -> bool {
    last.is_none_or(|(at, previous)| {
        level > previous || now.saturating_duration_since(at) >= REPEAT_INTERVAL
    })
}

/// Register, on the UI thread, how the app frees memory under pressure.
pub(crate) fn on_memory_pressure(release: impl Fn(MemoryPressure) + 'static) {
    RELEASE.with_borrow_mut(|current| *current = Some(Box::new(release)));
}

/// Report memory pressure from the operating system. Callable from any
/// thread; the work runs on the UI thread and the runtime, so platform
/// callbacks return at once.
pub(crate) fn memory_pressure(level: MemoryPressure) {
    {
        let mut last = LAST_SIGNAL.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if !should_handle(*last, now, level) {
            return;
        }
        *last = Some((now, level));
    }
    let _ = slint::invoke_from_event_loop(move || {
        RELEASE.with_borrow(|release| {
            if let Some(release) = release {
                release(level);
            }
        });
    });
}

/// libdispatch's `DISPATCH_MEMORYPRESSURE_*` flags.
#[cfg(any(test, target_os = "macos"))]
const DISPATCH_NORMAL: usize = 0x01;
#[cfg(any(test, target_os = "macos"))]
const DISPATCH_WARN: usize = 0x02;
#[cfg(any(test, target_os = "macos"))]
const DISPATCH_CRITICAL: usize = 0x04;

/// libdispatch merges the flags of events it hasn't delivered yet, so the
/// strongest level present wins. `NORMAL` alone means pressure is over.
#[cfg(any(test, target_os = "macos"))]
fn dispatch_pressure(flags: usize) -> Option<MemoryPressure> {
    if flags & DISPATCH_CRITICAL != 0 {
        Some(MemoryPressure::Critical)
    } else if flags & DISPATCH_WARN != 0 {
        Some(MemoryPressure::Moderate)
    } else {
        None
    }
}

/// Start listening to the system's memory-pressure signal. Android and
/// OpenHarmony forward theirs from the activity or ability as they arrive.
pub(crate) fn watch_pressure(runtime: &tokio::runtime::Handle) {
    #[cfg(linux_desktop)]
    linux::watch(runtime);
    #[cfg(not(linux_desktop))]
    let _ = runtime;
    #[cfg(target_os = "macos")]
    macos::watch();
    #[cfg(target_os = "windows")]
    windows::watch();
    #[cfg(mobile)]
    crate::platform::watch_memory_pressure();
}

/// Return already-free allocator pages to the operating system. Live
/// allocations are untouched, so this is safe while the window is visible.
pub(crate) fn release_free_heap() {
    release_heap(MemoryPressure::Moderate);
}

/// How long the window must go without input, and the email reader without
/// painting, before the memory that work freed is returned. A few seconds
/// keep the trims apart while the window is in use; Cinnamon's background
/// daemon trims 3 s after its last draw.
const UI_IDLE_DELAY: Duration = Duration::from_secs(3);

thread_local! {
    /// Restarted by every call to [`release_free_heap_when_idle`].
    static UI_IDLE: slint::Timer = slint::Timer::default();
    static IDLE_RELEASE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Register, on the UI thread, the working memory the app frees once the
/// window goes idle: what the next input or paint can allocate again.
pub(crate) fn on_ui_idle(release: impl Fn() + 'static) {
    IDLE_RELEASE.with_borrow_mut(|current| *current = Some(Box::new(release)));
}

/// Return free heap pages once the window has gone [`UI_IDLE_DELAY`] without
/// input or painting. Call on the UI thread after either; every call restarts
/// the countdown, so scrolling and typing pay nothing until they stop.
pub(crate) fn release_free_heap_when_idle() {
    UI_IDLE.with(|timer| {
        timer.start(
            slint::TimerMode::SingleShot,
            UI_IDLE_DELAY,
            release_after_ui_work,
        );
    });
}

/// Return what the allocator keeps after a burst of UI work: scrolling
/// through a message leaves about half a MiB. glibc keeps freed chunks inside
/// its heap until `malloc_trim`, the magazine allocator of macOS 15 and Intel
/// Macs keeps freed pages until relief (xzone returns them itself), and scudo
/// releases only while the app keeps freeing. Windows heaps decommit free
/// blocks on their own, so the heap optimization stays with the rarer releases.
/// The [`on_ui_idle`] release runs first, so the trim returns its pages too.
fn release_after_ui_work() {
    IDLE_RELEASE.with_borrow(|release| {
        if let Some(release) = release {
            release();
        }
    });
    #[cfg(mobile)]
    crate::platform::purge_allocator(Purge::Fast);
    #[cfg(glibc)]
    trim_heap();
    #[cfg(target_os = "macos")]
    relieve_malloc_zones();
}

/// How much work an allocator purge may do.
#[cfg(mobile)]
#[derive(Clone, Copy)]
pub(crate) enum Purge {
    /// Bounded, for frequent use.
    Fast,
    /// Every free page.
    Normal,
    /// Every free page and the thread caches, however long that takes.
    All,
}

/// Return free allocator pages, as far as `level` asks.
pub(crate) fn release_heap(level: MemoryPressure) {
    #[cfg(mobile)]
    crate::platform::purge_allocator(match level {
        MemoryPressure::Moderate => Purge::Normal,
        MemoryPressure::Critical => Purge::All,
    });
    #[cfg(not(mobile))]
    let _ = level;
    #[cfg(glibc)]
    trim_heap();
    #[cfg(target_os = "macos")]
    relieve_malloc_zones();
    #[cfg(target_os = "windows")]
    optimize_heaps();
}

#[cfg(glibc)]
fn trim_heap() {
    // SAFETY: malloc_trim only releases free heap pages; no pointers change.
    unsafe {
        libc::malloc_trim(0);
    }
    keep_heap_in_small_pages();
}

/// Keep the kernel from bringing the trimmed pages back.
///
/// Where transparent huge pages are on for every program, as Debian, Arch
/// and openSUSE ship them, the kernel's khugepaged thread goes round the
/// running programs and turns each stretch of memory the size of a huge page,
/// 2 MiB on most machines, with even one page in use into a single huge page.
/// On the heap that makes every page `malloc_trim` returned resident again:
/// after a first sync it took private memory from 19.8 back to 23.7 MiB while
/// the app sat idle. Asking for small pages on the heap stops that. The
/// switch for a whole process, `PR_SET_THP_DISABLE`, would pass to every
/// program the app starts, a browser or a document viewer among them.
///
/// The request stays with the memory it was made for and not with what the
/// heap grows by later, so it is made again after every trim.
#[cfg(glibc)]
fn keep_heap_in_small_pages() {
    let Some(start) = heap_start() else {
        return;
    };
    // SAFETY: sbrk(0) only reads where the heap ends. The advice covers the
    // heap's own pages and changes how the kernel backs them, never what they
    // hold.
    unsafe {
        let end = libc::sbrk(0) as usize;
        if end != usize::MAX && end > start {
            libc::madvise(
                start as *mut libc::c_void,
                end - start,
                libc::MADV_NOHUGEPAGE,
            );
        }
    }
}

/// Where the heap starts: the first mapping the kernel lists as `[heap]`.
#[cfg(glibc)]
fn heap_start() -> Option<usize> {
    use std::io::{BufRead, BufReader};
    static START: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        let maps = std::fs::File::open("/proc/self/maps").ok()?;
        BufReader::new(maps)
            .lines()
            .map_while(Result::ok)
            .find(|line| line.ends_with("[heap]"))
            .and_then(|line| usize::from_str_radix(line.split('-').next()?, 16).ok())
    })
}

#[cfg(target_os = "macos")]
fn relieve_malloc_zones() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: a null zone asks every malloc zone to release free pages.
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

#[cfg(target_os = "windows")]
fn optimize_heaps() {
    use windows_sys::Win32::System::{
        Memory::{HeapOptimizeResources, HeapSetInformation},
        SystemServices::{
            HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION,
        },
    };
    let information = HEAP_OPTIMIZE_RESOURCES_INFORMATION {
        Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
        Flags: 0,
    };
    // SAFETY: a null heap handle asks every heap of this process to decommit
    // its free cached memory. The structure outlives the call and its size is
    // passed with it.
    unsafe {
        HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            (&raw const information).cast(),
            size_of::<HEAP_OPTIMIZE_RESOURCES_INFORMATION>(),
        );
    }
}

/// Move this process's pages out of its working set, which is what Task
/// Manager reports. Only for a window that is hidden or stays minimized:
/// pages in use fault back in on the next interaction.
#[cfg(target_os = "windows")]
pub(crate) fn trim_working_set() {
    use windows_sys::Win32::System::{
        Memory::SetProcessWorkingSetSizeEx, Threading::GetCurrentProcess,
    };
    // SAFETY: this acts on the current process's own working set only.
    // Trimmed pages go to the standby list and fault back cheaply.
    unsafe {
        SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DISPATCH_CRITICAL, DISPATCH_NORMAL, DISPATCH_WARN, MemoryPressure, REPEAT_INTERVAL,
        UI_IDLE, UI_IDLE_DELAY, dispatch_pressure, on_ui_idle, release_free_heap_when_idle,
        should_handle,
    };
    use std::{
        cell::Cell,
        rc::Rc,
        time::{Duration, Instant},
    };

    #[test]
    fn repeats_are_merged_unless_stronger() {
        let start = Instant::now();
        let moderate = Some((start, MemoryPressure::Moderate));
        assert!(should_handle(None, start, MemoryPressure::Moderate));
        assert!(!should_handle(
            moderate,
            start + Duration::from_secs(1),
            MemoryPressure::Moderate
        ));
        assert!(should_handle(
            moderate,
            start + Duration::from_secs(1),
            MemoryPressure::Critical
        ));
        assert!(should_handle(
            moderate,
            start + REPEAT_INTERVAL,
            MemoryPressure::Moderate
        ));
        let critical = Some((start, MemoryPressure::Critical));
        assert!(!should_handle(
            critical,
            start + Duration::from_secs(5),
            MemoryPressure::Moderate
        ));
        assert!(should_handle(
            critical,
            start + REPEAT_INTERVAL,
            MemoryPressure::Moderate
        ));
    }

    #[test]
    fn dispatch_flags_take_the_strongest_level() {
        assert_eq!(dispatch_pressure(DISPATCH_NORMAL), None);
        assert_eq!(
            dispatch_pressure(DISPATCH_WARN),
            Some(MemoryPressure::Moderate)
        );
        assert_eq!(
            dispatch_pressure(DISPATCH_WARN | DISPATCH_NORMAL),
            Some(MemoryPressure::Moderate)
        );
        assert_eq!(
            dispatch_pressure(DISPATCH_CRITICAL | DISPATCH_WARN),
            Some(MemoryPressure::Critical)
        );
    }

    /// Timers only, on a clock the test moves.
    struct Clock(Rc<Cell<Duration>>);

    impl slint::platform::Platform for Clock {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Err(slint::PlatformError::NoPlatform)
        }

        fn duration_since_start(&self) -> Duration {
            self.0.get()
        }
    }

    #[test]
    fn activity_postpones_the_idle_release() {
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Clock(clock.clone()))).unwrap();
        let advance = |by: Duration| {
            clock.set(clock.get() + by);
            slint::platform::update_timers_and_animations();
        };
        let pending = || UI_IDLE.with(slint::Timer::running);
        let released = Rc::new(Cell::new(0));
        on_ui_idle({
            let released = released.clone();
            move || released.set(released.get() + 1)
        });

        release_free_heap_when_idle();
        advance(UI_IDLE_DELAY / 2);
        release_free_heap_when_idle();
        advance(UI_IDLE_DELAY / 2);
        assert!(pending(), "more activity restarts the countdown");
        assert_eq!(released.get(), 0);
        advance(UI_IDLE_DELAY / 2);
        assert!(!pending(), "the release runs once the window stays idle");
        assert_eq!(released.get(), 1, "the app's idle release runs with it");
    }

    /// The kernel lists the request as `nh` among a mapping's flags.
    #[cfg(glibc)]
    #[test]
    fn a_trim_asks_for_small_pages_on_the_heap() {
        // A kernel built without transparent huge pages refuses the request.
        if !std::path::Path::new("/sys/kernel/mm/transparent_hugepage/enabled").exists() {
            return;
        }
        super::trim_heap();
        let mappings = std::fs::read_to_string("/proc/self/smaps").unwrap();
        // What the heap grows by after the trim is a mapping of its own, so
        // only the first one is sure to carry the request.
        let heap = mappings.split("[heap]").nth(1).expect("no heap mapping");
        let flags = heap
            .lines()
            .find(|line| line.starts_with("VmFlags:"))
            .expect("no flags for the heap mapping");
        assert!(flags.split_whitespace().any(|flag| flag == "nh"), "{flags}");
    }
}
