// SPDX-License-Identifier: MIT OR Apache-2.0

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::{mem, ops::Range};
use fontdb::{Family, Query};
use unicode_script::Script;

use crate::{Attrs, BuildHasher, Font, FontMatchKey, FontSystem, HashMap, ShapeBuffer};

#[cfg(not(any(all(unix, not(target_os = "android")), target_os = "windows")))]
#[path = "other.rs"]
mod platform;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;

#[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
#[path = "unix.rs"]
mod platform;

#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;

/// The `Fallback` trait allows for configurable font fallback lists to be set during construction of the [`FontSystem`].
///
/// A custom fallback list can be added via the [`FontSystem::new_with_locale_and_db_and_fallback`] constructor.
///
/// A default implementation is provided by the [`PlatformFallback`] struct, which encapsulates the target platform's pre-configured fallback lists.
///
/// ```rust
/// # use unicode_script::Script;
/// # use cosmic_text::{Fallback, FontSystem};
/// struct MyFallback;
/// impl Fallback for MyFallback {
///     fn common_fallback(&self) -> &[&'static str] {
///         &[
///             "Segoe UI",
///             "Segoe UI Emoji",
///             "Segoe UI Symbol",
///             "Segoe UI Historic",
///         ]
///     }
///
///     fn forbidden_fallback(&self) -> &[&'static str] {
///         &[]
///     }
///
///     fn script_fallback(&self, script: Script, locale: &str) -> &[&'static str] {
///         match script {
///             Script::Adlam => &["Ebrima"],
///             Script::Bengali => &["Nirmala UI"],
///             Script::Canadian_Aboriginal => &["Gadugi"],
///             // ...
///             _ => &[],
///        }
///     }
/// }
///
/// let locale = "en-US".to_string();
/// let db = fontdb::Database::new();
/// let font_system = FontSystem::new_with_locale_and_db_and_fallback(locale, db, MyFallback);
/// ```
pub trait Fallback: Send + Sync {
    /// Fallbacks to use after any script specific fallbacks
    fn common_fallback(&self) -> &[&'static str];

    /// Fallbacks to never use
    fn forbidden_fallback(&self) -> &[&'static str];

    /// Fallbacks to use per script
    fn script_fallback(&self, script: Script, locale: &str) -> &[&'static str];
}

#[derive(Debug, Default)]
pub struct Fallbacks {
    lists: Vec<&'static str>,
    common_fallback_range: Range<usize>,
    forbidden_fallback_range: Range<usize>,
    // PERF: Consider using NoHashHasher since Script is just an integer
    script_fallback_ranges: HashMap<Script, Range<usize>>,
    locale: String,
}

impl Fallbacks {
    pub(crate) fn new(fallbacks: &dyn Fallback, scripts: &[Script], locale: &str) -> Self {
        let common_fallback = fallbacks.common_fallback();

        let forbidden_fallback = fallbacks.forbidden_fallback();

        let mut lists =
            Vec::with_capacity(common_fallback.len() + forbidden_fallback.len() + scripts.len());

        let mut index = lists.len();
        let mut new_range = |lists: &Vec<&str>| {
            let old_index = index;
            index = lists.len();
            old_index..index
        };

        lists.extend_from_slice(common_fallback);
        let common_fallback_range = new_range(&lists);

        lists.extend_from_slice(forbidden_fallback);
        let forbidden_fallback_range = new_range(&lists);

        let mut script_fallback_ranges =
            HashMap::with_capacity_and_hasher(scripts.len(), BuildHasher::default());
        for &script in scripts {
            let script_fallback = fallbacks.script_fallback(script, locale);
            lists.extend_from_slice(script_fallback);
            let script_fallback_range = new_range(&lists);
            script_fallback_ranges.insert(script, script_fallback_range);
        }

        let locale = locale.to_owned();
        Self {
            lists,
            common_fallback_range,
            forbidden_fallback_range,
            script_fallback_ranges,
            locale,
        }
    }

    pub(crate) fn extend(&mut self, fallbacks: &dyn Fallback, scripts: &[Script]) {
        self.lists.reserve(scripts.len());

        let mut index = self.lists.len();
        let mut new_range = |lists: &Vec<&str>| {
            let old_index = index;
            index = lists.len();
            old_index..index
        };

        for &script in scripts {
            self.script_fallback_ranges
                .entry(script)
                .or_insert_with_key(|&script| {
                    let script_fallback = fallbacks.script_fallback(script, &self.locale);
                    self.lists.extend_from_slice(script_fallback);
                    new_range(&self.lists)
                });
        }
    }

    pub(crate) fn common_fallback(&self) -> &[&'static str] {
        &self.lists[self.common_fallback_range.clone()]
    }

    pub(crate) fn forbidden_fallback(&self) -> &[&'static str] {
        &self.lists[self.forbidden_fallback_range.clone()]
    }

    pub(crate) fn script_fallback(&self, script: Script) -> &[&'static str] {
        self.script_fallback_ranges
            .get(&script)
            .map_or(&[], |range| &self.lists[range.clone()])
    }
}

pub use platform::PlatformFallback;

pub(crate) fn letters(which: &str) -> bool { std::env::var_os("LETTERS").is_some_and(|v| v == which) }


#[cfg(not(feature = "warn_on_missing_glyphs"))]
use log::debug as missing_warn;
#[cfg(feature = "warn_on_missing_glyphs")]
use log::warn as missing_warn;

// Match on lowest font_weight_diff, then script_non_matches, then font_weight
// Default font gets None for both `weight_offset` and `script_non_matches`, and thus, it is
// always the first to be popped from the set.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MonospaceFallbackInfo {
    font_weight_diff: Option<u16>,
    codepoint_non_matches: Option<usize>,
    font_weight: u16,
    id: fontdb::ID,
}

#[derive(Debug)]
pub struct FontFallbackIter<'a> {
    font_system: &'a mut FontSystem,
    font_match_keys: &'a [FontMatchKey],
    default_families: &'a [&'a Family<'a>],
    default_i: usize,
    scripts: &'a [Script],
    word: &'a str,
    script_i: (usize, usize),
    common_i: usize,
    other_i: usize,
    end: bool,
    ideal_weight: fontdb::Weight,
    ideal_stretch: fontdb::Stretch,
    ideal_style: fontdb::Style,
}

impl<'a> FontFallbackIter<'a> {
    pub fn new(
        font_system: &'a mut FontSystem,
        font_match_keys: &'a [FontMatchKey],
        default_families: &'a [&'a Family<'a>],
        scripts: &'a [Script],
        word: &'a str,
        attrs: &Attrs<'_>,
    ) -> Self {
        font_system
            .fallbacks
            .extend(font_system.dyn_fallback.as_ref(), scripts);
        font_system.monospace_fallbacks_buffer.clear();
        Self {
            font_system,
            font_match_keys,
            default_families,
            default_i: 0,
            scripts,
            word,
            script_i: (0, 0),
            common_i: 0,
            other_i: 0,
            end: false,
            ideal_weight: attrs.weight,
            ideal_stretch: attrs.stretch,
            ideal_style: attrs.style,
        }
    }

