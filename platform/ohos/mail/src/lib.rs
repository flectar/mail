//! Flectar Mail shell for OpenHarmony.
//!
//! Mirrors `platform/android/src/lib.rs`: a thin cdylib that builds the
//! `PlatformContext` (app-private paths, the Asset Store credential store, the
//! host document provider and the OAuth broker) and hands it to
//! `flectar_mail::run`, while the UI runs on the `slint-ohos-backend` platform.
//!
//! The ArkTS page owns the services native code cannot reach: opening the
//! system browser with a Want, the document pickers and the soft keyboard. See
//! `platform/ohos/README.md` for build, packaging and device notes.

#![allow(non_camel_case_types)]

use core::ffi::c_void;
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use flectar_mail::flectar_mail_core::accounts::credentials::{CredentialStore, Slot, WITHOUT_ID};
use flectar_mail::flectar_mail_core::error::{CoreError, Result as CoreResult};
use slint_ohos_backend::ffi::{self, napi_env, napi_value};

mod bridge;
mod device;
mod documents;
mod metered;
mod oauth;
mod proxy;
#[cfg(not(feature = "scan-kit"))]
mod qr;
mod trust;

// HarmonyOS scans with Scan Kit, and a feature can't take a dependency away.
#[cfg(feature = "scan-kit")]
use rqrr as _;

/// NAPI module name; must match the XComponent `libraryname` in the ArkTS page
/// (the loader resolves it to `libflectar_mail_ohos.so`).
const MODULE_NAME: &[u8] = b"flectar_mail_ohos\0";

/// App-private roots as seen from inside the app process (sandbox paths).
const APP_DATA_ROOT: &str = "/data/storage/el2/base/files";
const APP_CACHE_ROOT: &str = "/data/storage/el2/base/cache";

static INITIALIZED: AtomicBool = AtomicBool::new(false);
/// True once the XComponent module started the shared window in this process.
static WINDOW_LOADED: AtomicBool = AtomicBool::new(false);

/// The window and the WorkScheduler extension run in separate processes. A
/// lock file in the app's data directory keeps only one mail store open at a
/// time, so two sync engines never write the same database.
const STORE_LOCK_FILE: &str = "mail-store.lock";
static STORE_LOCK: Mutex<Option<File>> = Mutex::new(None);
/// The window holds this lock from before it waits for the store's until its
/// process ends. A check doesn't start while it's held, and a running one
/// stops once it is, so the window doesn't wait out a check's run even when
/// the system drops the window's request to stop it, as it does while the
/// check's process is still starting.
const WINDOW_LOCK_FILE: &str = "mail-window.lock";
/// The longest the window waits for a check to close its store. The system
/// ends a check after two minutes. Past this the window opens the store
/// anyway, as a window that never shows is worse than a check beside it.
const STORE_WAIT_LIMIT: Duration = Duration::from_secs(150);
/// How often a running check looks for the window.
#[cfg(background_engine)]
const WINDOW_LOOK_EVERY: Duration = Duration::from_millis(250);

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn try_lock_store(path: &Path) -> Result<File, String> {
    let file = open_lock_file(path)
        .map_err(|error| format!("could not open the mail store lock: {error}"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err("another process holds the mail store lock".into()),
        Err(TryLockError::Error(error)) => Err(format!("could not lock the mail store: {error}")),
    }
}

/// Take the window's lock, which stops a running check. `None` when it can't
/// be taken: the window opens all the same.
fn hold_window_lock(path: &Path) -> Option<File> {
    let file = match open_lock_file(path) {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(%error, "mail: could not open the window lock");
            return None;
        }
    };
    // A check holds this lock only for the moment it looks at it.
    match file.lock() {
        Ok(()) => Some(file),
        Err(error) => {
            tracing::warn!(%error, "mail: could not take the window lock");
            None
        }
    }
}

/// Wait for a check in the background to close its store and release the
/// store's lock. `None` when the lock can't be had: the window opens the
/// store anyway.
fn wait_for_store_lock(path: &Path) -> Option<File> {
    let file = match open_lock_file(path) {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(%error, "mail: could not open the mail store lock");
            return None;
        }
    };
    let deadline = Instant::now() + STORE_WAIT_LIMIT;
    let mut waiting = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                if !waiting {
                    tracing::info!("mail: waiting for the background check to close the store");
                    waiting = true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(TryLockError::WouldBlock) => {
                tracing::error!("mail: the background check kept the store; opening it anyway");
                return None;
            }
            Err(TryLockError::Error(error)) => {
                tracing::warn!(%error, "mail: could not lock the mail store");
                return None;
            }
        }
    }
}

