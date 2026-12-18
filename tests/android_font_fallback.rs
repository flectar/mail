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
fn equally_specific_families_stay_in_file_order() {
    for tag in ["zh-HK", "zh-Hant-HK", "zh-Hant"] {
        let first = FamilyId::new();
        let entries = [(lang(tag), first), (lang(tag), FamilyId::new())];
        assert_eq!(fallback(&entries, "zh-HK"), Some(first), "{tag}");
    }
}

#[test]
fn script_and_region_beat_the_script_alone_in_either_order() {
    for (request, full, script) in [
        ("zh-CN", "zh-Hans-CN", "zh-Hans"),
        ("zh-SG", "zh-Hans-SG", "zh-Hans"),
        ("zh-HK", "zh-Hant-HK", "zh-Hant"),
        ("zh-MO", "zh-Hant-MO", "zh-Hant"),
        ("zh-TW", "zh-Hant-TW", "zh-Hant"),
    ] {
        let local = (lang(full), FamilyId::new());
        let generic = (lang(script), FamilyId::new());
        let exact = (lang(request), FamilyId::new());
        for entries in [[generic, local], [local, generic]] {
            assert_eq!(fallback(&entries, request), Some(local.1), "{request}");
        }
        assert_eq!(
            fallback(&[generic, local, exact], request),
            Some(exact.1),
            "{request}"
        );
    }
}

#[test]
fn a_fully_qualified_entry_can_be_the_only_simplified_family() {
    let cn = FamilyId::new();
    let entries = [(lang("zh-Hant"), FamilyId::new()), (lang("zh-Hans-CN"), cn)];
    assert_eq!(fallback(&entries, "zh-CN"), Some(cn));
}

#[test]
fn a_missing_match_leaves_the_script_fallback_to_the_backend() {
    let entries = [
        (lang("zh-Hans-HK"), FamilyId::new()),
        (lang("zh-Hant-TW"), FamilyId::new()),
        (lang("yue-Hant"), FamilyId::new()),
    ];
    assert_eq!(fallback(&entries, "zh-HK"), None);
    assert_eq!(fallback(&entries, "ja"), None);
}
