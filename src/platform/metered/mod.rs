//! What the system tells of the device's network and its sleep, for the
//! core (`flectar_mail_core::connectivity`). Whether the connection costs by
//! the byte (#253) comes on Windows from the connection's data plan, on macOS
//! and iOS from an expensive path or Low Data Mode, on Android from its
//! connectivity manager, on HarmonyOS from Network Kit, and on Linux from the
//! desktop portal's network monitor or NetworkManager. All but HarmonyOS also
//! tell whether there is a network. Each watcher reports the answer at once
//! and again whenever it changes.

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(linux_desktop)]
mod linux;
#[cfg(any(target_os = "android", target_env = "ohos"))]
mod polled;
#[cfg(target_os = "windows")]
mod windows;

use flectar_mail_core::connectivity::Report;

/// Start watching, passing each answer to `reported`, and to `woke` that the
/// device woke from sleep, where the system tells. Whether this platform can
/// tell a metered connection; where it can't, none counts as metered.
pub(crate) fn watch(
    reported: impl Fn(Report) + Send + Sync + 'static,
    woke: impl Fn() + Send + Sync + 'static,
    runtime: &tokio::runtime::Handle,
) -> bool {
    #[cfg(linux_desktop)]
    {
        let _ = woke;
        linux::watch(metered_alone(reported), runtime);
        true
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (woke, runtime);
        windows::watch(metered_alone(reported));
        true
    }
    #[cfg(target_vendor = "apple")]
    {
        let _ = (woke, runtime);
        apple::watch(metered_alone(reported));
        true
    }
    #[cfg(any(target_os = "android", target_env = "ohos"))]
    {
        let _ = woke;
        polled::watch(metered_alone(reported), runtime)
    }
    #[cfg(not(any(
        linux_desktop,
        target_os = "windows",
        target_vendor = "apple",
        target_os = "android",
        target_env = "ohos"
    )))]
    {
        let _ = (reported, woke, runtime);
        false
    }
}

/// For a watcher that only learns whether the connection is metered.
#[allow(dead_code, reason = "not every system needs it")]
fn metered_alone(reported: impl Fn(Report)) -> impl Fn(bool) {
    move |metered| {
        reported(Report {
            metered: Some(metered),
            ..Report::default()
        });
    }
}
