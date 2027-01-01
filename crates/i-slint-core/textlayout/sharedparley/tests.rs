// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore bidi

use super::shaping::{TextParagraph, paragraph_ranges};
use super::*;
use crate::items::{TextCursorAffinity, TextCursorDirection};
use alloc::{format, string::String, vec};

fn paragraphs(text: &str) -> Vec<&str> {
    paragraph_ranges(text).map(|r| &text[r]).collect()
}

fn layout_text_with_options(text: &str, options: LayoutOptions) -> Layout {
    layout_text_with_builder(text, super::shaping::plain_builder_for_tests(), options)
}

// Don't load system fonts: that goes through fontconfig FFI, which Miri
// can't execute. Use the bundled Inter font instead.
pub(super) fn test_font_context() -> FontContext {
    let mut font_ctx = parley::FontContext {
        collection: fontique::Collection::new(fontique::CollectionOptions {
            system_fonts: false,
            ..Default::default()
        }),
        source_cache: Default::default(),
    };
    let data = include_bytes!("../../../common/sharedfontique/Inter-VariableFont.ttf");
    let families = font_ctx.collection.register_fonts(fontique::Blob::new(Arc::new(data)), None);
    font_ctx.collection.set_generic_families(
        fontique::GenericFamily::SansSerif,
        families.iter().map(|(id, _)| *id),
    );
    FontContext::new(font_ctx)
}

fn layout_text_with_builder(
    text: &str,
    builder: super::shaping::LayoutWithoutLineBreaksBuilder,
    options: LayoutOptions,
) -> Layout {
    layout_text_in_context(&mut test_font_context(), text, &builder, options)
}

fn layout_text_in_context(
    font_ctx: &mut FontContext,
    text: &str,
    builder: &super::shaping::LayoutWithoutLineBreaksBuilder,
    options: LayoutOptions,
) -> Layout {
    let paragraphs = create_text_paragraphs(
        builder,
        font_ctx,
        PlainOrStyledText::Plain(text.into()),
        Color::default(),
    );
    layout(builder, font_ctx, paragraphs, ScaleFactor::new(1.0), options, None)
}

fn layout_text(text: &str) -> Layout {
    layout_text_with_options(text, LayoutOptions::default())
}

fn visual_line_count(text: &str) -> usize {
    layout_text(text).paragraphs.iter().map(|p| p.layout.lines().len()).sum()
}

#[test]
fn styled_text_across_a_line_break_shapes() {
    // The shaper slices the text with the spans it is given, so a span that starts inside a
    // character panics there (#13548). The style opens at byte 5 of the first paragraph, which
    // in the second one falls inside its third character.
    let text = crate::styled_text::StyledText::from_markdown(
        "\u{44f}\u{44f} **a\n\u{44f}\u{44f}\u{44f}**",
    )
    .unwrap();
    let paragraphs = create_text_paragraphs(
        &super::shaping::plain_builder_for_tests(),
        &mut test_font_context(),
        PlainOrStyledText::Styled(text),
        Color::default(),
    );
    assert_eq!(paragraphs.len(), 2);
}

#[test]
fn bidi_selection_spans_are_ascending_in_x() {
    // The segment walk in `draw_glyph_run_with_selection` steps through a line's spans left to
    // right, so they have to arrive ascending in x. A bidi line is where that could plausibly
    // break: a logically contiguous selection reaching into an RTL run maps to several
    // disjoint visual rects, and the second one can be the *leftmost* on screen.
    let text = "abc\u{5d0}\u{5d1}\u{5d2}def";
    let layout = layout_text(text);
    let mut saw_line_with_several_spans = false;
    for start in [0, 2, 3, 4] {
        for end in [4, 6, 8, text.len()] {
            if start >= end {
                continue;
            }
            let spans = layout.selection_geometry(
                start..end,
                &(PhysicalLength::new(f32::NEG_INFINITY)..PhysicalLength::new(f32::INFINITY)),
                f32::round,
            );
            saw_line_with_several_spans |= spans.0.len() > 1;
            for [left, right] in spans.0.array_windows() {
                if (left.paragraph, left.line) != (right.paragraph, right.line) {
                    continue;
                }
                assert!(
                    left.x().start <= right.x().start,
                    "spans of {start}..{end} are out of order: {:?} before {:?}",
                    left.x(),
                    right.x()
                );
            }
        }
    }
    // Otherwise the ranges above stopped producing a split line and this proves nothing.
    assert!(saw_line_with_several_spans, "expected a bidi selection to split into spans");
}

#[test]
fn test_text_line_height_matches_shaped_single_line() {
    for (pixel_size, line_height_factor) in [(12.0, None), (25.5, None), (12.0, Some(1.5))] {
        let font_request =
            FontRequest { pixel_size: Some(LogicalLength::new(pixel_size)), ..Default::default() };
        let builder = super::shaping::LayoutWithoutLineBreaksBuilder::new(
            Some(font_request.clone()),
            line_height_factor,
            TextWrap::NoWrap,
            None,
            ScaleFactor::new(1.0),
        );
        let shaped = layout_text_with_builder("Hello world", builder, LayoutOptions::default());
        let fast =
            text_line_height(&mut test_font_context(), &font_request, line_height_factor).unwrap();
        assert!(
            (shaped.height.get() - fast.get()).abs() < 0.01,
            "shaped {} != estimated {} (size {pixel_size}, factor {line_height_factor:?})",
            shaped.height.get(),
            fast.get(),
        );
    }
}

