//! Exercise fontique's Android font matching on the host.

use parley::fontique::{FallbackKey, FamilyId, Language, Script};
use roxmltree::{Document, Node};

#[path = "../crates/fontique/src/backend/android_files.rs"]
mod android_files;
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

/// The families each language gets from `xml`, with every file in `installed`.
fn families_by_file(
    xml: &str,
    installed: &[(&str, u32, FamilyId)],
) -> Vec<(String, Option<FamilyId>)> {
    let doc = Document::parse(xml).unwrap();
    assert!(android_files::only_files(doc.root_element()));
    let mut files = android_files::FontFiles::default();
    for (file, index, family) in installed {
        files.insert(file, *index, *family);
    }
    let mut found = Vec::new();
    for family in doc.root_element().children().filter(Node::is_element) {
        let nodes: Vec<_> = family
            .children()
            .filter(|node| !node.has_attribute("fallbackFor"))
            .collect();
        let id = files.family(&nodes).copied();
        for lang in android_files::langs(family.attribute("lang").unwrap()) {
            found.push((lang.to_owned(), id));
        }
    }
    found
}

#[test]
fn android_8_names_fonts_by_file_and_index() {
    let [arabic, arabic_ui, sc, tc, ja, ko] = [(); 6].map(|()| FamilyId::new());
    let found = families_by_file(
        r#"<familyset version="22">
    <family lang="und-Arab" variant="elegant">
        <font weight="400" style="normal">NotoNaskhArabic-Regular.ttf</font>
        <font weight="700" style="normal">NotoNaskhArabic-Bold.ttf</font>
    </family>
    <family lang="und-Arab" variant="compact">
        <font weight="400" style="normal">NotoNaskhArabicUI-Regular.ttf</font>
    </family>
    <family lang="und-Thai">
        <font weight="400" style="normal">NotInstalled.ttf</font>
    </family>
    <family lang="zh-Hans">
        <font weight="400" style="normal" index="2">NotoSansCJK-Regular.ttc</font>
    </family>
    <family lang="zh-Hant">
        <font weight="400" style="normal" index="3">NotoSansCJK-Regular.ttc</font>
    </family>
    <family lang="ja">
        <font weight="400" style="normal" index="0">NotoSansCJK-Regular.ttc</font>
    </family>
    <family lang="ko">
        <font weight="400" style="normal" index="1">NotoSansCJK-Regular.ttc</font>
    </family>
</familyset>"#,
        &[
            // The regular Arabic face is missing, so the bold one answers.
            ("NotoNaskhArabic-Bold.ttf", 0, arabic),
            ("NotoNaskhArabicUI-Regular.ttf", 0, arabic_ui),
            ("NotoSansCJK-Regular.ttc", 0, ja),
            ("NotoSansCJK-Regular.ttc", 1, ko),
            ("NotoSansCJK-Regular.ttc", 2, sc),
            ("NotoSansCJK-Regular.ttc", 3, tc),
        ],
    );
    let expected = [
        ("und-Arab", Some(arabic)),
        ("und-Arab", Some(arabic_ui)),
        ("und-Thai", None),
        ("zh-Hans", Some(sc)),
        ("zh-Hant", Some(tc)),
        ("ja", Some(ja)),
        ("ko", Some(ko)),
    ];
    assert_eq!(found, expected.map(|(lang, id)| (lang.to_owned(), id)));
}

#[test]
fn android_9_to_11_separate_languages_and_mark_serif_fonts() {
    let [sans, serif, georgian] = [(); 3].map(|()| FamilyId::new());
    let installed = [
        ("NotoSansCJK-Regular.ttc", 3, sans),
        ("NotoSerifCJK-Regular.ttc", 3, serif),
        ("NotoSansGeorgian-VF.ttf", 0, georgian),
    ];
    for separator in [" ", ","] {
        let found = families_by_file(
            &format!(
                r#"<familyset version="23">
    <family lang="zh-Hant{separator}zh-Bopo">
        <font weight="400" style="normal" index="3" fallbackFor="serif">NotoSerifCJK-Regular.ttc</font>
        <font weight="400" style="normal" index="3">NotoSansCJK-Regular.ttc</font>
    </family>
    <family lang="und-Geor{separator}und-Geok">
        <font weight="400" style="normal">
            NotoSansGeorgian-VF.ttf
            <axis tag="wght" stylevalue="400"/>
        </font>
    </family>
</familyset>"#
            ),
            &installed,
        );
        let expected = [
            ("zh-Hant", sans),
            ("zh-Bopo", sans),
            ("und-Geor", georgian),
            ("und-Geok", georgian),
        ];
        assert_eq!(
            found,
            expected.map(|(lang, id)| (lang.to_owned(), Some(id)))
        );
    }
}

/// From Android 12 on the PostScript names decide, and a family without one
/// stays as it was.
#[test]
fn android_12_names_its_fonts() {
    let doc = Document::parse(
        r#"<familyset version="23">
    <family lang="und-Mymr"><font weight="400">NotoSansMyanmar-Regular.otf</font></family>
    <family lang="und-Arab"><font postScriptName="NotoNaskhArabic">NotoNaskhArabic-Regular.ttf</font></family>
</familyset>"#,
    )
    .unwrap();
    assert!(!android_files::only_files(doc.root_element()));
}
