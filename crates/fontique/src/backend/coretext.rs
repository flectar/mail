// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::{
    FallbackKey, FamilyId, FamilyInfo, FamilyNameMap, FontInfo, GenericFamily, GenericFamilyMap,
    ScriptExt, SourceInfo, SourcePathMap, scan,
};
use crate::source::{SourceId, SourceKind};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::{null, null_mut};
use hashbrown::{HashMap, HashSet};
use objc2_core_foundation::{
    CFArray, CFDictionary, CFRange, CFRetained, CFString, CFType, CFURL, CFURLPathStyle,
};
use objc2_core_text::{
    CTFont, CTFontCollection, CTFontDescriptor, CTFontUIFontType, kCTFontFamilyNameAttribute,
    kCTFontURLAttribute,
};
use objc2_foundation::{
    NSSearchPathDirectory, NSSearchPathDomainMask, NSSearchPathForDirectoriesInDomains,
};
use parlance::Script;
use std::path::{Path, PathBuf};

const DEFAULT_GENERIC_FAMILIES: &[(GenericFamily, &[&str])] = &[
    (GenericFamily::Serif, &["Times", "Times New Roman"]),
    (GenericFamily::SansSerif, &["Helvetica"]),
    (GenericFamily::Monospace, &["Courier", "Courier New"]),
    (GenericFamily::Cursive, &["Apple Chancery"]),
    (GenericFamily::Fantasy, &["Papyrus"]),
    (GenericFamily::SystemUi, &["System Font", ".SF NS"]),
    (GenericFamily::Emoji, &["Apple Color Emoji"]),
    (GenericFamily::Math, &["STIX Two Math"]),
];

/// The name is none of the ones known so far, but a font file not read yet may have it.
#[derive(Debug)]
pub(crate) struct NotReadYet;

/// The system's fonts: at first by the family names CoreText gives without opening a file, and
/// after [`Self::add_all_names`] by every name in their files.
pub(crate) struct SystemFonts {
    pub(crate) generic_families: Arc<GenericFamilyMap>,
    /// The families known to have a font that can be drawn.
    names: Arc<FamilyNameMap>,
    /// Whether `names` has every name of every font.
    has_all_names: bool,
    /// The files of `names`.
    files: HashMap<FamilyId, Vec<Arc<Path>>>,
    /// The files of the other families on CoreText's list, by the name in lowercase.
    listed: HashMap<String, Vec<Arc<Path>>>,
    /// The families of `listed` without a font that can be drawn, as far as it was looked up.
    undrawn: HashSet<String>,
    families: HashMap<FamilyId, FamilyInfo>,
    sources: SourcePathMap,
}

impl SystemFonts {
    pub(crate) fn new() -> Self {
        let list = FontList::from_core_text();
        // Apple hides certain fonts from CTFontCollection (notably SFNS.ttf, the San Francisco
        // system UI font). The Library/Fonts directories have what CoreText omits, and only
        // these files are read here.
        let mut unlisted = list.unnamed;
        unlisted.extend(
            library_font_files()
                .into_iter()
                .filter(|path| !list.files.contains(&**path))
                .map(Arc::from),
        );
        unlisted.sort_unstable();
        unlisted.dedup();

        let mut fonts = Self {
            generic_families: Arc::default(),
            names: Arc::default(),
            has_all_names: false,
            files: HashMap::new(),
            listed: list.families,
            undrawn: HashSet::new(),
            families: HashMap::new(),
            sources: SourcePathMap::default(),
        };
        fonts.add_names(read_names(&unlisted));

        let mut generic_families = GenericFamilyMap::default();
        for (family, names) in DEFAULT_GENERIC_FAMILIES {
            generic_families.set(
                *family,
                names
                    .iter()
                    .filter_map(|name| fonts.find(name).unwrap_or(None)),
            );
        }
        fonts.generic_families = Arc::new(generic_families);
        fonts
    }