#[test]
fn test_crlf_line_count() {
    assert_eq!(visual_line_count("hello\r\nworld"), visual_line_count("hello\nworld"));
    assert_eq!(visual_line_count("hello\r\nworld"), 2);
}

#[test]
fn test_cursor_between_cr_and_lf() {
    // The cursor can land between the '\r' and the '\n' (e.g. moving left from the start of
    // the next line); it draws at the end of the preceding paragraph, like on the '\r'.
    let layout = layout_text("hello\r\nworld");
    let cursor_width = PhysicalLength::new(1.0);
    let downstream = crate::items::TextCursorAffinity::NextCharacter;
    assert_eq!(
        layout.cursor_rect_for_byte_offset(6, downstream, cursor_width),
        layout.cursor_rect_for_byte_offset(5, downstream, cursor_width)
    );
    assert_ne!(
        layout.cursor_rect_for_byte_offset(6, downstream, cursor_width),
        layout.cursor_rect_for_byte_offset(0, downstream, cursor_width)
    );
}

#[test]
fn test_cursor_affinity_at_soft_line_break() {
    use crate::items::TextCursorAffinity;

    // Wraps before "wrapping", whose offset is both the end of line 1 and the start of line 2.
    let text = "When the amount of lines - due to wrapping and number of paragraphs";
    let layout = layout_text_with_builder(
        text,
        super::shaping::wrap_builder_for_tests(),
        LayoutOptions { max_width: Some(LogicalLength::new(200.)), ..Default::default() },
    );
    let break_offset = text.find("wrapping").unwrap();
    let line_of = |y: f32| {
        (y / layout.paragraphs[0].layout.lines().next().unwrap().metrics().line_height) as i32
    };

    // Hit-testing past the end of line 1 reports the break offset, upstream.
    let (offset, affinity) = layout.byte_offset_from_point(PhysicalPoint::new(1000., 1.));
    assert_eq!(offset, break_offset);
    assert_eq!(affinity, TextCursorAffinity::PreviousCharacter);

    // The two affinities of that offset resolve to its two visual positions.
    let cursor_width = PhysicalLength::new(1.0);
    let upstream = layout.cursor_rect_for_byte_offset(
        break_offset,
        TextCursorAffinity::PreviousCharacter,
        cursor_width,
    );
    let downstream = layout.cursor_rect_for_byte_offset(
        break_offset,
        TextCursorAffinity::NextCharacter,
        cursor_width,
    );
    assert_eq!(line_of(upstream.origin.y), 0);
    assert_eq!(line_of(downstream.origin.y), 1);
    assert!(upstream.origin.x > downstream.origin.x);
}

/// A place in the text, and the side of it the cursor shows on.
type TextCursor = (usize, TextCursorAffinity);

/// Where a key goes on in the order of the text, which is for the caller to find out.
const IN_ORDER: TextCursor = (usize::MAX, TextCursorAffinity::NextCharacter);

fn after_key(
    layout: &Layout,
    text: &str,
    cursor: TextCursor,
    direction: &TextCursorDirection,
) -> TextCursor {
    layout.cursor_after_key(text, cursor, 0..0, direction, false, IN_ORDER)
}

/// Where the cursor comes by while a key is held down, until it stays where it is.
fn way(
    layout: &Layout,
    text: &str,
    mut cursor: TextCursor,
    direction: TextCursorDirection,
) -> Vec<TextCursor> {
    let mut way = vec![];
    while way.len() <= text.len() {
        let next = after_key(layout, text, cursor, &direction);
        if next == cursor || next == IN_ORDER {
            break;
        }
        way.push(next);
        cursor = next;
    }
    way
}

fn places(way: Vec<TextCursor>) -> Vec<usize> {
    way.into_iter().map(|(place, _)| place).collect()
}

fn layout_wrapped_text(text: &str, max_width: PhysicalLength) -> Layout {
    layout_text_with_builder(
        text,
        super::shaping::wrap_builder_for_tests(),
        LayoutOptions {
            max_width: Some(LogicalLength::new(max_width.get())),
            ..Default::default()
        },
    )
}

/// Where the cursor is drawn, by its left edge and its top.
fn drawn_at(layout: &Layout, (place, affinity): TextCursor) -> PhysicalPoint {
    layout.cursor_rect_for_byte_offset(place, affinity, PhysicalLength::new(1.)).origin
}

const START: TextCursor = (0, TextCursorAffinity::NextCharacter);