    pub fn check_missing(&self, word: &str) {
        if self.end {
            missing_warn!(
                "Failed to find any fallback for {:?} locale '{}': '{}'",
                self.scripts,
                self.font_system.locale(),
                word
            );
        } else if self.other_i > 0 {
            missing_warn!(
                "Failed to find preset fallback for {:?} locale '{}', used '{}': '{}'",
                self.scripts,
                self.font_system.locale(),
                self.face_name(self.font_match_keys[self.other_i - 1].id),
                word
            );
        } else if !self.scripts.is_empty() && self.common_i > 0 {
            let family = self.font_system.fallbacks.common_fallback()[self.common_i - 1];
            missing_warn!(
                "Failed to find script fallback for {:?} locale '{}', used '{}': '{}'",
                self.scripts,
                self.font_system.locale(),
                family,
                word
            );
        }
    }

    pub fn face_name(&self, id: fontdb::ID) -> &str {
        self.font_system
            .db()
            .face(id)
            .map_or("invalid font id", |face| {
                if let Some((name, _)) = face.families.first() {
                    name
                } else {
                    &face.post_script_name
                }
            })
    }

    pub fn shape_caches(&mut self) -> &mut ShapeBuffer {
        &mut self.font_system.shape_buffer
    }

    fn face_contains_family(&self, id: fontdb::ID, family_name: &str) -> bool {
        self.font_system
            .db()
            .face(id)
            .is_some_and(|face| face.families.iter().any(|(name, _)| name == family_name))
    }

