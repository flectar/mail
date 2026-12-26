//! Lines that share a `div` look, read, copy and behave as lines that have a
//! `div` each.

use super::super::*;
use crate::plain_text_view::{Look, compared_document, document, document_apart, shown_html};
use parley::BaseDirection;

const USUAL: &str = "Hello Ana,\n\nTuesday suits me, see https://example.com/a?b=1 or \
    www.example.org and write to pat@example.com.\nThe second line follows at once, and is long \
    enough that it takes more than one line of the window in which it is read here.\n\n\n  set in\n\
    a\tb\tc\n1\t22\t333\n   \n- one\n- two (2)\n12:30 - 14:00\n\nBye\n\n\
    On Monday, Pat wrote:\n> Hi\n>\n> > Earlier\n> > Still earlier\n> Back\n> again\n\nMine\n\n-- \n\
    Pat\nExample Ltd\n\n> not a quote";
const SCRIPTS: &str = "Привет, Анна\n12:30 - 14:00\nдо встречи (2)\nand English\n- one\n\
    漢字とかな\n(2) 漢字\n- 漢字\nかな\n한국어\n-\nΚαλημέρα\n\nשלום Ana, 12 - 3?\n12 - 3\nHello שלום\n\
    - (4)\nمرحباً\n١٠ - ٢٠\n\u{202e}12\n- 3\n\u{2067}12\n- 3 😀\n😀\n\u{301}e\nend";

fn renderer(html: &str) -> GpuEmailRenderer {
    let mut renderer = GpuEmailRenderer::default();
    renderer.set_email(prepare_email_html(html).unwrap());
    renderer
}

/// Texts of every kind, and how each looks.
fn cases() -> Vec<(String, Look)> {
    let log: String = (0..100)
        .map(|i| format!("2026-12-26 21:00:{i:02} worker-{} INFO time={i}ms\n", i % 7))
        .collect();
    let wide = "word ".repeat(300);
    let texts = [
        USUAL.to_owned(),
        SCRIPTS.to_owned(),
        log,
        format!("a\n{wide}\nb\n{}\nc", "x".repeat(900)),
        "\n\nA\n\nB\n\n".to_owned(),
        "one".to_owned(),
        "carriage\rreturn\nnext\r\nlast".to_owned(),
    ];
    let mut cases = Vec::new();
    for text in texts {
        for direction in [BaseDirection::Auto, BaseDirection::Ltr, BaseDirection::Rtl] {
            for fixed_width in [false, true] {
                let look = Look {
                    fixed_width,
                    direction,
                };
                cases.push((text.clone(), look));
            }
        }
    }
    cases
}

/// Both forms of each text, the joined one first.
fn both() -> impl Iterator<Item = (String, GpuEmailRenderer, GpuEmailRenderer)> {
    cases().into_iter().map(|(text, look)| {
        let name = format!("{look:?} {:?}", text.chars().take(20).collect::<String>());
        let joined = renderer(&document(&text, look));
        (name, joined, renderer(&document_apart(&text, look)))
    })
}

fn pixels(renderer: &mut GpuEmailRenderer, width: u32, scale: f32) -> Vec<(String, Vec<u8>)> {
    renderer.set_visible_region(0.0, 6000.0);
    renderer.render_cpu_if_needed(width, 6000, scale).unwrap();
    let tiles = renderer.tiles.values().map(|tile| {
        let image = tile.image.to_rgba8().unwrap();
        let place = format!("{} {}x{}", tile.y, image.width(), image.height());
        (place, image.as_bytes().to_vec())
    });
    tiles.collect()
}

#[test]
fn joined_lines_look_the_same() {
    let mut joined_some = 0;
    for (name, mut joined, mut apart) in both() {
        let count = |renderer: &GpuEmailRenderer| renderer.unit_order.len();
        joined_some += usize::from(count(&joined) < count(&apart));
        for (width, scale) in [(520, 1.0), (520, 2.0), (300, 1.25)] {
            let (a, b) = (
                pixels(&mut joined, width, scale),
                pixels(&mut apart, width, scale),
            );
            assert!(!a.is_empty());
            assert_eq!(a.len(), b.len(), "{name} at {scale}");
            for ((place, a), (other, b)) in a.iter().zip(&b) {
                assert_eq!(place, other, "{name} at {scale}");
                assert!(a == b, "{name} at {scale}: the tile {place} differs");
            }
        }
    }
    assert!(joined_some > 10, "{joined_some}");
}

