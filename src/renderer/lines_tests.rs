//! Lines that share a `div` look, read, copy and behave as lines that have a
//! `div` each.

use super::*;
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
    // Paragraphs that go on in the direction they started in, and a quote from right to left with
    // lines without a letter in it.
    let filled = |start: &str| format!("{start}{}", ".".repeat(72 - start.chars().count()));
    let (hebrew, english) = (filled("שלום"), filled("Hello"));
    let directions = format!(
        "{hebrew}\nOutlook 2026\n2026.\nAda\n\n{english}\nשלום\n12:30\n> שלום\n> 12:30 (2)\n> - 3\n> Ada\n\
         > {hebrew}\n> 12:30\n12:30"
    );
    let texts = [
        USUAL.to_owned(),
        SCRIPTS.to_owned(),
        log,
        format!("a\n{wide}\nb\n{}\nc", "x".repeat(900)),
        "\n\nA\n\nB\n\n".to_owned(),
        "one".to_owned(),
        "carriage\rreturn\nnext\r\nlast".to_owned(),
        directions,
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

/// `html` as the reader has it, in which a line is 25.6 pixels high.
fn usual(html: String) -> String {
    html
}

/// `html` with lines of 28 pixels, which are whole pixels of the screen at 1.25 as well, and as
/// even gaps around the quotes.
fn even(html: String) -> String {
    let even = html
        .replace("line-height:1.6;", "line-height:1.75;")
        .replace("margin:.4em 0;", "margin:.5em 0;");
    assert_eq!(even.len(), html.len() + 1);
    even
}

/// Both forms of each text that has lines to join, the joined one first.
fn both(
    styled: fn(String) -> String,
) -> impl Iterator<Item = (String, GpuEmailRenderer, GpuEmailRenderer)> {
    let cases = cases().into_iter().filter_map(move |(text, look)| {
        let name = format!("{look:?} {:?}", text.chars().take(20).collect::<String>());
        let (joined, apart) = (document(&text, look), document_apart(&text, look));
        (joined != apart).then(|| (name, renderer(&styled(joined)), renderer(&styled(apart))))
    });
    let cases: Vec<_> = cases.collect();
    assert!(cases.len() > 10, "{}", cases.len());
    cases.into_iter()
}

/// Whether each block starts and ends at a whole pixel. Else a line can be a pixel higher or
/// lower: each block is put on a whole pixel, and the lines in one add up from there.
fn is_on_whole_pixels(renderer: &GpuEmailRenderer) -> bool {
    let document = &renderer.email.as_ref().unwrap().document;
    renderer.unit_order.iter().all(|&id| {
        let above = |id: &NodeId| document.get_node(*id).unwrap().parent;
        std::iter::successors(Some(id), above)
            .filter_map(|id| document.get_node(id))
            .filter(|node| node.is_element())
            .all(|node| {
                let layout = node.unrounded_layout();
                [layout.location.y, layout.size.height]
                    .into_iter()
                    .all(|at| (at - at.round()).abs() < 0.001)
            })
    })
}

/// The whole message as rows of pixels.
fn rows(renderer: &mut GpuEmailRenderer, width: u32, scale: f32) -> Vec<Vec<u8>> {
    renderer.set_visible_region(0.0, 6000.0);
    renderer.render_cpu_if_needed(width, 6000, scale).unwrap();
    let mut rows = Vec::new();
    for tile in renderer.tiles.values() {
        let image = tile.image.to_rgba8().unwrap();
        let bytes = 4 * image.width() as usize;
        rows.extend(image.as_bytes().chunks_exact(bytes).map(<[u8]>::to_vec));
    }
    assert!(!rows.is_empty());
    rows
}

/// Asserts that both pictures have the same rows in the same order, and that they differ only in
/// how many empty ones are between the lines, which leaves each line within `shift` of its place.
fn assert_same_lines(name: &str, a: &[Vec<u8>], b: &[Vec<u8>], shift: usize) {
    // Text is darker than the page and the bars beside a quote.
    let has_text = |row: &[u8]| {
        row.as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] > 127 && p[..3].iter().map(|&c| u32::from(c)).sum::<u32>() < 440)
    };
    // A line at another height is rounded another way, by one step of a color.
    let alike = |a: &[u8], b: &[u8]| {
        a.len() == b.len() && a.iter().zip(b).all(|(&a, &b)| a.abs_diff(b) <= 1)
    };
    let is_one_more = |rows: &[Vec<u8>], at: usize| {
        at > 0 && at < rows.len() && rows[at] == rows[at - 1] && !has_text(&rows[at])
    };
    let (mut at, mut other) = (0, 0);
    while at < a.len() || other < b.len() {
        if at < a.len() && other < b.len() && alike(&a[at], &b[other]) {
            assert!(
                at.abs_diff(other) <= shift,
                "{name}: row {at} is at {other}"
            );
            (at, other) = (at + 1, other + 1);
        } else if is_one_more(a, at) {
            at += 1;
        } else if is_one_more(b, other) {
            other += 1;
        } else {
            panic!("{name}: row {at} is not row {other}");
        }
    }
    assert!(a.len().abs_diff(b.len()) <= shift, "{name}: the height");
}

