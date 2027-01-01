//! Host integration layer. This is the only application module that names a
//! mobile operating system; shared code selects behaviour with the `mobile`,
//! `desktop` and `linux_desktop` aliases from build.rs and calls the items
//! re-exported here. Every mobile module provides the same crate-internal
//! items, so a new platform adds one module instead of editing call sites.
//! See platform/README.md for the full host contract.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::*;

#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "ios")]
pub use ios::*;

/// The iOS Keychain credential store, whose rules every platform tests.
#[cfg(any(test, target_os = "ios"))]
mod keychain;
/// The iOS sign-in session broker, whose rules every platform tests.
#[cfg(any(test, target_os = "ios"))]
mod web_authentication;

/// Whether the system lets the app check for new mail in the background.
#[cfg(background_checks)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundRefresh {
    On,
    /// Turned off for the app, or not allowed on the device.
    Off,
    /// Paused by Low Power Mode.
    LowPower,
}

#[cfg(target_env = "ohos")]
mod ohos;
#[cfg(target_env = "ohos")]
pub use ohos::*;

/// The spelling dictionaries OpenHarmony builds bundle, whose rules every
/// platform tests.
#[cfg(any(test, target_env = "ohos"))]
mod bundled_spelling;

/// The most clipboard HTML a formatted paste uses, so a host that reads the
/// clipboard's HTML can leave longer HTML out.
pub use crate::compose_paste::MAX_HTML_BYTES as MAX_CLIPBOARD_HTML_BYTES;

/// Android and OpenHarmony memory levels, whose mapping every platform tests.
#[cfg(any(test, target_os = "android", target_env = "ohos"))]
mod memory_levels;

/// Which window hears what Android tells of the network, whose rules every
/// platform tests.
#[cfg(any(test, target_os = "android"))]
mod network_watch;

/// Which key signed an Android copy, whose rules every platform tests.
#[cfg(any(test, target_os = "android"))]
mod android_signing;

/// How this copy is installed on Windows, whose command parsing every
/// platform tests.
#[cfg(any(test, target_os = "windows"))]
pub(crate) mod windows_install;
/// Pipes and other kernel objects only the current user can open.
#[cfg(target_os = "windows")]
pub(crate) mod windows_security;

/// What AppKit asks the app's delegate.
#[cfg(target_os = "macos")]
pub(crate) mod app_delegate;

/// The material the system draws behind a window, which the Windows-style
/// look stands on.
#[cfg(system_material)]
pub(crate) mod system_material;
/// The sidebar AppKit draws, which the Apple-style look puts under a window's
/// own pixels.
#[cfg(appkit_look)]
pub(crate) mod system_sidebar;
/// The system's own symbols, which the Apple-style look shows as its icons.
#[cfg(system_symbols)]
pub(crate) mod system_symbols;

#[cfg(any(test, target_os = "android"))]
mod android_fonts;

/// The languages chosen in the system's settings, best first, as locales.
#[cfg(not(target_env = "ohos"))]
pub(crate) fn system_languages() -> Vec<String> {
    sys_locale::get_locales().collect()
}

/// The first of [`system_languages`].
#[cfg(not(target_env = "ohos"))]
pub(crate) fn system_language() -> Option<String> {
    sys_locale::get_locale()
}

/// Google's servers can be reached, which isn't so where HarmonyOS devices
/// are sold.
pub(crate) const REACHES_GOOGLE: bool = cfg!(not(target_env = "ohos"));

/// The system can keep a window out of screen sharing, recordings and
/// screenshots. Macs, Linux, iPhones and iPads have nothing that works, and
/// OpenHarmony's `setWindowPrivacyMode` isn't built yet.
pub(crate) const HIDES_WINDOWS: bool = cfg!(any(target_os = "windows", target_os = "android"));

/// Hides the app's windows from screen sharing, or shows them there again.
/// `keep` has a system that keeps the choice for the next start keep it.
/// Returns whether the system took it for each window.
#[cfg(target_os = "windows")]
#[cfg_attr(test, allow(unused_imports))]
pub(crate) use crate::window_chrome::hide_from_screen_sharing;
#[cfg(not(any(target_os = "windows", target_os = "android")))]
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn hide_from_screen_sharing(_hidden: bool, _keep: bool) -> bool {
    true
}

/// The operating system's proxy settings.
mod system_proxy;
// Whether the connection is metered (#253).
pub(crate) mod metered;
pub(crate) use system_proxy::install as install_system_proxy;

/// Fonts a host without Fontconfig hands to the email (Blitz/Parley) renderer
/// and the composer: the platform font directory, and the fallback policy the
/// host applies to its own UI, so mail content falls back the same way.
pub struct EmailFonts {
    /// The platform font directory.
    pub dir: &'static std::path::Path,
    /// Family-name fragments of the Han (CJK) faces, most preferred first.
    pub han_families: &'static [&'static str],
    /// Scripts, as ISO 15924 tags, that fall back to every system family.
    pub fallback_scripts: &'static [[u8; 4]],
}

/// Desktop reach system fonts through the fontique system backend.
#[cfg(desktop)]
pub(crate) fn email_fonts() -> Option<&'static EmailFonts> {
    None
}

/// Only the iOS app brings a Chinese font.
#[cfg(desktop)]
pub(crate) fn bundled_chinese_font() -> Option<std::path::PathBuf> {
    None
}

/// Fonts for the composer on a phone, where cosmic-text knows neither the font
/// folder nor which font draws which script.
pub(crate) struct ComposerFonts {
    /// The font files to load, or folders of them.
    pub files: fn() -> Vec<std::path::PathBuf>,
    /// The families that draw a script, best first. `Common` stands for the
    /// signs scripts share, after the app's own fonts.
    pub families: fn(unicode_script::Script) -> &'static [&'static str],
    /// The families that draw Han ideographs as a language writes them, best
    /// first, after the interface's own.
    pub han_families: fn(crate::han_fallback::HanLanguage) -> &'static [&'static str],
}

