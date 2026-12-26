//! The network on macOS and iOS, and waking on macOS. Network.framework's
//! path monitor tells whether there is a network and whether it is metered
//! (#253): it counts a path as expensive on cellular data or a phone's
//! hotspot, and as constrained in Low Data Mode. Either one is metered, as
//! Apple's own downloads treat them. On iOS the app comes back to the front
//! instead of waking.

use super::Report;
use block2::RcBlock;
use std::ffi::{c_char, c_int, c_void};

type PathMonitor = *mut c_void;
type Path = *mut c_void;
type Queue = *mut c_void;

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_path_monitor_create() -> PathMonitor;
    fn nw_path_monitor_set_queue(monitor: PathMonitor, queue: Queue);
    fn nw_path_monitor_set_update_handler(
        monitor: PathMonitor,
        handler: &block2::Block<dyn Fn(Path)>,
    );
    fn nw_path_monitor_start(monitor: PathMonitor);
    fn nw_path_get_status(path: Path) -> c_int;
    fn nw_path_is_expensive(path: Path) -> bool;
    fn nw_path_is_constrained(path: Path) -> bool;
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: *mut c_void) -> Queue;
}

/// `nw_path_status_t`: the path can be used, or could be once a connection
/// asks for it, as with a VPN on demand. 2 is one that can't, and 0 one that
/// was never evaluated.
const SATISFIED: c_int = 1;
const SATISFIABLE: c_int = 3;

pub(super) fn watch(
    reported: impl Fn(Report) + Send + Sync + 'static,
    woke: impl Fn() + Send + Sync + 'static,
) {
    #[cfg(target_os = "macos")]
    follow_waking(woke);
    #[cfg(not(target_os = "macos"))]
    let _ = woke;
    // SAFETY: Network.framework and libdispatch are thread safe; the monitor
    // copies the handler block, and the monitor and its queue are kept for
    // the life of the app, as watching never stops.
    unsafe {
        let monitor = nw_path_monitor_create();
        if monitor.is_null() {
            return;
        }
        let queue =
            dispatch_queue_create(c"com.flectar.mail.metered".as_ptr(), std::ptr::null_mut());
        let handler = RcBlock::new(move |path: Path| {
            let status = nw_path_get_status(path);
            let available = status == SATISFIED || status == SATISFIABLE;
            // Without a network, nothing is known of what the next one costs.
            let metered = nw_path_is_expensive(path) || nw_path_is_constrained(path);
            reported(Report {
                available: Some(available),
                metered: available.then_some(metered),
                network: None,
            });
        });
        nw_path_monitor_set_update_handler(monitor, &handler);
        nw_path_monitor_set_queue(monitor, queue);
        nw_path_monitor_start(monitor);
    }
}

/// Call `woke` each time the Mac wakes from sleep.
#[cfg(target_os = "macos")]
fn follow_waking(woke: impl Fn() + Send + Sync + 'static) {
    use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
    use objc2_foundation::NSNotification;
    use std::ptr::NonNull;

    let block = RcBlock::new(move |_: NonNull<NSNotification>| woke());
    // AppKit posts it on the workspace's own notification center.
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: the name is AppKit's own constant, and the block may run on
    // whichever thread posts.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidWakeNotification),
            None,
            None,
            &block,
        )
    };
    // The observer lasts as long as the app.
    std::mem::forget(observer);
}
