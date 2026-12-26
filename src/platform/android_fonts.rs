//! The fonts Android gives the composer, which looks for none there itself.

use super::ComposerFonts;
use crate::han_fallback::HanLanguage;
use std::path::PathBuf;
use unicode_script::Script;

pub(crate) static COMPOSER_FONTS: ComposerFonts = ComposerFonts {
    files: || vec![font_folder(std::env::var_os("ANDROID_ROOT"))],
    families,
    han_families,
};

/// The folder the fontique system backend reads as well.
fn font_folder(root: Option<std::ffi::OsString>) -> PathBuf {
    root.map_or_else(|| PathBuf::from("/system"), PathBuf::from)
        .join("fonts")
}

/// The sans fonts Android names in fonts.xml, then Samsung's for Chinese,
/// Japanese and Korean. A font that no list names is found last, by trying
/// them all for each word.
fn families(script: Script) -> &'static [&'static str] {
    match script {
        Script::Cyrillic | Script::Greek => &["Roboto", "Roboto Flex", "Noto Sans"],
        Script::Arabic => &["Noto Naskh Arabic"],
        Script::Hebrew => &["Noto Sans Hebrew"],
        Script::Thai => &["Noto Sans Thai"],
        Script::Devanagari => &["Noto Sans Devanagari"],
        Script::Bengali => &["Noto Sans Bengali"],
        Script::Gujarati => &["Noto Sans Gujarati"],
        Script::Gurmukhi => &["Noto Sans Gurmukhi"],
        Script::Kannada => &["Noto Sans Kannada"],
        Script::Malayalam => &["Noto Sans Malayalam"],
        Script::Oriya => &["Noto Sans Oriya"],
        Script::Sinhala => &["Noto Sans Sinhala"],
        Script::Tamil => &["Noto Sans Tamil"],
        Script::Telugu => &["Noto Sans Telugu"],
        Script::Armenian => &["Noto Sans Armenian"],
        Script::Georgian => &["Noto Sans Georgian"],
        Script::Ethiopic => &["Noto Sans Ethiopic"],
        Script::Khmer => &["Noto Sans Khmer"],
        Script::Lao => &["Noto Sans Lao"],
        Script::Myanmar => &["Noto Sans Myanmar"],
        Script::Hiragana | Script::Katakana => &["Noto Sans CJK JP", "SEC CJK JP"],
        Script::Hangul => han_families(HanLanguage::Korean),
        Script::Bopomofo => &["Noto Sans CJK TC", "SEC CJK TC"],
        Script::Common => &["Roboto", "Noto Sans Symbols"],
        _ => &[],
    }
}

fn han_families(language: HanLanguage) -> &'static [&'static str] {
    match language {
        HanLanguage::Simplified => &["Noto Sans CJK SC", "SEC CJK SC"],
        HanLanguage::HongKong => &["Noto Sans CJK HK", "SEC CJK TC"],
        HanLanguage::Traditional => &["Noto Sans CJK TC", "SEC CJK TC"],
        HanLanguage::Japanese => &["Noto Sans CJK JP", "SEC CJK JP"],
        HanLanguage::Korean => &[
            "Noto Sans CJK KR",
            "One UI Sans KR VF",
            "SamsungKorean_v2.0",
            "SEC CJK KR",
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_follows_the_system_root() {
        assert_eq!(font_folder(None), PathBuf::from("/system/fonts"));
        assert_eq!(
            font_folder(Some("/other".into())),
            PathBuf::from("/other/fonts")
        );
    }

    #[test]
    fn each_script_gets_a_sans_font_and_han_follows_the_language() {
        use crate::han_fallback::{ComposeFallback, han_order};
        use cosmic_text::Fallback;
        let order = han_order(["ja"]);
        let fallback = ComposeFallback::with("ja-JP", Some(&COMPOSER_FONTS), &order);
        let first = |script| fallback.script_fallback(script, "ja-JP")[0];
        assert_eq!(first(Script::Cyrillic), "Roboto");
        assert_eq!(first(Script::Greek), "Roboto");
        assert_eq!(first(Script::Arabic), "Noto Naskh Arabic");
        assert_eq!(first(Script::Hangul), "Noto Sans CJK KR");
        assert_eq!(
            fallback.common_fallback()[..2],
            ["Google Sans Flex", "Noto Emoji"]
        );
        // After the families the interface uses, which another test sets.
        let han = fallback.script_fallback(Script::Han, "ja-JP");
        let start = han.iter().position(|name| *name == "Noto Sans CJK JP");
        let expected = [
            "Noto Sans CJK JP",
            "SEC CJK JP",
            "Noto Sans CJK SC",
            "SEC CJK SC",
            "Noto Sans CJK HK",
            "SEC CJK TC",
            "Noto Sans CJK TC",
            "Noto Sans CJK KR",
            "One UI Sans KR VF",
            "SamsungKorean_v2.0",
            "SEC CJK KR",
        ];
        assert_eq!(han[start.unwrap()..][..expected.len()], expected);
    }
}