/// Whether the window holds its lock, as it does from before it waits for
/// the store. Takes the lock for a moment. An error counts as no window,
/// and the store's lock still keeps the two apart.
#[cfg(background_engine)]
fn window_holds_lock(file: &File) -> bool {
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// Routes `tracing` (used throughout the app and its core) to hilog — mirroring
/// the Android shell's observability setup. Application stderr is not visible
/// on device, so this is the only way to see the app's own logs.
mod observability {
    use std::sync::Once;

    fn write_log(message: &str) {
        let mut buffer = String::with_capacity(message.len() + 1);
        buffer.push_str(&message.replace('\0', "\u{FFFD}"));
        buffer.push('\0');
        // SAFETY: static NUL-terminated format string + matching `%{public}s`
        // argument (LOG_APP, LOG_INFO, domain 0xD00D).
        unsafe {
            slint_ohos_backend::ffi::OH_LOG_Print(
                0,
                4,
                0xD00D,
                c"flectar-mail".as_ptr(),
                c"%{public}s".as_ptr(),
                buffer.as_ptr().cast::<core::ffi::c_char>(),
            );
        }
    }

    pub(super) fn install() {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            // Panics in the cdylib would otherwise kill the process silently
            // (application stderr is not visible on device): route them to
            // hilog so a crash leaves a trace we can read afterwards.
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                write_log(&format!("PANIC: {}", flectar_mail::said_of_panic(info)));
                // This one writes all of the panic to stderr.
                if cfg!(debug_assertions) {
                    previous(info);
                }
            }));
            flectar_mail::log_to_system(write_log);
        });
    }
}

unsafe extern "C" fn module_init(env: napi_env, exports: napi_value) -> napi_value {
    if INITIALIZED.swap(true, Ordering::SeqCst) {
        return exports;
    }
    observability::install();
    slint_ohos_backend::ohos_info!("mail: NAPI module init (XComponent load)");

    // SAFETY: `env`/`exports` are the NAPI module-init arguments, valid for the
    // duration of this call.
    unsafe { register_module_functions(env, exports) };

    // The XComponent page passes its surface to the module at load time. A
    // headless import (the WorkScheduler extension) has none: it only uses
    // the exported errand functions, so don't start the Slint thread for it.
    // SAFETY: `env`/`exports` are the NAPI module-init arguments; the property
    // lookup + `napi_unwrap` follow the OHOS XComponent module contract.
    let component = unsafe {
        let mut component_obj: napi_value = core::ptr::null_mut();
        let rc = ffi::napi_get_named_property(
            env,
            exports,
            ffi::OH_NATIVE_XCOMPONENT_OBJ.as_ptr().cast(),
            &mut component_obj,
        );
        // A missing property reads as `undefined`, not as an error.
        let mut kind: ffi::napi_valuetype = 0;
        if rc != ffi::NAPI_OK
            || ffi::napi_typeof(env, component_obj, &mut kind) != ffi::NAPI_OK
            || kind != ffi::NAPI_OBJECT
        {
            slint_ohos_backend::ohos_info!("mail: loaded without an XComponent (headless)");
            return exports;
        }
        let mut component: *mut c_void = core::ptr::null_mut();
        let rc = ffi::napi_unwrap(env, component_obj, &mut component);
        if rc != ffi::NAPI_OK || component.is_null() {
            slint_ohos_backend::ohos_error!("mail: XComponent pointer unavailable ({rc})");
            return exports;
        }
        component
    };

    WINDOW_LOADED.store(true, Ordering::SeqCst);
    if let Err(err) = slint_ohos_backend::start(run_mail) {
        slint_ohos_backend::ohos_error!("mail: failed to start Slint thread: {err}");
        return exports;
    }

    // SAFETY: `component` came from unwrapping the XComponent instance handed
    // to this module at load time; the loader keeps it valid for the process
    // lifetime.
    let rc = unsafe { slint_ohos_backend::register_xcomponent(component) };
    if rc != 0 {
        slint_ohos_backend::ohos_error!("mail: RegisterCallback failed: {rc}");
    }
    exports
}