#[test]
fn an_arrow_key_moves_the_cursor_to_its_own_side() {
    let end = |text: &str| (text.len(), TextCursorAffinity::PreviousCharacter);
    let way = |layout: &Layout, text: &str, cursor, direction| {
        places(way(layout, text, cursor, direction))
    };

    // The two letters in the middle go from right to left
    let text = "ab \u{5d0}\u{5d1} c";
    let layout = layout_text(text);
    assert_eq!(way(&layout, text, START, TextCursorDirection::Right), [1, 2, 3, 5, 7, 8, 9]);
    assert_eq!(way(&layout, text, end(text), TextCursorDirection::Left), [8, 7, 5, 3, 2, 1, 0]);
    // A selection is left at the end that is on the arrow's side
    let from_selection =
        |direction| layout.cursor_after_key(text, end(text), 3..7, &direction, false, START).0;
    assert_eq!(from_selection(TextCursorDirection::Left), 3);
    assert_eq!(from_selection(TextCursorDirection::Right), 7);

    // The last place is at the end of the line, not beside the last letter
    let text = "Hi \u{5de}\u{5e9}\u{5d4}";
    let layout = layout_text(text);
    assert_eq!(way(&layout, text, START, TextCursorDirection::Right), [1, 2, 3, 7, 5, 9]);
    let last = after_key(&layout, text, START, &TextCursorDirection::EndOfLine);
    assert_eq!(last, (9, TextCursorAffinity::LineEnd));
    assert_eq!(way(&layout, text, last, TextCursorDirection::Left), [5, 7, 3, 2, 1, 0]);
    // A letter that was typed there has the cursor beside it
    assert!(drawn_at(&layout, end(text)).x < drawn_at(&layout, last).x);

    // With Shift each arrow selects one letter more, or one less
    for (text, goes_left) in [(text, false), ("\u{5de}\u{5e9}\u{5d4} Hi", true)] {
        let layout = layout_text(text);
        let select = |place, left| {
            let cursor = (place, TextCursorAffinity::NextCharacter);
            let direction =
                if left { TextCursorDirection::Left } else { TextCursorDirection::Right };
            layout.cursor_after_key(text, cursor, 0..0, &direction, true, IN_ORDER).0
        };
        let places: Vec<_> = text.char_indices().map(|(at, _)| at).chain([text.len()]).collect();
        for &[place, next] in places.array_windows() {
            assert_eq!(select(place, goes_left), next);
            assert_eq!(select(next, !goes_left), place);
        }
    }

    // The second word of the first paragraph is on a line of its own, below
    let text = "\u{5d0}\u{5d1} \u{5d2}\u{5d3}\nab";
    let word = PhysicalLength::new(layout_text("\u{5d0}\u{5d1}").paragraphs[0].layout.width());
    let layout = layout_wrapped_text(text, word * 1.5);
    assert_eq!(layout.paragraphs[0].layout.len(), 2);
    assert_eq!(way(&layout, text, START, TextCursorDirection::Left), [2, 4, 5, 7, 9, 10]);
    let last_letter = (9, TextCursorAffinity::PreviousCharacter);
    assert_eq!(way(&layout, text, last_letter, TextCursorDirection::Right), [7, 5, 4, 2, 0]);

    // By word, down over the end of the line and back up
    assert_eq!(way(&layout, text, START, TextCursorDirection::LeftByWord), [4, 9, 12]);
    assert_eq!(way(&layout, text, last_letter, TextCursorDirection::RightByWord), [5, 0]);

    // An empty line and one of digits go the way of the letters above them, or else below
    let text = "\n\u{5d0}\n\n12\n\u{5d1}";
    let layout = layout_text(text);
    assert_eq!(way(&layout, text, START, TextCursorDirection::Left), [1, 3, 4, 5, 6, 7, 8, 10]);
    assert_eq!(way(&layout, text, end(text), TextCursorDirection::Right), [8, 7, 6, 5, 4, 3, 1, 0]);

    // Text from left to right goes its old way
    for (text, place) in [("ab", 0), ("ab\n\n12\n\u{5d0}", 3), ("12", 1)] {
        let next = (place + 1, TextCursorAffinity::NextCharacter);
        let layout = layout_text(text);
        for direction in [TextCursorDirection::Right, TextCursorDirection::EndOfLine] {
            let cursor = (place, TextCursorAffinity::NextCharacter);
            let after = layout.cursor_after_key(text, cursor, 0..0, &direction, false, next);
            assert_eq!(after, next);
        }
    }
}

/// Every text of up to that many letters, one of which goes from right to left at least.
fn mixed_texts(length: usize) -> Vec<String> {
    let mut texts = vec![String::new()];
    let mut longest = 0..1;
    for _ in 0..length {
        for index in longest.clone() {
            let text = texts[index].clone();
            texts.extend(['a', '1', ' ', '\u{5d0}'].map(|letter| format!("{text}{letter}")));
        }
        longest = longest.end..texts.len();
    }
    texts.retain(|text| text.contains('\u{5d0}'));
    texts
}

#[test]
fn an_arrow_key_comes_by_every_place_of_a_mixed_text() {
    let narrow = PhysicalLength::new(layout_text("aaa").paragraphs[0].layout.width());
    for text in &mixed_texts(5) {
        for layout in [layout_text(text), layout_wrapped_text(text, narrow)] {
            let goes_left = layout.paragraphs[0].goes_left;
            let (forward, back) = if goes_left {
                (TextCursorDirection::Left, TextCursorDirection::Right)
            } else {
                (TextCursorDirection::Right, TextCursorDirection::Left)
            };
            let start = after_key(&layout, text, START, &TextCursorDirection::StartOfLine);
            let mut there = vec![start];
            there.extend(way(&layout, text, start, forward));
            for [from, to] in there.array_windows() {
                let [from, to] = [from, to].map(|cursor| drawn_at(&layout, *cursor));
                let is_beside =
                    from.y == to.y && if goes_left { to.x < from.x } else { from.x < to.x };
                assert!(is_beside || from.y < to.y, "{text:?} comes by {there:?}");
            }
            let end = *there.last().unwrap();
            assert_eq!(after_key(&layout, text, end, &TextCursorDirection::EndOfLine), end);

            let there = places(there);
            let mut back = places(way(&layout, text, end, back));
            back.reverse();
            back.push(end.0);
            assert_eq!(there, back, "{text:?}");
            let mut in_order = there;
            in_order.sort_unstable();
            let all = text.char_indices().map(|(place, _)| place).chain([text.len()]);
            assert_eq!(in_order, all.collect::<Vec<_>>(), "{text:?}");
        }
    }
}

