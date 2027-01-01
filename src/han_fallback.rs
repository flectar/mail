//! Font fallback for Han ideographs, ordered by language.
//!
//! Chinese, Japanese and Korean share the Han code points, but each region's
//! fonts cover a different set of them: Japanese fonts lack Simplified-only
//! forms such as 暂 and 务. fontique asks the system for a single family per
//! script and, for text without a language, the system answers with the font
//! of its own language. On a Japanese Mac the only Han fallback was Hiragino,
//! so Simplified Chinese text lost those characters (#304).
//!
//! Browsers keep a list of CJK languages and try the font of each in turn:
//! the content language, then the user's and the system's languages, then a
//! fixed order that puts Chinese first because its fonts cover the most
//! characters (Firefox `gfxPlatformFontList::AppendCJKPrefLangs` with
//! `font.cjk_pref_fallback_order`, Chromium `LayoutLocale::LocaleForHan`).
//! This module builds the same list from the family the system picks for each
//! language, so the UI and mail bodies fall back through all of them. Each
//! family is only opened when the ones before it lack a character.
//!
//! # When fontique changes
//!
//! Check this module on every parley/fontique (or Slint) upgrade. Upstream,
//! linebender/parley#689 makes fontique return the system's ordered list per
//! script and language and look up single characters it still lacks.
//!
//! - Once fontique returns several families per key (CoreText cascade list,
//!   DirectWrite and Fontconfig per character), missing characters are fixed
//!   there. Keep this module only for the order: Slint never passes the UI
//!   language to parley, so text without a language would follow the system
//!   language again. Drop it entirely when Slint lays out text in the UI
//!   language as well.
//! - `use_traditional_heiti` goes when fontique picks Heiti TC for Traditional
//!   Chinese itself, or when skrifa reads `hvgl` outlines and fontique stops
//!   dropping PingFang (googlefonts/fontations#1369, linebender/parley#929).
//! - `use_bundled_chinese` and resources/fonts/noto-sans-sc go when skrifa reads
//!   `hvgl` outlines and fontique stops dropping PingFang, on every iOS version
//!   the app still supports.
//! - `warm_up` goes with `HanFonts::discover`: it only makes the same CoreText
//!   lookups earlier.
//! - fontique files Simplified Chinese and text without a language under one
//!   key, so mail marked `zh-CN` follows the UI order. When it keeps them
//!   apart, give `zh-CN` its own key in `HanFonts::install`.
//! - `ComposeFallback` is about cosmic-text, not fontique: it stays while the
//!   composer uses cosmic-text.

use crate::platform::ComposerFonts;
use parley::fontique::{Collection, FallbackKey, FamilyId, Language, Script};
use std::cell::RefCell;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const HAN: Script = Script::from_bytes(*b"Hani");

/// A language whose fonts draw Han ideographs in their own way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HanLanguage {
    Simplified,
    HongKong,
    Traditional,
    Japanese,
    Korean,
}

impl HanLanguage {
    /// Firefox's default `font.cjk_pref_fallback_order`, tried after the
    /// languages the user prefers.
    pub(crate) const FALLBACK_ORDER: [Self; 5] = [
        Self::Simplified,
        Self::HongKong,
        Self::Traditional,
        Self::Japanese,
        Self::Korean,
    ];

    fn index(self) -> usize {
        self as usize
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Simplified => "zh-CN",
            Self::HongKong => "zh-HK",
            Self::Traditional => "zh-TW",
            Self::Japanese => "ja",
            Self::Korean => "ko",
        }
    }

    /// The CJK language a BCP 47 or POSIX locale names, such as `ja-JP`,
    /// `zh-Hant-HK` or `zh_TW.UTF-8`.
    pub(crate) fn from_locale(locale: &str) -> Option<Self> {
        let mut subtags = locale
            .split(['-', '_', '.', '@'])
            .filter(|part| !part.is_empty());
        let language = subtags.next()?;
        if language.eq_ignore_ascii_case("ja") {
            return Some(Self::Japanese);
        }
        if language.eq_ignore_ascii_case("ko") {
            return Some(Self::Korean);
        }
        if !language.eq_ignore_ascii_case("zh") {
            return None;
        }
        let mut script = None;
        let mut region = None;
        if let Some(subtag) = subtags.next() {
            if subtag.len() == 4 {
                script = Some(subtag.to_ascii_lowercase());
                region = subtags.next().map(str::to_ascii_lowercase);
            } else {
                region = Some(subtag.to_ascii_lowercase());
            }
        }
        let hong_kong = matches!(region.as_deref(), Some("hk" | "mo"));
        Some(match script.as_deref() {
            Some("hans") => Self::Simplified,
            Some("hant") if hong_kong => Self::HongKong,
            Some("hant") => Self::Traditional,
            _ if hong_kong => Self::HongKong,
            _ if region.as_deref() == Some("tw") => Self::Traditional,
            _ => Self::Simplified,
        })
    }
}