/// Expose the bridge entry points on the module object. The ArkTS page calls
/// `setBridge({ ... })` from the XComponent `onLoad` callback with the closures
/// native code needs, `pickerClosed(...)` once a picker window closes, and
/// `submitBridgeResult(...)` when a callback-based flow (the file picker)
/// finishes.
///
/// SAFETY: `env` and `exports` must be the live NAPI module-init arguments.
unsafe fn register_module_functions(env: napi_env, exports: napi_value) {
    // SAFETY: NAPI calls on the module-init thread with module-owned handles.
    unsafe {
        for (name, callback) in [
            (
                &b"setBridge\0"[..],
                bridge::set_bridge as ffi::napi_callback,
            ),
            (
                &b"setSystemLanguages\0"[..],
                bridge::set_system_languages as ffi::napi_callback,
            ),
            (
                &b"submitBridgeResult\0"[..],
                bridge::submit_bridge_result as ffi::napi_callback,
            ),
            (
                &b"pickerClosed\0"[..],
                bridge::picker_closed as ffi::napi_callback,
            ),
            (
                &b"imeCommit\0"[..],
                bridge::ime_commit as ffi::napi_callback,
            ),
            (
                &b"imeDelete\0"[..],
                bridge::ime_delete as ffi::napi_callback,
            ),
            (
                &b"imeFunction\0"[..],
                bridge::ime_function as ffi::napi_callback,
            ),
            (
                &b"imeExtendAction\0"[..],
                bridge::ime_extend_action as ffi::napi_callback,
            ),
            (
                &b"setColorScheme\0"[..],
                bridge::set_color_scheme as ffi::napi_callback,
            ),
            (
                &b"suspendPreview\0"[..],
                bridge::suspend_preview as ffi::napi_callback,
            ),
            (
                &b"memoryLevel\0"[..],
                bridge::memory_level as ffi::napi_callback,
            ),
            (
                &b"reduceMotion\0"[..],
                bridge::reduce_motion as ffi::napi_callback,
            ),
            (
                &b"clipboardResult\0"[..],
                bridge::clipboard_result as ffi::napi_callback,
            ),
            (
                &b"setNotificationAvailability\0"[..],
                bridge::set_notification_availability as ffi::napi_callback,
            ),
            (
                &b"notificationResponse\0"[..],
                bridge::notification_response_napi as ffi::napi_callback,
            ),
            (
                &b"mailtoLink\0"[..],
                bridge::mailto_link_napi as ffi::napi_callback,
            ),
            (
                &b"oauthRedirect\0"[..],
                bridge::oauth_redirect_napi as ffi::napi_callback,
            ),
            (
                &b"appSetActive\0"[..],
                bridge::app_set_active as ffi::napi_callback,
            ),
            (
                &b"dragHover\0"[..],
                bridge::drag_hover_napi as ffi::napi_callback,
            ),
            (
                &b"filesDropped\0"[..],
                bridge::files_dropped_napi as ffi::napi_callback,
            ),
            (
                &b"dropFailed\0"[..],
                bridge::drop_failed_napi as ffi::napi_callback,
            ),
            #[cfg(not(feature = "scan-kit"))]
            (
                &b"findQrCode\0"[..],
                bridge::find_qr_code as ffi::napi_callback,
            ),
            #[cfg(background_engine)]
            (
                &b"respondNotification\0"[..],
                respond_notification as ffi::napi_callback,
            ),
        ] {
            let mut function: napi_value = core::ptr::null_mut();
            let rc = ffi::napi_create_function(
                env,
                name.as_ptr().cast(),
                name.len() - 1,
                callback,
                core::ptr::null_mut(),
                &mut function,
            );
            if rc != ffi::NAPI_OK {
                slint_ohos_backend::ohos_error!(
                    "mail: napi_create_function({}) failed: {rc}",
                    String::from_utf8_lossy(&name[..name.len() - 1])
                );
                continue;
            }
            let rc = ffi::napi_set_named_property(env, exports, name.as_ptr().cast(), function);
            if rc != ffi::NAPI_OK {
                slint_ohos_backend::ohos_error!(
                    "mail: napi_set_named_property({}) failed: {rc}",
                    String::from_utf8_lossy(&name[..name.len() - 1])
                );
            }
        }

        #[cfg(background_engine)]
        for (name, callback) in [
            (&b"checkForMail\0"[..], check_for_mail as ffi::napi_callback),
            (&b"stopCheck\0"[..], stop_check as ffi::napi_callback),
        ] {
            let mut function: napi_value = core::ptr::null_mut();
            let rc = ffi::napi_create_function(
                env,
                name.as_ptr().cast(),
                name.len() - 1,
                callback,
                core::ptr::null_mut(),
                &mut function,
            );
            if rc != ffi::NAPI_OK {
                slint_ohos_backend::ohos_error!(
                    "mail: napi_create_function({}) failed: {rc}",
                    String::from_utf8_lossy(&name[..name.len() - 1])
                );
                continue;
            }
            let rc = ffi::napi_set_named_property(env, exports, name.as_ptr().cast(), function);
            if rc != ffi::NAPI_OK {
                slint_ohos_backend::ohos_error!(
                    "mail: napi_set_named_property({}) failed: {rc}",
                    String::from_utf8_lossy(&name[..name.len() - 1])
                );
            }
        }
    }
}

/// Point the shared application at the native libraries installed beside this
/// cdylib (the hap's `libs/<abi>`), so PDF preview can load the bundled
/// `libpdfium.so` instead of reporting "not configured".
fn configure_native_libraries() -> std::result::Result<(), String> {
    // Resolve our own module path instead of trusting the page or a document.
    let mut info: libc::Dl_info = unsafe { core::mem::zeroed() };
    let symbol = register_module as *const libc::c_void;
    // SAFETY: `info` is a valid out-parameter and the symbol lives in this
    // module for the process lifetime.
    if unsafe { libc::dladdr(symbol, &mut info) } == 0 || info.dli_fname.is_null() {
        return Err("could not resolve the native library directory".into());
    }
    // SAFETY: dladdr filled dli_fname with a NUL-terminated path that stays
    // valid while the module is loaded.
    let raw = unsafe { core::ffi::CStr::from_ptr(info.dli_fname) };
    let path = raw
        .to_str()
        .map_err(|_| "the native library path is not UTF-8")?;
    let directory = std::path::Path::new(path)
        .parent()
        .ok_or("the native library path has no directory")?;
    slint_ohos_backend::ohos_info!("mail: native libraries in {}", directory.display());
    flectar_mail::platform::configure_pdfium(directory.to_path_buf())
}

/// Scans through the page (`bridge::scan_qr`), which needs no camera
/// permission: with Scan Kit's scanner on HarmonyOS, and in a picture from the
/// system's camera or gallery on OpenHarmony.
struct PageQrScanner;