#[test]
fn the_next_letter_goes_where_the_cursor_is() {
    for text in &mixed_texts(4) {
        let layout = layout_text(text);
        for (at, letter) in text.char_indices().filter(|(_, letter)| letter.is_alphabetic()) {
            // The same letter again, behind the first one
            let typed = at + letter.len_utf8()..at + 2 * letter.len_utf8();
            let longer = [&text[..typed.start], &text[at..]].concat();
            let from_start = |layout: &Layout, text: &str, cursor| {
                let start = after_key(layout, text, START, &TextCursorDirection::StartOfLine);
                (drawn_at(layout, cursor).x - drawn_at(layout, start).x).abs()
            };
            let side = layout.side_after_change(typed.start).unwrap();
            let shown = from_start(&layout, text, (typed.start, side));
            let longer_layout = layout_text(&longer);
            let [start, end] = [
                (typed.start, TextCursorAffinity::NextCharacter),
                (typed.end, TextCursorAffinity::PreviousCharacter),
            ]
            .map(|cursor| from_start(&longer_layout, &longer, cursor));
            assert!((start.min(end) - shown).abs() < 1., "{letter:?} at {at} of {text:?}");
        }
    }
    assert_eq!(layout_text("ab").side_after_change(1), None);
}

#[test]
fn a_line_has_its_ends_where_another_direction_begins() {
    // Only the last word goes below. The first line starts with digits, whose letters begin at
    // the other side than the line does
    let text = "12 \u{5d0}\u{5d1} \u{5d2}\u{5d3}";
    let line = PhysicalLength::new(layout_text("12 \u{5d0}\u{5d1}").paragraphs[0].layout.width());
    let layout = layout_wrapped_text(text, line * 1.2);
    let lines: Vec<_> = layout.paragraphs[0].layout.lines().collect();
    assert_eq!(lines.len(), 2);
    let word = text.find('\u{5d2}').unwrap();
    let below = lines[1].metrics().block_min_coord;
    let cursor = (word, TextCursorAffinity::NextCharacter);
    assert!(drawn_at(&layout, cursor).y >= below);
    for (key, place) in [
        (TextCursorDirection::StartOfLine, word),
        (TextCursorDirection::EndOfLine, text.len()),
        (TextCursorDirection::RightEndOfLine, word),
        (TextCursorDirection::LeftEndOfLine, text.len()),
    ] {
        assert_eq!(after_key(&layout, text, cursor, &key).0, place);
    }

    // The start of the first line is on the right of its digits
    let start = after_key(&layout, text, START, &TextCursorDirection::StartOfLine);
    assert_eq!(start, (0, TextCursorAffinity::LineStart));
    assert!(drawn_at(&layout, START).x < drawn_at(&layout, start).x);
    // That is where the cursor is with nothing in front of it. At a line break it goes on below
    assert_eq!(layout.side_after_change(0), Some(start.1));
    assert_eq!(layout.side_after_change(word), Some(TextCursorAffinity::NextCharacter));
    // A press beside a line goes to its ends as well
    let pressed = |x| layout.byte_offset_from_point(PhysicalPoint::new(x, 1.));
    assert_eq!(pressed(1000.), start);
    assert_eq!(pressed(-1000.), (word, TextCursorAffinity::PreviousCharacter));
}

#[test]
fn a_paragraph_is_on_the_side_its_letters_start_from() {
    let sides = |text: &str, horizontal_align, follows_letters, digits_from_left| {
        let layout = layout_text_with_options(
            text,
            LayoutOptions {
                max_width: Some(LogicalLength::new(200.)),
                horizontal_align,
                follows_letters,
                digits_from_left,
                ..Default::default()
            },
        );
        let on_the_right = |p: &TextParagraph| p.layout.get(0).unwrap().metrics().offset > 100.;
        layout.paragraphs.iter().map(on_the_right).collect::<Vec<_>>()
    };
    let text = "\nAda\n\u{5d0}\u{5d1}\u{5d2}\n\n12\n";
    assert_eq!(sides(text, TextHorizontalAlignment::Start, false, false), [false; 6]);
    assert_eq!(sides(text, TextHorizontalAlignment::Right, false, false), [true; 6]);
    for side in [TextHorizontalAlignment::Start, TextHorizontalAlignment::Right] {
        let is_right = side == TextHorizontalAlignment::Right;
        // One without letters goes with the one above, or else with the first below that has some
        assert_eq!(sides(text, side, true, false), [false, false, true, true, true, true]);
        assert_eq!(sides("12\n", side, true, false), [is_right; 2]);
        // Only an empty one does in an email, and never with one below
        assert_eq!(sides(text, side, true, true), [is_right, false, true, true, false, false]);
        assert_eq!(sides("12\n", side, true, true), [false; 2]);
        assert_eq!(sides("", side, true, true), [is_right]);
    }
}

