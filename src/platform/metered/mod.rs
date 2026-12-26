//! What the system tells of the device's network and its sleep, for the
//! core (`flectar_mail_core::connectivity`). Whether the connection costs by
//! the byte (#253) comes on Windows from the connection's data plan, on macOS
//! and iOS from an expensive path or Low Data Mode, on Android from its
//! connectivity manager, on HarmonyOS from Network Kit, and on Linux from the
//! desktop portal's network monitor or NetworkManager. All but HarmonyOS also
//! tell whether there is a network. Each watcher reports the answer at once
//! and again whenever it changes.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(linux_desktop)]
mod linux;
#[cfg(target_env = "ohos")]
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
        linux::watch(reported, woke, runtime);
        true
    }
    #[cfg(target_os = "windows")]
    {
        let _ = runtime;
        windows::watch(reported, woke);
        true
    }
    #[cfg(target_vendor = "apple")]
    {
        let _ = runtime;
        apple::watch(reported, woke);
        true
    }
    #[cfg(target_os = "android")]
    {
        let _ = (woke, runtime);
        android::watch(reported)
    }
    #[cfg(target_env = "ohos")]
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

/// What the connection costs now, on a system that tells of its network only
/// while the app is in front, for a check in the background.
#[cfg_attr(not(background_checks), allow(dead_code))]
pub(crate) fn cost() -> Option<Report> {
    #[cfg(target_os = "android")]
    {
        android::cost()
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

/// For a watcher that only learns whether the connection is metered.
#[cfg(target_env = "ohos")]
fn metered_alone(reported: impl Fn(Report)) -> impl Fn(bool) {
    move |metered| {
        reported(Report {
            metered: Some(metered),
            ..Report::default()
        });
    }
}
