//! Android integration used by platform/android. The Kotlin/Java activity and
//! JNI services live in that shell; this module only holds what the shared
//! application needs at runtime.
use crate::touch_feedback::Touch;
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
/// Hands the chosen icon's name to the activity.
type LauncherIconSwitch = Box<dyn Fn(&str) + Send + Sync>;
static LAUNCHER_ICON: OnceLock<LauncherIconSwitch> = OnceLock::new();

/// Names this platform to the settings that describe it.
pub(crate) const NAME: &str = "android";

/// The spell checker is the one the user chose in Android's settings, which the host brings
/// as `PlatformContext::spelling`.
pub(crate) const CHECKS_SPELLING: bool = false;

pub(crate) fn spell_checker() -> Option<std::sync::Arc<dyn crate::spelling::Checker>> {
    None
}

/// Supply ApplicationInfo.nativeLibraryDir, never a document-controlled path.
/// The APK uses extracted native libraries so this is a private installed file.
pub fn configure_pdfium(directory: PathBuf) -> Result<(), String> {
    if !directory.is_absolute() {
        return Err("Android did not provide an absolute native library directory.".into());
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

/// `onTrimMemory` from the activity, with the device's API level.
pub fn trim_memory(level: i32, sdk: i32) {
    if let Some(pressure) = super::memory_levels::android_trim_level(level, sdk) {
        crate::memory::memory_pressure(pressure);
    }
}

/// The activity forwards trim levels as they arrive; there is nothing to
/// subscribe to.
pub(crate) fn watch_memory_pressure() {}

/// Bionic returns free pages through mallopt. M_PURGE_FAST (API 37) is bounded
/// for frequent use, M_PURGE (API 28) returns every free page, and M_PURGE_ALL
/// (API 34) also drains every thread cache and takes longer. Options a device
/// lacks return 0, which is harmless, and fall back to M_PURGE.
pub(crate) fn purge_allocator(purge: crate::memory::Purge) {
    use crate::memory::Purge;
    use std::ffi::c_int;
    const M_PURGE: c_int = -101;
    const M_PURGE_ALL: c_int = -104;
    const M_PURGE_FAST: c_int = -105;
    unsafe extern "C" {
        fn mallopt(param: c_int, value: c_int) -> c_int;
    }
    let preferred = match purge {
        Purge::Fast => Some(M_PURGE_FAST),
        Purge::Normal => None,
        Purge::All => Some(M_PURGE_ALL),
    };
    // SAFETY: these options only return free pages; no pointers change.
    unsafe {
        if preferred.is_none_or(|option| mallopt(option, 0) != 1) {
            mallopt(M_PURGE, 0);
        }
    }
}

pub(crate) fn pdfium_library() -> Result<PathBuf, String> {
    PDFIUM_LIBRARY
        .get()
        .cloned()
        .ok_or_else(|| "PDF preview is not configured.".into())
}

/// The shell installs Slint's activity backend before entering the shared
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

/// Lifecycle callbacks arrive through FlectarActivity's JNI bridge.
pub(crate) fn install_preview_lifecycle() {}

/// Supply the bridge to FlectarActivity.setLauncherIcon, which receives the
/// icon's name and switches the launcher entry once the app leaves the
/// foreground.
pub fn configure_launcher_icon(switch: impl Fn(&str) + Send + Sync + 'static) {
    let _ = LAUNCHER_ICON.set(Box::new(switch));
}

/// Android apps may switch their launcher icon, so Settings offers the choice.
pub(crate) fn switches_app_icon() -> bool {
    true
}

pub(crate) fn show_app_icon(icon: AppIcon) {
    if let Some(switch) = LAUNCHER_ICON.get() {
        switch(icon.as_str());
    }
}

/// Android and iOS reach system fonts through the fontique system backend.
pub(crate) fn email_fonts() -> Option<&'static super::EmailFonts> {
    None
}

/// Only the iOS app brings a Chinese font.
pub(crate) fn bundled_chinese_font() -> Option<PathBuf> {
    None
}

pub(crate) fn composer_fonts() -> Option<&'static super::ComposerFonts> {
    Some(&super::android_fonts::COMPOSER_FONTS)
}

/// The composer reads Android's fonts only to fall back to them.
pub(crate) fn lists_installed_fonts() -> bool {
    false
}