impl flectar_mail::QrScannerHost for PageQrScanner {
    fn available(&self) -> bool {
        if cfg!(feature = "scan-kit") {
            device::scans_qr()
        } else {
            device::scans_qr_in_pictures()
        }
    }

    fn scan(&self, texts: flectar_mail::ScanTexts) -> flectar_mail::ScanFuture {
        Box::pin(bridge::scan_qr(texts))
    }
}

/// Runs on the Slint thread spawned by the backend.
fn run_mail() -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Application stderr is not reliably visible on device; route panics to
    // hilog so first-boot crashes are diagnosable.
    std::panic::set_hook(Box::new(|info| {
        let said = flectar_mail::said_of_panic(info);
        slint_ohos_backend::ohos_error!("mail: panic: {said}");
    }));

    configure_native_libraries()?;
    // Install the system certificate checks before the first connection.
    trust::install();

    let internal = PathBuf::from(APP_DATA_ROOT);
    let cache = PathBuf::from(APP_CACHE_ROOT);
    fs::create_dir_all(&internal)?;
    fs::create_dir_all(&cache)?;
    // Apps may switch to the alternate icons app.json5 declares from API 26,
    // so Settings offers the choice only there.
    if device::sdk_api_version() >= 26 {
        flectar_mail::platform::configure_app_icon(|icon| {
            if let Err(error) = bridge::set_app_icon(icon.as_str()) {
                tracing::warn!(%error, icon = icon.as_str(), "could not switch the app icon");
            }
        });
    }
    flectar_mail::platform::configure_installed_fonts(device::lists_installed_fonts());
    flectar_mail::platform::configure_magnifier(flectar_mail::platform::MagnifierBridge {
        show: Box::new(|x_px, y_px| {
            if let Err(error) = bridge::show_magnifier(true, x_px, y_px) {
                tracing::warn!(%error, "could not move the text magnifier");
            }
        }),
        dismiss: Box::new(|| {
            if let Err(error) = bridge::show_magnifier(false, 0.0, 0.0) {
                tracing::warn!(%error, "could not dismiss the text magnifier");
            }
        }),
    });
    flectar_mail::platform::configure_spelling(cache.join("spelling"), internal.join("spelling"));
    // The window asks the system to stop a running WorkScheduler check before
    // loading the page, and its lock stops the check too. Wait for the check's
    // process to close the store and release the store's lock. The window
    // keeps both locks for its lifetime, so while it stays in the background
    // the system's checks find the store taken and skip.
    let window_lock = hold_window_lock(&internal.join(WINDOW_LOCK_FILE));
    let store_lock = wait_for_store_lock(&internal.join(STORE_LOCK_FILE));
    // A store opened for an in-process errand closes before the window opens
    // its own.
    flectar_mail::window_starting();

    // Credentials live in the system Asset Store. Debug builds may opt into a
    // plaintext file store on devices where the asset service is unavailable;
    // release builds never take that path, even with the variable set.
    let allow_file_store =
        cfg!(debug_assertions) && std::env::var_os("FLECTAR_ALLOW_FILE_CREDENTIALS").is_some();
    let credentials: Arc<dyn CredentialStore> = if allow_file_store {
        slint_ohos_backend::ohos_info!(
            "mail: FLECTAR_ALLOW_FILE_CREDENTIALS set; using the file credential store (debug only)"
        );
        Arc::new(OhosFileCredentialStore::new(
            internal.join("credentials-v1.json"),
        ))
    } else {
        slint_ohos_backend::ohos_info!("mail: using the OHOS Asset Store credential backend");
        Arc::new(OhosAssetCredentialStore)
    };
    // Gmail uses the desktop registration's loopback listener; Outlook's
    // iOS custom-scheme redirect comes back through the ability.
    let oauth = oauth::broker();

    // Import/export go through the system document picker; authorization and
    // external addresses go through the ArkTS bridge (OHOS reaches the system
    // browser with a Want, which the page exposes as `openUrl`).
    let documents: Arc<dyn flectar_mail::documents::DocumentProvider> =
        Arc::new(documents::OhosDocuments);
    // Soft-keyboard control for Slint's editable fields.
    slint_ohos_backend::ime::set_hooks(bridge::show_ime, bridge::hide_ime, bridge::update_cursor);
    // A paste of what another app copied asks the page to read the clipboard
    // (see the backend's clipboard.rs), and a formatted paste takes the HTML
    // from the same read.
    slint_ohos_backend::clipboard::set_read_hook(bridge::read_clipboard);
    flectar_mail::platform::configure_clipboard_html(slint_ohos_backend::clipboard::html);
    flectar_mail::platform::configure_clipboard_image(slint_ohos_backend::clipboard::image_png);
    let mut platform =
        flectar_mail::PlatformContext::app_private(internal, cache, documents, credentials, oauth);
    platform.external_urls = flectar_mail::ExternalUrlOpener::new(bridge::open_url);
    platform.notifications = Some(Arc::new(PageNotifications));
    platform.qr_scanner = Some(Arc::new(PageQrScanner));
    platform.privacy_consent = flectar_mail::PrivacyConsent::new(bridge::withdraw_privacy_consent);
    let app_language = flectar_mail::AppLanguage::new(|mode, selected| {
        let _ = bridge::set_app_language(mode, selected);
    });
    bridge::install_app_language(app_language.clone());
    platform.app_language = app_language;
    // Flectar Mail Sync lists this device by its market name.
    if let Some(name) = device::name() {
        flectar_mail::platform::configure_device_name(&name);
    }
    flectar_mail::platform::configure_agents(device::serves_agents());
    // Mail content and the composer fall back to the same system faces as the
    // Slint UI the backend set up.
    flectar_mail::platform::configure_email_fonts(flectar_mail::platform::EmailFonts {
        dir: std::path::Path::new(slint_ohos_backend::fonts::SYSTEM_FONT_DIR),
        han_families: &slint_ohos_backend::fonts::HAN_FAMILIES,
        fallback_scripts: &slint_ohos_backend::fonts::FALLBACK_SCRIPTS,
    });
    // Read the system HTTP proxy before the first connection; the shared
    // network layer applies it to HTTP(S) traffic.
    proxy::install();
    // Whether the network is metered, for Pause downloads in Settings.
    metered::install();
    bridge::wait_for_system_languages();
    slint_ohos_backend::ohos_info!("mail: entering flectar_mail::run");
    let result = flectar_mail::run(platform)
        .inspect_err(|error| tracing::error!(%error, "the app ended with an error"))
        .map_err(|err| err.to_string());
    flectar_mail::window_ended();
    drop(store_lock);
    drop(window_lock);
    result?;
    Ok(())
}

