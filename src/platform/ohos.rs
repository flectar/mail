//! OpenHarmony integration used by platform/ohos. The ArkTS shell and the
//! XComponent Slint backend live in that host tree; this module only holds
//! what the shared application needs at runtime.

use super::bundled_spelling::{BUNDLED, BundledSpelling};
use crate::spelling::Checker;
use flectar_mail_core::models::AppIcon;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

static PDFIUM_LIBRARY: OnceLock<PathBuf> = OnceLock::new();

/// Names this platform to the settings that describe it.
pub(crate) const NAME: &str = "ohos";

/// How the host reads the system's proxy settings; see
/// [`configure_system_proxy`].
pub use flectar_mail_core::net::proxy::SystemProxies;

/// Supply the reader of the system's proxy settings, before the first
/// connection. The first reader counts.
pub fn configure_system_proxy(reader: impl SystemProxies + 'static) {
    static CONFIGURED: std::sync::Once = std::sync::Once::new();
    CONFIGURED.call_once(|| flectar_mail_core::net::proxy::set_system_source(reader));
}

type MeteredRead = Box<dyn Fn() -> bool + Send + Sync>;

static METERED: OnceLock<MeteredRead> = OnceLock::new();

/// Supply the reader of whether the default network is metered (#253),
/// Network Kit's `OH_NetConn_IsDefaultNetMetered`, once.
pub fn configure_metered(read: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = METERED.set(Box::new(read));
}

/// Whether the default network is metered, once the host told how to ask.
pub(crate) fn connection_metered() -> Option<bool> {
    METERED.get().map(|read| read())
}

/// The native window is the app while the page is showing; account changes
/// that request notification permission come from that foreground session.
pub(crate) fn app_is_active() -> bool {
    true
}

/// Spell checking uses the Hunspell dictionaries bundled in the hap, since
/// OpenHarmony provides no spell-checking service for third-party apps.
pub(crate) const CHECKS_SPELLING: bool = true;

/// Where the bundled dictionaries are unpacked and their indexes kept, and
/// where words the user adds are stored. The host sets both before startup.
static SPELL_DIRS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();

/// The shared spelling checker, created from the bundled dictionaries once a
/// first attempt succeeds.
static CHECKER: OnceLock<Arc<dyn Checker>> = OnceLock::new();
/// Serializes first-time checker setup between the warmup and UI threads.
static CHECKER_INIT: Mutex<()> = Mutex::new(());

/// Supply the writable cache and durable data directories for spell checking.
pub fn configure_spell(cache_dir: PathBuf, personal_dir: PathBuf) {
    if SPELL_DIRS.set((cache_dir, personal_dir)).is_ok() {
        let _ = std::thread::Builder::new()
            .name("flectar-spell-warmup".into())
            .spawn(|| {
                let _ = spell_checker();
            });
    }
}

fn spell_dirs() -> Option<(PathBuf, PathBuf)> {
    if let Some(dirs) = SPELL_DIRS.get() {
        return Some(dirs.clone());
    }
    #[cfg(test)]
    {
        static TEST_DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
        let dir = TEST_DIR.get_or_init(|| tempfile::tempdir().expect("spell test directory"));
        Some((dir.path().join("cache"), dir.path().join("data")))
    }
    #[cfg(not(test))]
    {
        None
    }
}

pub(crate) fn spell_checker() -> Option<Arc<dyn Checker>> {
    if let Some(checker) = CHECKER.get() {
        return Some(Arc::clone(checker));
    }
    let Some((cache_dir, personal_dir)) = spell_dirs() else {
        tracing::warn!("spelling: writable dictionary directories were not configured");
        return None;
    };
    let _initializing = CHECKER_INIT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(checker) = CHECKER.get() {
        return Some(Arc::clone(checker));
    }
    match BundledSpelling::new(BUNDLED, cache_dir, personal_dir) {
        Ok(checker) => {
            tracing::info!("spelling: bundled Hunspell dictionaries available");
            let checker: Arc<dyn Checker> = Arc::new(checker);
            let stored = CHECKER.get_or_init(|| Arc::clone(&checker));
            Some(Arc::clone(stored))
        }
        Err(error) => {
            tracing::warn!(%error, "spelling: could not unpack bundled dictionaries");
            None
        }
    }
}

/// Supply the application's native library directory (the hap's `libs/<abi>`,
/// which the host derives from its own loaded module path). Never a
/// document-controlled path.
pub fn configure_pdfium(directory: PathBuf) -> Result<(), String> {
    if !directory.is_absolute() {
        return Err("OpenHarmony did not provide an absolute native library directory.".into());
    }
    let path = directory.join("libpdfium.so");
    if let Some(existing) = PDFIUM_LIBRARY.get() {
        return if existing == &path {
            Ok(())
        } else {
            Err("PDF library directory changed.".into())
        };
    }
    PDFIUM_LIBRARY
        .set(path)
        .map_err(|_| "PDF library already configured.".into())
}

/// `onMemoryLevel` from the ability, forwarded by the page.
pub fn memory_level(level: i32) {
    if let Some(pressure) = super::memory_levels::ohos_memory_level(level) {
        crate::memory::memory_pressure(pressure);
    }
}

