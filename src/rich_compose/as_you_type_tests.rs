use super::super::PastedLayout;
use super::*;

/// Types `typed` at the cursor, a key at a time.
fn type_keys(document: &mut RichComposeDocument, typed: &str) {
    type_with(document, typed, Markdown::Off);
}

fn type_markdown(document: &mut RichComposeDocument, typed: &str) {
    type_with(document, typed, Markdown::Message);
}

fn type_with(document: &mut RichComposeDocument, typed: &str, markdown: Markdown) {
    for character in typed.chars() {
        insert(document, &character.to_string(), true, markdown);
    }
}

/// Puts `value` in at the cursor, from a key or, without one, as an input method does.
fn insert(document: &mut RichComposeDocument, value: &str, key: bool, markdown: Markdown) {
    let (start, end) =
        super::super::ordered(document.selection.0 as usize, document.selection.1 as usize);
    let mut text = document.text.clone();
    text.replace_range(start..end, value);
    let caret = to_i32(start + value.len());
    let key = if key { value } else { "" };
    document.type_text(&text, caret, caret, key, markdown);
}

/// An on-screen keyboard's Backspace.
fn delete_as_keyboards_do(document: &mut RichComposeDocument) {
    let caret = document.selection.1 as usize;
    let start = document.text[..caret].char_indices().next_back().unwrap().0;
    let mut text = document.text.clone();
    text.replace_range(start..caret, "");
    document.type_text(&text, to_i32(start), to_i32(start), "", Markdown::Message);
}

fn with_text(text: &str, caret: i32) -> RichComposeDocument {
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
    insert(&mut document, "- Milk and eggs", false, Markdown::Off);
    assert_eq!(document.text(), "- Milk and eggs");
}