#[test]
fn a_text_goes_the_way_that_the_application_knows() {
    // The prefixes of an answer, one from each side. No other text here has them.
    crate::translations::set_text_direction(|text| {
        let words = text.strip_prefix("Re: ").or_else(|| text.strip_prefix("\u{5d4}: "))?;
        Some(words.starts_with('\u{5d0}'))
    });
    for (text, right_to_left, mark) in [
        ("Re: \u{5d0} (ab)", true, '\u{2067}'),
        ("\u{5d4}: ab (\u{5d0})", false, '\u{2066}'),
        ("\u{5d0} (ab)", true, '\u{2068}'),
        ("ab (\u{5d0})", false, '\u{2068}'),
    ] {
        assert_eq!(layout_text(text).paragraphs[0].layout.is_rtl(), right_to_left, "{text}");
        let isolated = format!("{mark}{text}\u{2069}");
        assert_eq!(crate::translations::isolate(text), isolated);
    }
    // An email's text goes the way of each paragraph's first letter.
    let email = layout_text("Re: \u{5d0} (ab)\n\u{5d4}: ab (\u{5d0})");
    let directions: Vec<bool> = email.paragraphs.iter().map(|p| p.layout.is_rtl()).collect();
    assert_eq!(directions, [false, true]);
}

#[test]
fn the_cursor_of_an_empty_text_is_at_its_side() {
    for (horizontal_align, x) in [
        (TextHorizontalAlignment::Left, 0.),
        (TextHorizontalAlignment::Center, 100.),
        (TextHorizontalAlignment::Right, 200.),
    ] {
        let layout = layout_text_with_options(
            "",
            LayoutOptions {
                max_width: Some(LogicalLength::new(200.)),
                horizontal_align,
                ..Default::default()
            },
        );
        let cursor = layout.cursor_rect_for_byte_offset(
            0,
            crate::items::TextCursorAffinity::NextCharacter,
            PhysicalLength::new(1.),
        );
        assert_eq!(cursor.origin.x, x);
    }
}

#[test]
fn letter_spacing_leaves_joined_letters_alone() {
    let width = |text, letter_spacing| {
        let font_request = FontRequest {
            letter_spacing: Some(LogicalLength::new(letter_spacing)),
            ..Default::default()
        };
        let builder = super::shaping::LayoutWithoutLineBreaksBuilder::new(
            Some(font_request),
            None,
            TextWrap::NoWrap,
            None,
            ScaleFactor::new(1.0),
        );
        layout_text_with_builder(text, builder, LayoutOptions::default()).max_width.get()
    };
    for (text, gaps) in [
        ("Ada", 3.),
        ("\u{5d0}\u{5d1}\u{5d2}", 3.),
        ("\u{645}\u{631}\u{62d}\u{628}\u{627}", 0.),
        // Marks, a long joining line and the sign that keeps two letters apart are part of a word
        ("\u{645}\u{640}\u{64a}\u{200c}\u{62e}\u{64e}\u{300}", 0.),
        // The space between two words gets its share, and so do letters of another script
        ("\u{643}\u{644} \u{627}\u{644} Ada", 5.),
        // An emoji of several parts stays one character
        ("\u{1f468}\u{200d}\u{1f469}", 1.),
    ] {
        let added = width(text, 2.) - width(text, 0.);
        assert!((added - 2. * gaps).abs() < 0.01, "{text} got {added} wider");
    }
}

#[test]
fn test_paragraph_ranges() {
    assert_eq!(paragraphs(""), [""]);
    assert_eq!(paragraphs("hello"), ["hello"]);
    assert_eq!(paragraphs("hello\nworld"), ["hello", "world"]);
    assert_eq!(paragraphs("hello\n"), ["hello", ""]);
    assert_eq!(paragraphs("\n\n"), ["", "", ""]);
}

#[test]
fn test_paragraph_ranges_crlf() {
    assert_eq!(paragraphs("hello\r\nworld"), ["hello", "world"]);
    assert_eq!(paragraphs("hello\r\n"), ["hello", ""]);
    assert_eq!(paragraphs("\r\n\r\n"), ["", "", ""]);
    assert_eq!(paragraphs("a\r\n\nb"), ["a", "", "b"]);
    // A lone CR stays in the paragraph; parley breaks the line there.
    assert_eq!(paragraphs("hello\rworld"), ["hello\rworld"]);
}

fn layout_with_max_lines(text: &str, max_lines: usize) -> Layout {
    layout_text_with_options(
        text,
        LayoutOptions { max_lines: Some(max_lines), ..LayoutOptions::default() },
    )
}

#[test]
fn test_max_lines_cut_across_paragraphs() {
    // Three paragraphs with one line each; the limit lands on the paragraph boundary.
    let layout = layout_with_max_lines("a\nb\nc", 2);
    assert_eq!(layout.line_limit_cut, Some((1, 0)));
    assert_eq!(layout.visible_paragraphs().len(), 2);

    // Empty paragraphs still synthesize a line that counts towards the limit.
    let layout = layout_with_max_lines("a\n\nb", 2);
    assert_eq!(layout.line_limit_cut, Some((1, 0)));
}

#[test]
fn test_max_lines_cut_within_paragraph() {
    // A lone CR breaks lines within a single paragraph, so the limit lands mid-paragraph.
    let layout = layout_with_max_lines("a\rb\rc", 2);
    assert_eq!(layout.line_limit_cut, Some((0, 1)));
    assert_eq!(layout.visible_paragraphs().len(), 1);
}

#[test]
fn test_max_lines_no_cut_when_all_lines_fit() {
    // The limit only cuts when lines are actually dropped, and layout results (notably the
    // height) are unchanged when it doesn't.
    let unlimited = layout_text("a\nb\nc");
    for max_lines in [3, 4] {
        let layout = layout_with_max_lines("a\nb\nc", max_lines);
        assert_eq!(layout.line_limit_cut, None);
        assert_eq!(layout.visible_paragraphs().len(), 3);
        assert_eq!(layout.height, unlimited.height);
    }
}