    fn default_font_match_key(&self) -> Option<&FontMatchKey> {
        let default_family = self.default_families[self.default_i - 1];
        let default_family_name = self.font_system.db().family_name(default_family);

        self.font_match_keys
            .iter()
            .filter(|m_key| m_key.font_weight_diff == 0 || m_key.variable_weight_match)
            .find(|m_key| self.face_contains_family(m_key.id, default_family_name))
            .or_else(|| {
                if letters("before") { return None; }
                // The closest face of the family the text asks for comes first.
                self.font_match_keys
                    .first()
                    .filter(|m_key| self.face_contains_family(m_key.id, default_family_name))
            })
    }

    /// The font of a family in the fallback lists. CSS's rules choose it, as they choose the
    /// font the text asks for, so bold text stays in the font of the text beside it.
    fn font_in_family(&mut self, family_name: &str) -> Option<Arc<Font>> {
        if letters("before") || letters("middle") {
            let keys = self.font_match_keys;
            let mut closest = None;
            for m_key in keys {
                let has_weight = m_key.font_weight_diff == 0 || m_key.variable_weight_match;
                if (!has_weight && closest.is_some()) || !self.face_contains_family(m_key.id, family_name) { continue; }
                if has_weight {
                    if let Some(font) = self.font_system.get_font(m_key.id, self.ideal_weight) { return Some(font); }
                } else if letters("middle") {
                    closest = self.font_system.get_font(m_key.id, self.ideal_weight);
                }
            }
            return closest;
        }
        let id = self.font_system.db().query(&Query {
            families: &[Family::Name(family_name)],
            weight: self.ideal_weight,
            stretch: self.ideal_stretch,
            style: self.ideal_style,
        })?;
        let keys = self.font_match_keys;
        let chosen = keys.iter().find(|m_key| m_key.id == id)?;
        let mut on_axis = None;
        if chosen.font_weight_diff != 0 && !chosen.variable_weight_match {
            // The database knows one weight of each face. One with a weight axis may have
            // the weight of the text as well.
            on_axis = keys.iter().find(|m_key| {
                m_key.variable_weight_match
                    && m_key.font_stretch == chosen.font_stretch
                    && m_key.font_style_diff == chosen.font_style_diff
                    && self.face_contains_family(m_key.id, family_name)
            });
        }
        let id = on_axis.map_or(id, |m_key| m_key.id);
        self.font_system.get_font(id, self.ideal_weight)
    }

