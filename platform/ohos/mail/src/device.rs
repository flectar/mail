//! The name Flectar Mail Sync lists this device by, read from the system
//! parameters through Basic Services Kit's `deviceinfo.h`. ArkTS's
//! `deviceInfo.marketName` and `deviceInfo.productModel` read the same ones.

use core::ffi::{CStr, c_char};

#[link(name = "deviceinfo_ndk.z", kind = "dylib")]
unsafe extern "C" {
    /// The market name, such as "HUAWEI MateBook Pro".
    fn OH_GetMarketName() -> *const c_char;
    /// The product model, such as "HAD-W32".
    fn OH_GetProductModel() -> *const c_char;
    /// The kind of device, such as "phone", "tablet" or "2in1".
    fn OH_GetDeviceType() -> *const c_char;
    /// The SDK API level the device runs.
    fn OH_GetSdkApiVersion() -> i32;
}

/// The device's market name, or its product model when it has none. Android
/// names a device by its model the same way.
pub(super) fn name() -> Option<String> {
    // SAFETY: the call takes nothing and returns null or a NUL-terminated
    // string that the system keeps.
    let market = unsafe { text(OH_GetMarketName()) };
    // SAFETY: as above.
    market.or_else(|| unsafe { text(OH_GetProductModel()) })
}

/// The SDK API level the device runs.
pub(super) fn sdk_api_version() -> i32 {
    // SAFETY: the call takes nothing and returns an API level.
    unsafe { OH_GetSdkApiVersion() }
}

/// Whether Scan Kit's scanner runs here: on phones and tablets, not on
/// computers.
pub(super) fn scans_qr() -> bool {
    matches!(kind().as_deref(), Some("phone" | "tablet"))
}

/// Whether Flectar Mail serves AI agents here: on 2-in-1 devices, where an
/// agent's app can work in a window beside it. The system suspends an app
/// in the background, and its endpoint with it, so elsewhere an agent's
/// calls would hang as soon as the user switched to the agent's app.
pub(super) fn serves_agents() -> bool {
    kind().as_deref() == Some("2in1")
}

/// The kind of device, such as "phone", "tablet" or "2in1".
fn kind() -> Option<String> {
    // SAFETY: the call takes nothing and returns null or a NUL-terminated
    // string that the system keeps.
    unsafe { text(OH_GetDeviceType()) }
}

/// Whether the OpenHarmony flavour can scan with Camera Kit's system camera
/// picker and local decoding. Its hap installs on phones, tablets and 2in1
/// devices, all of which may have a camera.
pub(super) fn scans_qr_with_camera_picker() -> bool {
    // SAFETY: the call takes nothing and returns null or a NUL-terminated
    // string that the system keeps.
    let kind = unsafe { text(OH_GetDeviceType()) };
    matches!(kind.as_deref(), Some("phone" | "tablet" | "2in1"))
}

/// Whether this device lists its installed system fonts in Settings and the
/// composer by family name: the 2in1 desktop form factor reads them from
/// `/system/fonts` like a desktop.
pub(super) fn lists_installed_fonts() -> bool {
    kind().as_deref() == Some("2in1")
}

/// A system string without surrounding space, if it says anything.
///
/// # Safety
///
/// `value` is null or points to a NUL-terminated string.
unsafe fn text(value: *const c_char) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the caller's contract.
    let value = unsafe { CStr::from_ptr(value) }.to_string_lossy();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}