/// The composer finds a desktop's fonts itself.
#[cfg(desktop)]
pub(crate) fn composer_fonts() -> Option<&'static ComposerFonts> {
    None
}

/// Whether Settings and the composer offer the device's installed fonts by name.
/// Desktops do; mobile platforms say whether their form factor can read system font files.
#[cfg(desktop)]
pub(crate) fn lists_installed_fonts() -> bool {
    true
}

/// The certificate that signed an Android copy of the app. Google picks the
/// Cloud project for a sign-in from it rather than from a client ID, and only
/// one project can register each certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppSigning {
    /// Signed with Flectar's release key, as copies from GitHub and Google
    /// Play are. Its Google registration belongs to Flectar Mail's project.
    pub flectar_key: bool,
    /// The certificate's SHA-1, colon-separated, as a Google Cloud Android
    /// client asks for it. Empty when Android didn't say.
    pub sha1: String,
    /// The certificate's base64 SHA-1, the signature hash that a Microsoft
    /// Entra Android platform asks for.
    pub microsoft_hash: String,
}

impl AppSigning {
    /// The SHA-1 with a break allowed after each colon, so that a narrow
    /// screen wraps it between pairs of digits.
    pub fn sha1_shown(&self) -> String {
        self.sha1.replace(':', ":\u{200B}")
    }
}

/// Google sign-in here names its OAuth client by client ID, whatever key
/// signed the app.
#[cfg(desktop)]
pub(crate) fn app_signing() -> Option<&'static AppSigning> {
    None
}

/// Whether Google sign-in can start in this copy.
pub fn google_sign_in_available() -> bool {
    use flectar_mail_core::{models::Provider, oauth::providers};
    match app_signing() {
        // A client ID from Settings changes nothing here. Flectar's key
        // belongs to Flectar Mail's own project, which a build opens to
        // sign-in by bundling its client ID. Another key is the signer's own
        // to register.
        Some(signing) => {
            providers::has_bundled_credentials(Provider::Gmail) || !signing.flectar_key
        }
        None => providers::resolve_credentials(Provider::Gmail).is_ok(),
    }
}

/// Whether this build may send people to the web checkout for Flectar Mail Sync.
/// Direct downloads, Flathub and the Microsoft Store allow it; a store that
/// requires its own in-app purchases doesn't.
#[cfg(desktop)]
pub(crate) fn sells_sync() -> bool {
    true
}

/// The system this build is for, as the interface names it where something is
/// about one system only.
pub(crate) const fn system() -> &'static str {
    if cfg!(target_env = "ohos") {
        "ohos"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Whether this copy may lead people to a page that names Flectar Mail on other
/// systems, as each release's page does. The App Store's rules refuse that, on
/// the Mac too, where a copy from the store or TestFlight holds its receipt.
#[cfg(desktop)]
pub(crate) fn may_name_other_systems() -> bool {
    !(cfg!(target_os = "macos")
        && std::env::current_exe().is_ok_and(|executable| holds_store_receipt(&executable)))
}

/// Whether the app bundle with this executable in it, `Contents/MacOS/…`,
/// holds a receipt of the Mac App Store.
#[cfg(desktop)]
fn holds_store_receipt(executable: &std::path::Path) -> bool {
    executable
        .parent()
        .and_then(std::path::Path::parent)
        .is_some_and(|contents| contents.join("_MASReceipt/receipt").is_file())
}

/// How this device appears in Flectar Mail Sync's device list: its host name and
/// operating system.
#[cfg(desktop)]
pub(crate) fn device_description() -> flectar_mail_core::device_sync::DeviceDescription {
    flectar_mail_core::device_sync::DeviceDescription::default()
}

/// Build the platform context for the process launcher in src/desktop.rs.
#[cfg(desktop)]
pub fn launch_context() -> Result<crate::PlatformContext, flectar_mail_core::error::CoreError> {
    crate::PlatformContext::desktop()
}

/// Optional host bridge for a native touch text-selection magnifier (e.g.
/// `android.widget.Magnifier` on Android API 28+). Coordinates are in physical
/// window pixels.
pub struct MagnifierBridge {
    pub show: Box<dyn Fn(f32, f32) + Send + Sync>,
    pub dismiss: Box<dyn Fn() + Send + Sync>,
}

static MAGNIFIER: std::sync::OnceLock<MagnifierBridge> = std::sync::OnceLock::new();

/// Supply the native selection magnifier bridge, once.
pub fn configure_magnifier(bridge: MagnifierBridge) {
    let _ = MAGNIFIER.set(bridge);
}

pub(crate) fn show_magnifier(x_px: f32, y_px: f32) {
    if let Some(bridge) = MAGNIFIER.get() {
        (bridge.show)(x_px, y_px);
    }
}

pub(crate) fn dismiss_magnifier() {
    if let Some(bridge) = MAGNIFIER.get() {
        (bridge.dismiss)();
    }
}

#[cfg(all(test, desktop))]
#[test]
fn a_copy_from_the_mac_app_store_holds_a_receipt() {
    let folder = tempfile::tempdir().unwrap();
    let contents = folder.path().join("Flectar Mail.app/Contents");
    let executable = contents.join("MacOS/flectar-mail");
    std::fs::create_dir_all(contents.join("_MASReceipt")).unwrap();
    assert!(!holds_store_receipt(&executable));
    std::fs::write(contents.join("_MASReceipt/receipt"), "").unwrap();
    assert!(holds_store_receipt(&executable));
}