#[test]
fn test_max_lines_caps_preferred_width() {
    // The cut lands mid-paragraph (a lone CR breaks lines within one paragraph); the
    // dropped, longer line must not count towards the preferred width, so the layout is
    // exactly as wide as the kept line alone.
    let limited = layout_with_max_lines("ab\rlonger", 1);
    assert_eq!(limited.line_limit_cut, Some((0, 0)));
    assert!(limited.max_width < layout_text("ab\rlonger").max_width);
    assert_eq!(limited.max_width, layout_text("ab").max_width);

    // The per-line width formula used for the cut paragraph mirrors parley's `full_width`;
    // pin the equivalence so a change in parley's formula doesn't silently diverge.
    let unlimited = layout_text("ab\rlonger");
    let per_line_max = unlimited.paragraphs[0]
        .layout
        .lines()
        .map(|line| {
            let metrics = line.metrics();
            metrics.inline_min_coord + metrics.advance
        })
        .fold(0.0f32, f32::max);
    assert_eq!(per_line_max, unlimited.paragraphs[0].layout.full_width());
}

#[test]
fn test_max_lines_below_line_limit() {
    let limited = layout_with_max_lines("a\nb\nc", 2);
    // Within the visible text: hit-testing stays active.
    assert!(!limited.below_line_limit(PhysicalLength::zero()));
    assert!(!limited.below_line_limit(limited.height - PhysicalLength::new(1.0)));
    // At and below the bottom of the last kept line: dropped-line territory.
    assert!(limited.below_line_limit(limited.height));
    assert!(limited.below_line_limit(limited.height + PhysicalLength::new(100.0)));

    // Without an active cut nothing is below the limit, no matter the y.
    let unlimited = layout_text("a\nb\nc");
    assert!(!unlimited.below_line_limit(unlimited.height + PhysicalLength::new(100.0)));

    // paragraph_by_y honors the guard, so no hit-testing consumer sees dropped lines.
    assert!(limited.paragraph_by_y(limited.height).is_none());
    assert!(limited.paragraph_by_y(PhysicalLength::zero()).is_some());
}

#[test]
fn test_max_lines_caps_height() {
    let unlimited = layout_text("a\nb\nc");
    let limited = layout_with_max_lines("a\nb\nc", 1);
    assert!(limited.height < unlimited.height);
    assert!(limited.height > PhysicalLength::zero());
    // The capped height matches the bottom of the last kept line.
    let first_line_bottom = PhysicalLength::new(
        limited.paragraphs[0].layout.lines().next().unwrap().metrics().block_max_coord,
    );
    assert_eq!(limited.height, first_line_bottom);
}

type XRange = (f32, f32);

fn layout_elided(
    font_ctx: &mut FontContext,
    text: &str,
    builder: &super::shaping::LayoutWithoutLineBreaksBuilder,
    width: f32,
) -> Layout {
    layout_text_in_context(
        font_ctx,
        text,
        builder,
        LayoutOptions {
            max_width: Some(LogicalLength::new(width)),
            text_overflow: TextOverflow::Elide,
            ..Default::default()
        },
    )
}

/// Lays out `text` on one line, elided to `width`, and returns the kept glyph x ranges and
/// the ellipsis x range of each run on that line.
fn elided_line(
    font_ctx: &mut FontContext,
    text: &str,
    width: f32,
    force_elision: bool,
) -> Vec<(Vec<XRange>, Option<XRange>)> {
    let layout = layout_elided(font_ctx, text, &super::shaping::plain_builder_for_tests(), width);
    let paragraph = &layout.paragraphs[0];
    let line = paragraph.layout.lines().next().unwrap();
    let elision = layout.line_elision(&line, paragraph.layout.is_rtl(), force_elision);
    let x_range = |glyph: parley::layout::Glyph| (glyph.x, glyph.x + glyph.advance);
    line.items()
        .filter_map(|item| match item {
            parley::PositionedLayoutItem::GlyphRun(run) => Some(run),
            _ => None,
        })
        .enumerate()
        .map(|(index, run)| match &elision {
            Some(elision) => (
                elision.glyphs(index, &run).map(x_range).collect(),
                elision.ellipsis_for_run(index).map(|(glyph, ..)| x_range(glyph)),
            ),
            None => (run.positioned_glyphs().map(x_range).collect(), None),
        })
        .collect()
}

/// Asserts that the line of `runs` has one ellipsis, within `width`, and no kept glyph under it.
fn assert_one_ellipsis_in_box(runs: &[(Vec<XRange>, Option<XRange>)], width: f32, context: &str) {
    let ellipses: Vec<_> = runs.iter().filter_map(|(_, ellipsis)| *ellipsis).collect();
    assert_eq!(ellipses.len(), 1, "expected one ellipsis, {context}");
    let (ellipsis_start, ellipsis_end) = ellipses[0];
    assert!(
        ellipsis_start >= -0.01 && ellipsis_end <= width + 0.01,
        "ellipsis at {ellipsis_start}..{ellipsis_end} outside the box, {context}"
    );
    let glyphs: Vec<_> = runs.iter().flat_map(|(glyphs, _)| glyphs).collect();
    assert!(
        glyphs
            .iter()
            .all(|&&(start, end)| end <= ellipsis_start + 0.01 || start >= ellipsis_end - 0.01),
        "glyphs under the ellipsis at {ellipsis_start}..{ellipsis_end}, {context}: {glyphs:?}"
    );
}