    /// The family with this name in any language. Opens its files the first time.
    pub(crate) fn find(&mut self, name: &str) -> Result<Option<FamilyId>, NotReadYet> {
        if let Some(family) = self.names.get(name) {
            return Ok(Some(family.id()));
        }
        if self.has_all_names {
            return Ok(None);
        }
        let key = lowercase(name);
        if self.undrawn.contains(&key) {
            return Ok(None);
        }
        let files = self.listed.get(&key).ok_or(NotReadYet)?.clone();
        let read = self.read_family(&files, &key);
        if let Some(own_name) = read.name {
            let family = Arc::make_mut(&mut self.names).get_or_insert(&own_name);
            let id = family.id();
            self.listed.remove(&key);
            self.files.insert(id, files);
            self.families
                .insert(id, FamilyInfo::new(family, read.fonts));
            Ok(Some(id))
        } else if read.is_other_name {
            Err(NotReadYet)
        } else {
            self.undrawn.insert(key);
            Ok(None)
        }
    }

    pub(crate) fn family(&mut self, id: FamilyId) -> Option<FamilyInfo> {
        if let Some(family) = self.families.get(&id) {
            return Some(family.clone());
        }
        let name = self.names.get_by_id(id)?.clone();
        let files = self.files.get(&id)?.clone();
        let read = self.read_family(&files, &lowercase(name.name()));
        if read.fonts.is_empty() {
            return None;
        }
        let family = FamilyInfo::new(name, read.fonts);
        self.families.insert(id, family.clone());
        Some(family)
    }

    pub(crate) fn fallback(
        &mut self,
        key: impl Into<FallbackKey>,
    ) -> Result<Option<FamilyId>, NotReadYet> {
        const HANI: Script = Script::from_bytes(*b"Hani");
        const HANT: Script = Script::from_bytes(*b"Hant");
        const HANS: Script = Script::from_bytes(*b"Hans");
        let key = key.into();
        let script = key.script();
        let Some(font) = script
            .sample()
            .and_then(|sample| create_fallback_font_for_text(sample, key.locale_str(), false))
        else {
            return Ok(None);
        };
        let family_name = unsafe { font.family_name() }.to_string();
        match self.find(&family_name) {
            Ok(Some(family)) => return Ok(Some(family)),
            Ok(None) => {}
            // Its own file tells without the others whether it can be drawn.
            Err(not_read_yet) => {
                let url = unsafe { font.attribute(kCTFontURLAttribute) };
                let read = url
                    .and_then(file_path)
                    .map(|file| self.read_family(&[file.into()], &lowercase(&family_name)));
                if read.is_none_or(|read| read.name.is_some() || read.is_other_name) {
                    return Err(not_read_yet);
                }
            }
        }
        // HACK: if we don't have a usable PingFangUI due to our inability
        // to render hvgl outlines then try another font
        let name = match script {
            HANI | HANS => "Heiti SC",
            HANT => "Heiti TC",
            _ => return Ok(None),
        };
        // A family's own name is known from the start, so this one needs no other file.
        Ok(self.find(name).unwrap_or(None))
    }

    /// The files [`read_names`] has to read for [`Self::add_all_names`].
    pub(crate) fn files(&self) -> Vec<Arc<Path>> {
        let mut files: Vec<_> = self
            .files
            .values()
            .chain(self.listed.values())
            .flatten()
            .cloned()
            .collect();
        files.sort_unstable();
        files.dedup();
        files
    }

    /// Takes the names in all [`Self::files`], after which every lookup has an answer.
    pub(crate) fn add_all_names(&mut self, names: Vec<FontNames>) -> Arc<FamilyNameMap> {
        self.listed = HashMap::new();
        self.undrawn = HashSet::new();
        self.add_names(names);
        self.has_all_names = true;
        self.names.clone()
    }

    fn add_names(&mut self, read: Vec<FontNames>) {
        let names = Arc::make_mut(&mut self.names);
        for font in &read {
            let id = names.get_or_insert(&font.family).id();
            let files = self.files.entry(id).or_default();
            files.extend(
                self.listed
                    .remove(&lowercase(&font.family))
                    .unwrap_or_default(),
            );
            if !files.contains(&font.file) {
                files.push(font.file.clone());
            }
        }
        // A family's own name goes before the same name of another one.
        for font in &read {
            let id = names.get_or_insert(&font.family).id();
            for name in &font.other_names {
                if !self.listed.contains_key(&lowercase(name)) {
                    names.add_alias(id, name);
                }
            }
        }
    }

