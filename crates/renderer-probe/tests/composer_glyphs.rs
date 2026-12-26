//! Writes out the glyphs the composer's shaper picks and where they go, to
//! compare two versions of it. Run it with each on the same computer, and
//! compare the two files:
//!
//! ```sh
//! GLYPHS=before.txt cargo test -p flectar-renderer-probe --test composer_glyphs -- --ignored
//! ```
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Stretch, Style, Weight};
use cosmic_text::{fontdb, skrifa};
use skrifa::{FontRef, MetadataProvider};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::Arc;

const UI: &[u8] = include_bytes!(
    "../../../resources/fonts/google-sans-flex/GoogleSansFlex-VariableFont_slnt,wdth,wght.ttf"
);
const EMOJI: &[u8] = include_bytes!("../../../resources/fonts/noto-emoji/NotoEmoji[wght].ttf");
const CHINESE: &[u8] =
    include_bytes!("../../../resources/fonts/noto-sans-sc/NotoSansSC-Regular.otf");
const ARABIC: &[u8] = include_bytes!("../../../resources/test-fonts/NotoSansArabic-joining.ttf");

const TEXTS: [(&str, &str); 11] = [
    (
        "Latin",
        "Office affluent fjord, AVATAR To. Wave 1/2 -> != é ệ",
    ),
    ("Arabic", "السَّلَامُ عليكم، لا إله ١٢٣ محمّد"),
    ("Persian", "می‌خواهم پیوند گچ ۴۵۶"),
    ("Hebrew", "שָׁלוֹם לכולם, 12:30 בַּבֹּקֶר"),
    ("Devanagari", "नमस्ते क्षत्रिय हिन्दी र्कि श्री १२३"),
    ("Thai", "สวัสดีครับ น้ำ ที่นี่ ปู่ กตัญญู"),
    ("Chinese", "你好,世界。(测试)“引号”……"),
    ("Japanese", "こんにちは、「世界」ガギ プ ー。"),
    ("Korean", "안녕하세요 세계 한글"),
    ("Emoji", "😀 👩‍👩‍👧 🇩🇪 👍🏽 ❤️ 1️⃣"),
    ("Mixed", "Ada (موعد) 12:30 שלום, 你好 नमस्ते 😀"),
];

struct Face {
    family: String,
    name: String,
    index: u32,
    style: Style,
    weight: Weight,
    stretch: Stretch,
}

/// The installed faces with a glyph for every letter of `text`.
fn faces_for(fonts: &FontSystem, text: &str) -> Vec<Face> {
    let mut seen = BTreeSet::new();
    let mut faces = Vec::new();
    for face in fonts.db().faces() {
        let covered = fonts.db().with_face_data(face.id, |data, index| {
            FontRef::from_index(data, index).is_ok_and(|font| {
                let charmap = font.charmap();
                text.chars()
                    .filter(|letter| letter.is_alphanumeric())
                    .all(|letter| charmap.map(letter).is_some())
            })
        });
        if covered == Some(true) && seen.insert((face.post_script_name.clone(), face.weight)) {
            faces.push(Face {
                family: face.families[0].0.clone(),
                name: face.post_script_name.clone(),
                index: face.index,
                style: face.style,
                weight: face.weight,
                stretch: face.stretch,
            });
        }
    }
    faces.sort_by(|a, b| (&a.name, a.index).cmp(&(&b.name, b.index)));
    faces
}

fn write_glyphs(out: &mut String, fonts: &mut FontSystem, text: &str, attrs: &Attrs, size: f32) {
    let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.5));
    buffer.set_size(Some(4000.), None);
    buffer.set_text(text, attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(fonts, false);
    for glyph in buffer.layout_runs().flat_map(|run| run.glyphs) {
        let font = &fonts.db().face(glyph.font_id).unwrap().post_script_name;
        writeln!(
            out,
            "  {}..{} level {} {font} glyph {} x {:.3} width {:.3} offset {:.4} {:.4}",
            glyph.start,
            glyph.end,
            glyph.level.number(),
            glyph.glyph_id,
            glyph.x,
            glyph.w,
            glyph.x_offset,
            glyph.y_offset,
        )
        .unwrap();
    }
}

#[test]
#[ignore = "writes a file to compare two versions of the shaper"]
fn write_out_the_composers_glyphs() {
    let mut fonts = FontSystem::new();
    for font in [UI, EMOJI, CHINESE, ARABIC] {
        let source = fontdb::Source::Binary(Arc::new(font));
        fonts.db_mut().load_font_source(source);
    }
    let mut out = String::new();
    for (language, text) in TEXTS {
        let faces = faces_for(&fonts, text);
        for size in [14., 27.] {
            for (kind, family) in [
                ("default", Family::Name("Google Sans Flex")),
                ("serif", Family::Serif),
                ("fixed-width", Family::Monospace),
            ] {
                for weight in [Weight::NORMAL, Weight::BOLD] {
                    writeln!(out, "{language}, {kind}, weight {}, {size} px", weight.0).unwrap();
                    let attrs = Attrs::new().family(family).weight(weight);
                    write_glyphs(&mut out, &mut fonts, text, &attrs, size);
                }
            }
            for face in &faces {
                writeln!(
                    out,
                    "{language}, {} {}, {size} px",
                    face.name, face.weight.0
                )
                .unwrap();
                let attrs = Attrs::new()
                    .family(Family::Name(&face.family))
                    .style(face.style)
                    .weight(face.weight)
                    .stretch(face.stretch);
                write_glyphs(&mut out, &mut fonts, text, &attrs, size);
            }
        }
    }
    std::fs::write(std::env::var("GLYPHS").unwrap(), out).unwrap();
}
