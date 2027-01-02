//! OpenHarmony integration used by platform/ohos. The ArkTS shell and the
//! XComponent Slint backend live in that host tree; this module only holds
//! what the shared application needs at runtime.

use super::bundled_spelling::{BUNDLED, BundledSpelling, STAMP};
use crate::spelling::Checker;
use flectar_mail_core::connectivity::Report;
use flectar_mail_core::models::AppIcon;
use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock,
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

/// The languages chosen in the system's settings, best first.
static SYSTEM_LANGUAGES: OnceLock<Vec<String>> = OnceLock::new();

/// Supply the languages chosen in the system's settings, best first, as
/// language tags, the first with the region (#1309). Only ArkTS can read them:
/// `sys_locale` looks at environment variables here, which say nothing about
/// them. Call it before [`crate::run`] or a check in the background. The first
/// call counts, so a language changed in the system shows after a restart.
pub fn configure_system_languages(languages: Vec<String>) {
    let _ = SYSTEM_LANGUAGES.set(languages);
}

pub(crate) fn system_languages() -> Vec<String> {
    SYSTEM_LANGUAGES.get().cloned().unwrap_or_default()
}

pub(crate) fn system_language() -> Option<String> {
    SYSTEM_LANGUAGES.get()?.first().cloned()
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

static NETWORK: super::network_watch::NetworkWatch = super::network_watch::NetworkWatch::new();

/// Supply the system network watcher's registration bridge, once. The host
/// registers Network Kit's default-network callbacks while the app is in
/// front and reports each change through [`network_changed`].
pub fn configure_network_watch(register: impl Fn(bool) -> bool + Send + Sync + 'static) {
    NETWORK.configure(register);
}

/// Report the default network the system just described.
pub fn network_changed(available: bool, metered: Option<bool>, network: Option<u64>) {
    NETWORK.told(Report {
        available: Some(available),
        metered,
        network,
    });
}

/// Tell `reported` about the network now and whenever it changes from the
/// host's Network Kit callbacks.
pub(crate) fn follow_network(reported: impl Fn(Report) + Send + Sync + 'static) {
    NETWORK.follow(reported, app_is_active, super::metered::cost);
}

fn follow_network_in_front() {
    NETWORK.register(app_is_active, super::metered::cost);
}

/// Whether the app is in front of the user, as the page reports it from the
/// ability and window lifecycle.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The app came to the front (`true`) or went behind another app. Account
/// changes that request notification permission come from the foreground
/// session, and returning forgets the mail the user has now seen.
pub fn set_app_active(active: bool) {
    ACTIVE.store(active, Ordering::Relaxed);
    follow_network_in_front();
    if active {
        crate::motion::system_changed();
        #[cfg(background_checks)]
        {
            crate::notifications::app_became_active();
            let _ = slint::invoke_from_event_loop(crate::notifications::ui::came_to_front);
        }
        let _ = slint::invoke_from_event_loop(crate::composer::app_came_back);
        let _ = slint::invoke_from_event_loop(crate::whats_new::app_came_back);
    } else {
        #[cfg(background_checks)]
        crate::notifications::app_left_the_front();
        let _ = slint::invoke_from_event_loop(crate::composer::app_left_the_front);
        let _ = slint::invoke_from_event_loop(crate::whats_new::app_left_the_front);
    }
}

/// The app went to the background: it isn't on the screen any more, where the
/// system may end it without a word.
pub fn app_was_hidden() {
    let _ = slint::invoke_from_event_loop(crate::composer::app_was_hidden);
}

/// Whether the app is in front of the user.
pub(crate) fn app_is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Whether the app may check for new mail in the background. The host
/// schedules the check through WorkScheduler; the user can turn it off in
/// Settings, which the shared dispatcher reports through
/// `checks_wanted`.
#[cfg(background_checks)]
pub(crate) fn background_refresh() -> super::BackgroundRefresh {
    super::BackgroundRefresh::On
}

#[cfg(background_checks)]
pub(crate) fn open_app_settings() {}

/// Keep the mail store open for a button's action to reach the server, as
/// Android does with its background engine.
#[cfg(background_engine)]
pub(crate) fn stay_awake() -> crate::notifications::engine::Hold {
    crate::notifications::engine::hold()
}

/// OpenHarmony has no spell checker for apps, so the app checks with the
/// Hunspell dictionary it bundles (`super::bundled_spelling`).
pub(crate) const CHECKS_SPELLING: bool = true;

/// Where the bundled dictionaries are unpacked and indexed, and where the
/// words the user adds are kept.
static SPELLING_DIRS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();

/// Supply the cache directory for the bundled dictionaries and their indexes,
/// and the data directory for the words the user adds, before the
/// application starts. Nothing is written there until a message is checked.
pub fn configure_spelling(cache_dir: PathBuf, personal_dir: PathBuf) {
    let _ = SPELLING_DIRS.set((cache_dir, personal_dir));
}

/// The directories for spelling. Tests configure none, so they get a fixed
/// one, which later runs reuse.
fn spelling_dirs() -> Option<(PathBuf, PathBuf)> {
    SPELLING_DIRS.get().cloned().or_else(|| {
        cfg!(test).then(|| {
            let dir = std::env::temp_dir().join("flectar-mail-spelling-test");
            (dir.join("cache"), dir.join("data"))
        })
    })
}

/// The checker for the bundled dictionaries, which touches nothing on disk
/// until a message is checked.
pub(crate) fn spell_checker() -> Option<Arc<dyn Checker>> {
    static CHECKER: OnceLock<Arc<dyn Checker>> = OnceLock::new();
    if let Some(checker) = CHECKER.get() {
        return Some(Arc::clone(checker));
    }
    let Some((cache_dir, personal_dir)) = spelling_dirs() else {
        tracing::warn!("spelling: the host configured no directories for the dictionaries");
        return None;
    };
    let checker: Arc<dyn Checker> = Arc::new(BundledSpelling::new(
        BUNDLED,
        STAMP,
        cache_dir,
        personal_dir,
    ));
    Some(Arc::clone(CHECKER.get_or_init(|| checker)))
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

type AppIconSink = Box<dyn Fn(AppIcon) + Send + Sync>;

static APP_ICON_SINK: OnceLock<AppIconSink> = OnceLock::new();

/// Supply the host's app icon switch, before the application starts. The
/// host maps each icon to the alternate icon declared in app.json5
/// (`bundleManager.setAlternateIcon`), which apps may switch to from API 26,
/// so it supplies one only there.
pub fn configure_app_icon(sink: impl Fn(AppIcon) + Send + Sync + 'static) {
    let _ = APP_ICON_SINK.set(Box::new(sink));
}

/// Settings offers the choice where the host supplied its switch.
pub(crate) fn switches_app_icon() -> bool {
    APP_ICON_SINK.get().is_some()
}

pub(crate) fn show_app_icon(icon: AppIcon) {
    if let Some(sink) = APP_ICON_SINK.get() {
        sink(icon);
    }
}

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

/// Only the iOS app brings a Chinese font.
pub(crate) fn bundled_chinese_font() -> Option<PathBuf> {
    None
}

/// The composer reads the fonts in the directory `email_fonts` names.
pub(crate) fn composer_fonts() -> Option<&'static super::ComposerFonts> {
    None
}

/// Whether this form factor offers the system's installed fonts by name. The
/// 2in1 desktop lists them; the host sets this before the application starts.
static LISTS_INSTALLED_FONTS: AtomicBool = AtomicBool::new(false);

/// Say whether this device lists its installed fonts (2in1), before the
/// application starts.
pub fn configure_installed_fonts(offered: bool) {
    LISTS_INSTALLED_FONTS.store(offered, Ordering::Relaxed);
}

pub(crate) fn lists_installed_fonts() -> bool {
    LISTS_INSTALLED_FONTS.load(Ordering::Relaxed)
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
type ClipboardImageReader = fn() -> Option<Arc<[u8]>>;
static CLIPBOARD_IMAGE: OnceLock<ClipboardImageReader> = OnceLock::new();

/// Supply the host's reader of the clipboard's picture as PNG, before the
/// application starts. The host reads only when it is called, on a paste.
pub fn configure_clipboard_image(reader: ClipboardImageReader) {
    let _ = CLIPBOARD_IMAGE.set(reader);
}

pub(crate) fn clipboard_image_png() -> Option<Arc<[u8]>> {
    CLIPBOARD_IMAGE.get().and_then(|reader| reader())
}

/// Whether this build may send people to the web checkout for Flectar Mail Sync.
/// HarmonyOS apps ship only through AppGallery, which requires Huawei's
/// in-app purchases, so this build only shows what the group pays.
pub(crate) fn sells_sync() -> bool {
    false
}

/// Whether this copy may lead people to a page that names Flectar Mail on other
/// systems, as each release's page does.
pub(crate) fn may_name_other_systems() -> bool {
    true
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

/// Whether the host offers AI agents on this device.
static SERVES_AGENTS: AtomicBool = AtomicBool::new(false);

/// Offer AI agents on this device, before the application starts. The app
/// answers them only while it runs in the foreground, so the host offers
/// them where an agent's app can work beside it. Off until the host says.
pub fn configure_agents(offered: bool) {
    SERVES_AGENTS.store(offered, Ordering::Relaxed);
}

pub(crate) fn serves_agents() -> bool {
    SERVES_AGENTS.load(Ordering::Relaxed)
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

/// The host draws nothing in the window that is light or dark as the app is.
pub(crate) fn appearance_changed(_app: &crate::AppWindow) {}

/// The system has a Back of its own, which takes the swipes from its edges.
pub(crate) fn watch_edge_swipes(_app: &crate::AppWindow) {}
