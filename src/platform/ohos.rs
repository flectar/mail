//! OpenHarmony integration used by platform/ohos. The ArkTS shell and the
//! XComponent Slint backend live in that host tree; this module only holds
//! what the shared application needs at runtime.

use crate::spelling::{Checker, Language};
use flectar_mail_core::models::AppIcon;
use flectar_spell::{CheckError, Dictionary, IndexCache, PersonalWords, Speller};
use std::{
    collections::HashMap,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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

struct BundledDictionary {
    id: &'static str,
    aff: &'static [u8],
    dic: &'static [u8],
}

const BUNDLED_DICTIONARIES: &[BundledDictionary] = &[
    BundledDictionary {
        id: "en_US",
        aff: include_bytes!("../../crates/spellbook/vendor/en_US/en_US.aff"),
        dic: include_bytes!("../../crates/spellbook/vendor/en_US/en_US.dic"),
    },
    BundledDictionary {
        id: "fr_FR",
        aff: include_bytes!("../../crates/spellbook/vendor/fr_FR/fr.aff"),
        dic: include_bytes!("../../crates/spellbook/vendor/fr_FR/fr.dic"),
    },
];

struct OhosSpelling {
    speller: Speller,
    dictionaries: Vec<Dictionary>,
    /// Dictionaries whose last index attempt failed, and when to retry them.
    failed: Mutex<HashMap<String, Instant>>,
    indexing: Mutex<()>,
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("tmp");
    let temporary = path.with_extension(format!("{extension}.tmp"));
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)
}

