//! Arabic fallback in the reader and the editor. Neither uses Slint to paint mail.
use blitz_dom::{DocumentConfig, FontContext};
use blitz_html::HtmlDocument;
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, fontdb};
use parley::fontique::{Blob, Collection, CollectionOptions, GenericFamily, Script};
use parley::layout::{Glyph, PositionedLayoutItem};
use std::sync::Arc;

const UI: &[u8] = include_bytes!(
    "../../../resources/fonts/google-sans-flex/GoogleSansFlex-VariableFont_slnt,wdth,wght.ttf"
);
const MONO: &[u8] = include_bytes!("../../../resources/test-fonts/ComposerFallback.ttc");
const ARABIC: &[u8] = include_bytes!("../../../resources/test-fonts/NotoSansArabic-joining.ttf");
const GREETING: &str = "١٢ السَّلَامُ عليكم";
const STACK: &str = "س\u{651}\u{64e}";

// Spaces and join controls can stay in the primary font even when the
// letters around them need a different face.
fn check_face_for(text: &str) -> bool {
    text.contains(|c| !matches!(c, ' ' | '\u{200c}'))
}

fn visible(text: &str, glyphs: &[Glyph]) {
    assert!(glyphs.iter().any(|g| g.advance > 0.), "{text}: {glyphs:?}");
    for g in glyphs {
        assert_ne!(g.id, 0, "missing glyph in {text}: {glyphs:?}");
        assert!(
            g.advance.is_finite() && g.x.is_finite() && g.y.is_finite(),
            "{text}: {g:?}"
        );
    }
}

// These shape choices are specific to the Noto Sans Arabic fixture. Compare
// forms within each engine, independent of glyph numbering and visual order.
fn check_shaping(mut shape: impl FnMut(&str) -> Vec<Glyph>) {
    let mut checked = |text: &str| {
        let glyphs = shape(text);
        visible(text, &glyphs);
        glyphs
    };
    let letters = |glyphs: &[Glyph]| {
        let mut ids: Vec<_> = glyphs
            .iter()
            .filter(|g| g.advance > 0.)
            .map(|g| g.id)
            .collect();
        ids.sort_unstable();
        ids
    };
    let isolated = letters(&checked("م"));
    let joined = letters(&checked("ممم"));
    assert_eq!(isolated.len(), 1);
    assert_eq!(joined.len(), 3);
    assert!(!joined.contains(&isolated[0]));
    assert!(joined[0] < joined[1] && joined[1] < joined[2]);
    assert_eq!(letters(&checked("م\u{200c}م")), [isolated[0]; 2]);

    // Shadda and fatha stack without taking width or interrupting joining.
    let marked = checked("م\u{651}\u{64e}م");
    assert_eq!(letters(&marked), letters(&checked("مم")));
    let marks: Vec<_> = marked.iter().filter(|g| g.advance == 0.).collect();
    assert_eq!(marks.len(), 2);
    assert_ne!(marks[0].y, marks[1].y);
    let ligature = letters(&checked("لا"));
    assert_eq!(ligature.len(), 1);
    assert_ne!(ligature, letters(&checked("ل")));
    assert_ne!(ligature, letters(&checked("ا")));
    let vowel = checked("لَا");
    assert_eq!(letters(&vowel), ligature);
    assert!(vowel.iter().any(|g| g.advance == 0. && g.y != 0.));
    checked(GREETING);
}

fn reader(
    fonts: &FontContext,
    family: &str,
    text: &str,
    expected: Option<&Blob<u8>>,
) -> Vec<Glyph> {
    let mut doc = HtmlDocument::from_html(
        &format!("<div dir=rtl style=\"font:24px {family}\">{text}</div>"),
        DocumentConfig {
            font_ctx: Some(fonts.clone()),
            ..Default::default()
        },
    );
    doc.resolve(0.);
    let block = doc
        .get_node(doc.query_selector("div").unwrap().unwrap())
        .unwrap();
    let inline = block
        .element_data()
        .unwrap()
        .inline_layout_data
        .as_ref()
        .unwrap();
    let mut glyphs = Vec::new();
    for line in inline.layout.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(run) = item {
                if text == STACK {
                    use cosmic_text::skrifa::{FontRef, MetadataProvider, string::StringId};
                    let face = run.run().font();
                    let name = FontRef::from_index(face.data.as_ref(), face.index)
                        .unwrap()
                        .localized_strings(StringId::POSTSCRIPT_NAME)
                        .english_or_first()
                        .map(|name| name.to_string());
                    eprintln!("Reader {family} selected {name:?}");
                }
                if let Some(font) = expected
                    && check_face_for(&inline.text[run.run().text_range()])
                {
                    assert_eq!(run.run().font().data.id(), font.id(), "{family} {text}");
                    assert_eq!(run.run().font().index, 0, "{family} {text}");
                }
                glyphs.extend(run.glyphs());
            }
        }
    }
    glyphs
}

