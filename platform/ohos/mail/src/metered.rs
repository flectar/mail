//! Whether HarmonyOS's default network is metered (#253), read through
//! Network Kit's native API: mobile data, or a network the user marked as
//! metered. The call needs `ohos.permission.GET_NETWORK_INFO`, which the
//! system grants at install.
//!
//! `libnet_connection.so` is a system library; the SDK ships a link-time stub.
//! The shared app asks again every quarter minute (`src/platform/metered/`).

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

#[repr(C)]
struct NetConnNetHandle {
    net_id: i32,
}

type OnNetworkAvailable = unsafe extern "C" fn(*mut NetConnNetHandle);
type OnNetCapabilitiesChange = unsafe extern "C" fn(*mut NetConnNetHandle, *mut c_void);
type OnConnectionProperties = unsafe extern "C" fn(*mut NetConnNetHandle, *mut c_void);
type OnNetLost = unsafe extern "C" fn(*mut NetConnNetHandle);
type OnNetUnavailable = unsafe extern "C" fn();
type OnNetBlockStatusChange = unsafe extern "C" fn(*mut NetConnNetHandle, bool);

#[repr(C)]
struct NetConnNetConnCallback {
    on_network_available: Option<OnNetworkAvailable>,
    on_net_capabilities_change: Option<OnNetCapabilitiesChange>,
    on_connection_properties: Option<OnConnectionProperties>,
    on_net_lost: Option<OnNetLost>,
    on_net_unavailable: Option<OnNetUnavailable>,
    on_net_block_status_change: Option<OnNetBlockStatusChange>,
}

#[link(name = "net_connection", kind = "dylib")]
unsafe extern "C" {
    /// `OH_NetConn_IsDefaultNetMetered`: 0 on success, 201 without the
    /// permission.
    fn OH_NetConn_IsDefaultNetMetered(is_metered: *mut i32) -> i32;
    fn OH_NetConn_HasDefaultNet(has_default_net: *mut i32) -> i32;
    fn OH_NetConn_GetDefaultNet(net_handle: *mut NetConnNetHandle) -> i32;
    fn OH_NetConn_RegisterDefaultNetConnCallback(
        callback: *mut NetConnNetConnCallback,
        callback_id: *mut u32,
    ) -> i32;
    fn OH_NetConn_UnregisterNetConnCallback(callback_id: u32) -> i32;
}

static NETWORK_LOGGED: AtomicI32 = AtomicI32::new(0);
static CALLBACK_ID: Mutex<Option<u32>> = Mutex::new(None);
/// Availability, metered flag and network ID sent to the shared watcher.
type NetworkReport = (bool, Option<bool>, Option<u64>);
/// The last report sent to the shared watcher, so only changes are logged.
static LAST_REPORT: Mutex<Option<NetworkReport>> = Mutex::new(None);

static NETWORK_CALLBACK: NetConnNetConnCallback = NetConnNetConnCallback {
    on_network_available: Some(on_network_change),
    on_net_capabilities_change: Some(on_capabilities_change),
    on_connection_properties: Some(on_properties_change),
    on_net_lost: Some(on_network_lost),
    on_net_unavailable: Some(on_network_unavailable),
    on_net_block_status_change: Some(on_block_status_change),
};

unsafe extern "C" fn on_network_change(_handle: *mut NetConnNetHandle) {
    report_current();
}

unsafe extern "C" fn on_capabilities_change(_handle: *mut NetConnNetHandle, _caps: *mut c_void) {
    report_current();
}

unsafe extern "C" fn on_properties_change(_handle: *mut NetConnNetHandle, _props: *mut c_void) {
    report_current();
}

unsafe extern "C" fn on_network_lost(_handle: *mut NetConnNetHandle) {
    report_current();
}

unsafe extern "C" fn on_network_unavailable() {
    report_current();
}

unsafe extern "C" fn on_block_status_change(_handle: *mut NetConnNetHandle, _blocked: bool) {
    report_current();
}