/// CJK languages in the order their fonts are tried: those named by
/// `preferred` (the app's language, then the system's), then the rest in
/// Firefox's default order.
pub(crate) fn han_order<'a>(preferred: impl IntoIterator<Item = &'a str>) -> Vec<HanLanguage> {
    let mut order = Vec::with_capacity(HanLanguage::FALLBACK_ORDER.len());
    let named = preferred.into_iter().filter_map(HanLanguage::from_locale);
    for language in named.chain(HanLanguage::FALLBACK_ORDER) {
        if !order.contains(&language) {
            order.push(language);
        }
    }
    order
}

/// The family the system picks for Han text in each CJK language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HanFonts {
    families: [Option<FamilyId>; 5],
}

impl HanFonts {
    /// Ask the collection's system backend for each language's Han family.
    ///
    /// Run it before any text is laid out with `collection`. fontique files
    /// Simplified Chinese and text without a language under one key and
    /// keeps the first answer, so after a layout the Simplified Chinese
    /// family would be the system language's.
    pub(crate) fn discover(collection: &mut Collection) -> Self {
        Self::of_system(collection).with_bundled(collection)
    }

    /// Those of the system alone, which are the same in all collections that
    /// share its fonts.
    pub(crate) fn of_system(collection: &mut Collection) -> Self {
        let mut fonts = Self::default();
        for language in HanLanguage::FALLBACK_ORDER {
            let Ok(tag) = Language::parse(language.tag()) else {
                continue;
            };
            fonts.families[language.index()] = collection
                .fallback_families(FallbackKey::new(HAN, Some(&tag)))
                .next();
        }
        fonts.use_traditional_heiti(collection);
        fonts
    }

    /// [`discover`](Self::discover) without asking the system again. `self`
    /// is what [`of_system`](Self::of_system) gave for another collection
    /// with the same system fonts, and `collection` ends up as after it.
    pub(crate) fn share_with(self, collection: &mut Collection) -> Self {
        for language in HanLanguage::FALLBACK_ORDER {
            if let Ok(tag) = Language::parse(language.tag())
                && let Some(family) = self.family(language)
            {
                collection
                    .set_fallbacks(FallbackKey::new(HAN, Some(&tag)), std::iter::once(family));
            }
        }
        self.with_bundled(collection)
    }

    /// Add the font the app brings where the system has none.
    fn with_bundled(mut self, collection: &mut Collection) -> Self {
        if let Some(font) = crate::platform::bundled_chinese_font() {
            self.use_bundled_chinese(collection, &font);
        }
        self
    }

    /// fontique can't read PingFang's outlines, so on macOS it substitutes
    /// Heiti SC for every Chinese language: it picks the substitute by
    /// script, and the script of Han text is never Traditional. Heiti TC is
    /// installed alongside and draws the Traditional forms.
    #[cfg(target_vendor = "apple")]
    fn use_traditional_heiti(&mut self, collection: &mut Collection) {
        let languages = [HanLanguage::HongKong, HanLanguage::Traditional];
        // An iPhone has no Heiti, and the answer would wait for all its fonts to be read.
        if languages.iter().all(|&language| self.family(language).is_none()) {
            return;
        }
        let Some(heiti_sc) = collection.family_id("Heiti SC") else {
            return;
        };
        let Some(heiti_tc) = collection.family_id("Heiti TC") else {
            return;
        };
        for language in languages {
            let family = &mut self.families[language.index()];
            if *family == Some(heiti_sc) {
                *family = Some(heiti_tc);
            }
        }
    }

    #[cfg(not(target_vendor = "apple"))]
    fn use_traditional_heiti(&mut self, _collection: &mut Collection) {}