/// What the host does with the clipboard beside the plain text that Slint
/// copies and pastes.
pub struct FormattedClipboard {
    /// The clipboard's text as HTML, unless it has no formatting.
    pub html: fn() -> Option<String>,
    /// The picture on the clipboard as a file.
    pub picture: fn() -> Option<Vec<u8>>,
    /// Copies HTML, and the plain text for apps that take no other. False when
    /// Android didn't take it.
    pub set_html: fn(&str, &str) -> bool,
}

static FORMATTED_CLIPBOARD: OnceLock<FormattedClipboard> = OnceLock::new();

/// Supply the host's clipboard, once and before the application starts.
pub fn configure_formatted_clipboard(clipboard: FormattedClipboard) {
    let _ = FORMATTED_CLIPBOARD.set(clipboard);
}

pub(crate) fn clipboard_html() -> Option<String> {
    (FORMATTED_CLIPBOARD.get()?.html)()
}

pub(crate) fn clipboard_picture() -> Option<Arc<[u8]>> {
    (FORMATTED_CLIPBOARD.get()?.picture)().map(Arc::from)
}

pub(crate) fn set_clipboard_html(html: &str, text: &str) -> bool {
    FORMATTED_CLIPBOARD
        .get()
        .is_some_and(|clipboard| (clipboard.set_html)(html, text))
}

/// Whether this copy may lead people to a page that names Flectar Mail on other
/// systems, as each release's page does.
pub(crate) fn may_name_other_systems() -> bool {
    true
}

static SELLS_SYNC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether this copy may send people to the web checkout for Flectar Mail
/// Sync. The APKs on GitHub may. One Google Play installed must not: Play
/// requires its own billing for in-app purchases.
pub(crate) fn sells_sync() -> bool {
    SELLS_SYNC.load(std::sync::atomic::Ordering::Relaxed)
}

/// Say whether Google Play installed this copy, before the app starts.
pub fn installed_by_play(play: bool) {
    SELLS_SYNC.store(!play, std::sync::atomic::Ordering::Relaxed);
}

static APP_SIGNING: OnceLock<super::AppSigning> = OnceLock::new();

/// Say which certificate signed this copy, by the SHA-1 and SHA-256 digests
/// of its DER encoding, before the app starts.
pub fn signed_with(sha1: &[u8], sha256: &[u8]) {
    let _ = APP_SIGNING.set(super::AppSigning::from_digests(sha1, sha256));
}

/// The certificate that signed this copy. Google picks the Cloud project for
/// a sign-in from it, through Play services, rather than from a client ID.
pub(crate) fn app_signing() -> Option<&'static super::AppSigning> {
    static UNKNOWN: super::AppSigning = super::AppSigning::unknown();
    Some(APP_SIGNING.get().unwrap_or(&UNKNOWN))
}

/// How this device appears in Flectar Mail Sync's device list: by its model,
/// such as "Pixel 8", as Chrome names Android devices. Android has no host
/// name for it, and the name the user gave the phone needs the Java APIs.
pub(crate) fn device_description() -> flectar_mail_core::device_sync::DeviceDescription {
    flectar_mail_core::device_sync::DeviceDescription {
        name: system_property(c"ro.product.model").unwrap_or_default(),
        platform: "android".to_owned(),
    }
}

/// A read-only system property, if set.
fn system_property(name: &std::ffi::CStr) -> Option<String> {
    let mut value = [0 as std::ffi::c_char; libc::PROP_VALUE_MAX as usize];
    // SAFETY: `value` holds PROP_VALUE_MAX bytes, the most the call writes,
    // and it ends them with a NUL.
    let length = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr()) };
    if length <= 0 {
        return None;
    }
    // SAFETY: the call wrote a NUL-terminated string into `value`.
    let value = unsafe { std::ffi::CStr::from_ptr(value.as_ptr()) };
    Some(value.to_string_lossy().trim().to_owned()).filter(|value| !value.is_empty())
}

/// Whether the activity is in front of the user, as its host reports it.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The activity was resumed (`true`) or paused. Coming to the front, the
/// user sees what came while the app wasn't running, and with an account set
/// up it is the moment to ask for permission to notify.
pub fn set_app_active(active: bool) {
    ACTIVE.store(active, Ordering::Relaxed);
    if active {
        crate::motion::system_changed();
        crate::notifications::app_became_active();
        follow_network_in_front();
        let _ = slint::invoke_from_event_loop(crate::notifications::ui::came_to_front);
        let _ = slint::invoke_from_event_loop(crate::composer::app_came_back);
        let _ = slint::invoke_from_event_loop(crate::whats_new::app_came_back);
    } else {
        follow_network_in_front();
        crate::notifications::app_left_the_front();
        let _ = slint::invoke_from_event_loop(crate::composer::app_left_the_front);
        let _ = slint::invoke_from_event_loop(crate::whats_new::app_left_the_front);
    }
}