#[test]
fn joined_lines_look_the_same() {
    let mut alike = 0;
    for (name, mut joined, mut apart) in both(even) {
        for (width, scale) in [(520, 1.0), (520, 2.0), (300, 1.25)] {
            let (a, b) = (
                rows(&mut joined, width, scale),
                rows(&mut apart, width, scale),
            );
            let name = format!("{name} at {scale}");
            // A font that stands in for another can make a line higher, by half a pixel at 2.
            if is_on_whole_pixels(&apart) {
                assert!(a == b, "{name}");
                alike += 1;
            } else {
                assert!(scale > 1.0, "{name}: not on whole pixels");
                assert_same_lines(&name, &a, &b, 2);
            }
        }
    }
    assert!(alike > 30, "{alike}");
}

#[test]
fn joined_lines_are_at_most_a_pixel_from_their_place() {
    for (name, mut joined, mut apart) in both(usual) {
        for scale in [1, 2] {
            let (a, b) = (
                rows(&mut joined, 520, scale as f32),
                rows(&mut apart, 520, scale as f32),
            );
            assert_same_lines(&format!("{name} at {scale}"), &a, &b, scale);
        }
    }
}

#[test]
fn joined_lines_read_and_copy_the_same() {
    read_and_copy_the_same(even, 0.01);
    read_and_copy_the_same(usual, 1.01);
}

/// `shift` is how far a line may be from its place.
fn read_and_copy_the_same(styled: fn(String) -> String, shift: f32) {
    for (name, mut joined, mut apart) in both(styled) {
        let fixed_width = name.contains("fixed_width: true");
        assert_eq!(joined.plain_text(), apart.plain_text(), "{name}");
        let near = |a: &[f32], b: &[f32]| {
            assert_eq!(a.len(), b.len(), "{name}");
            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                assert!((a - b).abs() <= shift, "{name}: {index} at {a} and {b}");
            }
        };
        // The place of a link counts from its block, which is the line now.
        let rows = |renderer: &GpuEmailRenderer| {
            let items = renderer.reader_items().into_iter();
            let rows = items.map(|item| {
                let y = if item.url.is_empty() { item.y } else { 0.0 };
                ((item.name, item.kind, item.url, item.rtl), y)
            });
            rows.unzip::<_, _, Vec<_>, Vec<_>>()
        };
        let ((a, a_y), (b, b_y)) = (rows(&joined), rows(&apart));
        assert_eq!(a, b, "{name}");
        near(&a_y, &b_y);
        assert!(joined.select_all() && apart.select_all());
        assert_eq!(joined.selected_text(), apart.selected_text(), "{name}");
        assert_eq!(joined.selected_html(), apart.selected_html(), "{name}");
        // Each block has the ends of its lines after the lines, so the order is another one.
        let rects = |renderer: &GpuEmailRenderer| {
            let mut rects = renderer.selection_rects();
            rects.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
            let rects = rects.into_iter().map(|r| {
                let sides = [r.x, r.width].map(|side| (side * 8.0).round() as i32);
                (sides, [r.y, r.y + r.height])
            });
            rects.unzip::<_, _, Vec<_>, Vec<_>>()
        };
        let ((a, a_y), (b, b_y)) = (rects(&joined), rects(&apart));
        assert_eq!(a.len(), b.len(), "{name}");
        for (index, ([x, width], [other_x, other])) in a.into_iter().zip(b).enumerate() {
            // The end of a line is marked as wide as a space in the font of its last character,
            // which is the line end in joined lines. In others it can be an emoji.
            let is_end_after_emoji = fixed_width && width.max(other) <= 80;
            assert!(
                x == other_x && (width == other || is_end_after_emoji),
                "{name}: mark {index} at {x} is {width} wide, not {other} at {other_x}"
            );
        }
        near(a_y.as_flattened(), b_y.as_flattened());
        for words in ["a", "12", "e", "one", "worker-3", "word word", "漢字", "-"] {
            let (one, two) = (joined.find(words, 0), apart.find(words, 0));
            assert_eq!((one.0, one.1), (two.0, two.1), "{name}: {words}");
            near(one.2.as_slice(), two.2.as_slice());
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
