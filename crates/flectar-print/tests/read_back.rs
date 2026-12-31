//! The text of a printed message can be searched and copied, in any script,
//! with two PDF readers that share no code.
//!
//! The ignored tests need the Noto and DejaVu fonts, `pdftotext`, and PDFium
//! at `FLECTAR_TEST_PDFIUM`. "Feature builds" runs them.
#![cfg(not(target_os = "android"))]

use blitz_dom::DocumentConfig;
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use flectar_print::{Paper, Part};
use pdfium_render::prelude::*;
use std::process::Command;
use std::sync::LazyLock;

/// A program can load it only once, and the tests run at the same time.
static PDFIUM: LazyLock<Pdfium> = LazyLock::new(|| {
    let library = std::env::var("FLECTAR_TEST_PDFIUM").expect("FLECTAR_TEST_PDFIUM");
    Pdfium::new(Pdfium::bind_to_library(library).unwrap())
});

const BOTH: &[&str] = &["pdfium", "poppler"];

/// A name, a font, a direction, the text, and the readers that read it right.
/// The others get it wrong in the PDFs that browsers write as well: they put
/// marks and brackets in another order, or lose a space.
const LINES: &[(&str, &str, &str, &str, &[&str])] = &[
    (
        "ligature",
        "DejaVu Sans",
        "ltr",
        "Office fiesta, an efficient waffle afloat.",
        BOTH,
    ),
    (
        "variable",
        "Noto Sans",
        "ltr",
        "Naïve café, Zürich, Łódź, Ελλάδα, Привет.",
        BOTH,
    ),
    (
        "arabic",
        "Noto Naskh Arabic",
        "rtl",
        "مرحبا بالعالم، هذه رسالة.",
        &["pdfium"],
    ),
    (
        "lam-alef",
        "Noto Naskh Arabic",
        "rtl",
        "سلام الآن ولا أحد",
        BOTH,
    ),
    (
        "arabic-vowels",
        "Noto Naskh Arabic",
        "rtl",
        "السَّلَامُ عَلَيْكُمْ",
        &[],
    ),
    (
        "arabic-other-font",
        "DejaVu Sans",
        "rtl",
        "مرحبا بالعالم",
        BOTH,
    ),
    (
        "hebrew",
        "Noto Sans Hebrew",
        "rtl",
        "שלום עולם, זו הודעה.",
        &["pdfium"],
    ),
    ("hebrew-vowels", "Noto Sans Hebrew", "rtl", "שָׁלוֹם עוֹלָם", &[]),
    (
        "chinese",
        "Noto Sans CJK SC",
        "ltr",
        "你好,世界。这是一封邮件。",
        BOTH,
    ),
    (
        "japanese",
        "Noto Sans CJK JP",
        "ltr",
        "こんにちは、一通のメールです。",
        BOTH,
    ),
    (
        "korean",
        "Noto Sans CJK KR",
        "ltr",
        "안녕하세요 메일입니다",
        BOTH,
    ),
    (
        "hindi",
        "Noto Sans Devanagari",
        "ltr",
        "नमस्ते हिन्दी",
        &["poppler"],
    ),
    ("thai", "Noto Sans Thai", "ltr", "สวัสดีที่นี่", BOTH),
    ("emoji", "Noto Color Emoji", "ltr", "🎉 👨‍👩‍👧 🇪🇸 👍🏽", BOTH),
    (
        "shared-glyph",
        "DejaVu Sans",
        "ltr",
        "Ohm Ω and omega Ω, 5 µm and μ, a\u{a0}b c",
        BOTH,
    ),
    (
        "accents",
        "DejaVu Sans",
        "ltr",
        "e\u{301}te\u{301} x\u{323}\u{302}",
        BOTH,
    ),
    (
        "mixed-ltr",
        "DejaVu Sans",
        "ltr",
        "Meet שלום at 10:30, then مرحبا (ok).",
        &[],
    ),
    (
        "mixed-rtl",
        "DejaVu Sans",
        "rtl",
        "שלום Anna, נפגש ב-10:30 (ok).",
        &[],
    ),
    (
        "soft-hyphen",
        "DejaVu Sans",
        "ltr",
        "A steam\u{ad}ship of the har\u{ad}bour.",
        BOTH,
    ),
    // From a private range, for which no font has a letter. What stands beside it reads right.
    (
        "no-glyph",
        "DejaVu Sans",
        "ltr",
        "Before \u{f1234} and after.",
        BOTH,
    ),
];

const A4: Paper = Paper {
    width: 595.0,
    height: 842.0,
    left: 28.0,
    top: 28.0,
    right: 28.0,
    bottom: 28.0,
};