    /// iOS has only PingFang for Chinese, without Heiti as a substitute, so
    /// there the app brings a font. It stands in for each Chinese language the
    /// system gave no family for. A `font` that can't be read changes nothing.
    fn use_bundled_chinese(&mut self, collection: &mut Collection, font: &Path) {
        use HanLanguage::{HongKong, Simplified, Traditional};
        let chinese = [Simplified, HongKong, Traditional];
        if chinese
            .iter()
            .all(|&language| self.family(language).is_some())
            || !is_whole(font)
        {
            return;
        }
        collection.load_fonts_from_paths([font]);
        let bundled = collection.family_id("Noto Sans SC");
        for language in chinese {
            let family = &mut self.families[language.index()];
            *family = family.or(bundled);
        }
    }

    fn family(&self, language: HanLanguage) -> Option<FamilyId> {
        self.families[language.index()]
    }

    /// Fall back through every language's family: text without a language
    /// (or in Simplified Chinese, which fontique files with it) in `order`,
    /// text in another CJK language through its own family first. Returns
    /// the families text without a language falls back to.
    pub(crate) fn install(
        &self,
        collection: &mut Collection,
        order: &[HanLanguage],
    ) -> Vec<FamilyId> {
        let chain: Vec<FamilyId> = order
            .iter()
            .filter_map(|language| self.family(*language))
            .fold(Vec::new(), push_new);
        if chain.is_empty() {
            return chain;
        }
        // Keep families someone else added, such as the platform faces
        // OpenHarmony hands over, after the chain.
        let default_key = FallbackKey::new(HAN, None);
        let added: Vec<FamilyId> = collection.fallback_families(default_key).collect();
        let default_chain = chain.into_iter().chain(added).fold(Vec::new(), push_new);
        collection.set_fallbacks(default_key, default_chain.iter().copied());

        let keys = [
            ("zh-HK", HanLanguage::HongKong),
            ("zh-MO", HanLanguage::HongKong),
            ("zh-TW", HanLanguage::Traditional),
            ("zh-SG", HanLanguage::Simplified),
            ("ja", HanLanguage::Japanese),
            ("ko", HanLanguage::Korean),
        ];
        for (tag, language) in keys {
            let Ok(tag) = Language::parse(tag) else {
                continue;
            };
            let families = self
                .family(language)
                .into_iter()
                .chain(default_chain.iter().copied())
                .fold(Vec::new(), push_new);
            collection.set_fallbacks(FallbackKey::new(HAN, Some(&tag)), families.into_iter());
        }
        default_chain
    }
}

/// Whether the file of a font holds everything its table directory lists. A
/// font cut short can still say which characters it has, and draw them blank.
/// A collection, which only a system brings, isn't looked into.
pub(crate) fn is_whole(font: &Path) -> bool {
    let read = || -> std::io::Result<bool> {
        let mut file = std::fs::File::open(font)?;
        let length = file.metadata()?.len();
        let mut header = [0; 12];
        file.read_exact(&mut header)?;
        if header.starts_with(b"ttcf") {
            return Ok(true);
        }
        let count = u16::from_be_bytes([header[4], header[5]]);
        for _ in 0..count {
            // A table's tag, checksum, offset and length, four bytes each.
            let mut table = [0; 16];
            file.read_exact(&mut table)?;
            let [.., a, b, c, d, e, f, g, h] = table;
            let offset = u32::from_be_bytes([a, b, c, d]);
            let size = u32::from_be_bytes([e, f, g, h]);
            if u64::from(offset) + u64::from(size) > length {
                return Ok(false);
            }
        }
        Ok(count > 0)
    };
    read().unwrap_or(false)
}

fn push_new<T: PartialEq>(mut families: Vec<T>, family: T) -> Vec<T> {
    if !families.contains(&family) {
        families.push(family);
    }
    families
}

/// The app's UI language, once known.
static UI_LANGUAGE: Mutex<Option<String>> = Mutex::new(None);
/// Bumped when the UI language changes the order, so collections built
/// earlier follow it.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn current_order() -> Vec<HanLanguage> {
    let ui = UI_LANGUAGE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let system = crate::platform::system_languages();
    han_order(ui.iter().chain(&system).map(String::as_str))
}