#[test]
fn input_methods_start_lists_too() {
    let mut document = RichComposeDocument::default();
    insert(&mut document, "-", false, Markdown::Off);
    insert(&mut document, " ", false, Markdown::Off);
    insert(&mut document, "안", false, Markdown::Off);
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

/// What is typed with Markdown on, the text it becomes, and the buttons that make the same of
/// a piece of that text.
type Row = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

const FORMATTED: &[Row] = &[
    ("a **bold** z", "a bold z", &[("bold", "bold")]),
    ("a *slanted* z", "a slanted z", &[("italic", "slanted")]),
    (
        "***both***",
        "both",
        &[("bold", "both"), ("italic", "both")],
    ),
    ("~~gone~~, yes", "gone, yes", &[("strike", "gone")]),
    ("run `cargo` now", "run cargo now", &[("code", "cargo")]),
    ("` a b `", "a b", &[("code", "a b")]),
    ("__bold__ z", "bold z", &[("bold", "bold")]),
    ("_slanted_, z", "slanted, z", &[("italic", "slanted")]),
    (
        "___both___. ",
        "both. ",
        &[("bold", "both"), ("italic", "both")],
    ),
    ("_a_\nb", "a\nb", &[("italic", "a")]),
    (
        "**a *b* c**",
        "a b c",
        &[("bold", "a b c"), ("italic", "b")],
    ),
    ("**_a_**", "a", &[("bold", "a"), ("italic", "a")]),
    ("(*a*)", "(a)", &[("italic", "a")]),
    ("*a _b* c_ ", "a _b c_ ", &[("italic", "a _b")]),
    ("**snake_case**", "snake_case", &[("bold", "snake_case")]),
    ("*שלום* x", "שלום x", &[("italic", "שלום")]),
    ("**é👩‍🚀**", "é👩‍🚀", &[("bold", "é👩‍🚀")]),
    ("这是**重点**内容", "这是重点内容", &[("bold", "重点")]),
    ("`*a*`", "*a*", &[("code", "*a*")]),
    ("# Plans", "Plans", &[("heading:1", "Plans")]),
    ("## Plans", "Plans", &[("heading:2", "Plans")]),
    ("### Plans", "Plans", &[("heading:3", "Plans")]),
    ("# *a*", "a", &[("heading:1", "a"), ("italic", "a")]),
];

fn buttons(text: &str, formats: &[(&str, &str)]) -> RichComposeDocument {
    let mut document = with_text(text, 0);
    for (kind, piece) in formats {
        let start = text.find(piece).unwrap();
        let end = start + piece.len();
        document.format(kind, text, to_i32(start), to_i32(end));
    }
    document
}

#[test]
fn markdown_as_you_type_is_what_the_buttons_make() {
    for (typed, text, formats) in FORMATTED {
        let mut document = RichComposeDocument::default();
        type_markdown(&mut document, typed);
        assert_eq!(document.text(), *text, "{typed}");
        let caret = to_i32(text.len());
        assert_eq!(document.selection, (caret, caret), "{typed}");
        let button = buttons(text, formats);
        assert_eq!(document.body_html(), button.body_html(), "{typed}");
        assert_eq!(document.plain_text(), button.plain_text(), "{typed}");
    }
}

#[test]
fn markdown_stays_as_typed_with_the_switch_off() {
    let others = ["> a", "---\na", "```\na", "[a](https://example.com)"];
    for typed in FORMATTED.iter().map(|(typed, ..)| *typed).chain(others) {
        let mut document = RichComposeDocument::default();
        type_keys(&mut document, typed);
        assert_eq!(document.text(), typed);
        assert_eq!(
            document.body_html(),
            with_text(typed, 0).body_html(),
            "{typed}"
        );
    }
}

#[test]
fn what_only_looks_like_markdown_stays() {
    for typed in [
        "snake_case_name ",
        "_private_name ",
        "__init__.py ",
        "a_b_/c_ ",
        "2 * 3 * 4 ",
        "2*3*4 ",
        "a*b* ",
        "src/*.rs and lib/*.rs ",
        "*.rs and *.toml ",
        "/usr/*/lib/*/x ",
        "C:\\*\\x\\* ",
        "** ",
        "**** ",
        "**bold* ",
        "~sub~ ",
        "a * ",
        "\\*a\\* ",
        "#tag ",
        "#### a",
        "a # b",
        "a > b",
        "a --- b\n",
        "----\n",
        "-- \nPat",
        "```rust\na",
        "https://example.com/*a* ",
        "https://example.com/_a_ ",
        "`*a* ",
        "`` ",
        "[a](above) ",
        "[a](javascript:b) ",
        "![a](https://example.com) ",
        "[ ](https://example.com) ",
        "[a] (https://example.com) ",
        "\\[a](https://example.com) ",
        "(https://example.com) ",
        "[a](https://) ",
    ] {
        let mut document = RichComposeDocument::default();
        type_markdown(&mut document, typed);
        assert_eq!(document.text(), typed);
        assert_eq!(
            document.body_html(),
            with_text(typed, 0).body_html(),
            "{typed}"
        );
    }
}

#[test]
fn a_typed_link_is_what_the_dialog_makes() {
    for (typed, label, url) in [
        (
            "[our site](https://example.com/a_(b)_c)",
            "our site",
            "https://example.com/a_(b)_c",
        ),
        (
            "[write](mailto:pat@example.com)",
            "write",
            "mailto:pat@example.com",
        ),
        ("[a [b]](http://example.com)", "a [b]", "http://example.com"),
    ] {
        let mut document = RichComposeDocument::default();
        type_markdown(&mut document, &format!("See {typed}."));
        let text = format!("See {label}.");
        assert_eq!(document.text(), text);
        let mut dialog = with_text(&text, 0);
        dialog.set_link(url, &text, 4, 4 + to_i32(label.len()));
        assert_eq!(document.body_html(), dialog.body_html());
        assert_eq!(document.plain_text(), dialog.plain_text());
    }
    // The address can be pasted, as only the marks have to be typed.
    let mut document = RichComposeDocument::default();
    type_markdown(&mut document, "[a](");
    let pasted = format!("{}https://example.com/b-1_*", document.text());
    let caret = to_i32(pasted.len());
    document.synchronize_key_edit(&pasted, caret, caret, "");
    type_markdown(&mut document, ")");
    assert_eq!(document.text(), "a");
    assert_eq!(
        document.style_at(0).unwrap().link.as_deref(),
        Some("https://example.com/b-1_*")
    );
}

#[test]
fn quotes_and_lines_across_as_you_type() {
    let mut document = with_text("Yes\nNo", 4);
    type_markdown(&mut document, "> ");
    let mut button = with_text("Yes\nNo", 4);
    button.format("quote", "Yes\nNo", 4, 4);
    assert_eq!(document.text(), "Yes\n│ No");
    assert_eq!(document.body_html(), button.body_html());

    for rest in ["", "\nLater"] {
        let text = format!("Now\n{rest}");
        let mut document = with_text(&text, 4);
        type_markdown(&mut document, "---\n");
        let mut button = with_text(&text, 4);
        button.format("rule", &text, 4, 4);
        assert_eq!(document.text(), button.text());
        assert_eq!(document.body_html(), button.body_html());
        document.history("undo").unwrap();
        assert_eq!(document.text(), format!("Now\n---\n{rest}"));
        assert_eq!(document.selection, (8, 8));
    }
}

#[test]
fn three_backticks_turn_code_on_and_off() {
    for rest in ["", "\nLater"] {
        let mut document = with_text(rest, 0);
        type_markdown(&mut document, "```\nlet a = *b*;\n# c\n```\n*d*");
        assert_eq!(document.text(), format!("let a = *b*;\n# c\nd{rest}"));
        let marks = |piece: &str| {
            let at = document.text().find(piece).unwrap();
            document.style_at(at).unwrap().marks
        };
        assert_eq!(marks("let"), CODE);
        assert_eq!(marks("*b*"), CODE);
        assert_eq!(marks("# c"), CODE);
        assert_eq!(marks("d"), ITALIC);
        if !rest.is_empty() {
            assert_eq!(marks("Later"), 0);
        }
    }
    // Text below the marks isn't what they are about.
    let mut document = with_text("a", 0);
    type_markdown(&mut document, "```\n");
    assert_eq!(document.text(), "```\na");
}

#[test]
fn undo_and_backspace_give_the_typed_marks_back() {
    for (typed, _, _) in FORMATTED {
        // Up to the character that finishes it.
        let mut document = RichComposeDocument::default();
        let mut so_far = String::new();
        for character in typed.chars() {
            so_far.push(character);
            insert(
                &mut document,
                &character.to_string(),
                true,
                Markdown::Message,
            );
            if document.automatic.is_some() {
                break;
            }
        }
        let formatted = document.text().to_owned();
        assert_ne!(formatted, so_far);
        document.history("undo").unwrap();
        assert_eq!(document.text(), so_far);
        assert_eq!(document.selection.0, to_i32(so_far.len()), "{typed}");
        document.history("redo").unwrap();
        assert_eq!(document.text(), formatted);

        document.history("undo").unwrap();
        // It stays from then on.
        type_markdown(&mut document, " ");
        assert_eq!(document.text(), format!("{so_far} "));
    }
    let mut document = RichComposeDocument::default();
    type_markdown(&mut document, "**bold**");
    document.delete_beside_caret(true);
    assert_eq!(document.text(), "**bold**");
    document.delete_beside_caret(true);
    assert_eq!(document.text(), "**bold*");
    let mut document = RichComposeDocument::default();
    type_markdown(&mut document, "**bold**");
    delete_as_keyboards_do(&mut document);
    assert_eq!(document.text(), "**bold**");
}

#[test]
fn typing_goes_on_without_the_marks() {
    let mut document = RichComposeDocument::default();
    type_markdown(&mut document, "a **b** c");
    assert_eq!(
        document.body_html().as_deref(),
        Some("<div>a <strong>b</strong> c</div>")
    );
    // Within bold text it goes on in bold.
    let mut document = RichComposeDocument::default();
    document.format("bold", "", 0, 0);
    type_markdown(&mut document, "a *b* c");
    let formats = [("bold", "a b c"), ("italic", "b")];
    assert_eq!(document.body_html(), buttons("a b c", &formats).body_html());
}

#[test]
fn marks_can_go_around_text_that_is_there() {
    let text = "Buy https://example.com milk today";
    let mut document = with_text(text, 0);
    document.format("bold", text, 0, 3);
    document.update_selection(28, 28);
    assert_eq!(&text[24..28], "milk");
    document.update_selection(24, 24);
    type_markdown(&mut document, "*");
    document.update_selection(29, 29);
    type_markdown(&mut document, "*");
    assert_eq!(document.text(), text);
    assert_eq!(document.selection, (28, 28));
    assert_eq!(document.style_at(24).unwrap().marks, ITALIC);
    assert_eq!(document.style_at(0).unwrap().marks, BOLD);
    assert!(document.style_at(4).unwrap().link.is_some());
    // One typed behind the cursor still counts after a change in front of it.
    let mut document = with_text("b", 0);
    type_markdown(&mut document, "*");
    document.update_selection(0, 0);
    type_markdown(&mut document, "_a_ ");
    assert_eq!(document.text(), "a *b");
    document.update_selection(4, 4);
    type_markdown(&mut document, "*");
    assert_eq!(document.text(), "a b");
    assert_eq!(document.style_at(2).unwrap().marks, ITALIC);
    // An opening mark that was there before isn't one.
    let mut document = with_text("*milk", 5);
    type_markdown(&mut document, "* ");
    assert_eq!(document.text(), "*milk* ");
}

#[test]
fn underscores_in_a_list_count_at_enter() {
    for (text, expected) in [
        ("1. a\n2. b", "1. a\n2. c\n3. \n4. b"),
        ("• a\n• b", "• a\n• c\n• \n• b"),
    ] {
        let mut document = with_text(text, to_i32(text.find('\n').unwrap()));
        type_markdown(&mut document, "\n_c_\n");
        assert_eq!(document.text(), expected);
        let at = document.text().find('c').unwrap();
        assert_eq!(document.style_at(at).unwrap().marks, ITALIC);
    }
}

#[test]
fn keyboards_hand_over_words_with_their_marks() {
    let mut document = RichComposeDocument::default();
    for piece in ["*", "*", "bold", "*", "*", " ", "~", "~", "gone", "~", "~"] {
        insert(&mut document, piece, false, Markdown::Message);
    }
    assert_eq!(document.text(), "bold gone");
    let mut document = RichComposeDocument::default();
    for piece in ["*", "it's", "*"] {
        insert(&mut document, piece, false, Markdown::Message);
    }
    assert_eq!(document.text(), "it's");
    let mut document = RichComposeDocument::default();
    for piece in ["*", "bold*"] {
        insert(&mut document, piece, false, Markdown::Message);
    }
    assert_eq!(document.text(), "bold");
    // Several marks at once are from a keyboard's clipboard.
    let mut document = RichComposeDocument::default();
    insert(&mut document, "**bold**", false, Markdown::Message);
    assert_eq!(document.text(), "**bold**");
    // A dead key pressed twice gives both at once.
    let mut document = RichComposeDocument::default();
    for piece in ["~~", "g", "~~"] {
        insert(&mut document, piece, true, Markdown::Message);
    }
    assert_eq!(document.text(), "g");
}

#[test]
fn a_description_takes_the_markdown_it_can_hold() {
    for (typed, text) in [
        ("**a** _b_ ~~c~~ ", "a b c "),
        ("[a](https://example.com)", "a"),
        ("> a", "│ a"),
        ("# a", "# a"),
        ("`a` ", "`a` "),
        ("`*a* ", "`a "),
        ("---\na", "---\na"),
        ("```\na", "```\na"),
    ] {
        let mut document = RichComposeDocument::default();
        type_with(&mut document, typed, Markdown::Description);
        assert_eq!(document.text(), text);
    }
}

#[test]
fn a_heading_typed_on_a_heading_stays_one() {
    let mut document = with_text("Plans\nMore", 0);
    document.format("heading:2", "Plans\nMore", 0, 0);
    type_markdown(&mut document, "## ");
    assert_eq!(document.text(), "Plans\nMore");
    assert_eq!(document.paragraph_heading(0), 2);
    assert_eq!(document.paragraph_heading(6), 0);
    // Alone on its line, and on the last one.
    for text in ["", "\nMore"] {
        let mut document = with_text(text, 0);
        type_markdown(&mut document, "# Plans\nbody");
        assert_eq!(document.text(), format!("Plans\nbody{text}"));
        assert_eq!(document.paragraph_heading(0), 1);
        assert_eq!(document.paragraph_heading(6), 0);
    }
}

#[test]
fn a_mark_far_back_in_a_long_line_is_not_looked_for() {
    let near = "word ".repeat(700);
    let far = "word ".repeat(900);
    for (words, formatted) in [(near, true), (far, false)] {
        let words = words.trim_end();
        let mut document = with_text(words, 0);
        type_markdown(&mut document, "**");
        let end = to_i32(document.text().len());
        document.update_selection(end, end);
        type_markdown(&mut document, "**");
        assert_eq!(document.text() == words, formatted);
    }
}

#[test]
fn cost_of_a_key_in_a_long_message() {
    use std::time::{Duration, Instant};
    let line = "Some words of a long message, about eighty letters in every line of the text.\n";
    let long = line.repeat(200_000 / line.len());
    let mut report = String::new();
    let mut median = |name: &str, start: &str, last: &str, markdown: Option<Markdown>| {
        let mut times: Vec<Duration> = (0..41)
            .map(|_| {
                let mut document = with_text(&long, 100_000);
                insert(&mut document, "\n", true, Markdown::Off);
                for character in start.chars() {
                    insert(
                        &mut document,
                        &character.to_string(),
                        true,
                        Markdown::Message,
                    );
                }
                let caret = document.selection.1 as usize;
                let mut text = document.text.clone();
                text.insert_str(caret, last);
                let caret = to_i32(caret + last.len());
                let begun = Instant::now();
                match markdown {
                    Some(markdown) => document.type_text(&text, caret, caret, last, markdown),
                    None => document.synchronize_key_edit(&text, caret, caret, last),
                };
                begun.elapsed()
            })
            .collect();
        times.sort();
        report += &format!(
            "{name}: {:?} ({:?} to {:?})\n",
            times[20], times[4], times[36]
        );
    };
    for _ in 0..2 {
        median("letter, before", "a", "b", None);
        median("letter, off", "a", "b", Some(Markdown::Off));
        median("letter, on", "a", "b", Some(Markdown::Message));
        median("star that ends nothing, before", "a ", "*", None);
        median(
            "star that ends nothing, on",
            "a ",
            "*",
            Some(Markdown::Message),
        );
        median("last star of bold, before", "**bold*", "*", None);
        median(
            "last star of bold, on",
            "**bold*",
            "*",
            Some(Markdown::Message),
        );
    }
    panic!("{report}");
}