#[test]
fn blitz_falls_back_to_arabic_for_body_and_fixed_width_mail() {
    let mut fonts = FontContext {
        collection: Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        }),
        source_cache: Default::default(),
    };
    let collection = &mut fonts.collection;
    let sans = Blob::new(Arc::new(UI));
    let mono = Blob::new(Arc::new(MONO));
    let arabic = Blob::new(Arc::new(ARABIC));
    collection.register_fonts(sans.clone(), None);
    // Fontique returns the collection's families in arbitrary order. The
    // bitmap-only face in the same file deliberately has unusable metrics.
    collection.register_fonts(mono.clone(), None);
    let fixed = collection.family_id("Flectar Mono Test").unwrap();
    let fallback = collection.register_fonts(arabic.clone(), None)[0].0;
    collection.set_generic_families(GenericFamily::Monospace, [fixed].into_iter());
    collection.set_fallbacks(Script::from_bytes(*b"Arab"), [fallback].into_iter());
    for (family, primary) in [("'Google Sans Flex'", &sans), ("monospace", &mono)] {
        visible("E", &reader(&fonts, family, "E", Some(primary)));
        check_shaping(|text| reader(&fonts, family, text, Some(&arabic)));
    }
}

fn composer(
    fonts: &mut FontSystem,
    family: Family,
    text: &str,
    expected: Option<fontdb::ID>,
) -> Vec<Glyph> {
    let mut buffer = Buffer::new(fonts, Metrics::new(24., 40.));
    buffer.set_size(Some(600.), None);
    buffer.set_text(text, &Attrs::new().family(family), Shaping::Advanced, None);
    buffer.shape_until_scroll(fonts, false);
    buffer
        .layout_runs()
        .flat_map(|run| run.glyphs)
        .map(|g| {
            if text == STACK && g.w > 0. {
                let face = fonts.db().face(g.font_id).unwrap();
                eprintln!("Composer {family:?} selected {}", face.post_script_name);
            }
            if let Some(id) = expected
                && check_face_for(&text[g.start..g.end])
            {
                assert_eq!(g.font_id, id, "{family:?} {text}");
            }
            Glyph {
                id: g.glyph_id.into(),
                x: g.x_offset,
                y: g.y_offset,
                advance: g.w,
            }
        })
        .collect()
}

#[test]
fn cosmic_text_falls_back_to_arabic_for_rich_and_fixed_width_drafts() {
    let mut db = fontdb::Database::new();
    let mut load =
        |bytes: &'static [u8]| db.load_font_source(fontdb::Source::Binary(Arc::new(bytes)))[0];
    let sans = load(UI);
    let mono = load(MONO);
    let arabic = load(ARABIC);
    db.set_monospace_family("Flectar Mono Test");
    let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
    for (family, primary) in [
        (Family::Name("Google Sans Flex"), sans),
        (Family::Monospace, mono),
    ] {
        visible("E", &composer(&mut fonts, family, "E", Some(primary)));
        check_shaping(|text| composer(&mut fonts, family, text, Some(arabic)));
    }
}

#[test]
#[ignore = "requires installed Arabic fonts"]
fn installed_fonts_cover_arabic_mail_and_drafts() {
    let mut fonts = FontContext::new();
    fonts
        .collection
        .register_fonts(Blob::new(Arc::new(UI)), None);
    let mut editor = FontSystem::new();
    editor
        .db_mut()
        .load_font_source(fontdb::Source::Binary(Arc::new(UI)));
    for (css, family) in [
        ("'Google Sans Flex'", Family::Name("Google Sans Flex")),
        ("monospace", Family::Monospace),
    ] {
        visible(GREETING, &reader(&fonts, css, GREETING, None));
        visible(GREETING, &composer(&mut editor, family, GREETING, None));
        // A face can cover both marks but draw them on top of each other.
        // Report the offsets for device review. Some fonts form one combined
        // glyph, so the two-mark assertion above only applies to the fixture.
        for glyphs in [
            reader(&fonts, css, STACK, None),
            composer(&mut editor, family, STACK, None),
        ] {
            visible(STACK, &glyphs);
            eprintln!("{STACK}: {glyphs:?}");
        }
    }
}