fn bundled_stamp() -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for entry in BUNDLED_DICTIONARIES {
        for bytes in [entry.aff, entry.dic] {
            hash = (hash ^ bytes.len() as u64).wrapping_mul(0x100_0000_01b3);
            for &byte in bytes {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    format!("{}:{hash:016x}", env!("CARGO_PKG_VERSION"))
}

impl OhosSpelling {
    fn new(cache_dir: PathBuf, personal_dir: PathBuf) -> io::Result<Self> {
        let bundled = cache_dir.join("bundled");
        fs::create_dir_all(&bundled)?;
        let stamp_path = bundled.join("stamp");
        let expected_stamp = bundled_stamp();
        let stamp_matches =
            fs::read_to_string(&stamp_path).is_ok_and(|stamp| stamp.trim_end() == expected_stamp);
        let mut write_stamp = !stamp_matches;
        let mut dictionaries = Vec::new();
        for entry in BUNDLED_DICTIONARIES {
            let aff = bundled.join(format!("{}.aff", entry.id));
            let dic = bundled.join(format!("{}.dic", entry.id));
            // A matching stamp lets later launches skip reading the unpacked
            // dictionaries to compare them byte for byte.
            let unchanged = |path: &Path, bytes: &[u8]| {
                stamp_matches
                    && fs::metadata(path).is_ok_and(|metadata| {
                        metadata.is_file() && metadata.len() == bytes.len() as u64
                    })
            };
            if !unchanged(&aff, entry.aff) {
                write_if_changed(&aff, entry.aff)?;
                write_stamp = true;
            }
            if !unchanged(&dic, entry.dic) {
                write_if_changed(&dic, entry.dic)?;
                write_stamp = true;
            }
            dictionaries.push(Dictionary {
                name: entry.id.to_owned(),
                aff,
                dic,
            });
        }
        if write_stamp {
            fs::write(&stamp_path, &expected_stamp)?;
        }
        let speller = Speller::new(
            IndexCache::new(cache_dir.join("index")),
            Some(PersonalWords::new(personal_dir)),
        );
        Ok(Self {
            speller,
            dictionaries,
            failed: Mutex::new(HashMap::new()),
            indexing: Mutex::new(()),
        })
    }

    fn dictionaries_for(&self, languages: &[String]) -> Vec<Dictionary> {
        let failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        languages
            .iter()
            .filter_map(|id| {
                self.dictionaries
                    .iter()
                    .find(|dictionary| &dictionary.name == id)
            })
            .filter(|dictionary| {
                failed
                    .get(&dictionary.name)
                    .is_none_or(|retry_at| *retry_at <= now)
            })
            .cloned()
            .collect()
    }

    fn index(&self, unindexed: &[Dictionary]) {
        let _indexing = self.indexing.lock().unwrap_or_else(|e| e.into_inner());
        for dictionary in unindexed {
            if self.speller.cache().is_built(dictionary) {
                continue;
            }
            match self.speller.cache().build(dictionary) {
                Ok(()) => {
                    self.failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&dictionary.name);
                    tracing::info!(
                        dictionary = %dictionary.name,
                        "spelling: indexed bundled dictionary"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        dictionary = %dictionary.name,
                        "spelling: bundled dictionary unusable"
                    );
                    self.failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(
                            dictionary.name.clone(),
                            Instant::now() + Duration::from_secs(60),
                        );
                }
            }
        }
    }

    fn with_dictionaries<T>(
        &self,
        languages: &[String],
        checked: impl Fn(&[Dictionary]) -> Result<T, CheckError>,
    ) -> Result<T, String> {
        let dictionaries = self.dictionaries_for(languages);
        if dictionaries.is_empty() {
            return Err("No usable spelling dictionary is available.".into());
        }
        match checked(&dictionaries) {
            Err(CheckError::Unindexed(unindexed)) => {
                self.index(&unindexed);
                let dictionaries = self.dictionaries_for(languages);
                if dictionaries.is_empty() {
                    return Err("No usable spelling dictionary is available.".into());
                }
                checked(&dictionaries).map_err(|error| error.to_string())
            }
            result => result.map_err(|error| error.to_string()),
        }
    }
}

impl Checker for OhosSpelling {
    fn languages(&self) -> Vec<Language> {
        self.dictionaries
            .iter()
            .map(|dictionary| Language {
                id: dictionary.name.clone(),
                name: crate::spelling::names::display_name(&dictionary.name),
            })
            .collect()
    }

    fn check(
        &self,
        text: &str,
        languages: &[String],
        skip: &[Range<usize>],
        ignored: &[String],
    ) -> Result<Vec<Range<usize>>, String> {
        if languages.is_empty() {
            return Ok(Vec::new());
        }
        self.with_dictionaries(languages, |dictionaries| {
            self.speller.check(text, dictionaries, skip, |word| {
                ignored.iter().any(|ignored| ignored == word)
            })
        })
    }

    fn suggest(&self, word: &str, languages: &[String]) -> Result<Vec<String>, String> {
        self.with_dictionaries(languages, |dictionaries| {
            self.speller.suggest(word, dictionaries)
        })
    }

    fn add_word(&self, word: &str, language: &str) -> Result<(), String> {
        let dictionary = self
            .dictionaries
            .iter()
            .find(|dictionary| dictionary.name == language)
            .ok_or_else(|| format!("no {language} dictionary is bundled"))?;
        self.speller
            .add_word(word, dictionary)
            .map_err(|error| error.to_string())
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
    match OhosSpelling::new(cache_dir, personal_dir) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_dictionaries_check_suggest_and_store_personal_words() {
        let root = tempfile::tempdir().unwrap();
        let checker =
            OhosSpelling::new(root.path().join("cache"), root.path().join("data")).unwrap();
        let ids: Vec<String> = checker
            .languages()
            .into_iter()
            .map(|language| language.id)
            .collect();
        assert_eq!(ids, ["en_US", "fr_FR"]);

        let english = vec!["en_US".to_owned()];
        let text = "Teh cat sat on teh mat";
        let found = checker.check(text, &english, &[], &[]).unwrap();
        let words: Vec<&str> = found.iter().map(|range| &text[range.clone()]).collect();
        assert_eq!(words, ["Teh", "teh"]);
        let suggestions = checker.suggest("teh", &english).unwrap();
        assert!(
            suggestions.iter().any(|word| word == "the"),
            "{suggestions:?}"
        );

        checker.add_word("Flectar", "en_US").unwrap();
        assert!(
            checker
                .check("Flectar", &english, &[], &[])
                .unwrap()
                .is_empty()
        );

        let french = vec!["fr_FR".to_owned()];
        let text = "Bonjour le mndo";
        let found = checker.check(text, &french, &[], &[]).unwrap();
        let words: Vec<&str> = found.iter().map(|range| &text[range.clone()]).collect();
        assert_eq!(words, ["mndo"]);
    }

    #[test]
    fn unknown_spelling_languages_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let checker =
            OhosSpelling::new(root.path().join("cache"), root.path().join("data")).unwrap();
        let error = checker
            .check("hello", &["xx_XX".to_owned()], &[], &[])
            .unwrap_err();
        assert!(error.contains("No usable spelling dictionary"), "{error}");
    }
}