    /// The fonts in `files` of the family with this name in lowercase.
    fn read_family(&mut self, files: &[Arc<Path>], name: &str) -> ReadFamily {
        let mut files = files.to_vec();
        files.sort_unstable();
        let mut read = ReadFamily::default();
        for file in files {
            let source = self.sources.get_or_insert(&file);
            scan::scan_file(&file, &source, |names, font| {
                if lowercase(&names[0]) == name {
                    read.name.get_or_insert_with(|| names[0].clone());
                    read.fonts.push(font);
                } else if names.iter().any(|other| lowercase(other) == name) {
                    read.is_other_name = true;
                }
            });
        }
        read
    }
}

#[derive(Default)]
struct ReadFamily {
    /// The name as the fonts write it.
    name: Option<String>,
    fonts: Vec<FontInfo>,
    /// Whether another family in the files has the name as well, such as in another language.
    is_other_name: bool,
}

/// The names of a family in one of its files.
#[derive(PartialEq)]
pub(crate) struct FontNames {
    file: Arc<Path>,
    family: String,
    other_names: Vec<String>,
}

/// Reads the names of all fonts in `files` that can be drawn.
pub(crate) fn read_names(files: &[Arc<Path>]) -> Vec<FontNames> {
    let mut read = Vec::new();
    for file in files {
        let source = SourceInfo::new(SourceId::new(), SourceKind::Path(file.clone()));
        scan::scan_file(file, &source, |names, _| {
            let [family, other_names @ ..] = names else {
                return;
            };
            let names = FontNames {
                file: file.clone(),
                family: family.clone(),
                other_names: other_names.to_vec(),
            };
            // The fonts of a file mostly differ in weight alone.
            if read.last() != Some(&names) {
                read.push(names);
            }
        });
    }
    read
}

/// As [`FamilyNameMap`] compares names.
fn lowercase(name: &str) -> String {
    name.chars().flat_map(char::to_lowercase).collect()
}

/// The fonts CoreText lists.
#[derive(Default)]
struct FontList {
    /// The files of each family, by its name in lowercase.
    families: HashMap<String, Vec<Arc<Path>>>,
    /// All files of `families`.
    files: HashSet<Arc<Path>>,
    /// Files of fonts CoreText has no family name for.
    unnamed: Vec<Arc<Path>>,
}

impl FontList {
    fn from_core_text() -> Self {
        let mut list = Self::default();
        // SAFETY: Calls into CoreText. If anything fails the list stays empty, and the files in the
        // Library/Fonts directories are read.
        let collection = unsafe { CTFontCollection::from_available_fonts(None) };
        let Some(descriptors) = (unsafe { collection.matching_font_descriptors() }) else {
            return list;
        };
        let descriptors: CFRetained<CFArray<CTFontDescriptor>> =
            unsafe { CFRetained::cast_unchecked(descriptors) };
        for index in 0..descriptors.len() {
            let Some(descriptor) = descriptors.get(index) else {
                continue;
            };
            let Some(path) =
                unsafe { descriptor.attribute(kCTFontURLAttribute) }.and_then(file_path)
            else {
                continue;
            };
            let file = match list.files.get(&*path) {
                Some(file) => file.clone(),
                None => Arc::from(path),
            };
            let name = unsafe { descriptor.attribute(kCTFontFamilyNameAttribute) }
                .and_then(|name| name.downcast::<CFString>().ok());
            let Some(name) = name else {
                list.unnamed.push(file);
                continue;
            };
            let files = list
                .families
                .entry(lowercase(&name.to_string()))
                .or_default();
            if !files.contains(&file) {
                files.push(file.clone());
            }
            list.files.insert(file);
        }
        list
    }
}

