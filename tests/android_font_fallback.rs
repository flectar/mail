//! Exercise the Android font matcher on the host with the keys the app uses.

use parley::fontique::{FallbackKey, FamilyId, Language, Script};

#[path = "../crates/fontique/src/backend/android_locale.rs"]
mod android_locale;

const HAN: Script = Script::from_bytes(*b"Hani");

fn lang(tag: &str) -> Language {
    Language::parse(tag).unwrap()
}

fn fallback(entries: &[(Language, FamilyId)], tag: &str) -> Option<FamilyId> {
    android_locale::fallback(FallbackKey::new(HAN, Some(&lang(tag))), entries)
}

#[test]
fn regional_chinese_locales_find_their_script_in_fonts_xml() {
    let hans = FamilyId::new();
    let hant = FamilyId::new();
    let ja = FamilyId::new();
    let ko = FamilyId::new();
    let entries = [
        (lang("zh-Hans"), hans),
        (lang("zh-Hant"), hant),
        (lang("ja"), ja),
        (lang("ko"), ko),
    ];

    for (tag, family) in [
        ("zh-CN", hans),
        ("zh-SG", hans),
        ("zh-HK", hant),
        ("zh-MO", hant),
        ("zh-TW", hant),
        ("zh-Hans", hans),
        ("zh-Hant", hant),
        ("ja", ja),
        ("ko", ko),
    ] {
        assert_eq!(fallback(&entries, tag), Some(family), "{tag}");
    }
    assert_eq!(fallback(&entries, "fr"), None);
    assert_eq!(android_locale::fallback(HAN.into(), &entries), None);
}

#[test]
fn exact_regional_entry_beats_an_earlier_script_match() {
    let hk = FamilyId::new();
    let entries = [(lang("zh-Hant"), FamilyId::new()), (lang("zh-HK"), hk)];
    assert_eq!(fallback(&entries, "zh-HK"), Some(hk));
}