#[test]
fn test_elide_left_to_right_line() {
    let runs = elided_line(&mut test_font_context(), &"abc ".repeat(20), 100., false);
    let (glyphs, ellipsis) = &runs[0];
    let (ellipsis_start, ellipsis_end) = ellipsis.expect("the line overflows");
    assert!(ellipsis_end <= 100.);
    assert!(!glyphs.is_empty());
    assert!(glyphs.iter().all(|&(start, end)| start >= 0. && end <= ellipsis_start));
}

#[test]
fn test_elide_right_to_left_line() {
    // An overflowing right-to-left line spills out on the left, so it's cut off there (#14434).
    // The test font has no Hebrew, so those glyphs are missing-glyph boxes, which still have an
    // advance.
    let font_ctx = &mut test_font_context();
    let text = "\u{5d0}\u{5d1}\u{5d2} ".repeat(20);
    let runs = elided_line(font_ctx, &text, 100., false);
    let ellipses: Vec<_> = runs.iter().filter_map(|(_, ellipsis)| *ellipsis).collect();
    assert_eq!(ellipses.len(), 1, "expected one ellipsis on the line of {text:?}");
    let (ellipsis_start, ellipsis_end) = ellipses[0];
    assert!(ellipsis_start >= 0.);
    let glyphs: Vec<_> = runs.iter().flat_map(|(glyphs, _)| glyphs).collect();
    assert!(!glyphs.is_empty());
    assert!(
        glyphs.iter().all(|&&(start, end)| start >= ellipsis_end - 0.01 && end <= 100.01),
        "glyphs outside the box or under the ellipsis: {glyphs:?}"
    );
    let left = glyphs.iter().map(|&&(start, _)| start).fold(f32::MAX, f32::min);
    assert!(
        left - ellipsis_end < 0.01,
        "the ellipsis ends at {ellipsis_end}, not at the first kept glyph at {left}"
    );
    let max_advance = glyphs.iter().map(|&&(start, end)| end - start).fold(0., f32::max);
    assert!(
        ellipsis_start < max_advance + 0.01,
        "more than one glyph was cut before the ellipsis at {ellipsis_start}"
    );
    let right = glyphs.iter().map(|&&(_, end)| end).fold(f32::MIN, f32::max);
    assert!(right > 99., "the kept text of {text:?} ends at {right}, not at the right edge");
}

/// What shows from left to right of the first line of `text`, elided to `width` and with the
/// lines below dropped.
fn elided_text(
    font_ctx: &mut FontContext,
    text: &str,
    builder: &super::shaping::LayoutWithoutLineBreaksBuilder,
    width: f32,
) -> String {
    let layout = layout_elided(font_ctx, text, builder, width);
    let paragraph = &layout.paragraphs[0];
    let line = paragraph.layout.lines().next().unwrap();
    let has_dropped_lines = paragraph.layout.lines().len() > 1;
    let elision = layout.line_elision(&line, paragraph.layout.is_rtl(), has_dropped_lines);
    let is_seen = |glyph: &parley::layout::Glyph| glyph.advance > 0.;
    let letters: std::collections::HashMap<_, _> = line
        .runs()
        .flat_map(|run| run.visual_clusters())
        .filter_map(|cluster| {
            let glyph = cluster.glyphs().find(is_seen)?;
            Some((glyph.id, text[cluster.text_range()].chars().next()?))
        })
        .collect();
    let mut shown = Vec::new();
    let runs = line.items().filter_map(|item| match item {
        parley::PositionedLayoutItem::GlyphRun(run) => Some(run),
        _ => None,
    });
    for (index, run) in runs.enumerate() {
        let glyphs: Vec<_> = match &elision {
            Some(elision) => {
                shown.extend(elision.ellipsis_for_run(index).map(|(glyph, ..)| (glyph, '…')));
                elision.glyphs(index, &run).collect()
            }
            None => run.positioned_glyphs().collect(),
        };
        shown.extend(glyphs.into_iter().filter(is_seen).map(|glyph| (glyph, letters[&glyph.id])));
    }
    shown.sort_by(|(a, _), (b, _)| a.x.total_cmp(&b.x));
    let mut x = shown[0].0.x;
    // A whole line may be up to a pixel wider than its box
    let spare = if elision.is_some() { 0.01 } else { 1. };
    let is_in_box = |x: f32| x > -spare && x < width + spare;
    assert!(is_in_box(x), "{text:?} starts at {x} at {width}px");
    for (glyph, letter) in &shown {
        assert!((glyph.x - x).abs() < 0.01, "{letter} is at {}, not {x}, in {text:?}", glyph.x);
        x += glyph.advance;
    }
    assert!(is_in_box(x), "{text:?} ends at {x} at {width}px");
    shown.into_iter().map(|(_, letter)| letter).collect()
}