/// The path of a file URL, which is typed as `CFType` as an attribute.
fn file_path(url: CFRetained<CFType>) -> Option<PathBuf> {
    let url = url.downcast::<CFURL>().ok()?;
    let path = url.file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)?;
    Some(PathBuf::from(path.to_string()))
}

fn library_font_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in NSSearchPathForDirectoriesInDomains(
        NSSearchPathDirectory::LibraryDirectory,
        NSSearchPathDomainMask::AllDomainsMask,
        true,
    ) {
        collect_files(&PathBuf::from(format!("{dir}/Fonts")), 8, 0, &mut files);
    }
    files
}

fn collect_files(dir: &Path, max_depth: u32, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        // The directory tells what an entry is, unless it is a link.
        let is_dir = match entry.file_type() {
            Ok(kind) if !kind.is_symlink() => kind.is_dir(),
            _ => path.is_dir(),
        };
        if is_dir {
            if depth < max_depth {
                collect_files(&path, max_depth, depth + 1, out);
            }
        } else {
            out.push(path);
        }
    }
}

fn create_base_font(prefer_ui_font: bool) -> CFRetained<CTFont> {
    if prefer_ui_font
        && let Some(font) =
            unsafe { CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None) }
    {
        return font;
    }
    unsafe {
        let attrs = CFDictionary::new(None, null_mut(), null_mut(), 0, null(), null());
        let desc = CTFontDescriptor::with_attributes(&attrs.unwrap());
        CTFont::with_font_descriptor(&desc, 0.0, null())
    }
}