fn write(body: &str, bottom: f32) -> (Vec<u8>, usize) {
    let (width, height) = (720, 1050);
    let mut document = HtmlDocument::from_html(
        &format!("<body style='margin:0;font-size:18px'>{body}</body>"),
        DocumentConfig {
            viewport: Some(Viewport::new(width, height, 1.0, ColorScheme::Light)),
            ..Default::default()
        },
    );
    document.resolve(0.0);
    let part = Part {
        document: &mut document,
        width: width as f32,
        height: bottom,
    };
    flectar_print::write(&mut [part], A4, true, || false).expect("the page is written")
}

fn plain(text: &str) -> String {
    // Marks that only steer the direction, which a reader may add, soft hyphens,
    // and the letter without a glyph, which prints as a box that has no text.
    let text: String = text
        .chars()
        .filter(|c| !matches!(c, '\u{ad}' | '\u{f1234}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
#[ignore = "needs PDFium, pdftotext and fonts"]
fn the_text_reads_back_in_every_script() {
    let out = std::path::PathBuf::from(std::env::var("FLECTAR_TEST_OUT").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join("flectar-print")
            .display()
            .to_string()
    }));
    std::fs::create_dir_all(&out).unwrap();
    let mut wrong = Vec::new();
    let mut check = |name: &str, html: &str, expected: &[(&str, &[&str])]| {
        let (bytes, _) = write(html, 1050.0);
        let file = out.join(format!("{name}.pdf"));
        std::fs::write(&file, &bytes).unwrap();
        let document = PDFIUM.load_pdf_from_byte_slice(&bytes, None).unwrap();
        let page = document.pages().iter().next().unwrap();
        let first = page.text().unwrap().all();
        let second = Command::new("pdftotext")
            .arg(&file)
            .arg("-")
            .output()
            .unwrap();
        let second = String::from_utf8_lossy(&second.stdout).into_owned();
        println!("== {name}, {} bytes", bytes.len());
        for (reader, read) in [("pdfium", first), ("poppler", second)] {
            let read = plain(&read);
            for (line, _) in expected
                .iter()
                .filter(|(_, readers)| readers.contains(&reader))
            {
                let ok = read.contains(&plain(line));
                println!(
                    "{} {reader}: {}",
                    if ok { "right" } else { "WRONG" },
                    plain(line)
                );
                if !ok {
                    println!("      read: {read}\n      as:   {}", read.escape_unicode());
                    wrong.push(format!("{name} with {reader}"));
                }
            }
        }
    };
    let line = |(_, font, direction, text, _): &(&str, &str, &str, &str, &[&str])| {
        format!("<p dir={direction} style='font-family:\"{font}\"'>{text}</p>")
    };
    for case in LINES {
        check(case.0, &line(case), &[(case.3, case.4)]);
    }
    // All on one page, where the same fonts serve several lines.
    let page: String = LINES.iter().map(line).collect();
    // Among other lines poppler moves more marks, so PDFium alone counts here.
    let texts: Vec<(&str, &[&str])> = LINES
        .iter()
        .filter(|case| case.4.contains(&"pdfium"))
        .map(|case| (case.3, &["pdfium"][..]))
        .collect();
    check("all", &page, &texts);
    let styled = "<p style='font-family:\"DejaVu Sans\"'>Red <b>bold</b> <i>slanted</i> \
        <span style='color:#c00'>waff</span>les <u>under</u></p>\
        <p style='text-shadow:1px 1px 2px #999'>Once only</p>\
        <div style='background:linear-gradient(90deg,#06c,#0a6);color:#fff;padding:12px;\
        border-radius:8px;width:200px'>Open it</div>";
    check(
        "styled",
        styled,
        &[
            ("Red bold slanted waffles under", BOTH),
            ("Once only", BOTH),
            ("Open it", BOTH),
        ],
    );
    assert!(wrong.is_empty(), "read wrong: {wrong:#?}");
}

#[test]
#[ignore = "needs PDFium"]
fn every_line_of_a_long_message_is_on_one_page() {
    // Lines this tight reach into their neighbours.
    let body: String = (0..400)
        .map(|line| format!("<div style='height:21px;line-height:14px'>Entry{line}g</div>"))
        .collect();
    let (bytes, pages) = write(&body, 400.0 * 21.0);
    let document = PDFIUM.load_pdf_from_byte_slice(&bytes, None).unwrap();
    assert_eq!(document.pages().len() as usize, pages);
    assert_eq!(pages, 9);
    let words: Vec<String> = document
        .pages()
        .iter()
        .flat_map(|page| {
            let text = page.text().unwrap().all();
            text.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    let expected: Vec<String> = (0..400).map(|line| format!("Entry{line}g")).collect();
    assert_eq!(words, expected);
}

fn laid_out(html: &str, width: u32) -> HtmlDocument {
    let mut document = HtmlDocument::from_html(
        html,
        DocumentConfig {
            viewport: Some(Viewport::new(width, 1000, 1.0, ColorScheme::Light)),
            ..Default::default()
        },
    );
    document.resolve(0.0);
    document
}

#[test]
#[ignore = "needs PDFium"]
fn a_wide_message_is_made_smaller_below_its_head() {
    let mut head = laid_out("<body style='margin:0;font-size:20px'>Head</body>", 720);
    // Its own styles don't reach the head.
    let message = "<style>body{margin:0;font-size:20px;color:red}</style>\
        <div style='height:1900px'>Top</div><div>Last</div>";
    let mut message = laid_out(message, 1440);
    let mut parts = [
        Part {
            document: &mut head,
            width: 720.0,
            height: 100.0,
        },
        Part {
            document: &mut message,
            width: 1440.0,
            height: 2000.0,
        },
    ];
    let (bytes, pages) = flectar_print::write(&mut parts, A4, true, || false).unwrap();
    // 100 pixels, and 2000 at half the size, on pages 1049 pixels high.
    assert_eq!(pages, 2);
    let document = PDFIUM.load_pdf_from_byte_slice(&bytes, None).unwrap();
    let sizes: Vec<Vec<(String, f32)>> = document
        .pages()
        .iter()
        .map(|page| {
            let text = page.text().unwrap();
            let words = text.all();
            words
                .split_whitespace()
                .map(|word| {
                    let first = words.find(word).unwrap();
                    let char = text.chars().get(words[..first].chars().count()).unwrap();
                    (word.to_owned(), char.scaled_font_size().value.round())
                })
                .collect()
        })
        .collect();
    let of = |word: &str, size: f32| (word.to_owned(), size);
    assert_eq!(
        sizes,
        [
            vec![of("Head", 15.0), of("Top", 7.0)],
            vec![of("Last", 7.0)]
        ]
    );

    assert_eq!(
        flectar_print::write(&mut parts, A4, true, || true),
        Err(flectar_print::Unwritten::Cancelled)
    );
}

#[test]
fn empty_room_at_the_end_gets_no_page() {
    let line = "<div style='height:1000px'>Entry</div>";
    let room = |style: &str| format!("{line}<div style='height:3000px;{style}'></div>");
    assert_eq!(write(line, 1000.0).1, 1);
    assert_eq!(write(&room(""), 4000.0).1, 1);
    assert_eq!(write(&room("background:white"), 4000.0).1, 1);
    // What shows keeps the empty pages before it.
    assert_eq!(write(&room("border-bottom:1px solid red"), 4001.0).1, 4);
    assert_eq!(write("", 3000.0).1, 1);
}

#[test]
#[ignore = "needs PDFium"]
fn a_box_leaves_no_line_on_the_page_beside_it() {
    // A page is 1049 pixels high here, and both boxes are cut off whole.
    let above = "<div style='height:1000px'></div><div>Text</div>";
    let red = "<a style='padding:12px;border-radius:6px;background:red'>Red</a>";
    let picture = "<table style='border-spacing:0'><tr>\
        <td style='padding:0;height:200px;width:300px;background:red'></td></tr></table>";
    let gap = "<div style='height:840px'></div>";
    for (name, body) in [
        (
            "button",
            format!("{above}<div style='margin-top:20px'>{red}</div>"),
        ),
        ("cell", format!("{above}{picture}")),
        ("before", format!("{gap}{picture}<div>Text</div>")),
    ] {
        let (bytes, pages) = write(&body, 1250.0);
        assert_eq!(pages, 2, "{name}");
        let document = PDFIUM.load_pdf_from_byte_slice(&bytes, None).unwrap();
        let red = |page: PdfPage<'_>, width: i32| {
            let settings = PdfRenderConfig::new().set_target_width(width);
            let picture = page.render_with_config(&settings).unwrap();
            let pixels = picture.as_rgba_bytes();
            let pixels = pixels.as_chunks::<4>().0.iter();
            pixels.filter(|p| p[0] > p[1].saturating_add(8)).count()
        };
        let (here, beside) = if name == "before" { (0, 1) } else { (1, 0) };
        // Every size puts the edges of the page elsewhere between two pixels.
        for width in [500, 595, 733, 912, 1240] {
            let page = |index| document.pages().get(index).unwrap();
            assert!(red(page(here), width) > 100, "{name} at {width}");
            assert_eq!(red(page(beside), width), 0, "{name} at {width}");
        }
    }
}

#[test]
fn a_message_of_too_many_pages_is_refused() {
    let mut document = laid_out("<body>Hello</body>", 720);
    let mut part = [Part {
        document: &mut document,
        width: 720.0,
        height: 1_060_000.0,
    }];
    // It isn't cut off, as nobody would see that some of it is missing.
    assert_eq!(
        flectar_print::write(&mut part, A4, true, || false),
        Err(flectar_print::Unwritten::Failed("too many pages".into()))
    );
}

#[test]
fn what_is_larger_than_any_paper_is_left_out() {
    let huge = "transform:scale(2e36);width:300px;height:300px";
    for body in [
        format!("<div style='{huge};background:red'></div>"),
        format!("<div style='{huge};border:9px solid red'></div>"),
        format!("<div style='{huge};background:linear-gradient(red,blue)'></div>"),
        format!("<div style='{huge};overflow:hidden'>Text</div>"),
        format!("<div style='{huge}'>Text</div>"),
        "<div style='font-size:1e30px'>Text</div>".to_owned(),
        "<div style='transform:scaleX(0);background:linear-gradient(red,blue)'>Text</div>"
            .to_owned(),
    ] {
        assert_eq!(write(&format!("{body}<p>After</p>"), 1000.0).1, 1, "{body}");
    }
}

#[test]
#[ignore = "needs PDFium"]
fn the_words_of_a_missing_picture_stand_in_its_place() {
    let picture = |words: &str, style: &str| {
        format!("<img src='https://pictures.example/{words}' alt='{words}' style='{style}'>")
    };
    let html = [
        picture("Winter sale", "display:block;width:600px;height:200px"),
        picture("Brass lamp", ""),
        picture("Counted", "width:1px;height:1px"),
        format!(
            "<div style='max-height:0;overflow:hidden'>{}</div>",
            picture("Preview", "display:block;width:90px;height:90px")
        ),
    ];
    let mut document = laid_out(&format!("<body>{}</body>", html.concat()), 720);
    let missing: Vec<String> = document.pending_image_urls().map(str::to_owned).collect();
    assert_eq!(missing.len(), 4);
    for url in missing {
        document.fail_image(&url);
    }
    document.resolve(0.0);
    let part = Part {
        document: &mut document,
        width: 720.0,
        height: 1000.0,
    };
    let (bytes, _) = flectar_print::write(&mut [part], A4, true, || false).unwrap();
    let document = PDFIUM.load_pdf_from_byte_slice(&bytes, None).unwrap();
    let text = document.pages().get(0).unwrap().text().unwrap().all();
    assert_eq!(plain(&text), "Winter sale Brass lamp");
}

/// The text of the first page.
fn read(body: &str) -> String {
    let (bytes, _) = write(body, 1000.0);
    let document = PDFIUM.load_pdf_from_byte_slice(&bytes, None).unwrap();
    plain(&document.pages().get(0).unwrap().text().unwrap().all())
}

#[test]
#[ignore = "needs PDFium"]
fn a_box_without_height_leaves_no_text() {
    // At the very top it would be left out as part of the page before, and without
    // a box in it Blitz draws nothing.
    let hidden = "<p>Before</p><div style='max-height:0;overflow:hidden'><div>Preview</div></div>\
        <p>Shown</p>";
    assert_eq!(read(hidden), "Before Shown");
}

#[test]
#[ignore = "needs PDFium"]
fn text_too_small_to_see_is_left_out() {
    // A line of its own height isn't left out with its paragraph.
    let tiny = "<p style='opacity:0.5;font-size:1e-37px;letter-spacing:90px;line-height:20px'>Tiny</p>\
        <p>Shown</p>";
    assert_eq!(read(tiny), "Shown");
}

#[test]
#[ignore = "needs PDFium"]
fn text_that_a_filter_hides_is_left_out() {
    let hidden = "<p style='filter:opacity(0)'>Hidden</p>\
        <p style='filter:opacity(0.5) grayscale(1)'>Shown</p>";
    assert_eq!(read(hidden), "Shown");
}

#[test]
#[ignore = "needs PDFium and fonts"]
fn a_font_without_an_italic_leans_forward() {
    let (bytes, _) = write(
        "<p style='font-family:\"Noto Sans CJK SC\"'>你<i>好</i></p>",
        1000.0,
    );
    let document = PDFIUM.load_pdf_from_byte_slice(&bytes, None).unwrap();
    let page = document.pages().get(0).unwrap();
    let text = page.text().unwrap();
    // How far the top of each letter is to the right of its foot, for its height.
    let leans: Vec<(String, f32)> = text
        .chars()
        .iter()
        .filter_map(|letter| Some((letter.unicode_string()?, letter.matrix().unwrap())))
        .filter(|(letter, _)| !letter.trim().is_empty())
        .map(|(letter, matrix)| (letter, matrix.c() / matrix.d()))
        .collect();
    let [(_, upright), (_, italic)] = &leans[..] else {
        panic!("read {leans:?}");
    };
    assert_eq!(*upright, 0.0);
    assert!(*italic > 0.1, "the italic letter leans by {italic}");
}