/// Make the lookups [`HanFonts::discover`] does on a background thread, so
/// the UI thread finds CoreText's answers cached when it installs the
/// fallback before the first frame. Cold, CoreText reads each language's font
/// for its first answer: on a Mac whose disk cache was emptied the five took
/// 75 to 90 ms. DirectWrite and Fontconfig answer in well under a
/// millisecond, so other systems skip this.
#[cfg(target_vendor = "apple")]
pub(crate) fn warm_up() {
    use objc2_core_foundation::{CFDictionary, CFRange, CFString};
    use objc2_core_text::{CTFont, CTFontDescriptor};
    use parley::fontique::ScriptExt;
    use std::ptr::{null, null_mut};

    let spawned = std::thread::Builder::new()
        .name("han-fonts".into())
        .spawn(|| {
            // CoreText autoreleases, and a new thread has no pool.
            objc2::rc::autoreleasepool(|_| {
                // fontique's lookup: an empty descriptor's font as the base,
                // the script's sample text, the language.
                // SAFETY: an empty dictionary with null callbacks, and a null
                // matrix for the identity transform, as fontique passes them.
                let Some(attributes) =
                    (unsafe { CFDictionary::new(None, null_mut(), null_mut(), 0, null(), null()) })
                else {
                    return;
                };
                let base = unsafe {
                    CTFont::with_font_descriptor(
                        &CTFontDescriptor::with_attributes(&attributes),
                        0.0,
                        null(),
                    )
                };
                let Some(sample) = HAN.sample() else {
                    return;
                };
                let text = CFString::from_str(sample);
                let range = CFRange {
                    location: 0,
                    length: text.length(),
                };
                for language in HanLanguage::FALLBACK_ORDER {
                    let tag = CFString::from_str(language.tag());
                    // SAFETY: the range covers `text`.
                    unsafe { CTFont::for_string_with_language(&base, &text, range, Some(&tag)) };
                }
            });
        });
    // Without the thread the UI thread makes the same lookups itself.
    drop(spawned);
}

#[cfg(not(target_vendor = "apple"))]
pub(crate) fn warm_up() {}

/// A collection whose Han fallback follows the UI language.
#[derive(Clone)]
pub(crate) struct HanFallback {
    fonts: HanFonts,
    generation: u64,
    chain: Vec<FamilyId>,
}

impl HanFallback {
    /// Install the fallback in the UI's collection, before any text is laid
    /// out. `system` is what [`HanFonts::of_system`] found in it.
    /// [`follow_ui_language`] takes the fallback on the UI thread.
    pub(crate) fn install_ui(system: HanFonts, collection: &mut Collection) -> Self {
        let fallback = Self::install_discovered(system.with_bundled(collection), collection);
        remember_ui_names(collection, &fallback.chain);
        fallback
    }

    /// Install families [`HanFonts::discover`] found in `collection`.
    pub(crate) fn install_discovered(fonts: HanFonts, collection: &mut Collection) -> Self {
        let generation = GENERATION.load(Ordering::Acquire);
        let chain = fonts.install(collection, &current_order());
        Self {
            fonts,
            generation,
            chain,
        }
    }

    /// Reinstall when the UI language changed the order since the last
    /// install.
    pub(crate) fn follow(&mut self, collection: &mut Collection) {
        let generation = GENERATION.load(Ordering::Acquire);
        if generation != self.generation {
            let mut chain = self.fonts.install(collection, &current_order());
            // The order changes, not the families. Fonts asked last came after the install, and
            // the composer has its own for symbols and emoji.
            chain.retain(|family| self.chain.contains(family));
            self.chain = chain;
            self.generation = generation;
        }
    }
}

thread_local! {
    /// The Slint collection's fallback, on the UI thread.
    static UI_FALLBACK: RefCell<Option<HanFallback>> = const { RefCell::new(None) };
}

/// Let the fallback of the UI's collection follow the UI language. Call it on
/// the UI thread, before [`set_ui_language`].
pub(crate) fn follow_ui_language(fallback: HanFallback) {
    UI_FALLBACK.with(|ui| *ui.borrow_mut() = Some(fallback));
}

/// Put the UI language's fonts first. `collection` is the UI's, which is
/// only asked for when the order changed.
pub(crate) fn set_ui_language(language: &str, collection: impl FnOnce() -> Collection) {
    let changed = {
        let mut ui = UI_LANGUAGE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = ui.as_deref().and_then(HanLanguage::from_locale);
        let changed = previous != HanLanguage::from_locale(language);
        *ui = Some(language.to_owned());
        changed
    };
    if !changed {
        return;
    }
    GENERATION.fetch_add(1, Ordering::AcqRel);
    UI_FALLBACK.with(|ui| {
        if let Some(fallback) = ui.borrow_mut().as_mut() {
            let mut collection = collection();
            fallback.follow(&mut collection);
            remember_ui_names(&mut collection, &fallback.chain);
        }
    });
}

/// The UI's Han fallback families by name, for the composer, whose
/// cosmic-text font database is separate.
static UI_NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