fn create_fallback_font_for_text(
    text: &str,
    locale: Option<&str>,
    prefer_ui_font: bool,
) -> Option<CFRetained<CTFont>> {
    let text = CFString::from_str(text);
    let text_range = CFRange {
        location: 0,
        length: text.length(),
    };
    let locale = locale.map(CFString::from_str);
    let base_font = create_base_font(prefer_ui_font);
    let font = unsafe {
        if let Some(locale) = locale {
            CTFont::for_string_with_language(&base_font, &text, text_range, Some(&locale))
        } else {
            CTFont::for_string(&base_font, &text, text_range)
        }
    };
    Some(font)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Language;
    use std::time::Instant;

    /// Every font by the names in its file, as looked up before CoreText was asked for names.
    fn scan_all(reversed: bool) -> scan::ScannedCollection {
        let collection = unsafe { CTFontCollection::from_available_fonts(None) };
        let descriptors = unsafe { collection.matching_font_descriptors() }.unwrap();
        let descriptors: CFRetained<CFArray<CTFontDescriptor>> =
            unsafe { CFRetained::cast_unchecked(descriptors) };
        let mut paths: Vec<_> = (0..descriptors.len())
            .filter_map(|index| descriptors.get(index))
            .filter_map(|font| unsafe { font.attribute(kCTFontURLAttribute) })
            .filter_map(file_path)
            .filter(|path| path.exists())
            .chain(library_font_files())
            .collect();
        paths.sort();
        paths.dedup();
        if reversed {
            paths.reverse();
        }
        scan::ScannedCollection::from_paths(paths.iter(), 0)
    }

    fn faces(family: &FamilyInfo) -> Vec<String> {
        let mut faces: Vec<_> = family
            .fonts()
            .iter()
            .map(|font| {
                format!(
                    "{:?} {} {:?} {:?} {:?}",
                    font.source().kind(),
                    font.index(),
                    font.weight(),
                    font.width(),
                    font.style()
                )
            })
            .collect();
        faces.sort();
        faces
    }

    #[test]
    fn a_family_is_the_same_before_and_after_all_files_are_read() {
        let start = Instant::now();
        let scanned = scan_all(false);
        let scan_time = start.elapsed();
        let reversed = scan_all(true);
        let start = Instant::now();
        let mut fonts = SystemFonts::new();
        std::println!(
            "reading all {scan_time:?}, CoreText's names {:?}",
            start.elapsed()
        );

        // Which family a name means that two have depends on the order the files are read in.
        let family_of = |scanned: &scan::ScannedCollection, name: &str| {
            let id = scanned.family_names.get(name)?.id();
            Some(scanned.family_names.get_by_id(id)?.name().to_string())
        };
        let (names, unclear): (Vec<_>, Vec<_>) = scanned
            .family_names
            .iter()
            .map(|name| name.name().to_string())
            .partition(|name| family_of(&scanned, name) == family_of(&reversed, name));
        std::println!("{} names, and by order {unclear:?}", names.len());
        assert!(names.len() > 100, "a Mac has more fonts");

        let mut differences = Vec::new();
        let mut not_read_yet = Vec::new();
        for (id, expected) in &scanned.families {
            if unclear.iter().any(|name| name == expected.name()) {
                continue;
            }
            assert_eq!(
                expected.id(),
                *id,
                "a family is filed under its own identifier"
            );
            match fonts.find(expected.name()) {
                Ok(Some(found)) => {
                    let found = fonts.family(found).unwrap();
                    if found.name() != expected.name() || faces(&found) != faces(expected) {
                        differences.push(format!("{} is another", expected.name()));
                    }
                }
                Ok(None) => differences.push(format!("{} is missing", expected.name())),
                // CoreText doesn't list it, so whoever asks for it waits for all files.
                Err(NotReadYet) => not_read_yet.push(expected),
            }
        }
        let unlisted: Vec<_> = not_read_yet.iter().map(|family| family.name()).collect();
        std::println!("not on CoreText's list: {unlisted:?}");

        for (generic, names) in DEFAULT_GENERIC_FAMILIES {
            let expected: Vec<_> = names
                .iter()
                .filter_map(|name| family_of(&scanned, name))
                .collect();
            let found: Vec<_> = fonts
                .generic_families
                .get(*generic)
                .iter()
                .map(|id| fonts.names.get_by_id(*id).unwrap().name().to_string())
                .collect();
            if found != expected {
                differences.push(format!("{generic:?} is {found:?} for {expected:?}"));
            }
        }

        let languages = [
            "zh-Hans", "zh-Hant", "zh-HK", "zh-TW", "ja", "ko", "en", "ar", "fa", "ur", "he", "hi",
            "ru", "sr", "th", "vi",
        ];
        for (script, sample) in Script::all_samples() {
            for language in [None].into_iter().chain(languages.map(Some)) {
                let language = language.map(|tag| Language::parse(tag).unwrap());
                let key = FallbackKey::new(*script, language.as_ref());
                let name = create_fallback_font_for_text(sample, key.locale_str(), false)
                    .map(|font| unsafe { font.family_name() }.to_string());
                let expected = name
                    .as_ref()
                    .and_then(|name| family_of(&scanned, name))
                    .or_else(|| match &script.to_bytes() {
                        b"Hani" | b"Hans" => family_of(&scanned, "Heiti SC"),
                        b"Hant" => family_of(&scanned, "Heiti TC"),
                        _ => None,
                    });
                let found = fonts
                    .fallback(key)
                    .map(|id| id.map(|id| fonts.names.get_by_id(id).unwrap().name().to_string()));
                if found.as_ref().ok() != Some(&expected) {
                    differences.push(format!(
                        "{script:?} {language:?}: CoreText {name:?}, {found:?} for {expected:?}"
                    ));
                }
            }
        }

        let all_names = read_names(&fonts.files());
        let all_names = fonts.add_all_names(all_names);
        for expected in not_read_yet {
            let found = fonts.find(expected.name()).unwrap();
            let found = found.and_then(|id| fonts.family(id));
            if found.is_none_or(|found| {
                found.name() != expected.name() || faces(&found) != faces(expected)
            }) {
                differences.push(format!("{} is another after all files", expected.name()));
            }
        }
        for name in &names {
            let found = all_names
                .get(name)
                .and_then(|found| all_names.get_by_id(found.id()))
                .map(|family| family.name().to_string());
            if found != family_of(&scanned, name) {
                differences.push(format!("the name {name} is {found:?}"));
            }
        }
        for name in all_names.iter() {
            if scanned.family_names.get(name.name()).is_none() {
                differences.push(format!("the name {} is new", name.name()));
            }
        }
        assert!(differences.is_empty(), "{differences:#?}");
    }
}