/// New-mail notifications through the page's NotificationKit hook. Settings
/// offers the system's notification settings when they are off.
struct PageNotifications;

impl flectar_mail::NotificationHost for PageNotifications {
    fn show(
        &self,
        alerts: Vec<flectar_mail::Alert>,
    ) -> flectar_mail::HostFuture<Vec<Result<(), flectar_mail::Failure>>> {
        let shown = alerts
            .iter()
            .map(|alert| bridge::notify(alert).map_err(flectar_mail::Failure::Retry))
            .collect();
        Box::pin(std::future::ready(shown))
    }

    fn withdraw(&self, ids: Vec<flectar_mail::AlertId>) -> flectar_mail::HostFuture<()> {
        if let Err(error) = bridge::withdraw(&ids) {
            tracing::warn!(%error, "notifications: could not take back the notifications");
        }
        Box::pin(std::future::ready(()))
    }

    fn availability(&self) -> flectar_mail::HostFuture<flectar_mail::Availability> {
        let availability = match bridge::notification_availability() {
            1 => flectar_mail::Availability::Allowed,
            2 => flectar_mail::Availability::Denied,
            _ => flectar_mail::Availability::NotAsked,
        };
        Box::pin(std::future::ready(availability))
    }

    fn request_permission(&self) -> flectar_mail::HostFuture<flectar_mail::Availability> {
        let _ = bridge::request_notification_permission();
        self.availability()
    }

    fn controls(&self) -> flectar_mail::Controls {
        flectar_mail::Controls {
            settings: true,
            // notificationFlags can turn only the sound off from API 23.
            sound: device::sdk_api_version() >= 23,
            badge: true,
        }
    }

    fn open_settings(&self) {
        let _ = bridge::open_notification_settings();
    }

    fn set_badge(&self, badge: Option<flectar_mail::Badge>) -> flectar_mail::HostFuture<()> {
        let count = badge.map_or(0, |badge| badge.count);
        if let Err(error) = bridge::set_badge(count) {
            tracing::warn!(%error, "notifications: could not set the app icon badge");
        }
        Box::pin(std::future::ready(()))
    }

    fn checks_wanted(&self, wanted: bool) {
        if let Err(error) = bridge::checks_wanted(wanted) {
            tracing::warn!(%error, "notifications: could not schedule background checks");
        }
    }