    fn next_item(&mut self, fallbacks: &Fallbacks) -> Option<<Self as Iterator>::Item> {
        if let Some(fallback_info) = self.font_system.monospace_fallbacks_buffer.pop_first() {
            if let Some(font) = self
                .font_system
                .get_font(fallback_info.id, self.ideal_weight)
            {
                return Some(font);
            }
        }

        let font_match_keys_iter = |is_mono| {
            self.font_match_keys.iter().filter(move |m_key| {
                m_key.font_weight_diff == 0 || m_key.variable_weight_match || is_mono
            })
        };

        'DEF_FAM: while self.default_i < self.default_families.len() {
            self.default_i += 1;
            let is_mono = self.default_families[self.default_i - 1] == &Family::Monospace;
            let default_font_match_key = self.default_font_match_key().copied();
            let word_chars_count = self.word.chars().count();

            macro_rules! mk_mono_fallback_info {
                ($m_key:expr) => {{
                    let supported_cp_count_opt =
                        self.font_system.get_font_supported_codepoints_in_word(
                            $m_key.id,
                            self.ideal_weight,
                            self.word,
                        );

                    supported_cp_count_opt.map(|supported_cp_count| {
                        let codepoint_non_matches = word_chars_count - supported_cp_count;

                        MonospaceFallbackInfo {
                            font_weight_diff: Some($m_key.font_weight_diff),
                            codepoint_non_matches: Some(codepoint_non_matches),
                            font_weight: $m_key.font_weight,
                            id: $m_key.id,
                        }
                    })
                }};
            }

            match (is_mono, default_font_match_key.as_ref()) {
                (false, None) => {
                    missing_warn!(
                        "No default font match for {:?} at weight {}",
                        self.default_families[self.default_i - 1],
                        self.ideal_weight.0,
                    );
                    break 'DEF_FAM;
                }
                (false, Some(m_key)) => {
                    if let Some(font) = self.font_system.get_font(m_key.id, self.ideal_weight) {
                        return Some(font);
                    }
                    break 'DEF_FAM;
                }
                (true, None) => (),
                (true, Some(m_key)) => {
                    // Default Monospace font
                    if let Some(mut fallback_info) = mk_mono_fallback_info!(m_key) {
                        fallback_info.font_weight_diff = None;

                        // Return early if default Monospace font supports all word codepoints.
                        // Otherewise, add to fallbacks set
                        if fallback_info.codepoint_non_matches == Some(0) {
                            if let Some(font) =
                                self.font_system.get_font(m_key.id, self.ideal_weight)
                            {
                                return Some(font);
                            }
                        } else {
                            assert!(self
                                .font_system
                                .monospace_fallbacks_buffer
                                .insert(fallback_info));
                        }
                    }
                }
            }

            let mono_ids_for_scripts = if is_mono && !self.scripts.is_empty() {
                let scripts = self.scripts.iter().filter_map(|script| {
                    let script_as_lower = script.short_name().to_lowercase();
                    <[u8; 4]>::try_from(script_as_lower.as_bytes()).ok()
                });
                self.font_system.get_monospace_ids_for_scripts(scripts)
            } else {
                Vec::new()
            };

            for m_key in font_match_keys_iter(is_mono) {
                if Some(m_key.id) != default_font_match_key.as_ref().map(|m_key| m_key.id) {
                    let is_mono_id = if mono_ids_for_scripts.is_empty() {
                        self.font_system.is_monospace(m_key.id)
                    } else {
                        mono_ids_for_scripts.binary_search(&m_key.id).is_ok()
                    };

                    if is_mono_id {
                        let supported_cp_count_opt =
                            self.font_system.get_font_supported_codepoints_in_word(
                                m_key.id,
                                self.ideal_weight,
                                self.word,
                            );
                        if let Some(supported_cp_count) = supported_cp_count_opt {
                            let codepoint_non_matches =
                                self.word.chars().count() - supported_cp_count;

                            let fallback_info = MonospaceFallbackInfo {
                                font_weight_diff: Some(m_key.font_weight_diff),
                                codepoint_non_matches: Some(codepoint_non_matches),
                                font_weight: m_key.font_weight,
                                id: m_key.id,
                            };
                            assert!(self
                                .font_system
                                .monospace_fallbacks_buffer
                                .insert(fallback_info));
                        }
                    }
                }
            }
            // If default family is Monospace fallback to first monospaced font
            if let Some(fallback_info) = self.font_system.monospace_fallbacks_buffer.pop_first() {
                if let Some(font) = self
                    .font_system
                    .get_font(fallback_info.id, self.ideal_weight)
                {
                    return Some(font);
                }
            }
        }

        while self.script_i.0 < self.scripts.len() {
            let script = self.scripts[self.script_i.0];

            let script_families = fallbacks.script_fallback(script);

            while self.script_i.1 < script_families.len() {
                let script_family = script_families[self.script_i.1];
                self.script_i.1 += 1;
                if let Some(font) = self.font_in_family(script_family) {
                    return Some(font);
                }
                log::debug!(
                    "failed to find family '{}' for script {:?} and locale '{}'",
                    script_family,
                    script,
                    self.font_system.locale(),
                );
            }

            self.script_i.0 += 1;
            self.script_i.1 = 0;
        }

        let common_families = fallbacks.common_fallback();
        while self.common_i < common_families.len() {
            let common_family = common_families[self.common_i];
            self.common_i += 1;
            if let Some(font) = self.font_in_family(common_family) {
                return Some(font);
            }
            log::debug!("failed to find family '{common_family}'");
        }

        //TODO: do we need to do this?
        //TODO: do not evaluate fonts more than once!
        let forbidden_families = fallbacks.forbidden_fallback();
        while self.other_i < self.font_match_keys.len() {
            let id = self.font_match_keys[self.other_i].id;
            self.other_i += 1;
            if forbidden_families
                .iter()
                .all(|family_name| !self.face_contains_family(id, family_name))
            {
                if let Some(font) = self.font_system.get_font(id, self.ideal_weight) {
                    return Some(font);
                }
            }
        }

        self.end = true;
        None
    }
}

impl Iterator for FontFallbackIter<'_> {
    type Item = Arc<Font>;
    fn next(&mut self) -> Option<Self::Item> {
        let mut fallbacks = mem::take(&mut self.font_system.fallbacks);
        let item = self.next_item(&fallbacks);
        mem::swap(&mut fallbacks, &mut self.font_system.fallbacks);
        item
    }
}

#[cfg(all(test, feature = "std", feature = "swash"))]
mod tests {
    use super::*;
    use crate::{Buffer, Metrics, Shaping};
    use fontdb::{Database, FaceInfo, Style, Weight};