/// The activity was stopped: it isn't on the screen any more, where Android
/// may end the app without a word.
pub fn app_was_hidden() {
    let _ = slint::invoke_from_event_loop(crate::composer::app_was_hidden);
}

/// Whether the activity is in front of the user.
pub(crate) fn app_is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// How the host reads Android's proxy settings; see [`configure_system_proxy`].
pub use flectar_mail_core::net::proxy::SystemProxies;

/// Supply the reader of Android's proxy settings, before the first
/// connection of the window or of a check in the background. The first
/// reader counts.
pub fn configure_system_proxy(reader: impl SystemProxies + 'static) {
    static CONFIGURED: std::sync::Once = std::sync::Once::new();
    CONFIGURED.call_once(|| flectar_mail_core::net::proxy::set_system_source(reader));
}

type MeteredRead = Box<dyn Fn() -> bool + Send + Sync>;

static METERED: OnceLock<MeteredRead> = OnceLock::new();

/// Supply the reader of whether the network in use is metered (#253),
/// `ConnectivityManager.isActiveNetworkMetered`, once.
pub fn configure_metered(read: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = METERED.set(Box::new(read));
}

/// Whether the network in use is metered, once the host told how to ask.
pub(crate) fn connection_metered() -> Option<bool> {
    METERED.get().map(|read| read())
}

static NETWORK: super::network_watch::NetworkWatch = super::network_watch::NetworkWatch::new();

/// Supply the bridge to NetworkWatch.java, once: it registers the callback of
/// ConnectivityManager for the default network (`true`) or takes it back, and
/// says whether that worked.
pub fn configure_network_watch(register: impl Fn(bool) -> bool + Send + Sync + 'static) {
    NETWORK.configure(register);
}

/// ConnectivityManager told of the default network: its number, and whether
/// it is metered. `None` when there is none.
pub fn network_changed(network: Option<(u64, bool)>) {
    NETWORK.told(Report {
        available: Some(network.is_some()),
        // Nothing is known of what the next one costs.
        metered: network.map(|(_, metered)| metered),
        network: network.map(|(network, _)| network),
    });
}

/// Pass on what Android tells of the network from now on, in place of the
/// window before.
pub(crate) fn follow_network(reported: impl Fn(Report) + Send + Sync + 'static) {
    NETWORK.follow(reported, app_is_active, super::metered::cost);
}

fn follow_network_in_front() {
    NETWORK.register(app_is_active, super::metered::cost);
}

type ReduceMotion = Box<dyn Fn() -> bool + Send + Sync>;

static REDUCE_MOTION: OnceLock<ReduceMotion> = OnceLock::new();

/// Supply the bridge to FlectarActivity.animationsRemoved, once.
pub fn configure_reduce_motion(read: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = REDUCE_MOTION.set(Box::new(read));
}

/// Remove animations, in the accessibility settings, asks apps to reduce
/// motion.
pub(crate) fn reduce_motion() -> bool {
    REDUCE_MOTION.get().is_some_and(|read| read())
}

/// Android announces no change of the setting, so the app reads it again
/// whenever it comes back to the front (`set_app_active`).
pub(crate) fn watch_reduce_motion() {}

/// Slint gives the icons in the system's bars a color that shows on the window.
pub(crate) fn appearance_changed(_app: &crate::AppWindow) {}

type Feel = Box<dyn Fn(i32) + Send + Sync>;

static FEEL: OnceLock<Feel> = OnceLock::new();

/// Supply the bridge to FlectarActivity.feel, once.
pub fn configure_touch_feedback(feel: impl Fn(i32) + Send + Sync + 'static) {
    let _ = FEEL.set(Box::new(feel));
}

pub(crate) fn touch_feedback(_window: &slint::Window, touch: Touch) {
    if let Some(feel) = FEEL.get() {
        match touch {
            Touch::Held => feel(0),
            Touch::Begun => {}
            Touch::Armed(true) => feel(1),
            Touch::Armed(false) => feel(2),
        }
    }
}