/// Current default network state, sent to the shared connectivity watcher.
fn report_current() {
    let mut has_default = 0i32;
    // SAFETY: both pointers are live writable values during the call.
    let rc = unsafe { OH_NetConn_HasDefaultNet(&mut has_default) };
    if rc != 0 {
        note_network_error(rc);
        return;
    }
    if has_default == 0 {
        publish_network(false, None, None);
        return;
    }
    let mut handle = NetConnNetHandle { net_id: 0 };
    let rc = unsafe { OH_NetConn_GetDefaultNet(&mut handle) };
    let network = (rc == 0)
        .then(|| u64::try_from(handle.net_id.max(0)).ok())
        .flatten();
    if rc != 0 {
        note_network_error(rc);
    }
    let metered = default_net_metered().ok();
    publish_network(true, metered, network);
}

fn publish_network(available: bool, metered: Option<bool>, network: Option<u64>) {
    let current = (available, metered, network);
    let mut last = LAST_REPORT.lock().unwrap_or_else(|e| e.into_inner());
    if *last != Some(current) {
        *last = Some(current);
        drop(last);
        tracing::info!(
            available,
            metered,
            network,
            "HarmonyOS default network changed"
        );
    }
    flectar_mail::platform::network_changed(available, metered, network);
}

fn note_network_error(code: i32) {
    if NETWORK_LOGGED.swap(code, Ordering::Relaxed) != code {
        tracing::warn!(code, "could not read the HarmonyOS default network");
    }
}

/// Register or unregister Network Kit's default-network callbacks as the
/// shared watcher asks while the app enters and leaves the front.
fn set_registered(active: bool) -> bool {
    let mut registered = CALLBACK_ID.lock().unwrap_or_else(|e| e.into_inner());
    if active {
        if registered.is_some() {
            report_current();
            return true;
        }
        let mut id = 0u32;
        // SAFETY: the callback table lives for the process lifetime and the
        // system copies it on registration.
        let rc = unsafe {
            OH_NetConn_RegisterDefaultNetConnCallback(
                &NETWORK_CALLBACK as *const _ as *mut _,
                &mut id,
            )
        };
        if rc == 0 {
            *registered = Some(id);
            tracing::info!(callback_id = id, "HarmonyOS network callback registered");
            report_current();
            true
        } else {
            note_network_error(rc);
            false
        }
    } else {
        if let Some(id) = registered.take() {
            // SAFETY: `id` came from a successful registration.
            let _ = unsafe { OH_NetConn_UnregisterNetConnCallback(id) };
            tracing::info!(callback_id = id, "HarmonyOS network callback released");
        }
        true
    }
}

/// The last error code logged, so a failing call is told of once, not at
/// every read.
static LOGGED: AtomicI32 = AtomicI32::new(0);

/// Install the metered reader. Call before `flectar_mail::run`, which starts
/// the watch.
pub(super) fn install() {
    flectar_mail::platform::configure_metered(metered);
    flectar_mail::platform::configure_network_watch(set_registered);
}

/// Whether the default network is metered. A read that fails counts as not
/// metered, so downloads never wait on an answer the system couldn't give.
fn metered() -> bool {
    match default_net_metered() {
        Ok(metered) => {
            LOGGED.store(0, Ordering::Relaxed);
            metered
        }
        Err(code) => {
            if LOGGED.swap(code, Ordering::Relaxed) != code {
                tracing::warn!(
                    code,
                    "could not ask HarmonyOS whether the network is metered"
                );
            }
            false
        }
    }
}

/// Network Kit's answer, or the call's error code.
fn default_net_metered() -> Result<bool, i32> {
    let mut metered = 0;
    // SAFETY: `metered` is a live, writable `int32_t`.
    let rc = unsafe { OH_NetConn_IsDefaultNetMetered(&mut metered) };
    if rc == 0 { Ok(metered != 0) } else { Err(rc) }
}
