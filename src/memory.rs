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
const PRESSURE_WINDOW: Duration = Duration::from_secs(20);

static LAST_SIGNAL: Mutex<Option<(Instant, MemoryPressure)>> = Mutex::new(None);

/// What the UI thread frees under pressure, and how long overscan stays off
/// afterwards.
type PressureRelease = Box<dyn Fn(MemoryPressure, Duration)>;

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
pub(crate) fn on_memory_pressure(release: impl Fn(MemoryPressure, Duration) + 'static) {
    RELEASE.with_borrow_mut(|current| *current = Some(Box::new(release)));
}

/// The window stays hidden: free, on the UI thread, what pressure would. The
/// window paints as always once it shows again.
pub(crate) fn release_while_hidden() {
    RELEASE.with_borrow(|release| {
        if let Some(release) = release {
            release(MemoryPressure::Moderate, Duration::ZERO);
        }
    });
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
                release(level, PRESSURE_WINDOW);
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

/// Whether a window was used since [`take_used`] last asked.
#[cfg(desktop)]
static USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// When a window was last used, or [`unused_for`] first asked.
#[cfg(desktop)]
static LAST_USED: Mutex<Option<Instant>> = Mutex::new(None);

/// A window's event, other than a repaint: what it freed is returned once the
/// windows go still, and what was read for it can fill the page caches.
#[cfg(desktop)]
pub(crate) fn window_used() {
    USED.store(true, std::sync::atomic::Ordering::Relaxed);
    *LAST_USED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    release_free_heap_when_idle();
}

/// Whether a window was used since the last call. On phones no window's event
/// comes here, so there one always may have been.
pub(crate) fn take_used() -> bool {
    #[cfg(desktop)]
    {
        USED.swap(false, std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(desktop))]
    {
        true
    }
}

/// How long no window was used: no key, no click, no touch and no move of the
/// pointer. `None` on phones, for the reason [`take_used`] gives.
pub(crate) fn unused_for() -> Option<Duration> {
    #[cfg(desktop)]
    {
        let mut last = LAST_USED.lock().unwrap_or_else(PoisonError::into_inner);
        Some(last.get_or_insert_with(Instant::now).elapsed())
    }
    #[cfg(not(desktop))]
    {
        None
    }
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
    // SAFETY: sbrk(0) only reads where the heap ends.
    let end = unsafe { libc::sbrk(0) } as usize;
    if end != usize::MAX {
        ask_for_small_pages(start, end);
    }
}

/// Ask for small pages on the whole huge pages between `start` and `end`.
///
/// The kernel rebuilds nothing less than a whole huge page inside one
/// mapping, so the heap's two ends need no request, and the one at the top is
/// better off without. A request splits the heap into mappings, and what the
/// heap grows by above a mapping that has one can never join it: with every
/// page asked for, 60 rounds of new mail and clicks took the heap from 3
/// mappings to 12. With the top left alone the heap grows inside its last
/// mapping and stayed in three.
#[cfg(glibc)]
fn ask_for_small_pages(start: usize, end: usize) {
    let Some(pages) = whole_huge_pages(start, end, huge_page_size()) else {
        return;
    };
    // SAFETY: the advice changes how the kernel backs these pages, never what
    // they hold.
    unsafe {
        libc::madvise(
            pages.start as *mut libc::c_void,
            pages.len(),
            libc::MADV_NOHUGEPAGE,
        );
    }
}

/// The whole huge pages between `start` and `end`, if there are any.
#[cfg(glibc)]
fn whole_huge_pages(start: usize, end: usize, huge: usize) -> Option<std::ops::Range<usize>> {
    let first = start.checked_next_multiple_of(huge)?;
    let last = end / huge * huge;
    (first < last).then_some(first..last)
}

/// The size of a huge page: the memory one page of page-table entries maps,
/// 2 MiB with 4 KiB pages. The kernel's own figure is under `/sys/kernel/mm`,
/// which a Flatpak sandbox hides.
#[cfg(glibc)]
fn huge_page_size() -> usize {
    // SAFETY: sysconf only reads a constant.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    page * (page / size_of::<u64>())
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
        should_handle, take_used, unused_for, window_used,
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

        take_used();
        release_free_heap_when_idle();
        advance(UI_IDLE_DELAY / 2);
        release_free_heap_when_idle();
        // Repaints call it too.
        assert!(!take_used(), "only a window's events count as use");
        advance(UI_IDLE_DELAY / 2);
        assert!(pending(), "more activity restarts the countdown");
        assert_eq!(released.get(), 0);
        advance(UI_IDLE_DELAY / 2);
        assert!(!pending(), "the release runs once the window stays idle");
        assert_eq!(released.get(), 1, "the app's idle release runs with it");

        window_used();
        assert!(pending());
        assert!(take_used() && !take_used());

        let rested = Duration::from_millis(20);
        std::thread::sleep(rested);
        assert!(unused_for().unwrap() >= rested);
        let before = Instant::now();
        window_used();
        assert!(unused_for().unwrap() <= before.elapsed());
    }

    /// Where the kernel keeps its huge page settings.
    #[cfg(glibc)]
    const HUGE_PAGES: &str = "/sys/kernel/mm/transparent_hugepage";

    #[cfg(glibc)]
    #[test]
    fn only_whole_huge_pages_are_asked_for() {
        use super::whole_huge_pages;
        const HUGE: usize = 2 << 20;
        assert_eq!(
            whole_huge_pages(HUGE - 4096, 3 * HUGE + 4096, HUGE),
            Some(HUGE..3 * HUGE)
        );
        assert_eq!(whole_huge_pages(HUGE, 2 * HUGE, HUGE), Some(HUGE..2 * HUGE));
        assert_eq!(whole_huge_pages(HUGE + 4096, 3 * HUGE - 4096, HUGE), None);
        assert_eq!(whole_huge_pages(HUGE, 2 * HUGE - 4096, HUGE), None);
        assert_eq!(whole_huge_pages(usize::MAX - 4096, usize::MAX, HUGE), None);
    }

    #[cfg(glibc)]
    #[test]
    fn the_huge_page_size_is_the_kernels() {
        // Where a sandbox hides the kernel's figure there is nothing to compare.
        let Ok(size) = std::fs::read_to_string(format!("{HUGE_PAGES}/hpage_pmd_size")) else {
            return;
        };
        assert_eq!(
            super::huge_page_size(),
            size.trim().parse::<usize>().unwrap()
        );
    }

    /// The kernel lists the request as `nh` among a mapping's flags.
    #[cfg(glibc)]
    #[test]
    fn the_kernel_takes_the_request_for_whole_huge_pages() {
        // A kernel built without transparent huge pages refuses the request.
        if !std::path::Path::new(HUGE_PAGES).exists() {
            return;
        }
        let huge = super::huge_page_size();
        // SAFETY: sysconf only reads a constant.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let len = 3 * huge;
        // SAFETY: a new mapping of memory nobody uses, unmapped below.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        assert_ne!(map, libc::MAP_FAILED);
        // A page in from both ends, so neither end is a whole huge page.
        let (start, end) = (map as usize + page, map as usize + len - page);
        let pages = super::whole_huge_pages(start, end, huge).unwrap();
        super::ask_for_small_pages(start, end);

        let mappings = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut asked = Vec::new();
        let mut mapping = 0..0;
        for line in mappings.lines() {
            let bounds = line
                .split(' ')
                .next()
                .and_then(|range| range.split_once('-'));
            if let Some((from, to)) = bounds
                && let Ok(from) = usize::from_str_radix(from, 16)
                && let Ok(to) = usize::from_str_radix(to, 16)
            {
                mapping = from..to;
            } else if line.starts_with("VmFlags:")
                && line.split_whitespace().any(|flag| flag == "nh")
                && mapping.start < end
                && start < mapping.end
            {
                asked.push(mapping.clone());
            }
        }
        // SAFETY: the mapping made above.
        unsafe {
            libc::munmap(map, len);
        }
        assert_eq!(asked, [pages]);
    }
}