    struct TestFallback(&'static [&'static str]);

    impl Fallback for TestFallback {
        fn common_fallback(&self) -> &[&'static str] {
            self.0
        }

        fn forbidden_fallback(&self) -> &[&'static str] {
            &[]
        }

        fn script_fallback(&self, _script: Script, _locale: &str) -> &[&'static str] {
            &[]
        }
    }

    fn build_test_font_system() -> FontSystem {
        let mut source_db = Database::new();
        source_db
            .load_font_file(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../resources/test-fonts/ComposerFallback.ttc"
            ))
            .expect("load ComposerFallback.ttc");
        let template = source_db
            .faces()
            .find(|face| face.families[0].0 == "Flectar Outline Test")
            .expect("find Flectar Outline Test face")
            .clone();

        let mut db = Database::new();
        db.push_face_info(FaceInfo {
            families: alloc::vec![("RegularOnly".to_owned(), template.families[0].1)],
            weight: Weight::NORMAL,
            style: Style::Normal,
            ..template.clone()
        });
        for weight in [Weight::NORMAL, Weight::BOLD] {
            db.push_face_info(FaceInfo {
                families: alloc::vec![("FallbackBold".to_owned(), template.families[0].1)],
                weight,
                style: Style::Normal,
                ..template.clone()
            });
        }
        for style in [Style::Normal, Style::Italic] {
            db.push_face_info(FaceInfo {
                families: alloc::vec![("RegularAndItalic".to_owned(), template.families[0].1)],
                weight: Weight::NORMAL,
                style,
                ..template.clone()
            });
        }

        FontSystem::new_with_locale_and_db_and_fallback(
            "en-US".to_owned(),
            db,
            TestFallback(&["FallbackBold"]),
        )
    }

    fn shape_single_glyph(
        fonts: &mut FontSystem,
        text: &str,
        attrs: &Attrs<'_>,
    ) -> (String, Weight, Style, crate::CacheKey) {
        let mut buffer = Buffer::new(fonts, Metrics::new(24.0, 30.0));
        buffer.set_text(text, attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let run = buffer.layout_runs().next().expect("layout run");
        assert_eq!(run.glyphs.len(), 1);
        let glyph = &run.glyphs[0];
        let face = fonts.db().face(glyph.font_id).expect("face");
        let family = face.families[0].0.clone();
        let weight = face.weight;
        let style = face.style;
        let cache_key = glyph.physical((0.0, 0.0), 1.0).cache_key;
        (family, weight, style, cache_key)
    }

    #[test]
    fn bold_keeps_chosen_regular_only_family_and_marks_glyph() {
        let mut fonts = build_test_font_system();
        let regular_attrs = Attrs::new()
            .family(Family::Name("RegularOnly"))
            .weight(Weight::NORMAL);
        let bold_attrs = Attrs::new()
            .family(Family::Name("RegularOnly"))
            .weight(Weight::BOLD);

        let (reg_family, reg_weight, _, reg_key) =
            shape_single_glyph(&mut fonts, "漢", &regular_attrs);
        let (bold_family, bold_weight, _, bold_key) =
            shape_single_glyph(&mut fonts, "漢", &bold_attrs);

        assert_eq!(reg_family, "RegularOnly");
        assert_eq!(reg_weight, Weight::NORMAL);
        assert_eq!(bold_family, "RegularOnly");
        assert_eq!(bold_weight, Weight::NORMAL);
        assert!(!reg_key.flags.contains(crate::CacheKeyFlags::FAKE_BOLD));
        assert!(bold_key.flags.contains(crate::CacheKeyFlags::FAKE_BOLD));
    }

    #[test]
    fn bold_still_prefers_real_bold_face_when_available() {
        let mut fonts = build_test_font_system();
        let attrs = Attrs::new()
            .family(Family::Name("FallbackBold"))
            .weight(Weight::BOLD);

        let (family, weight, _, key) = shape_single_glyph(&mut fonts, "漢", &attrs);
        assert_eq!(family, "FallbackBold");
        assert_eq!(weight, Weight::BOLD);
        assert!(!key.flags.contains(crate::CacheKeyFlags::FAKE_BOLD));
    }

    #[test]
    fn bold_italic_keeps_italic_face_and_synthesizes_only_bold() {
        let mut fonts = build_test_font_system();
        let attrs = Attrs::new()
            .family(Family::Name("RegularAndItalic"))
            .weight(Weight::BOLD)
            .style(Style::Italic);

        let (family, weight, style, key) = shape_single_glyph(&mut fonts, "漢", &attrs);
        assert_eq!(family, "RegularAndItalic");
        assert_eq!(weight, Weight::NORMAL);
        assert_eq!(style, Style::Italic);
        assert!(key.flags.contains(crate::CacheKeyFlags::FAKE_BOLD));
        assert!(!key.flags.contains(crate::CacheKeyFlags::FAKE_ITALIC));
    }

    /// The weight and style of the face that text gets from the only family in the fallback
    /// lists, and whether it is marked to be thickened.
    fn listed(faces: &[(Weight, Style)], attrs: &Attrs<'_>) -> (Weight, Style, bool) {
        let source = build_test_font_system();
        let template = source.db().faces().next().expect("a face");
        let mut db = Database::new();
        for &(weight, style) in faces {
            db.push_face_info(FaceInfo {
                families: alloc::vec![("Listed".to_owned(), template.families[0].1)],
                weight,
                style,
                ..template.clone()
            });
        }
        let fallback = TestFallback(&["Listed"]);
        let mut fonts =
            FontSystem::new_with_locale_and_db_and_fallback("en-US".to_owned(), db, fallback);
        let attrs = attrs.clone().family(Family::Name("Not installed"));
        let (_, weight, style, key) = shape_single_glyph(&mut fonts, "漢", &attrs);
        let thickened = key.flags.contains(crate::CacheKeyFlags::FAKE_BOLD);
        (weight, style, thickened)
    }

    /// The weight of the one of two faces that text of a weight gets, and whether it is
    /// marked to be thickened.
    fn listed_weight(weights: [u16; 2], wanted: Weight) -> (u16, bool) {
        let faces = weights.map(|weight| (Weight(weight), Style::Normal));
        let (weight, _, thickened) = listed(&faces, &Attrs::new().weight(wanted));
        (weight.0, thickened)
    }

    #[test]
    fn regular_text_takes_a_medium_face_before_a_light_one() {
        assert_eq!(listed_weight([300, 500], Weight::NORMAL), (500, false));
    }

    #[test]
    fn bold_text_takes_a_heavier_face_before_a_lighter_one() {
        assert_eq!(listed_weight([500, 900], Weight::BOLD), (900, false));
        assert_eq!(listed_weight([600, 900], Weight::BOLD), (900, false));
        assert_eq!(listed_weight([300, 400], Weight::BOLD), (400, true));
    }

    #[test]
    fn a_listed_font_keeps_the_style_before_the_weight() {
        let faces = [
            (Weight::BOLD, Style::Normal),
            (Weight::NORMAL, Style::Italic),
        ];
        let bold = Attrs::new().weight(Weight::BOLD);
        assert_eq!(listed(&faces, &bold), (Weight::BOLD, Style::Normal, false));
        let bold_italic = bold.style(Style::Italic);
        assert_eq!(
            listed(&faces, &bold_italic),
            (Weight::NORMAL, Style::Italic, true)
        );
    }

    #[test]
    fn a_listed_font_with_a_weight_axis_is_not_thickened() {
        let source = build_test_font_system();
        let mut db = Database::new();
        let regular = source.db().faces().next().expect("a face").clone();
        db.load_font_file(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../resources/fonts/google-sans-flex/GoogleSansFlex-VariableFont_slnt,wdth,wght.ttf"
        ))
        .expect("load Google Sans Flex");
        let variable = db.faces().next().expect("a face").clone();
        let mut db = Database::new();
        for face in [regular, variable] {
            db.push_face_info(FaceInfo {
                families: alloc::vec![("Listed".to_owned(), face.families[0].1)],
                weight: Weight::NORMAL,
                style: Style::Normal,
                stretch: fontdb::Stretch::Normal,
                ..face
            });
        }
        let on_axis = db.faces().last().expect("two faces").id;
        let fallback = TestFallback(&["Listed"]);
        let mut fonts =
            FontSystem::new_with_locale_and_db_and_fallback("en-US".to_owned(), db, fallback);
        let attrs = Attrs::new()
            .family(Family::Name("Not installed"))
            .weight(Weight::BOLD);
        let (_, _, _, key) = shape_single_glyph(&mut fonts, "E", &attrs);
        assert_eq!(key.font_id, on_axis);
        assert!(!key.flags.contains(crate::CacheKeyFlags::FAKE_BOLD));
    }
}