fn remember_ui_names(collection: &mut Collection, chain: &[FamilyId]) {
    let names = chain
        .iter()
        .filter_map(|family| collection.family_name(*family).map(intern))
        .collect();
    *UI_NAMES.lock().unwrap_or_else(|error| error.into_inner()) = names;
}

/// cosmic-text takes fallback names as `&'static str`. The few Han family
/// names are kept for the life of the process, each once.
fn intern(name: &str) -> &'static str {
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(known) = names.iter().find(|known| **known == name) {
        return known;
    }
    let leaked: &'static str = Box::leak(name.into());
    names.push(leaked);
    leaked
}

/// cosmic-text's fallback lists for the composer, with the UI's Han
/// families first, so typed CJK text uses the fonts the UI and mail bodies
/// draw it with. cosmic-text picks one family by the system language.
///
/// On a phone, `ComposerFonts` names the families, as cosmic-text knows none
/// there. The app's own fonts come first for the signs scripts share.
pub(crate) struct ComposeFallback {
    platform: cosmic_text::PlatformFallback,
    phone: Option<&'static ComposerFonts>,
    common: Vec<&'static str>,
    han: Vec<&'static str>,
}

impl ComposeFallback {
    pub(crate) fn new(locale: &str) -> Self {
        Self::with(locale, crate::platform::composer_fonts(), &current_order())
    }

    pub(crate) fn with(
        locale: &str,
        phone: Option<&'static ComposerFonts>,
        order: &[HanLanguage],
    ) -> Self {
        use cosmic_text::Fallback;
        use unicode_script::Script;
        let platform = cosmic_text::PlatformFallback;
        let ui = UI_NAMES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let named = phone.into_iter().flat_map(|phone| {
            order
                .iter()
                .flat_map(|language| (phone.han_families)(*language))
                .copied()
        });
        let han = ui
            .into_iter()
            .chain(named)
            .chain(
                platform
                    .script_fallback(Script::Han, locale)
                    .iter()
                    .copied(),
            )
            .fold(Vec::new(), push_new);
        let common = match phone {
            Some(phone) => [crate::compose_editor::UI_FONT_FAMILY, "Noto Emoji"]
                .iter()
                .chain((phone.families)(Script::Common))
                .copied()
                .collect(),
            None => platform.common_fallback().to_vec(),
        };
        Self {
            platform,
            phone,
            common,
            han,
        }
    }
}

impl cosmic_text::Fallback for ComposeFallback {
    fn common_fallback(&self) -> &[&'static str] {
        &self.common
    }

    fn forbidden_fallback(&self) -> &[&'static str] {
        self.platform.forbidden_fallback()
    }

    fn script_fallback(&self, script: unicode_script::Script, locale: &str) -> &[&'static str] {
        if script == unicode_script::Script::Han {
            &self.han
        } else if let Some(phone) = self.phone {
            (phone.families)(script)
        } else {
            self.platform.script_fallback(script, locale)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HanLanguage::*;
    use parley::fontique::{Blob, CollectionOptions, FontInfoOverride};
    use std::sync::Arc;

    #[test]
    fn locales_name_their_cjk_language() {
        let cases = [
            ("ja", Some(Japanese)),
            ("ja-JP", Some(Japanese)),
            ("ja_JP.UTF-8", Some(Japanese)),
            ("ko-KR", Some(Korean)),
            ("zh", Some(Simplified)),
            ("zh_Hans", Some(Simplified)),
            ("zh-Hans-HK", Some(Simplified)),
            ("zh-CN", Some(Simplified)),
            ("zh-SG", Some(Simplified)),
            ("zh-Hant", Some(Traditional)),
            ("zh-TW", Some(Traditional)),
            ("zh_TW.Big5", Some(Traditional)),
            ("zh-Hant-TW", Some(Traditional)),
            ("zh-HK", Some(HongKong)),
            ("zh-Hant-HK", Some(HongKong)),
            ("zh-MO", Some(HongKong)),
            ("en-JP", None),
            ("en", None),
            ("", None),
        ];
        for (locale, expected) in cases {
            assert_eq!(HanLanguage::from_locale(locale), expected, "{locale}");
        }
    }

    #[test]
    fn preferred_languages_come_first_then_chinese_before_japanese() {
        assert_eq!(
            han_order(["en", "es"]),
            vec![Simplified, HongKong, Traditional, Japanese, Korean]
        );
        // The setup in #304: a Simplified Chinese UI on a Japanese system.
        assert_eq!(
            han_order(["zh_Hans", "ja-JP", "en-US"]),
            vec![Simplified, Japanese, HongKong, Traditional, Korean]
        );
        assert_eq!(
            han_order(["en", "ja-JP", "ko-KR", "ja"]),
            vec![Japanese, Korean, Simplified, HongKong, Traditional]
        );
    }

    /// A collection without system fonts holding the bundled UI font under
    /// each of `names`.
    fn collection_with_families(names: &[&str]) -> (Collection, Vec<FamilyId>) {
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        });
        let families = names
            .iter()
            .map(|name| {
                let info = FontInfoOverride {
                    family_name: Some(name),
                    ..FontInfoOverride::default()
                };
                collection
                    .register_fonts(
                        Blob::new(Arc::new(crate::compose_editor::UI_FONT_DATA)),
                        Some(info),
                    )
                    .first()
                    .map(|(family, _)| *family)
                    .expect("bundled UI font registers")
            })
            .collect();
        (collection, families)
    }