#[test]
fn test_elide_line_with_both_directions() {
    // Such a line is cut where its text ends. At the edge of the box can be the start of a name.
    // The test font has no Hebrew, so overrides turn Latin letters around.
    let font_ctx = &mut test_font_context();
    let as_it_grows = [
        ("ab \u{202e}cdefgh\u{202c}", "…|a…|ab…|ab …|ab …c|ab …dc|ab …edc|ab …fedc|ab hgfedc"),
        (
            "ab \u{202e}cd\u{202c} efgh",
            "…|a…|ab…|ab …|ab …c|ab dc…|ab dc …|ab dc e…|ab dc ef…|ab dc efgh",
        ),
        ("\u{200f}ab cdefgh", "…|a…|ab…|ab …|ab c…|ab cd…|ab cde…|ab cdef…|ab cdefgh"),
        (
            "\u{200f}\u{202e}ab\u{202c} cdefgh",
            "…|…a|…ba|… ba|c… ba|cd… ba|cde… ba|cdef… ba|cdefgh ba",
        ),
    ];
    let one_line = super::shaping::plain_builder_for_tests();
    for (text, expected) in as_it_grows {
        let mut shown: Vec<_> =
            (12..100).map(|width| elided_text(font_ctx, text, &one_line, width as f32)).collect();
        shown.dedup();
        assert_eq!(shown.join("|"), expected, "{text:?}");
    }
    // One that fits, with others dropped below, has the ellipsis instead of the space at its end
    let several_lines = super::shaping::wrap_builder_for_tests();
    for (text, expected) in [
        ("ab \u{202e}cd\u{202c} efghij", "ab dc…"),
        ("\u{200f}ab \u{202e}cd\u{202c} efghij", "…dc ab"),
        ("\u{200f}ab cd efghij", "ab cd…"),
    ] {
        assert_eq!(elided_text(font_ctx, text, &several_lines, 50.), expected, "{text:?}");
    }
}

#[test]
fn test_elide_right_to_left_line_that_fits() {
    // parley hangs the trailing space past the left edge, which isn't an overflow.
    let runs = elided_line(&mut test_font_context(), "\u{5d0}\u{5d1}\u{5d2} ", 100., false);
    assert!(runs.iter().all(|(_, ellipsis)| ellipsis.is_none()));
    assert_eq!(runs.iter().map(|(glyphs, _)| glyphs.len()).sum::<usize>(), 4);
}

#[test]
fn test_elide_line_of_several_runs() {
    // Uppercase words stand in for right-to-left text: right-to-left marks lay them out from
    // right to left, one glyph run per word, and an isolate holds them in a left-to-right
    // paragraph. The line is cut once, wherever that falls, even when the overflowing run ends
    // closer to the box edge than the ellipsis is wide, which put the ellipsis partly outside the
    // box.
    let font_ctx = &mut test_font_context();
    for text in [
        "\u{200f}ALPHA\u{200f} BETA\u{200f} gamma delta\u{200f} EPSILON\u{200f} ZETA",
        "alpha beta \u{2067}GAMMA\u{200f} DELTA\u{2069} epsilon zeta",
    ] {
        assert!(
            elided_line(font_ctx, text, 1000., false).len() > 1,
            "{text:?} lays out as one run"
        );
        for width in [40., 70., 105.] {
            assert_one_ellipsis_in_box(
                &elided_line(font_ctx, text, width, false),
                width,
                &alloc::format!("{text:?} at {width}px"),
            );
        }
    }
}

#[test]
fn test_elide_vertically_truncated_line_of_several_runs() {
    // A line that fits but whose lines below were dropped gets one ellipsis, not one per run.
    let font_ctx = &mut test_font_context();
    for (text, is_rtl) in [
        ("\u{200f}ONE\u{200f} TWO\u{200f} three four", true),
        ("one two \u{2067}THREE\u{200f} FOUR\u{2069}", false),
    ] {
        let runs = elided_line(font_ctx, text, 200., true);
        assert!(runs.len() > 1, "{text:?} lays out as one run");
        assert_one_ellipsis_in_box(&runs, 200., &alloc::format!("{text:?}"));
        let (ellipsis_start, ellipsis_end) =
            runs.iter().find_map(|(_, ellipsis)| *ellipsis).unwrap();
        let glyphs: Vec<_> = runs.iter().flat_map(|(glyphs, _)| glyphs).copied().collect();
        if is_rtl {
            let left = glyphs.iter().map(|&(start, _)| start).fold(f32::MAX, f32::min);
            assert!((left - ellipsis_end).abs() < 0.01, "ellipsis not next to the text");
        } else {
            let right = glyphs.iter().map(|&(_, end)| end).fold(f32::MIN, f32::max);
            assert!((right - ellipsis_start).abs() < 0.01, "ellipsis not next to the text");
        }
    }
}

#[test]
fn test_control_glyphs() {
    // Fonts have no glyph for a tab, which rendered as a missing-glyph box (#10177)
    let cases: [(&str, &[bool]); 3] = [
        ("ab", &[]),
        ("ab\tc\u{7}", &[false, false, true, false, true]),
        // A right-to-left paragraph is laid out in reverse.
        ("\u{5d0}\t\u{5d1}\u{5d2}", &[false, false, true, false]),
    ];
    for (text, expected) in cases {
        let layout = layout_text(text);
        let paragraph = &layout.paragraphs[0];
        let line = paragraph.layout.lines().next().unwrap();
        assert_eq!(paragraph.control_glyphs(&line), expected, "{text:?}");
    }

    let layout = layout_text("ab\tc\u{7}");
    let paragraph = &layout.paragraphs[0];
    let line = paragraph.layout.lines().next().unwrap();
    let missing_glyphs = line
        .items()
        .filter_map(|item| match item {
            parley::PositionedLayoutItem::GlyphRun(run) => Some(run),
            _ => None,
        })
        .flat_map(|run| run.glyphs().map(|glyph| glyph.id == 0).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(missing_glyphs, paragraph.control_glyphs(&line));
}