#[test]
fn joined_lines_read_and_copy_the_same() {
    for (name, mut joined, mut apart) in both() {
        assert_eq!(joined.plain_text(), apart.plain_text(), "{name}");
        // The place of a link counts from its block, which is the line now.
        let rows = |renderer: &GpuEmailRenderer| {
            let items = renderer.reader_items().into_iter();
            items
                .map(|item| {
                    let y = if item.url.is_empty() { item.y } else { 0.0 };
                    (item.name, item.kind, item.url, item.rtl, y.round() as i32)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&joined), rows(&apart), "{name}");
        assert!(joined.select_all() && apart.select_all());
        assert_eq!(joined.selected_text(), apart.selected_text(), "{name}");
        assert_eq!(joined.selected_html(), apart.selected_html(), "{name}");
        let rects = |renderer: &GpuEmailRenderer| {
            let rects = renderer.selection_rects().into_iter();
            rects
                .map(|r| [r.x, r.y, r.width, r.height].map(|side| (side * 8.0).round() as i32))
                .collect::<Vec<_>>()
        };
        assert_eq!(rects(&joined), rects(&apart), "{name}");
        for words in ["a", "12", "e", "one", "worker-3", "word word", "漢字", "-"] {
            let (one, two) = (joined.find(words, 0), apart.find(words, 0));
            assert_eq!(one, two, "{name}: {words}");
            assert_eq!(joined.selected_text(), apart.selected_text(), "{name}");
        }
        joined.end_find();
        apart.end_find();
    }
}

/// Clicks all over the page: one, two and three at a time.
#[test]
fn clicks_on_joined_lines_select_the_same() {
    let text = format!("{USUAL}\n");
    let look = Look::default();
    for (x, y) in
        (0..60).flat_map(|row| [40.0, 90.0, 250.0, 480.0].map(|x| (x, 36.0 + 13.0 * row as f32)))
    {
        let selected = |html: &str| {
            let mut renderer = renderer(html);
            let mut after = Vec::new();
            for _ in 0..3 {
                renderer.pointer_input(x, y, "down", InputModifiers::default());
                renderer.pointer_input(x, y, "up", InputModifiers::default());
                after.push((renderer.selected_text(), renderer.selected_html()));
            }
            after
        };
        assert_eq!(
            selected(&document(&text, look)),
            selected(&document_apart(&text, look)),
            "at {x}, {y}"
        );
    }
}

/// Where the keys take the cursor, as places on the page. An empty line had
/// two that looked the same in a `div` of its own.
#[test]
fn keys_move_the_same_through_joined_lines() {
    let text = "Hello Ana, how are you?\nsecond line\nthe third one is long enough that it \
                takes more than one line of the window in which it is read\nfourth";
    let steps = [
        NamedKey::ArrowDown,
        NamedKey::ArrowRight,
        NamedKey::End,
        NamedKey::ArrowDown,
        NamedKey::Home,
        NamedKey::PageDown,
        NamedKey::ArrowUp,
        NamedKey::ArrowLeft,
        NamedKey::PageUp,
    ];
    for word in [false, true] {
        for key in steps {
            let walk = |html: &str| {
                let mut renderer = renderer(html);
                renderer.pointer_input(60.0, 70.0, "down", InputModifiers::default());
                renderer.pointer_input(60.0, 70.0, "up", InputModifiers::default());
                let mods = InputModifiers::new(word, false, false, false);
                let mut places = Vec::new();
                for step in 0..40 {
                    let key = if step % 7 == 6 {
                        NamedKey::ArrowRight
                    } else {
                        key
                    };
                    renderer.move_selection(Key::Named(key), mods);
                    let caret = renderer.focus_caret();
                    places.push((caret.x.round() as i32, caret.y.round() as i32));
                }
                places
            };
            assert_eq!(
                walk(&document(text, Look::default())),
                walk(&document_apart(text, Look::default())),
                "{key:?} {word}"
            );
        }
    }
}

/// The end that a message repeats folds wherever it begins, and what is folded
/// is the same.
#[test]
fn a_repeated_end_folds_from_the_line_it_begins_in() {
    let earlier = "Would Tuesday suit you? It is at 12:30.\n\nWe meet at the station.";
    let quoted: String = earlier.lines().map(|line| format!("> {line}\n")).collect();
    for (reply, folds) in [
        (format!("Yes!\n\nOn Monday, Pat wrote:\n{quoted}"), true),
        (format!("Yes: fine\nto me\n{earlier}"), true),
        (
            format!("Yes!\nSee you\n\n-----Original Message-----\nFrom: Pat\n\n{earlier}"),
            true,
        ),
        // Nothing but what programs write above a quote.
        (format!("From: Pat\nSubject: Plan\n{earlier}"), false),
        (format!("{earlier}\n{earlier}"), true),
    ] {
        let mut message = crate::mail::fixture_messages().remove(0);
        message.html_part = false;
        message.text = Some(reply.clone());
        let mut words = flectar_mail_core::repeated_text::ComparedText::default();
        for line in earlier.lines() {
            words.end_line();
            words.push_text(line);
        }
        let end = words.as_str();
        let joined = shown_html(&message, Some(end)).unwrap();
        let button = |html: &str| {
            let mut renderer = GpuEmailRenderer::default();
            let repeated = Repeated {
                end: Some(end.into()),
                open: false,
            };
            let email = renderer.prepare_scanned_html(&ScannedHtml::new(html), false, &repeated);
            renderer.set_email(email.unwrap());
            let rows: Vec<_> = renderer
                .reader_items()
                .into_iter()
                .map(|item| (item.name, item.kind))
                .collect();
            let button = renderer
                .quote_button()
                .map(|button| button.y.round() as i32);
            (button, rows, renderer.plain_text())
        };
        let together = button(&joined);
        assert_eq!(together.0.is_some(), folds, "{reply:?}");
        assert_eq!(together, button(&compared_document(&reply)), "{reply:?}");
    }
}

/// A sender's own mark says nothing.
#[test]
fn the_mark_of_joined_lines_is_only_ours() {
    let html = flectar_mail_core::mime::sanitize_html("<div data-lines>one\ntwo</div>");
    assert!(!html.contains("data-lines"), "{html}");
}