    fn fallbacks(collection: &mut Collection, tag: Option<&str>) -> Vec<FamilyId> {
        let tag = tag.map(|tag| Language::parse(tag).unwrap());
        collection
            .fallback_families(FallbackKey::new(HAN, tag.as_ref()))
            .collect()
    }

    #[test]
    fn every_key_falls_back_through_every_language() {
        let (mut collection, ids) =
            collection_with_families(&["Han SC", "Han HK", "Han TC", "Han JP", "Han KR"]);
        let [sc, hk, tc, jp, kr] = [ids[0], ids[1], ids[2], ids[3], ids[4]];
        let fonts = HanFonts {
            families: [Some(sc), Some(hk), Some(tc), Some(jp), Some(kr)],
        };
        fonts.install(&mut collection, &han_order(["zh_Hans", "ja-JP"]));

        assert_eq!(fallbacks(&mut collection, None), [sc, jp, hk, tc, kr]);
        assert_eq!(
            fallbacks(&mut collection, Some("zh-CN")),
            [sc, jp, hk, tc, kr]
        );
        assert_eq!(
            fallbacks(&mut collection, Some("zh-SG")),
            [sc, jp, hk, tc, kr]
        );
        assert_eq!(fallbacks(&mut collection, Some("ja")), [jp, sc, hk, tc, kr]);
        assert_eq!(
            fallbacks(&mut collection, Some("zh-TW")),
            [tc, sc, jp, hk, kr]
        );
        assert_eq!(
            fallbacks(&mut collection, Some("zh-MO")),
            [hk, sc, jp, tc, kr]
        );
        assert_eq!(fallbacks(&mut collection, Some("ko")), [kr, sc, jp, hk, tc]);

        // A new UI language reorders the same families.
        fonts.install(&mut collection, &han_order(["en", "ko-KR"]));
        assert_eq!(fallbacks(&mut collection, None), [kr, sc, hk, tc, jp]);
        assert_eq!(fallbacks(&mut collection, Some("ja")), [jp, kr, sc, hk, tc]);
    }

    #[test]
    fn fonts_asked_last_stay_last_when_the_language_changes() {
        let (mut collection, ids) = collection_with_families(&["Han SC", "Han KR", "Symbols"]);
        let [sc, kr, symbols] = [ids[0], ids[1], ids[2]];
        let fonts = HanFonts {
            families: [Some(sc), None, None, None, Some(kr)],
        };
        fonts.install(&mut collection, &han_order(["en"]));
        crate::emoji_font::ask_last(&mut collection, [symbols]);
        assert_eq!(fallbacks(&mut collection, None), [sc, kr, symbols]);
        assert_eq!(fallbacks(&mut collection, Some("ko")), [kr, sc]);

        fonts.install(&mut collection, &han_order(["ko"]));
        assert_eq!(fallbacks(&mut collection, None), [kr, sc, symbols]);
        assert_eq!(fallbacks(&mut collection, Some("ko")), [kr, sc, symbols]);

        // The composer takes the chain, which has no symbols before or after the change.
        let mut fallback = HanFallback {
            fonts,
            generation: GENERATION.load(Ordering::Acquire).wrapping_sub(1),
            chain: vec![kr, sc],
        };
        fallback.follow(&mut collection);
        assert_eq!(fallback.chain.len(), 2);
        assert!(!fallback.chain.contains(&symbols));
    }

