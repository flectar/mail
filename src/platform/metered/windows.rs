//! The network and waking on Windows. The connection to the Internet tells
//! whether it is metered (#253) by its cost: a fixed or variable data plan,
//! roaming, or a plan over its limit counts, as Microsoft's guidance for
//! apps that download in the background has it.

use super::Report;
use std::ffi::c_void;
use std::sync::PoisonError;
use windows::Networking::Connectivity::{
    ConnectionProfile, NetworkConnectivityLevel, NetworkCostType, NetworkInformation,
    NetworkStatusChangedEventHandler,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Power::{
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification,
};
use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC};

pub(super) fn watch(
    reported: impl Fn(Report) + Send + Sync + 'static,
    woke: impl Fn() + Send + Sync + 'static,
) {
    follow_waking(Box::new(woke));
    let started = std::thread::Builder::new()
        .name("metered".into())
        .spawn(move || {
            // SAFETY: called once on this new thread, before any other COM
            // use on it. The system calls the handler on its own threads.
            let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if let Err(error) = joined.ok() {
                tracing::warn!(%error, "the network can't be read");
                return;
            }
            // Windows may call the handler again before it returned, and an
            // older answer must not come after a newer one.
            let tell = std::sync::Arc::new(std::sync::Mutex::new(move || reported(now())));
            let on_change = std::sync::Arc::clone(&tell);
            let handler = NetworkStatusChangedEventHandler::new(move |_| {
                on_change.lock().unwrap_or_else(PoisonError::into_inner)();
                Ok(())
            });
            // Followed first, so that no change goes unseen in between.
            let followed = NetworkInformation::NetworkStatusChanged(&handler);
            tell.lock().unwrap_or_else(PoisonError::into_inner)();
            if let Err(error) = followed {
                tracing::warn!(%error, "changes to the network won't be followed");
                return;
            }
            // The thread stays in the apartment the handler was registered
            // from, for the life of the app.
            loop {
                std::thread::park();
            }
        });
    if let Err(error) = started {
        tracing::warn!(%error, "the network can't be watched");
    }
}

/// The connection to the Internet now. Without one, nothing is known of what
/// the next one costs.
fn now() -> Report {
    let connected = NetworkInformation::GetInternetConnectionProfile()
        .ok()
        .filter(|profile| {
            profile
                .GetNetworkConnectivityLevel()
                .is_ok_and(|level| level != NetworkConnectivityLevel::None)
        });
    Report {
        available: Some(connected.is_some()),
        metered: connected.as_ref().and_then(metered),
        network: connected.as_ref().and_then(network),
    }
}

/// `None` when Windows doesn't say, so that what it said before holds.
fn metered(profile: &ConnectionProfile) -> Option<bool> {
    let cost = profile.GetConnectionCost().ok()?;
    let kind = cost.NetworkCostType().ok()?;
    Some(
        kind == NetworkCostType::Fixed
            || kind == NetworkCostType::Variable
            || cost.Roaming().unwrap_or(false)
            || cost.OverDataLimit().unwrap_or(false),
    )
}

/// Windows' identifier of the network, folded to a number.
fn network(profile: &ConnectionProfile) -> Option<u64> {
    let id = profile
        .NetworkAdapter()
        .and_then(|adapter| adapter.NetworkItem())
        .and_then(|network| network.NetworkId())
        .ok()?
        .to_u128();
    #[expect(clippy::cast_possible_truncation, reason = "both halves are folded in")]
    Some((id >> 64) as u64 ^ id as u64)
}

type Woke = Box<dyn Fn() + Send + Sync>;

/// Call `woke` each time the computer resumes, from sleep and from modern
/// standby.
fn follow_waking(woke: Woke) {
    // Windows keeps the pointers, and the app follows for as long as it runs.
    let parameters = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
        Callback: Some(power_changed),
        Context: Box::into_raw(Box::new(woke)).cast(),
    }));
    let mut registration = std::ptr::null_mut();
    // SAFETY: with DEVICE_NOTIFY_CALLBACK the recipient is a pointer to the
    // parameters, which are never freed, as is what they point to.
    let registered = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            HANDLE(std::ptr::from_mut(parameters).cast()),
            &raw mut registration,
        )
    };
    if let Err(error) = registered.ok() {
        tracing::warn!(%error, "waking from sleep won't be noticed");
    }
}

/// Windows sends `PBT_APMRESUMEAUTOMATIC` every time the system resumes, and
/// `PBT_APMRESUMESUSPEND` after it only when a person woke it.
unsafe extern "system" fn power_changed(
    context: *const c_void,
    kind: u32,
    _setting: *const c_void,
) -> u32 {
    if kind == PBT_APMRESUMEAUTOMATIC {
        // SAFETY: `follow_waking` passed a `Woke` that is never freed.
        let woke = unsafe { &*context.cast::<Woke>() };
        woke();
    }
    0
}
