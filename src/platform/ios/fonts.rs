//! The Chinese font the app brings, and the fonts iOS gives the composer, which
//! looks for none there itself.

use crate::han_fallback::HanLanguage;
use crate::platform::ComposerFonts;
use objc2_core_foundation::{CFString, CFURL, CFURLPathStyle};
use objc2_core_text::{CTFont, kCTFontURLAttribute};
use std::path::PathBuf;
use unicode_script::Script;

pub(crate) static COMPOSER_FONTS: ComposerFonts = ComposerFonts {
    files: || {
        bundled_chinese_font()
            .into_iter()
            .chain(FONTS.iter().filter_map(|name| system_font(name)))
            .collect()
    },
    families,
    han_families: |language| match language {
        HanLanguage::Japanese => &["Hiragino Sans"],
        HanLanguage::Korean => &["Apple SD Gothic Neo"],
        _ => &["Noto Sans SC"],
    },
};

/// A font of each family below, by its PostScript name. Its file holds the
/// family's other weights. Loading all of iOS's fonts would open 400 MB of
/// files, among them LastResort, which draws a box for every character.
const FONTS: [&str; 24] = [
    "HelveticaNeue",
    "GeezaPro",
    "ArialHebrew",
    "Thonburi",
    "KohinoorDevanagari-Regular",
    "KohinoorBangla-Regular",
    "KohinoorGujarati-Regular",
    "MuktaMahee-Regular",
    "NotoSansKannada-Regular",
    "MalayalamSangamMN",
    "NotoSansOriya",
    "SinhalaSangamMN",
    "TamilSangamMN",
    "KohinoorTelugu-Regular",
    "NotoSansArmenian-Regular",
    "KefaIII-Regular",
    // Before Kefa III.
    "Kefa-Regular",
    "KhmerSangamMN",
    "LaoSangamMN",
    "NotoSansMyanmar-Regular",
    "Kailasa",
    "HiraginoSans-W4",
    "AppleSDGothicNeo-Regular",
    "AppleSymbols",
];

fn families(script: Script) -> &'static [&'static str] {
    match script {
        Script::Cyrillic | Script::Greek => &["Helvetica Neue"],
        Script::Arabic => &["Geeza Pro"],
        Script::Hebrew => &["Arial Hebrew"],
        Script::Thai => &["Thonburi"],
        Script::Devanagari => &["Kohinoor Devanagari"],
        Script::Bengali => &["Kohinoor Bangla"],
        Script::Gujarati => &["Kohinoor Gujarati"],
        Script::Gurmukhi => &["Mukta Mahee"],
        Script::Kannada => &["Noto Sans Kannada"],
        Script::Malayalam => &["Malayalam Sangam MN"],
        Script::Oriya => &["Noto Sans Oriya"],
        Script::Sinhala => &["Sinhala Sangam MN"],
        Script::Tamil => &["Tamil Sangam MN"],
        Script::Telugu => &["Kohinoor Telugu"],
        Script::Armenian => &["Noto Sans Armenian"],
        Script::Ethiopic => &["Kefa III", "Kefa"],
        Script::Khmer => &["Khmer Sangam MN"],
        Script::Lao => &["Lao Sangam MN"],
        Script::Myanmar => &["Noto Sans Myanmar"],
        Script::Tibetan => &["Kailasa"],
        Script::Hiragana | Script::Katakana => &["Hiragino Sans"],
        Script::Hangul => &["Apple SD Gothic Neo"],
        Script::Common => &["Helvetica Neue", "Apple Symbols"],
        _ => &[],
    }
}

/// The font platform/ios/project.yml copies into the app, beside the program.
/// iOS keeps its Chinese font, PingFang, in a format the app can't read.
pub(crate) fn bundled_chinese_font() -> Option<PathBuf> {
    let font = std::env::current_exe()
        .ok()?
        .with_file_name("NotoSansSC-Regular.otf");
    font.is_file().then_some(font)
}

/// The file of a font that comes with iOS, by its PostScript name.
fn system_font(name: &str) -> Option<PathBuf> {
    // SAFETY: a null matrix stands for the identity transform.
    let font = unsafe { CTFont::with_name(&CFString::from_str(name), 0.0, std::ptr::null()) };
    // CoreText answers with another font when it doesn't know the name.
    // SAFETY: plain queries on a live font.
    if unsafe { font.post_script_name() }.to_string() != name {
        return None;
    }
    // SAFETY: the key is one of CoreText's constants.
    let url = unsafe { font.attribute(kCTFontURLAttribute) }?
        .downcast::<CFURL>()
        .ok()?;
    let path = url.file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)?;
    Some(PathBuf::from(path.to_string()))
}