/// How long people hold something, which they choose in Android's settings.
pub(crate) fn hold_time(window: &slint::Window) -> Option<std::time::Duration> {
    let window = i_slint_core::window::WindowInner::from_pub(window);
    let platform = window.context().platform();
    Some(platform.long_press_interval(i_slint_core::InternalToken))
}

type SystemSwipes = Box<dyn Fn(f32) -> bool + Send + Sync>;

static SYSTEM_SWIPES: OnceLock<SystemSwipes> = OnceLock::new();

/// Supply the bridge to FlectarActivity.takesSwipeFrom, once.
pub fn configure_system_swipes(takes: impl Fn(f32) -> bool + Send + Sync + 'static) {
    let _ = SYSTEM_SWIPES.set(Box::new(takes));
}

type NavigationButtons = Box<dyn Fn() -> bool + Send + Sync>;

static NAVIGATION_BUTTONS: OnceLock<NavigationButtons> = OnceLock::new();

/// Supply the bridge to FlectarActivity.navigationHasButtons, once.
pub fn configure_navigation_buttons(shown: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = NAVIGATION_BUTTONS.set(Box::new(shown));
}

/// Only on an iPhone or iPad does a tap on the status bar mean the page's top.
pub(crate) fn watch_status_bar(_app: &crate::AppWindow) {}

/// Android has a Back of its own, which takes the swipes from its edges. The
/// app can have seen all of a quick one by then, so the rows ask whose it is.
pub(crate) fn watch_edge_swipes(app: &crate::AppWindow) {
    use slint::ComponentHandle as _;

    let window = app.as_weak();
    app.global::<crate::SwipeSettings>()
        .on_starts_system_gesture(move |x| {
            let (Some(takes), Some(app)) = (SYSTEM_SWIPES.get(), window.upgrade()) else {
                return false;
            };
            takes(x * app.window().scale_factor())
        });
    // Its Back can be a button too, in the bar at the end of the screen. The
    // window asks as that bar changes its height, which it does from buttons
    // to gestures as well.
    app.global::<crate::WindowChrome>()
        .on_end_has_buttons(|| NAVIGATION_BUTTONS.get().is_some_and(|shown| shown()));
}

/// The schemes Android makes from the wallpaper, a light one and a dark one.
#[cfg(wallpaper_colors)]
type WallpaperSchemes = [[u32; crate::look::material::ROLES]; 2];

#[cfg(wallpaper_colors)]
static WALLPAPER_SCHEMES: std::sync::Mutex<Option<WallpaperSchemes>> = std::sync::Mutex::new(None);

/// Supply `WallpaperColors.roles` as the activity starts, for the window it
/// opens. Android before version 12 has none.
#[cfg(wallpaper_colors)]
pub fn set_wallpaper_colors(roles: &[i32]) {
    let schemes = match roles.as_chunks::<{ crate::look::material::ROLES }>() {
        ([light, dark], []) => Some([light, dark].map(|roles| roles.map(i32::cast_unsigned))),
        _ => None,
    };
    *WALLPAPER_SCHEMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = schemes;
}

/// The schemes the window that opens now draws with, where Android has them.
#[cfg(wallpaper_colors)]
pub(crate) fn wallpaper_schemes() -> Option<WallpaperSchemes> {
    *WALLPAPER_SCHEMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the host reports and opens about the app's work in the background.
pub struct BackgroundBridge {
    /// Whether Android lets the app check for mail in the background now.
    pub state: Box<dyn Fn() -> super::BackgroundRefresh + Send + Sync>,
    /// The app's page in Settings, where its background use is allowed.
    pub open_settings: Box<dyn Fn() + Send + Sync>,
}

static BACKGROUND: OnceLock<BackgroundBridge> = OnceLock::new();

/// Supply the bridge to the host's background state, once.
pub fn configure_background(bridge: BackgroundBridge) {
    let _ = BACKGROUND.set(bridge);
}

pub(crate) fn background_refresh() -> super::BackgroundRefresh {
    BACKGROUND
        .get()
        .map_or(super::BackgroundRefresh::On, |bridge| (bridge.state)())
}

pub(crate) fn open_app_settings() {
    if let Some(bridge) = BACKGROUND.get() {
        (bridge.open_settings)();
    }
}

/// Keeps a mail store opened for a background errand open while the guard
/// lives, such as while a button's action goes to the server.
pub(crate) fn stay_awake() -> crate::notifications::engine::Hold {
    crate::notifications::engine::hold()
}