    #[test]
    fn shared_families_and_added_families_appear_once() {
        let (mut collection, ids) = collection_with_families(&["Pan CJK", "Platform Han"]);
        let [pan, platform] = [ids[0], ids[1]];
        collection.set_fallbacks(FallbackKey::new(HAN, None), [platform].into_iter());
        let fonts = HanFonts {
            families: [Some(pan), Some(pan), None, Some(pan), None],
        };
        let chain = fonts.install(&mut collection, &han_order(["en"]));
        assert_eq!(chain, [pan, platform]);
        assert_eq!(fallbacks(&mut collection, None), [pan, platform]);
        assert_eq!(fallbacks(&mut collection, Some("ja")), [pan, platform]);
        assert_eq!(fallbacks(&mut collection, Some("zh-TW")), [pan, platform]);
    }

    fn bundled_chinese_font() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources/fonts/noto-sans-sc/NotoSansSC-Regular.otf")
    }

    #[test]
    fn the_bundled_font_stands_in_for_chinese_the_system_has_no_font_for() {
        let (mut collection, ids) = collection_with_families(&["Han JP", "Han KR"]);
        let [jp, kr] = [ids[0], ids[1]];
        let mut fonts = HanFonts {
            families: [None, None, None, Some(jp), Some(kr)],
        };
        fonts.use_bundled_chinese(&mut collection, &bundled_chinese_font());
        let noto = collection
            .family_id("Noto Sans SC")
            .expect("the bundled font registers");
        assert_eq!(
            fonts.families,
            [Some(noto), Some(noto), Some(noto), Some(jp), Some(kr)]
        );

        fonts.install(&mut collection, &han_order(["zh_Hans", "ja-JP"]));
        assert_eq!(fallbacks(&mut collection, None), [noto, jp, kr]);
        for tag in ["zh-CN", "zh-TW", "zh-HK"] {
            assert_eq!(fallbacks(&mut collection, Some(tag)), [noto, jp, kr]);
        }
        assert_eq!(fallbacks(&mut collection, Some("ja")), [jp, noto, kr]);
        assert_eq!(fallbacks(&mut collection, Some("ko")), [kr, noto, jp]);

        // Japanese and Korean keep their own characters' shapes in their UI.
        fonts.install(&mut collection, &han_order(["ja"]));
        assert_eq!(fallbacks(&mut collection, None), [jp, noto, kr]);
        fonts.install(&mut collection, &han_order(["ko"]));
        assert_eq!(fallbacks(&mut collection, None), [kr, noto, jp]);
    }

    #[test]
    fn the_systems_chinese_fonts_come_before_the_bundled_one() {
        let (mut collection, ids) = collection_with_families(&["Han SC", "Han HK", "Han TC"]);
        let [sc, hk, tc] = [ids[0], ids[1], ids[2]];
        let mut fonts = HanFonts {
            families: [Some(sc), None, Some(tc), None, None],
        };
        fonts.use_bundled_chinese(&mut collection, &bundled_chinese_font());
        let noto = collection.family_id("Noto Sans SC");
        assert!(noto.is_some());
        assert_eq!(fonts.families, [Some(sc), noto, Some(tc), None, None]);

        // With a font for each, the file isn't even opened.
        let (mut collection, _) = collection_with_families(&[]);
        let all = [Some(sc), Some(hk), Some(tc), None, None];
        let mut fonts = HanFonts { families: all };
        fonts.use_bundled_chinese(&mut collection, &bundled_chinese_font());
        assert_eq!(fonts.families, all);
        assert_eq!(collection.family_id("Noto Sans SC"), None);
    }

    #[test]
    fn an_unreadable_bundled_font_changes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let broken = directory.path().join("broken.otf");
        std::fs::write(&broken, b"OTTO, but not a font").unwrap();
        let font = std::fs::read(bundled_chinese_font()).unwrap();
        // The second still has its list of characters, the third lacks only
        // its last byte.
        let cut = [1000, 100_000, font.len() - 1].map(|length| {
            let path = directory.path().join(format!("{length}.otf"));
            std::fs::write(&path, &font[..length]).unwrap();
            path
        });
        let missing = directory.path().join("missing.otf");
        for path in [missing, broken].into_iter().chain(cut) {
            let (mut collection, ids) = collection_with_families(&["Han JP"]);
            let families = [None, None, None, Some(ids[0]), None];
            let mut fonts = HanFonts { families };
            fonts.use_bundled_chinese(&mut collection, &path);
            assert_eq!(fonts.families, families, "{}", path.display());
        }
    }

    #[test]
    fn the_bundled_font_has_every_character_of_the_chinese_catalogs() {
        use cosmic_text::skrifa::{FontRef, MetadataProvider};
        use unicode_script::{Script, UnicodeScript};
        let data = std::fs::read(bundled_chinese_font()).unwrap();
        let characters = FontRef::new(&data).unwrap().charmap();
        let lang = Path::new(env!("CARGO_MANIFEST_DIR")).join("lang");
        for language in ["zh_Hans", "zh_Hant"] {
            let catalog = lang.join(language).join("LC_MESSAGES/flectar-mail.po");
            let catalog = std::fs::read_to_string(catalog).unwrap();
            let missing: String = catalog
                .lines()
                .filter(|line| !line.starts_with('#'))
                .flat_map(str::chars)
                // Ideographs, and the punctuation written with them.
                .filter(|c| {
                    c.script() == Script::Han
                        || matches!(c, '\u{3000}'..='\u{303f}' | '\u{ff00}'..='\u{ffef}')
                })
                .filter(|c| characters.map(*c).is_none())
                .collect();
            assert_eq!(missing, "", "{language}");
        }
    }

    #[test]
    fn the_composer_tries_the_ui_families_first_for_han_only() {
        use cosmic_text::Fallback;
        use unicode_script::Script;
        *UI_NAMES.lock().unwrap() = vec![intern("Heiti SC"), intern("Hiragino Sans")];
        let fallback = ComposeFallback::new("ja-JP");
        let platform = cosmic_text::PlatformFallback;
        let han = fallback.script_fallback(Script::Han, "ja-JP");
        assert_eq!(&han[..2], ["Heiti SC", "Hiragino Sans"]);
        for name in platform.script_fallback(Script::Han, "ja-JP") {
            assert_eq!(han.iter().filter(|known| *known == name).count(), 1);
        }
        assert_eq!(
            fallback.script_fallback(Script::Hangul, "ja-JP"),
            platform.script_fallback(Script::Hangul, "ja-JP")
        );
        assert_eq!(fallback.common_fallback(), platform.common_fallback());
        assert!(std::ptr::eq(intern("Heiti SC"), intern("Heiti SC")));
    }

    #[test]
    fn only_a_new_cjk_ui_language_reorders() {
        let generation = GENERATION.load(Ordering::Acquire);
        set_ui_language("en", || unreachable!("no UI collection in tests"));
        set_ui_language("es", || unreachable!());
        assert_eq!(GENERATION.load(Ordering::Acquire), generation);
        set_ui_language("zh_Hans", || unreachable!());
        assert_eq!(GENERATION.load(Ordering::Acquire), generation + 1);
        set_ui_language("zh_Hans", || unreachable!());
        set_ui_language("en", || unreachable!());
        assert_eq!(GENERATION.load(Ordering::Acquire), generation + 2);
    }

    #[test]
    fn fonts_found_for_another_collection_give_the_same_fallbacks() {
        let mut ui = Collection::new(CollectionOptions::default());
        let system = HanFonts::of_system(&mut ui);
        let mut asked = ui.with_same_system_fonts();
        let mut told = ui.with_same_system_fonts();
        let discovered = HanFonts::discover(&mut asked);
        let shared = system.share_with(&mut told);
        let order = han_order(["ja"]);
        // The bundled font, where there is one, is each collection's own.
        if crate::platform::bundled_chinese_font().is_none() {
            assert_eq!(discovered, shared);
            assert_eq!(
                discovered.install(&mut asked, &order),
                shared.install(&mut told, &order)
            );
            for tag in [None, Some("zh-CN"), Some("zh-TW"), Some("ja"), Some("ko")] {
                assert_eq!(fallbacks(&mut asked, tag), fallbacks(&mut told, tag));
            }
        }
    }

    #[test]
    fn without_system_families_the_collection_is_left_alone() {
        let (mut collection, ids) = collection_with_families(&["Platform Han"]);
        let fonts = HanFonts::discover(&mut collection);
        assert_eq!(fonts, HanFonts::default());
        collection.set_fallbacks(FallbackKey::new(HAN, None), [ids[0]].into_iter());
        assert!(
            fonts
                .install(&mut collection, &han_order(["ja"]))
                .is_empty()
        );
        assert_eq!(fallbacks(&mut collection, None), [ids[0]]);
        assert!(fallbacks(&mut collection, Some("ja")).is_empty());
    }
}
