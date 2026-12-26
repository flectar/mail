//! The text around the cursor as a Mac's input method sees it (patches/winit,
//! 0013): places count UTF-16 code units from the start of the whole text.

#[path = "../crates/winit/src/platform_impl/macos/surrounding_text.rs"]
mod surrounding_text;

use surrounding_text::SurroundingText;

/// Letters of two, three and four bytes, and all of them with a plain one.
const LETTERS: [&str; 4] = ["é", "가", "😀", "aé가😀"];

fn long(letters: &str) -> String {
    letters.repeat(12_000 / letters.len())
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The start, the middle, the end and the places right beside them.
fn places(text: &str) -> Vec<usize> {
    let all: Vec<usize> = text
        .char_indices()
        .map(|(at, _)| at)
        .chain([text.len()])
        .collect();
    let last = all.len() - 1;
    [0, 1, last / 2 - 1, last / 2, last / 2 + 1, last - 1, last]
        .map(|at| all[at])
        .to_vec()
}

#[test]
fn the_cursor_has_its_place_in_the_whole_text() {
    for text in LETTERS.map(long) {
        for cursor in places(&text) {
            let place = units(&text[..cursor]);
            let surrounding = SurroundingText::new(text.clone(), cursor, cursor).unwrap();
            assert_eq!(surrounding.cursor(""), place);
            assert_eq!(surrounding.selection(""), place..place);
            // Typed text moves it on before the application has it.
            assert_eq!(surrounding.cursor("한😀"), place + 3);
            assert_eq!(surrounding.selection("한😀"), place + 3..place + 3);
        }
    }
}

#[test]
fn a_selection_can_be_longer_than_4000_bytes() {
    for text in LETTERS.map(long) {
        let (start, end) = (places(&text)[1], places(&text)[5]);
        assert!(end - start > 4000);
        let range = units(&text[..start])..units(&text[..end]);
        for (cursor, anchor) in [(start, end), (end, start)] {
            let surrounding = SurroundingText::new(text.clone(), cursor, anchor).unwrap();
            assert_eq!(surrounding.selection(""), range);
            assert_eq!(surrounding.cursor(""), units(&text[..cursor]));
            // What is typed takes the selection's place.
            assert_eq!(
                surrounding.selection("한"),
                range.start + 1..range.start + 1
            );
            let typed = format!("{}한{}", &text[..start], &text[end..]);
            let whole = surrounding.substring(0..usize::MAX, "한", "");
            assert_eq!(whole, Some((typed.clone(), 0..units(&typed))));
        }
    }
}

#[test]
fn a_part_of_the_text_is_what_the_whole_text_has_there() {
    for text in LETTERS.map(long) {
        for cursor in places(&text) {
            let surrounding = SurroundingText::new(text.clone(), cursor, cursor).unwrap();
            let marked = format!("{}にほ{}", &text[..cursor], &text[cursor..]);
            for start in places(&marked) {
                for end in places(&marked).into_iter().filter(|end| *end >= start) {
                    let range = units(&marked[..start])..units(&marked[..end]);
                    let part = (marked[start..end].to_owned(), range.clone());
                    let wanted = (start < marked.len()).then_some(part);
                    assert_eq!(surrounding.substring(range, "", "にほ"), wanted);
                }
            }
        }
    }
}

#[test]
fn a_range_past_the_end_is_cut_and_one_outside_gets_nothing() {
    let surrounding = SurroundingText::new("a가😀".to_owned(), 0, 0).unwrap();
    assert_eq!(
        surrounding.substring(1..90, "", ""),
        Some(("가😀".to_owned(), 1..4))
    );
    assert_eq!(surrounding.substring(4..5, "", ""), None);
    assert_eq!(surrounding.substring(90..95, "", ""), None);
    // Half a character comes whole.
    assert_eq!(
        surrounding.substring(3..4, "", ""),
        Some(("😀".to_owned(), 2..4))
    );
    assert_eq!(
        surrounding.substring(1..3, "", ""),
        Some(("가😀".to_owned(), 1..4))
    );
    let empty = SurroundingText::new(String::new(), 0, 0).unwrap();
    assert_eq!(empty.substring(0..1, "", ""), None);
}

#[test]
fn a_replaced_range_becomes_bytes_beside_the_selection() {
    for text in LETTERS.map(long) {
        let all = places(&text);
        let (before, cursor, after) = (all[2], all[3], all[4]);
        let surrounding = SurroundingText::new(text.clone(), cursor, cursor).unwrap();
        let [from, at, to] = [before, cursor, after].map(|place| units(&text[..place]));
        assert_eq!(
            surrounding.around_selection(from..at, 0),
            Some((cursor - before, 0))
        );
        assert_eq!(
            surrounding.around_selection(at..to, 0),
            Some((0, after - cursor))
        );
        // Marked text of two code units sits between the two.
        let around = Some((cursor - before, after - cursor));
        assert_eq!(surrounding.around_selection(from..to + 2, 2), around);
        assert_eq!(surrounding.around_selection(0..from, 0), None);
    }
    // A range that cuts an emoji takes all of it, and one between its halves takes nothing.
    let around = |cursor, range| {
        let surrounding = SurroundingText::new("a😀b".into(), cursor, cursor).unwrap();
        surrounding.around_selection(range, 0)
    };
    assert_eq!(around(5, 1..2), Some((4, 0)));
    assert_eq!(around(5, 2..3), Some((4, 0)));
    assert_eq!(around(1, 1..2), Some((0, 4)));
    assert_eq!(around(1, 2..2), Some((0, 0)));
}

#[test]
fn an_offset_inside_a_character_is_refused() {
    assert!(SurroundingText::new("가".to_owned(), 1, 0).is_none());
    assert!(SurroundingText::new("가".to_owned(), 0, 4).is_none());
}