    /// `bridge::notify` shows new mail only, so Settings leaves event
    /// reminders out here.
    fn shows_reminders(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Errands without the window (WorkScheduler extension)
// ---------------------------------------------------------------------------

/// What opens the mail store for the WorkScheduler extension: the same
/// app-private paths, Asset Store and notification host as the window, but
/// no Slint surface.
#[cfg(background_engine)]
pub(crate) fn engine_services() -> Result<flectar_mail::EngineServices, String> {
    let internal = PathBuf::from(APP_DATA_ROOT);
    let window = open_lock_file(&internal.join(WINDOW_LOCK_FILE))
        .map_err(|error| format!("could not open the window lock: {error}"))?;
    if window_holds_lock(&window) {
        return Err("the window has the mail store".into());
    }
    let lock = try_lock_store(&internal.join(STORE_LOCK_FILE))?;
    {
        let mut held = STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *held = Some(lock);
    }
    Ok(flectar_mail::EngineServices {
        paths: flectar_mail::PlatformContext::app_private_paths(
            internal,
            PathBuf::from(APP_CACHE_ROOT),
        ),
        credentials: Arc::new(OhosAssetCredentialStore),
        oauth_redirects: Arc::new(
            flectar_mail::flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default(),
        ),
        host: Arc::new(PageNotifications),
    })
}

#[cfg(background_engine)]
unsafe fn undefined(env: napi_env) -> napi_value {
    let mut value: napi_value = core::ptr::null_mut();
    // SAFETY: plain NAPI call on the JS thread.
    unsafe { ffi::napi_get_undefined(env, &mut value) };
    value
}

/// Stop check `work_id` while the window holds its lock, until the check
/// ends. The window may come before the check is far enough along to stop,
/// so this keeps asking while the window waits.
#[cfg(background_engine)]
fn watch_for_window(work_id: i32, ended: &std::sync::mpsc::Receiver<()>) {
    let window = match open_lock_file(&PathBuf::from(APP_DATA_ROOT).join(WINDOW_LOCK_FILE)) {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(%error, "mail: could not watch for the window");
            return;
        }
    };
    while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
        ended.recv_timeout(WINDOW_LOOK_EVERY)
    {
        if window_holds_lock(&window) {
            flectar_mail::stop_check(work_id);
        }
    }
}

#[cfg(background_engine)]
struct CheckWork {
    deferred: ffi::napi_deferred,
    work: ffi::napi_async_work,
    work_id: i32,
    every: bool,
}

#[cfg(background_engine)]
unsafe extern "C" fn check_work_execute(_env: napi_env, data: *mut c_void) {
    let work = unsafe { &mut *data.cast::<CheckWork>() };
    observability::install();
    proxy::install();
    metered::install();
    trust::install();
    let (check_ended, ended) = std::sync::mpsc::channel::<()>();
    let work_id = work.work_id;
    let watch = match std::thread::Builder::new()
        .name("window-watch".into())
        .spawn(move || watch_for_window(work_id, &ended))
    {
        Ok(watch) => Some(watch),
        Err(error) => {
            tracing::warn!(%error, "mail: could not watch for the window");
            None
        }
    };
    work.every = flectar_mail::check_for_mail(engine_services, work.work_id);
    drop(check_ended);
    if let Some(watch) = watch {
        let _ = watch.join();
    }
    let held = STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if held.is_some() {
        // Close the errand store synchronously so the window in another
        // process can take this lock as soon as the check ends.
        flectar_mail::window_starting();
        flectar_mail::window_ended();
        drop(held);
    }
}

#[cfg(background_engine)]
unsafe extern "C" fn check_work_complete(
    env: napi_env,
    _status: ffi::napi_status,
    data: *mut c_void,
) {
    let work = unsafe { Box::from_raw(data.cast::<CheckWork>()) };
    let mut value: napi_value = core::ptr::null_mut();
    let rc = unsafe { ffi::napi_get_boolean(env, work.every, &mut value) };
    if rc != ffi::NAPI_OK {
        value = unsafe { undefined(env) };
    }
    unsafe {
        ffi::napi_resolve_deferred(env, work.deferred, value);
        ffi::napi_delete_async_work(env, work.work);
    }
}

/// `checkForMail(workId)` from the WorkScheduler extension. Runs the shared
/// background check asynchronously so the extension's JS thread stays free
/// to publish the notifications it raises, and resolves with whether every
/// account answered.
#[cfg(background_engine)]
pub(crate) unsafe extern "C" fn check_for_mail(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info`; `argv` holds one integer.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        let work_id = if rc == ffi::NAPI_OK && argc >= 1 {
            let mut value: i64 = 0;
            let _ = ffi::napi_get_value_int64(env, argv[0], &mut value);
            value as i32
        } else {
            0
        };
        let mut deferred: ffi::napi_deferred = core::ptr::null_mut();
        let mut promise: napi_value = core::ptr::null_mut();
        let rc = ffi::napi_create_promise(env, &mut deferred, &mut promise);
        if rc != ffi::NAPI_OK {
            slint_ohos_backend::ohos_error!("mail: napi_create_promise failed: {rc}");
            return undefined(env);
        }
        let mut resource: napi_value = core::ptr::null_mut();
        let name = c"flectarCheckForMail";
        let _ =
            ffi::napi_create_string_utf8(env, name.as_ptr(), name.to_bytes().len(), &mut resource);
        let data = Box::into_raw(Box::new(CheckWork {
            deferred,
            work: core::ptr::null_mut(),
            work_id,
            every: false,
        }));
        let mut work: ffi::napi_async_work = core::ptr::null_mut();
        let rc = ffi::napi_create_async_work(
            env,
            core::ptr::null_mut(),
            resource,
            check_work_execute,
            check_work_complete,
            data.cast(),
            &mut work,
        );
        if rc != ffi::NAPI_OK {
            slint_ohos_backend::ohos_error!("mail: napi_create_async_work failed: {rc}");
            drop(Box::from_raw(data));
            let mut value: napi_value = core::ptr::null_mut();
            let _ = ffi::napi_get_boolean(env, false, &mut value);
            let _ = ffi::napi_resolve_deferred(env, deferred, value);
            return promise;
        }
        (*data).work = work;
        let rc = ffi::napi_queue_async_work(env, work);
        if rc != ffi::NAPI_OK {
            slint_ohos_backend::ohos_error!("mail: napi_queue_async_work failed: {rc}");
            let _ = ffi::napi_delete_async_work(env, work);
            drop(Box::from_raw(data));
            let mut value: napi_value = core::ptr::null_mut();
            let _ = ffi::napi_get_boolean(env, false, &mut value);
            let _ = ffi::napi_resolve_deferred(env, deferred, value);
        }
        promise
    }
}

/// Async work for a notification button handled by the action ability.
#[cfg(background_engine)]
struct ActionWork {
    deferred: ffi::napi_deferred,
    work: ffi::napi_async_work,
    payload: String,
}

/// Run one notification action. In a process that already has the window,
/// the window's core takes it through `respond`; in the headless action
/// ability a store opens for the errand, saves the action and closes again,
/// as the Android receiver does.
#[cfg(background_engine)]
unsafe extern "C" fn action_work_execute(_env: napi_env, data: *mut c_void) {
    let work = unsafe { &mut *data.cast::<ActionWork>() };
    observability::install();
    proxy::install();
    metered::install();
    trust::install();
    if WINDOW_LOADED.load(Ordering::SeqCst) {
        if let Some((route, act)) = flectar_mail::parse_payload(&work.payload) {
            flectar_mail::respond(flectar_mail::Response {
                route,
                act,
                activation_token: None,
            });
            tracing::info!("notification action handed to the running window");
        } else {
            tracing::warn!("notification action payload could not be parsed");
        }
    } else {
        let valid = flectar_mail::parse_payload(&work.payload).is_some();
        flectar_mail::respond_in_background(engine_services, &work.payload);
        tracing::info!(valid, "notification action ran in the headless process");
    }
}

/// Complete `respondNotification`, resolving its promise whatever happened:
/// the action is saved or there was nothing valid to do.
#[cfg(background_engine)]
unsafe extern "C" fn action_work_complete(
    env: napi_env,
    _status: ffi::napi_status,
    data: *mut c_void,
) {
    let work = unsafe { Box::from_raw(data.cast::<ActionWork>()) };
    let mut value: napi_value = core::ptr::null_mut();
    unsafe {
        ffi::napi_get_undefined(env, &mut value);
        ffi::napi_resolve_deferred(env, work.deferred, value);
        ffi::napi_delete_async_work(env, work.work);
    }
}

/// `respondNotification(payload)` from the action ability: carry out a
/// notification button without showing the window. Resolves once the action
/// is saved (or the window's request queue accepted it).
#[cfg(background_engine)]
pub(crate) unsafe extern "C" fn respond_notification(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info`; `argv` holds one payload string.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        let payload = if rc == ffi::NAPI_OK && argc >= 1 {
            bridge::read_string(env, argv[0]).unwrap_or_default()
        } else {
            String::new()
        };
        let mut deferred: ffi::napi_deferred = core::ptr::null_mut();
        let mut promise: napi_value = core::ptr::null_mut();
        let rc = ffi::napi_create_promise(env, &mut deferred, &mut promise);
        if rc != ffi::NAPI_OK {
            slint_ohos_backend::ohos_error!("mail: napi_create_promise failed: {rc}");
            return undefined(env);
        }
        if payload.is_empty() {
            let mut value: napi_value = core::ptr::null_mut();
            let _ = ffi::napi_get_undefined(env, &mut value);
            let _ = ffi::napi_resolve_deferred(env, deferred, value);
            return promise;
        }
        let mut resource: napi_value = core::ptr::null_mut();
        let name = c"flectarRespondNotification";
        let _ =
            ffi::napi_create_string_utf8(env, name.as_ptr(), name.to_bytes().len(), &mut resource);
        let data = Box::into_raw(Box::new(ActionWork {
            deferred,
            work: core::ptr::null_mut(),
            payload,
        }));
        let mut work: ffi::napi_async_work = core::ptr::null_mut();
        let rc = ffi::napi_create_async_work(
            env,
            core::ptr::null_mut(),
            resource,
            action_work_execute,
            action_work_complete,
            data.cast(),
            &mut work,
        );
        if rc != ffi::NAPI_OK {
            slint_ohos_backend::ohos_error!("mail: napi_create_async_work failed: {rc}");
            drop(Box::from_raw(data));
            let mut value: napi_value = core::ptr::null_mut();
            let _ = ffi::napi_get_undefined(env, &mut value);
            let _ = ffi::napi_resolve_deferred(env, deferred, value);
            return promise;
        }
        (*data).work = work;
        let rc = ffi::napi_queue_async_work(env, work);
        if rc != ffi::NAPI_OK {
            slint_ohos_backend::ohos_error!("mail: napi_queue_async_work failed: {rc}");
            let _ = ffi::napi_delete_async_work(env, work);
            drop(Box::from_raw(data));
            let mut value: napi_value = core::ptr::null_mut();
            let _ = ffi::napi_get_undefined(env, &mut value);
            let _ = ffi::napi_resolve_deferred(env, deferred, value);
        }
        promise
    }
}