/// The ability forwards memory levels as they arrive; there is nothing to
/// subscribe to.
pub(crate) fn watch_memory_pressure() {}

/// OpenHarmony's C library stubs `mallopt` and has no `malloc_trim`, so only
/// the app's own caches can be released.
pub(crate) fn purge_allocator(_purge: crate::memory::Purge) {}

pub(crate) fn pdfium_library() -> Result<PathBuf, String> {
    PDFIUM_LIBRARY
        .get()
        .cloned()
        .ok_or_else(|| "PDF preview is not configured.".into())
}

/// The slint-ohos backend installs the platform (and selects the renderer
/// itself, with an automatic software fallback) before entering the shared
/// application, so only the renderer name is reported here.
pub(crate) fn select_renderer() -> Result<&'static str, slint::PlatformError> {
    Ok("software")
}

pub(crate) fn lower_current_thread_priority() {
    // SAFETY: nice only adjusts the calling thread's scheduling priority.
    unsafe {
        libc::nice(10);
    }
}

/// Preview lifecycle is owned by the ArkTS shell.
pub(crate) fn install_preview_lifecycle() {}

/// Switching the home screen icon is a system API on OpenHarmony
/// (`bundleManager.enableDynamicIcon`), so Settings does not offer the choice.
pub(crate) const SWITCHES_APP_ICON: bool = false;

/// Only the default icon reaches here; see [`SWITCHES_APP_ICON`].
pub(crate) fn show_app_icon(_icon: AppIcon) {}

static EMAIL_FONTS: OnceLock<super::EmailFonts> = OnceLock::new();

/// Supply the platform fonts and the fallback policy the backend applies to
/// the Slint UI, before the application starts. OpenHarmony ships no
/// Fontconfig, so the email renderer and the composer load them explicitly.
pub fn configure_email_fonts(fonts: super::EmailFonts) {
    let _ = EMAIL_FONTS.set(fonts);
}

pub(crate) fn email_fonts() -> Option<&'static super::EmailFonts> {
    EMAIL_FONTS.get()
}

/// Google sign-in here names its OAuth client by client ID, whatever key
/// signed the app.
pub(crate) fn app_signing() -> Option<&'static super::AppSigning> {
    None
}

/// Reads the clipboard's HTML when the user pastes.
static CLIPBOARD_HTML: OnceLock<fn() -> Option<String>> = OnceLock::new();

/// Supply the host's reader of the clipboard's HTML, before the application
/// starts. The host reads only when it is called, which is on a paste.
pub fn configure_clipboard_html(reader: fn() -> Option<String>) {
    let _ = CLIPBOARD_HTML.set(reader);
}

pub(crate) fn clipboard_html() -> Option<String> {
    CLIPBOARD_HTML.get().and_then(|reader| reader())
}

/// Reads the clipboard's picture as PNG when the user pastes it.
static CLIPBOARD_IMAGE: OnceLock<fn() -> Option<Vec<u8>>> = OnceLock::new();

/// Supply the host's reader of the clipboard's picture as PNG, before the
/// application starts. The host reads only when it is called, on a paste.
pub fn configure_clipboard_image(reader: fn() -> Option<Vec<u8>>) {
    let _ = CLIPBOARD_IMAGE.set(reader);
}

pub(crate) fn clipboard_image_png() -> Option<Vec<u8>> {
    CLIPBOARD_IMAGE.get().and_then(|reader| reader())
}

/// Whether this build may send people to the web checkout for Flectar Mail Sync.
/// HarmonyOS apps ship only through AppGallery, which requires Huawei's
/// in-app purchases, so this build only shows what the group pays.
pub(crate) fn sells_sync() -> bool {
    false
}

/// The device's market name, which the host reads before the app starts.
static DEVICE_NAME: OnceLock<String> = OnceLock::new();

/// Supply the device's market name, such as "HUAWEI MateBook Pro", before the
/// application starts. A blank name leaves the shared default.
pub fn configure_device_name(name: &str) {
    let name = name.trim();
    if !name.is_empty() {
        let _ = DEVICE_NAME.set(name.to_owned());
    }
}

/// How this device appears in Flectar Mail Sync's device list: by its market
/// name, as Android uses its model name, or else by the shared default.
pub(crate) fn device_description() -> flectar_mail_core::device_sync::DeviceDescription {
    let name = match DEVICE_NAME.get() {
        Some(name) => name.clone(),
        None => flectar_mail_core::device_sync::DeviceDescription::default().name,
    };
    flectar_mail_core::device_sync::DeviceDescription {
        name,
        platform: "harmonyos".to_owned(),
    }
}

/// The animation reduction setting, as the page last reported it.
static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);

/// The page reports animation reduction, from the accessibility settings of
/// API 23 and later, when it shows and whenever the setting changes.
pub fn set_reduce_motion(reduced: bool) {
    REDUCE_MOTION.store(reduced, Ordering::Relaxed);
    crate::motion::system_changed();
}

pub(crate) fn reduce_motion() -> bool {
    REDUCE_MOTION.load(Ordering::Relaxed)
}

/// Changes arrive through `set_reduce_motion`.
pub(crate) fn watch_reduce_motion() {}
