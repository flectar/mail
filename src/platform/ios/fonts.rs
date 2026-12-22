//! Font files for text the app can't draw with a font iOS offers it by itself.

use objc2_core_foundation::{CFString, CFURL, CFURLPathStyle};
use objc2_core_text::{CTFont, kCTFontURLAttribute};
use std::path::PathBuf;

/// The font platform/ios/project.yml copies into the app, beside the program.
/// iOS keeps its Chinese font, PingFang, in a format the app can't read.
pub(crate) fn bundled_chinese_font() -> Option<PathBuf> {
    let font = std::env::current_exe()
        .ok()?
        .with_file_name("NotoSansSC-Regular.otf");
    font.is_file().then_some(font)
}

/// The composer looks for no fonts on iOS itself, so it gets the Chinese
/// font and the system's Korean one.
pub(crate) fn composer_fonts() -> Vec<PathBuf> {
    bundled_chinese_font()
        .into_iter()
        .chain(system_font("AppleSDGothicNeo-Regular"))
        .collect()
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