/// `stopCheck(workId)` from the WorkScheduler extension.
#[cfg(background_engine)]
pub(crate) unsafe extern "C" fn stop_check(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info`; `argv` holds one integer.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK && argc >= 1 {
            let mut value: i64 = 0;
            let _ = ffi::napi_get_value_int64(env, argv[0], &mut value);
            flectar_mail::stop_check(value as i32);
        }
        let mut undefined: napi_value = core::ptr::null_mut();
        let _ = ffi::napi_get_undefined(env, &mut undefined);
        undefined
    }
}

// ---------------------------------------------------------------------------
// Debug-only fallback credential store
// ---------------------------------------------------------------------------

/// App-private JSON credential store for debug builds.
///
/// Release builds always use the system Asset Store (see `run_mail`). This
/// fallback keeps development on devices without a working asset service
/// usable; it mirrors the core's `DevelopmentFileCredentialStore` and never
/// logs secret material.
struct OhosFileCredentialStore {
    path: PathBuf,
}

impl OhosFileCredentialStore {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn file_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn key(account_id: i64, slot: Slot) -> String {
        format!("{}:{}", account_id, slot.key())
    }

    fn load_map(&self) -> CoreResult<BTreeMap<String, String>> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                CoreError::CredentialStoreUnavailable(format!("credential file corrupt: {error}"))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(CoreError::CredentialStoreUnavailable(error.to_string())),
        }
    }

    fn save_map(&self, map: &BTreeMap<String, String>) -> CoreResult<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| CoreError::CredentialStoreUnavailable(error.to_string()))?;
        }
        let encoded = serde_json::to_vec(map)
            .map_err(|error| CoreError::CredentialStoreUnavailable(error.to_string()))?;
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, &encoded)
            .map_err(|error| CoreError::CredentialStoreUnavailable(error.to_string()))?;
        // The trait requires durability across process death: sync before the
        // rename so a crash cannot leave a renamed-but-empty file.
        if let Ok(file) = fs::File::open(&temporary) {
            let _ = file.sync_all();
        }
        fs::rename(&temporary, &self.path)
            .map_err(|error| CoreError::CredentialStoreUnavailable(error.to_string()))?;
        Ok(())
    }
}

impl CredentialStore for OhosFileCredentialStore {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> CoreResult<()> {
        let _guard = Self::file_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = self.load_map()?;
        map.insert(Self::key(account_id, slot), secret.to_string());
        self.save_map(&map)
    }

    fn load(&self, account_id: i64, slot: Slot) -> CoreResult<String> {
        let _guard = Self::file_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_map()?
            .remove(&Self::key(account_id, slot))
            .ok_or_else(|| CoreError::Auth("no stored credential".into()))
    }

    fn delete(&self, account_id: i64, slot: Slot) -> CoreResult<()> {
        let _guard = Self::file_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = self.load_map()?;
        map.remove(&Self::key(account_id, slot));
        self.save_map(&map)
    }

    fn delete_all(&self, account_id: i64) -> CoreResult<()> {
        let _guard = Self::file_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = self.load_map()?;
        let prefix = format!("{account_id}:");
        map.retain(|key, _| !key.starts_with(&prefix));
        self.save_map(&map)
    }
}

// ---------------------------------------------------------------------------
// Credential store (OHOS Asset Store)
// ---------------------------------------------------------------------------

/// Credentials in the system Asset Store, aliased as `flectar:{account}:{slot}`
/// (see `slint_ohos_backend::asset`). No per-app permission is required.
struct OhosAssetCredentialStore;

impl OhosAssetCredentialStore {
    fn alias(account_id: i64, slot: Slot) -> String {
        format!("flectar:{account_id}:{}", slot.key())
    }
}

impl CredentialStore for OhosAssetCredentialStore {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> CoreResult<()> {
        slint_ohos_backend::asset::put(&Self::alias(account_id, slot), secret)
            .map_err(CoreError::CredentialStoreUnavailable)
    }

    fn load(&self, account_id: i64, slot: Slot) -> CoreResult<String> {
        match slint_ohos_backend::asset::get(&Self::alias(account_id, slot))
            .map_err(CoreError::CredentialStoreUnavailable)?
        {
            Some(secret) => Ok(secret),
            None => Err(CoreError::Auth("no stored credential".into())),
        }
    }

    fn delete(&self, account_id: i64, slot: Slot) -> CoreResult<()> {
        slint_ohos_backend::asset::remove(&Self::alias(account_id, slot))
            .map_err(CoreError::CredentialStoreUnavailable)
    }

    fn delete_all(&self, account_id: i64) -> CoreResult<()> {
        for slot in WITHOUT_ID {
            self.delete(account_id, slot)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// NAPI module registration
// ---------------------------------------------------------------------------

// SAFETY: the NAPI runtime reads this once from the module registry; the
// `static mut` is only handed to `napi_module_register` by address and never
// mutated afterwards.
static mut MODULE: ffi::NapiModule = ffi::NapiModule {
    nm_version: 1,
    nm_flags: 0,
    nm_filename: core::ptr::null(),
    nm_register_func: Some(module_init),
    nm_modname: MODULE_NAME.as_ptr().cast(),
    nm_priv: core::ptr::null_mut(),
    reserved: [core::ptr::null_mut(); 4],
};

extern "C" fn register_module() {
    // SAFETY: `addr_of_mut!` avoids creating a reference to the mutable static.
    unsafe { ffi::napi_module_register(core::ptr::addr_of_mut!(MODULE)) };
}

#[used]
#[unsafe(link_section = ".init_array")]
static REGISTER_MODULE: extern "C" fn() = register_module;
