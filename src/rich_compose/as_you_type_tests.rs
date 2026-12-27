use super::super::PastedLayout;
use super::*;

/// Types `typed` at the cursor, a key at a time.
pub(super) fn type_keys(document: &mut RichComposeDocument, typed: &str) {
    for character in typed.chars() {
        insert(document, &character.to_string(), true);
    }
}

/// Puts `value` in at the cursor, from a key or, without one, as an input method does.
fn insert(document: &mut RichComposeDocument, value: &str, key: bool) {
    let (start, end) =
        super::super::ordered(document.selection.0 as usize, document.selection.1 as usize);
    let mut text = document.text.clone();
    text.replace_range(start..end, value);
    let caret = to_i32(start + value.len());
    let key = if key { value } else { "" };
    document.type_text(&text, caret, caret, key);
}

/// An on-screen keyboard's Backspace.
fn delete_as_keyboards_do(document: &mut RichComposeDocument) {
    let caret = document.selection.1 as usize;
    let start = document.text[..caret].char_indices().next_back().unwrap().0;
    let mut text = document.text.clone();
    text.replace_range(start..caret, "");
    document.type_text(&text, to_i32(start), to_i32(start), "");
}

pub(super) fn with_text(text: &str, caret: i32) -> RichComposeDocument {
    let mut document = RichComposeDocument::default();
    document.load(text, caret, caret);
    document
}

#[test]
fn a_mark_at_the_start_of_a_line_starts_a_list() {
    for (typed, text, html) in [
        ("- ", "• ", None),
        ("- Milk", "• Milk", Some("<ul><li>Milk</li></ul>")),
        ("* Milk", "• Milk", Some("<ul><li>Milk</li></ul>")),
        ("1) Milk", "1. Milk", Some("<ol><li>Milk</li></ol>")),
        ("1. Milk", "1. Milk", Some("<ol><li>Milk</li></ol>")),
        (
            "- Milk\nEggs",
            "• Milk\n• Eggs",
            Some("<ul><li>Milk</li><li>Eggs</li></ul>"),
        ),
    ] {
        let mut document = RichComposeDocument::default();
        type_keys(&mut document, typed);
        assert_eq!(document.text(), text, "{typed}");
        assert_eq!(document.selection().start, to_i32(text.len()), "{typed}");
        if let Some(html) = html {
            assert_eq!(document.body_html().as_deref(), Some(html), "{typed}");
        }
    }
    // Everything else stays as typed.
    for typed in [
        "-- Pat",
        "-5 degrees",
        "a - b",
        "2) two",
        "11) no",
        " - a",
        "*a",
        "-",
        "1)a",
        "+ a",
    ] {
        let mut document = RichComposeDocument::default();
        type_keys(&mut document, typed);
        assert_eq!(document.text(), typed);
    }
    let mut document = RichComposeDocument::default();
    type_keys(&mut document, "- - a");
    assert_eq!(document.text(), "• - a");
}

#[test]
fn a_list_as_you_type_is_what_the_button_makes() {
    for (typed, kind) in [("- ", "bullet"), ("* ", "bullet"), ("1) ", "number")] {
        for text in ["Buy milk", "Buy milk\n\nPat", "\tBuy milk", "שלום"] {
            let caret = if text.starts_with('\t') { 1 } else { 0 };
            let mut document = with_text(text, caret);
            type_keys(&mut document, typed);
            let mut button = with_text(text, caret);
            button.format(kind, text, caret, caret);
            assert_eq!(document.text(), button.text(), "{typed}{text}");
            assert_eq!(document.body_html(), button.body_html(), "{typed}{text}");
            assert_eq!(document.plain_text(), button.plain_text(), "{typed}{text}");
            assert_eq!(document.selection(), button.selection(), "{typed}{text}");
        }
    }
}

#[test]
fn undo_and_backspace_give_the_typed_mark_back() {
    type TakeBack = fn(&mut RichComposeDocument);
    let ways: [TakeBack; 3] = [
        |document| {
            document.history("undo").unwrap();
        },
        |document| {
            document.delete_beside_caret(true);
        },
        delete_as_keyboards_do,
    ];
    for take_back in ways {
        for (before, typed) in [("", "- "), ("He said so", "- "), ("Next", "1) ")] {
            let mut document = with_text(before, 0);
            type_keys(&mut document, typed);
            assert_ne!(document.text(), format!("{typed}{before}"));
            take_back(&mut document);
            assert_eq!(document.text(), format!("{typed}{before}"));
            assert_eq!(document.selection().start, to_i32(typed.len()));
            // The same mark stays from then on.
            type_keys(&mut document, "a");
            assert_eq!(document.text(), format!("{typed}a{before}"));
            document.delete_beside_caret(true);
            document.delete_beside_caret(true);
            type_keys(&mut document, " ");
            assert_eq!(document.text(), format!("{typed}{before}"));
        }
    }
    // Redo makes the list again.
    let mut document = RichComposeDocument::default();
    type_keys(&mut document, "- ");
    document.history("undo").unwrap();
    document.history("redo").unwrap();
    assert_eq!(document.text(), "• ");
}

#[test]
fn backspace_only_takes_back_what_just_happened() {
    let mut document = with_text("milk", 0);
    type_keys(&mut document, "- a");
    document.delete_beside_caret(true);
    assert_eq!(document.text(), "• milk");
    // Nor after the cursor was elsewhere.
    let mut document = with_text("milk", 0);
    type_keys(&mut document, "- ");
    let caret = document.selection().start;
    document.update_selection(caret + 1, caret + 1);
    document.update_selection(caret, caret);
    document.delete_beside_caret(true);
    assert_eq!(document.text(), "•milk");
}

#[test]
fn only_typed_marks_count() {
    // Pasted, put in by the app, or there before.
    let mut document = RichComposeDocument::default();
    document.synchronize_key_edit("- ", 2, 2, "");
    assert_eq!(document.text(), "- ");
    let mut document = RichComposeDocument::default();
    document.insert_text("- ");
    assert_eq!(document.text(), "- ");
    let mut document = RichComposeDocument::default();
    document
        .paste_html("<div>-</div>", PastedLayout::Merge)
        .unwrap();
    type_keys(&mut document, " ");
    assert_eq!(document.text(), "- ");
    let mut document = with_text("-", 1);
    type_keys(&mut document, " a");
    assert_eq!(document.text(), "- a");
    // A keyboard's clipboard puts in all of it at once.
    let mut document = RichComposeDocument::default();
    insert(&mut document, "- Milk and eggs", false);
    assert_eq!(document.text(), "- Milk and eggs");
}

#[test]
fn input_methods_start_lists_too() {
    let mut document = RichComposeDocument::default();
    insert(&mut document, "-", false);
    insert(&mut document, " ", false);
    insert(&mut document, "안", false);
    assert_eq!(document.text(), "• 안");
}

#[test]
fn a_list_keeps_the_style_being_typed() {
    let mut document = RichComposeDocument::default();
    document.format("bold", "", 0, 0);
    type_keys(&mut document, "- Milk");
    assert_eq!(
        document.body_html().as_deref(),
        Some("<ul><li><strong>Milk</strong></li></ul>")
    );
}
