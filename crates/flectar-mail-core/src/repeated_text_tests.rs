use super::*;
use crate::db::testutil;

const QUESTION: &str = "<p>Hello Ana,</p><p>would <b>Tuesday</b> or Wednesday suit you? \
    We meet at the station and walk from there.</p><p>Ben</p>";

fn html(html: &str) -> Body {
    Body {
        html: Some(html.to_owned()),
        text: None,
    }
}

fn plain(text: &str) -> Body {
    Body {
        html: None,
        text: Some(text.to_owned()),
    }
}

fn end_of(shown: &Body, earlier: &Body) -> RepeatedEnd {
    let mut shown = Shown::new(shown);
    shown.compare(1, earlier);
    shown.end()
}

fn words(text: &str) -> String {
    ComparedText::of_html(text).unwrap().text
}

/// The part of `shown` that repeats `earlier`, or nothing.
fn repeated(shown: &str, earlier: &str) -> String {
    end_of(&html(shown), &html(earlier))
        .html
        .map(|end| end.to_string())
        .unwrap_or_default()
}

/// Whether a reply that quotes `quoted` repeats all of `earlier`.
fn is_quote_of(quoted: &str, earlier: &str) -> bool {
    let end = repeated(
        &format!("<p>See my marks below</p><blockquote>{quoted}</blockquote>"),
        earlier,
    );
    !end.is_empty() && end == words(earlier)
}

#[test]
fn a_reply_repeats_the_message_it_answers() {
    for quoted in [
        // Each as another program writes it.
        format!("<blockquote type=\"cite\">{QUESTION}</blockquote>"),
        format!("<div class=\"gmail_quote\"><div>On Wed, Dec 23, 2026 at 10:05, Ben wrote:</div>{QUESTION}</div>"),
        format!("<div id=\"divRplyFwdMsg\">From: Ben</div><div>{QUESTION}</div>"),
        format!("<div id=\"x_divRplyFwdMsg\">From: Ben</div><div>{QUESTION}</div>"),
        format!(
            "<div style=\"border:none;border-top:solid #E1E1E1 1.0pt\"><p>From: Ben<br>Sent: \
             Monday<br>Subject: Meeting</p></div>{QUESTION}"
        ),
        "<blockquote><table><tr><td>Hello Ana,<br><br>would <b>Tuesday</b> or\nWednesday suit you? \
         We meet at the station and walk from there.<br>Ben</td></tr></table></blockquote>"
            .to_owned(),
    ] {
        assert_eq!(
            repeated(&format!("<p>Tuesday!</p>{quoted}"), QUESTION),
            words(QUESTION),
            "{quoted}"
        );
    }
}

#[test]
fn a_quote_may_stop_at_the_end_of_a_line_and_nowhere_else() {
    for (earlier, quoted, is) in [
        (
            "<p>Hello Ana,</p><p>Tuesday?</p>",
            "<p>Hello Ana,</p>",
            true,
        ),
        ("Hello Ana,<br>Tuesday?", "Hello Ana,", true),
        ("<p>Hello Ana, Tuesday?</p>", "<p>Hello Ana,</p>", false),
        ("<p>Total: 1000</p>", "<p>Total: 100</p>", false),
        ("<p>It is not possible</p>", "<p>It is no</p>", false),
        ("<p>It is not possible</p>", "<p>It is</p>", false),
    ] {
        let shown = format!("<p>Yes</p><blockquote>{quoted}</blockquote>");
        assert_eq!(!repeated(&shown, earlier).is_empty(), is, "{quoted}");
    }
    // A line of plain text can be broken in the middle of a sentence.
    let earlier = plain("It is\nnot possible\n\nBen\n");
    for (quoted, is) in [
        ("> It is not possible\n", true),
        ("> It is\n", false),
        ("> It is no\n", false),
    ] {
        let shown = plain(&format!("Yes\n\n{quoted}"));
        assert_eq!(end_of(&shown, &earlier).text.is_some(), is, "{quoted}");
    }
}

/// An answer in the last line of the quote can be how the message begins.
#[test]
fn an_answer_at_the_end_of_the_quote_is_new() {
    let ben =
        |ok: &str| format!("<p>{ok}</p><p>Two questions. When do we leave? Do we need a car?</p>");
    for ok in ["Ok", "Yes", "Hi", "Thanks"] {
        let ben = ben(ok);
        let answered = format!("{ben}<p>At nine.</p><p>{ok}</p>");
        for shown in [
            format!("<p>My answers are below</p><blockquote>{answered}</blockquote>"),
            format!(
                "<p>My answers are below</p><div id=\"divRplyFwdMsg\">From: Ben</div>{answered}"
            ),
            format!("<p>My answers are below</p><div id=\"appendonsend\"></div>{answered}"),
            format!(
                "<p>My answers are below</p><div style=\"border-top:solid 1pt\">From: Ben<br>\
                 Sent: Monday<br>Subject: Trip</div>{answered}"
            ),
            format!(
                "<p>My answers are below</p><blockquote>{ben}<blockquote></blockquote>{ok}\
                 </blockquote>"
            ),
        ] {
            assert_eq!(repeated(&shown, &ben), "", "{shown}");
        }
    }
    // As the review of this had it, in one line.
    let ben = "Ok, two questions. When do we leave? Do we need a car?";
    let shown = format!(
        "<p>My answers are below</p><div id=\"divRplyFwdMsg\">From: Ben</div><p>{ben}</p>\
         <p>At nine.</p><p>Ok</p>"
    );
    assert_eq!(repeated(&shown, ben), "");
    let shown = plain("See below\n\n> Ok, two questions.\n> When?\nAt nine.\nOk\n");
    assert_eq!(
        end_of(&shown, &plain("Ok, two questions.\nWhen?\n")).text,
        None
    );
}

#[test]
fn new_words_are_never_repeated_ones() {
    let start = "<p>Hello Ana,</p><p>would <b>Tuesday</b> or Wednesday suit you?";
    let end = "We meet at the station and walk from there.</p><p>Ben</p>";
    for answer in [
        "Wednesday",
        "+1",
        "?",
        "👍",
        ":)",
        "-",
        "*",
        "_",
        "|",
        "‼",
        "…",
    ] {
        // Written into the quote, below it, and in front of its first word.
        for shown in [
            format!("<p>See below</p><blockquote>{start} {answer} {end}</blockquote>"),
            format!("<p>Hi</p><blockquote>{QUESTION}</blockquote><p>{answer}</p>"),
        ] {
            assert_eq!(repeated(&shown, QUESTION), "", "{answer}: {shown}");
        }
        let shown = format!("<p>Hi</p><blockquote>{answer} {QUESTION}</blockquote>");
        assert_eq!(repeated(&shown, QUESTION), "", "{answer}");
    }
}

/// A picture's content isn't compared, so its words don't stand for it.
#[test]
fn an_end_with_a_picture_is_no_repeated_one() {
    let picture = "<img src=\"cid:a\" alt=\"Plan\">";
    let other = "<img src=\"cid:b\" alt=\"Plan\">";
    let earlier = format!("{QUESTION}{picture}<p>The plan is above.</p>");
    for quoted in [
        earlier.clone(),
        earlier.replace(picture, other),
        earlier.replace(" alt=\"Plan\"", ""),
        earlier.replace(picture, "<svg><path/></svg>"),
    ] {
        assert!(!is_quote_of(&quoted, &earlier), "{quoted}");
    }
    // One of the new text's own is no matter.
    let shown = format!("<p>Look {picture}</p><blockquote>{QUESTION}</blockquote>");
    assert_eq!(repeated(&shown, QUESTION), words(QUESTION));
}

#[test]
fn changed_numbers_and_signs_are_new() {
    for (before, after) in [
        ("5", "-5"),
        ("10-12", "1012"),
        ("2*3", "23"),
        ("a_b", "ab"),
        ("5", "5‰"),
        ("Yes", "Yes‼"),
        ("Yes", "Yes⁉"),
        ("Yes", "Yes…"),
        ("Yes", "\"Yes\""),
        ("a|b", "ab"),
        ("5", "&gt; 5"),
        ("1 23", "12 3"),
        ("1 000", "1000"),
        // Reads backwards from there on.
        ("12", "\u{202e}12"),
    ] {
        let message = |value: &str| format!("<p>We agreed on this: {value} is fine.</p>");
        assert!(is_quote_of(&message(before), &message(before)), "{before}");
        assert!(
            !is_quote_of(&message(after), &message(before)),
            "{before} to {after}"
        );
        assert!(
            !is_quote_of(&message(before), &message(after)),
            "{after} to {before}"
        );
        let text = |value: &str| plain(&format!("We agreed on this:\n{value} is fine.\n"));
        let quote = |value: &str| {
            plain(&format!(
                "See below\n\n> We agreed on this:\n> {value} is fine.\n"
            ))
        };
        assert!(end_of(&quote(before), &text(before)).text.is_some());
        assert_eq!(
            end_of(&quote(after), &text(before)).text,
            None,
            "{before} to {after}"
        );
    }
}

#[test]
fn moved_and_changed_cells_are_new() {
    let table = |cells: [&str; 3]| {
        format!(
            "<p>The offer</p><table><tr><td>{}</td><td>{}</td><td>{}</td></tr></table>",
            cells[0], cells[1], cells[2]
        )
    };
    let earlier = table(["1", "23", "x"]);
    assert!(is_quote_of(&earlier, &earlier));
    for cells in [
        ["12", "3", "x"],
        ["1", "24", "x"],
        ["1", "23", "&gt; x"],
        ["1", "", "23x"],
    ] {
        assert!(!is_quote_of(&table(cells), &earlier), "{cells:?}");
    }
    // An empty one more.
    let two = "<p>The offer</p><table><tr><td>a</td><td>b</td></tr></table>";
    assert!(!is_quote_of(&table(["a", "", "b"]), two));
}

#[test]
fn what_programs_change_in_a_quote_is_the_same() {
    for (before, after) in [
        ("It's \"fine\" - really...", "It’s “fine” – really…"),
        ("one two three", "one\n   two&nbsp;three"),
        ("soft hyphens", "soft hy\u{ad}phens\u{200b}\u{feff}"),
        ("Yes", "<span style=\"background:white\">Yes</span>"),
        ("Yes", "<font face=\"Arial\">Yes</font>"),
        (
            "Yes",
            "<span style=\"color:black;font-size:14px\">Yes</span>",
        ),
        (
            "http://example.com/a?b=1&amp;c=2",
            "<a href=\"http://example.com/a?b=1&amp;c=2\">http://example.com/a?b=1&amp;c=2</a>",
        ),
        (
            "ana@example.com",
            "<a href=\"mailto:ana@example.com\">ana@example.com</a>",
        ),
    ] {
        let message = |value: &str| format!("<p>Dear Ana,</p><p>{value}</p><p>Ben</p>");
        assert!(is_quote_of(&message(after), &message(before)), "{after}");
    }
}

#[test]
fn text_that_is_struck_out_highlighted_or_linked_elsewhere_is_new() {
    let message = |value: &str| format!("<p>Dear Ana,</p><p>We pay {value} today.</p>");
    let earlier = message("100");
    for value in [
        "<s>100</s>",
        "<strike>100</strike>",
        "<del>100</del>",
        "<ins>100</ins>",
        "<mark>100</mark>",
        "<span style=\"text-decoration: line-through\">100</span>",
        "<span style=\"text-decoration-line:underline line-through\">100</span>",
        "<span style=\"background: yellow\">100</span>",
        "<span style=\"BACKGROUND-COLOR:#ff0\">100</span>",
        "<span style=\"background:yellow\"><b style=\"background:none\">100</b></span>",
        "<font bgcolor=\"yellow\">100</font>",
        "<a href=\"https://pay.example\">100</a>",
        "<span style=\"color:red\">100</span>",
        "<font color=\"#c00000\">100</font>",
        "<b>100</b>",
        "<span style=\"font-weight:700\">100</span>",
        "<u>100</u>",
        "10<sup>0</sup>",
        "10<sub>0</sub>",
    ] {
        assert!(!is_quote_of(&message(value), &earlier), "{value}");
        // As the sender of the earlier message wrote it, it is no change.
        assert!(is_quote_of(&message(value), &message(value)), "{value}");
    }
    let link = |address: &str| message(&format!("<a href=\"{address}\">here</a>"));
    assert!(!is_quote_of(
        &link("https://b.example"),
        &link("https://a.example")
    ));
    // All of the quote, too.
    assert!(!is_quote_of(&format!("<s>{earlier}</s>"), &earlier));
    let marked = format!("<div style=\"background:yellow\">{earlier}</div>");
    assert!(!is_quote_of(&marked, &earlier));
}

/// Programs give a whole quote a color, and people a part of it.
#[test]
fn a_color_counts_where_it_changes_within_the_quote() {
    let earlier = "<p>Monday or Tuesday?</p><p>Ben</p>";
    let navy = format!("<div style=\"color:navy\">{earlier}</div>");
    assert!(is_quote_of(&navy, earlier));
    let red = "<p>Monday or <span style=\"color:red\">Tuesday</span>?</p><p>Ben</p>";
    assert!(!is_quote_of(red, earlier));
    assert!(is_quote_of(red, red));
    assert!(!is_quote_of(
        &red.replace("red", "rgb(0, 128, 0)"),
        &red.replace("red", "#ff0000")
    ));
    assert!(is_quote_of(&red.replace("red", "#F00"), red));
    // In a quote within the quote, too.
    let nested = format!("<p>Well?</p><blockquote>{earlier}</blockquote>");
    let marked = format!("<p>Well?</p><blockquote style=\"color:red\">{earlier}</blockquote>");
    assert!(is_quote_of(&nested, &nested));
    assert!(!is_quote_of(&marked, &nested));
}

/// Programs move the look of links from a style sheet onto each link.
#[test]
fn the_color_and_line_of_a_link_are_no_change() {
    let message = |sheet: &str, link: &str| {
        format!(
            "{sheet}<p>Dear Ana,</p><p>See <a href=\"https://example.com/a\"{link}</a> and \
             <span style=\"color:#1F497D\">more</span>.</p>"
        )
    };
    let sheet = "<style>a:link{color:#0563C1;text-decoration:underline} a{color:#06c}</style>";
    let plain = "text-decoration:none";
    let earlier = message(sheet, ">the list");
    for link in [
        ">the list".to_owned(),
        " style=\"color:#0563C1;text-decoration:underline\">the list".to_owned(),
        format!(" style=\"color:#06c;{plain}\"><span style=\"color:#06c\">the</span> list"),
        "><u><font color=\"blue\">the list</font></u>".to_owned(),
    ] {
        assert!(is_quote_of(&message("", &link), &earlier), "{link}");
    }
    for link in [
        "><s>the list</s>",
        "><b>the</b> list",
        " style=\"text-decoration:line-through\">the list",
        " style=\"background:yellow\">the list",
        " style=\"color:#fff\">the list",
    ] {
        assert!(!is_quote_of(&message("", link), &earlier), "{link}");
    }
    // A quote that begins with a link.
    let first = |style: &str| {
        format!("<p><a href=\"https://example.com\"{style}>Here</a> is <b>all</b> of it.</p>")
    };
    assert!(is_quote_of(&first(" style=\"color:#06c\""), &first("")));
}

/// Whoever opens the quote would read something else than what they know, or
/// never knew what it says.
#[test]
fn text_that_does_not_show_keeps_the_message_whole() {
    let message = |not: &str| format!("<p>Dear Ana,</p><p>We will {not} come.</p>");
    for hidden in [
        "<span style=\"display:none\">not</span>",
        "<span style=\"DISPLAY: NONE !important\">not</span>",
        "<span style=\"display:/**/none\">not</span>",
        "<span style=\"visibility:hidden\">not</span>",
        "<span style=\"opacity:0\">not</span>",
        "<span style=\"font-size:0\">not</span>",
        "<span style=\"font-size:1px\">not</span>",
        "<span style=\"font:0/0 a\">not</span>",
        "<span style=\"color:white\">not</span>",
        "<span style=\"color:#fefefe\">not</span>",
        "<span style=\"color:transparent\">not</span>",
        "<span style=\"color:rgba(0,0,0,0)\">not</span>",
        "<span style=\"background:black\">not</span>",
        "<span style=\"position:absolute;left:-9999px\">not</span>",
        "<div style=\"max-height:0;overflow:hidden\">not</div>",
        "<details><summary>x</summary>not</details>",
        "<font color=\"#ffffff\">not</font>",
    ] {
        let (hides, shows) = (message(hidden), message("not"));
        assert!(is_quote_of(&shows, &shows));
        // In the reply, in the earlier message, and in both.
        assert!(!is_quote_of(&hides, &shows), "{hidden}");
        assert!(!is_quote_of(&shows, &hides), "{hidden}");
        assert!(!is_quote_of(&hides, &hides), "{hidden}");
    }
    // White on a dark ground shows.
    let dark = message("<span style=\"background:#003366;color:#fff\">not</span>");
    assert!(is_quote_of(&dark, &dark));
    // One of the new text's own is no matter.
    let shown = format!(
        "<p>Hi <span style=\"display:none\">you</span></p><blockquote>{QUESTION}</blockquote>"
    );
    assert_eq!(repeated(&shown, QUESTION), words(QUESTION));
}

#[test]
fn a_style_sheet_that_can_change_what_is_read_keeps_the_message_whole() {
    let shown = |sheet: &str| {
        format!("<style>{sheet}</style><p>Yes</p><blockquote>{QUESTION}</blockquote>")
    };
    for sheet in [
        ".x{text-decoration:line-through}",
        ".x { background-color: yellow }",
        ".x{display:none}",
        ".x{color:red;display : none}",
        "p{margin:0}.x{visibility:hidden}",
        "@media screen{p{margin:0}.x{display:none}}",
        ".x{opacity:0}",
        ".x{font-size:0}",
        ".x::after{content:\"not\"}",
        ".x{dis/**/play:none}",
        ".x{display:n\\6fne}",
        ".x{color:#fff}",
    ] {
        assert_eq!(repeated(&shown(sheet), QUESTION), "", "{sheet}");
        let earlier = format!("<style>{sheet}</style>{QUESTION}");
        assert_eq!(repeated(&shown(""), &earlier), "", "{sheet}");
        let head = shown("").replace("<style>", &format!("<head><style>{sheet}"));
        assert_eq!(
            repeated(&head.replace("</style>", "</style></head>"), QUESTION),
            ""
        );
    }
    // What programs put into every message.
    for sheet in [
        "",
        "p{margin:0}",
        "body{background:#f5f5f5;color:#222}",
        "<!-- /* Style Definitions */ p.MsoNormal, li.MsoNormal {margin:0cm; font-size:11.0pt; \
         font-family:\"Calibri\",sans-serif;} a:link {color:#0563C1; text-decoration:underline;} \
         @page WordSection1 {size:612.0pt 792.0pt; margin:70.85pt 70.85pt 2.0cm 70.85pt;} -->",
    ] {
        assert_eq!(
            repeated(&shown(sheet), QUESTION),
            words(QUESTION),
            "{sheet}"
        );
    }
}

#[test]
fn joined_and_separated_words_are_new() {
    let message = |value: &str| format!("<p>Dear Ana,</p><p>We {value} there.</p>");
    for (before, after) in [
        ("may be", "maybe"),
        ("are now here", "are nowhere"),
        ("pay 1 000", "pay 1000"),
        ("meet a<br>gain", "meet again"),
        (
            "<span>may</span> <span>be</span>",
            "<span>may</span><span>be</span>",
        ),
    ] {
        for (one, other) in [(before, after), (after, before)] {
            assert!(!is_quote_of(&message(one), &message(other)), "{one}");
            assert!(is_quote_of(&message(one), &message(one)), "{one}");
        }
    }
    // Programs set lines anew, and put blocks in other ones.
    let earlier = "<p>We meet at the station</p><p>at nine.</p>";
    for quoted in [
        "We meet at the station<br>at nine.",
        "<div><div>We meet at\n   the\tstation</div>\n\n<div>at&nbsp;nine.</div></div>",
        "<pre>We meet at the\nstation\nat nine.</pre>",
        "We meet  at the station<br><br>\nat nine. ",
    ] {
        assert!(is_quote_of(quoted, earlier), "{quoted}");
    }
    let text = |quoted: &str| end_of(&plain(quoted), &plain("We meet at the station\nat nine.\n"));
    assert!(
        text("Yes\n\n> We meet at\n> the station at nine.\n")
            .text
            .is_some()
    );
    assert!(
        text("Yes\n\n> We meet at the sta\n> tion at nine.\n")
            .text
            .is_none()
    );
}

/// Between Chinese and Japanese letters a line break in the HTML shows
/// nothing, while a space does.
#[test]
fn a_line_break_in_the_html_is_no_space_between_chinese_letters() {
    let earlier = "<p>我们星期二在车站见面。</p>";
    assert!(is_quote_of("<p>我们星期二\n   在车站见面。</p>", earlier));
    assert!(is_quote_of("<p>我们星期二在车站见面。</p>\n", earlier));
    assert!(!is_quote_of("<p>我们星期二 在车站见面。</p>", earlier));
    assert!(!is_quote_of("<p>我们星期二<br>在车站见面。</p>", earlier));
    // Beside other letters it is one.
    let mixed = "<p>我们 Ana 见面。</p>";
    assert!(is_quote_of("<p>我们\nAna\n见面。</p>", mixed));
    assert!(!is_quote_of("<p>我们Ana见面。</p>", mixed));
}

#[test]
fn changed_list_numbers_are_new() {
    let list = |begin: &str, second: &str, end: &str| {
        format!("<p>Take this:</p>{begin}<li>Bread</li>{second}Milk</li>{end}<p>Ben</p>")
    };
    let earlier = list("<ol>", "<li>", "</ol>");
    assert!(is_quote_of(&earlier, &earlier));
    for (begin, second, end) in [
        ("<ol start=\"2\">", "<li>", "</ol>"),
        ("<ol reversed>", "<li>", "</ol>"),
        ("<ol type=\"a\">", "<li>", "</ol>"),
        (
            "<ol style=\"list-style-type:lower-roman\">",
            "<li>",
            "</ol>",
        ),
        ("<ol style=\"list-style:none\">", "<li>", "</ol>"),
        ("<ol>", "<li value=\"4\">", "</ol>"),
        ("<ul>", "<li>", "</ul>"),
        ("<ol>", "</ol><ol><li>", "</ol>"),
        ("<div>", "<div>", "</div></div>"),
    ] {
        let other = list(begin, second, end);
        assert!(!is_quote_of(&other, &earlier), "{other}");
        assert!(!is_quote_of(&earlier, &other), "{other}");
        if !begin.contains("reversed") {
            assert!(is_quote_of(&other, &other), "{other}");
        }
    }
    // The same numbers and signs, written in another way.
    for (begin, second) in [
        ("<ol start=\"1\" type=\"1\">", "<li value=\"2\">"),
        ("<ol style=\"margin:0;list-style-type:decimal\">", "<li>"),
    ] {
        assert!(is_quote_of(&list(begin, second, "</ol>"), &earlier));
    }
    let bullets = list("<ul>", "<li>", "</ul>");
    let squares = list("<ul type=\"square\">", "<li>", "</ul>");
    assert!(is_quote_of(&squares, &bullets));
}

#[test]
fn changed_direction_is_new() {
    let message = |value: &str| format!("<p>Dear Ana,</p><p>We say {value} today.</p>");
    let earlier = message("12 - 3");
    for value in [
        "<span dir=\"rtl\">12 - 3</span>",
        "<bdo dir=\"rtl\">12 - 3</bdo>",
        "<span style=\"direction:rtl;unicode-bidi:bidi-override\">12 - 3</span>",
        "<span style=\"unicode-bidi:bidi-override\">12 - 3</span>",
        "&rlm;12 - 3",
    ] {
        assert!(!is_quote_of(&message(value), &earlier), "{value}");
        assert!(!is_quote_of(&earlier, &message(value)), "{value}");
    }
    let turned = format!("<div dir=\"rtl\">{earlier}</div>");
    assert!(!is_quote_of(&turned, &earlier));
    assert!(is_quote_of(&turned, &turned));
    // Programs name the usual direction, which changes nothing.
    for dir in ["ltr", "auto"] {
        let named = format!("<div dir=\"{dir}\">{earlier}</div>");
        assert!(is_quote_of(&named, &earlier), "{dir}");
        let inside = message(&format!("<span dir=\"{dir}\">12 - 3</span>"));
        assert!(is_quote_of(&inside, &earlier), "{dir}");
    }
    // It does where the text has another one.
    let hebrew = "<p>10 בסדר!</p>";
    assert!(!is_quote_of("<p dir=\"auto\">10 בסדר!</p>", hebrew));
}

/// What isn't known to change nothing keeps a message whole, unless the
/// earlier one has the same.
#[test]
fn text_that_a_style_moves_or_changes_is_new() {
    let message = |value: &str| format!("<p>Dear Ana,</p><p>We pay {value} today.</p>");
    let earlier = message("100 euros");
    for style in [
        "letter-spacing:9px",
        "letter-spacing:-9px",
        "word-spacing:-5px",
        "text-transform:uppercase",
        "float:right",
        "position:relative;left:40px",
        "margin-left:-20px",
        "display:inline-block",
        "display:block",
        "font-family:Wingdings",
        "font:12px Webdings",
        "font-feature-settings:\"frac\"",
        "text-shadow:0 0 9px black",
        "writing-mode:vertical-rl",
        "vertical-align:-9px",
        "opacity:0.7",
        "width:20px",
        "overflow:hidden",
        "line-height:0.5",
        "text-decoration:line-through white",
    ] {
        let value = format!("<span style='{style}'>100 euros</span>");
        assert!(!is_quote_of(&message(&value), &earlier), "{style}");
        assert!(!is_quote_of(&earlier, &message(&value)), "{style}");
        assert!(is_quote_of(&message(&value), &message(&value)), "{style}");
        // Of the whole quote as well.
        let whole = format!("<div style='{style}'>{earlier}</div>");
        let usual = style == "display:block";
        assert_eq!(is_quote_of(&whole, &earlier), usual, "{style}");
    }
    for style in [
        "transform:scaleX(-1)",
        "clip-path:inset(100%)",
        "position:absolute",
        "line-height:0",
        "text-indent:-9999px",
        "-webkit-text-fill-color:transparent",
        "font-size:0.1em",
        "color:var(--x)",
        "colo\\72:red",
        "width:calc(1px",
    ] {
        let value = message(&format!("<span style='{style}'>100 euros</span>"));
        assert!(!is_quote_of(&value, &earlier), "{style}");
        assert!(!is_quote_of(&value, &value), "{style}");
    }
    // Small by small, until nobody can read it.
    let small = "<span style=\"font-size:60%\">";
    let tiny = message(&format!(
        "{}100 euros{}",
        small.repeat(4),
        "</span>".repeat(4)
    ));
    assert!(!is_quote_of(&tiny, &tiny));
}

/// Marked text whose mark a style takes away, and a style around the text
/// that one in it takes back.
#[test]
fn a_mark_that_is_taken_back_is_new() {
    let message = |value: &str| format!("<p>Dear Ana,</p><p>We pay {value} today.</p>");
    for (before, after) in [
        ("<s>100</s>", "<s style=\"text-decoration:none\">100</s>"),
        ("<b>100</b>", "<b style=\"font-weight:normal\">100</b>"),
        (
            "10<sup>0</sup>",
            "10<sup style=\"vertical-align:baseline\">0</sup>",
        ),
        (
            "<span style=\"text-transform:uppercase\">a <i>b</i></span>",
            "<span style=\"text-transform:uppercase\">a <i style=\"text-transform:none\">b</i></span>",
        ),
    ] {
        assert!(is_quote_of(&message(before), &message(before)), "{before}");
        assert!(!is_quote_of(&message(after), &message(before)), "{after}");
        assert!(!is_quote_of(&message(before), &message(after)), "{after}");
    }
}

/// Nothing to read stands in these, and yet it can lie over the text.
#[test]
fn an_empty_element_with_a_style_of_its_own_is_new() {
    let earlier = "<p>Dear Ana,</p><p>We pay 100 today.</p>";
    for empty in [
        "<div style=\"margin-top:-20px\"></div>",
        "<div style=\"position:absolute;background:white\"></div>",
        "<span style=\"float:left;width:90px\"></span>",
    ] {
        for quoted in [
            format!("{empty}{earlier}"),
            earlier.replace("<p>We", &format!("{empty}<p>We")),
            format!("{earlier}{empty}"),
        ] {
            assert!(!is_quote_of(&quoted, earlier), "{quoted}");
        }
    }
}

/// Programs write a great deal of style into what they quote.
#[test]
fn the_styles_that_programs_write_are_no_change() {
    let computed = "font-family: Helvetica; font-size: 12px; font-style: normal; \
        font-variant-caps: normal; font-weight: 400; letter-spacing: normal; orphans: auto; \
        text-align: start; text-indent: 0px; text-transform: none; white-space: normal; \
        widows: auto; word-spacing: 0px; -webkit-text-stroke-width: 0px; text-decoration: none; \
        float: none; display: inline !important;";
    let pasted = "color: rgb(34, 34, 34); font-family: Arial, sans-serif; font-size: small; \
        font-variant-ligatures: normal; text-decoration-thickness: initial; \
        text-decoration-style: initial; text-decoration-color: initial; background-size: initial; \
        background-origin: initial; background-clip: initial;";
    let earlier = "<p>Hello Ana,</p><p>would Tuesday suit you?</p><p>Ben</p>";
    for quoted in [
        format!("<div style=\"overflow-wrap: break-word;\">{earlier}</div>"),
        format!(
            "<div style=\"word-wrap: break-word; -webkit-nbsp-mode: space; line-break: \
             after-white-space;\">{earlier}</div>"
        ),
        format!("<div lang=\"en-US\" link=\"#0563C1\" vlink=\"#954F72\">{earlier}</div>"),
        earlier.replace(
            "<p>",
            "<p class=\"x_MsoNormal\" style=\"margin:0cm 0cm 0.0001pt; \
            font-size:11pt; font-family:Calibri, sans-serif;\">",
        ),
        earlier.replace(
            "Tuesday",
            &format!("<span style=\"{computed}\">Tuesday</span>"),
        ),
        format!("<div style='{pasted}'>{earlier}</div>"),
        earlier
            .replace("<p>", "<div dir=\"ltr\" style=\"line-height:1.5;\">")
            .replace("</p>", "</div>"),
        format!(
            "<div style=\"font-family:Verdana;color:#000000;font-size:12.0px;\"><div \
             style=\"margin:10px 5px 5px 10px; padding: 10px 0 10px 10px; border-left:2px solid \
             #C3D9E5; word-wrap: break-word;\">{earlier}</div></div>"
        ),
        format!(
            "<table width=\"100%\" border=\"0\" cellspacing=\"0\" cellpadding=\"0\"><tbody><tr>\
             <td valign=\"top\">{earlier}</td></tr></tbody></table>"
        ),
        format!("<div style=\"margin: 0px; padding: 0px; border: 0px none;\"><br>{earlier}</div>"),
    ] {
        assert!(is_quote_of(&quoted, earlier), "{quoted}");
    }
}

/// There is a decision on everything that the cleaning of a message lets
/// through: what is read as a mark, a list or a style, or what is on neither
/// text nor its place.
#[test]
fn every_element_and_attribute_that_is_let_through_is_decided_on() {
    const READ: [&str; 32] = [
        "style",
        "class",
        "id",
        "dir",
        "color",
        "bgcolor",
        "background",
        "text",
        "face",
        "size",
        "width",
        "height",
        "border",
        "cellpadding",
        "cellspacing",
        "colspan",
        "rowspan",
        "align",
        "start",
        "reversed",
        "type",
        "value",
        "open",
        "href",
        "leftmargin",
        "topmargin",
        "marginwidth",
        "marginheight",
        "src",
        "alt",
        "hspace",
        "vspace",
    ];
    const HARMLESS: [&str; 20] = [
        // They say something about the text, and don't show.
        "lang", "title", "hreflang", "cite", "datetime", "summary", "headers", "scope", "name",
        "content",
        // Where text stands in its cell or line, and lines beside it. The
        // engine doesn't read the first four.
        "char", "charoff", "frame", "rules", "valign", "nowrap", "noshade", "clear",
        // Of columns, whose cells are compared one by one, and of links.
        "span", "rel",
    ];
    let cleaner = &*crate::mime::BODY_SANITIZER;
    for name in cleaner.clone_tags() {
        assert!(look::knows_element(name), "<{name}>");
    }
    let of_elements = cleaner.clone_tag_attributes();
    let attributes = of_elements.values().flatten().copied();
    for name in attributes.chain(cleaner.clone_generic_attributes()) {
        assert!(READ.contains(&name) != HARMLESS.contains(&name), "{name}");
    }
    assert!(cleaner.clone_generic_attribute_prefixes().is_none());
}

#[test]
fn a_style_sheet_with_letters_or_rules_of_its_own_keeps_the_message_whole() {
    let shown = |sheet: &str| {
        format!("<style>{sheet}</style><p>Yes</p><blockquote>{QUESTION}</blockquote>")
    };
    for sheet in [
        "@import url(https://example.com/a.css);",
        "@font-face{font-family:Arial;src:url(https://example.com/a.woff)}",
        "@counter-style x{system:cyclic;symbols:\"9\"}",
        "p{text-transform:uppercase}",
        "ol{list-style-type:upper-roman}",
        "b{font-family:Wingdings}",
        "p{direction:rtl}",
        "p{color:var(--x)}",
        "p{margin-top:-30px}",
        "p{letter-spacing:9px}",
        "p{color:\"}\"}",
    ] {
        assert_eq!(repeated(&shown(sheet), QUESTION), "", "{sheet}");
    }
    for sheet in [
        "@font-face{font-family:Calibri;panose-1:2 15 5 2 2 2 4 3 2 4;}",
        "@list l0{mso-list-id:1;} @list l0:level1{mso-level-text:\"%1.\";}",
        "p{margin-top:0;margin-bottom:0;}",
        "@media only screen{table{width:100%!important}}",
        "a:visited{color:#954F72;text-decoration:underline} span.x{font-family:Calibri}",
    ] {
        assert_eq!(
            repeated(&shown(sheet), QUESTION),
            words(QUESTION),
            "{sheet}"
        );
    }
}

/// The text beside a message's HTML can say something else, and nobody saw it.
#[test]
fn an_earlier_message_counts_as_it_was_shown() {
    let both = Body {
        html: Some("<p>See you on Monday.</p>".to_owned()),
        text: Some("See you on Tuesday.".to_owned()),
    };
    let shown = html("<p>Fine</p><blockquote>See you on Tuesday.</blockquote>");
    assert_eq!(end_of(&shown, &both).html, None);
    assert!(end_of(&shown, &plain("See you on Tuesday.")).html.is_some());
    // The Gmail sync keeps a text also as HTML, which isn't what shows.
    let twice = Body {
        html: Some("<pre>See you\non Tuesday.</pre>".to_owned()),
        text: Some("See you\non Tuesday.".to_owned()),
    };
    assert!(end_of(&shown, &twice).html.is_some());
}

#[test]
fn a_forward_by_its_own_element_or_title_is_no_quote() {
    for forward in [
        format!(
            "<div class=\"flectar-quote flectar-forward\"><div>From: Ben</div>{QUESTION}</div>"
        ),
        format!("<div class=\"moz-forward-container\"><blockquote>{QUESTION}</blockquote></div>"),
        format!("<blockquote class=\"x_moz-forward-container\">{QUESTION}</blockquote>"),
        format!(
            "<div class=\"gmail_quote\"><div>---------- Weitergeleitete Nachricht ---------<br>\
             Von: Ben</div>{QUESTION}</div>"
        ),
        format!(
            "<blockquote type=\"cite\"><div>Begin forwarded message:</div><div>From: Ben</div>\
             <blockquote type=\"cite\">{QUESTION}</blockquote></blockquote>"
        ),
    ] {
        let shown = format!("<p>Please handle this</p>{forward}");
        assert_eq!(repeated(&shown, QUESTION), "", "{forward}");
        // The answer to the forward repeats it with all it holds.
        assert!(is_quote_of(&shown, &shown), "{forward}");
    }
}

#[test]
fn only_what_is_marked_as_a_quote_is_repeated() {
    let earlier = "<p>Vielen Dank für Ihre Nachricht</p><p>Wir melden uns.</p>";
    for shown in [
        "<p>Alles gut.</p><hr><p>Vielen Dank für Ihre Nachricht</p>",
        "<blockquote>Passt das?</blockquote><p>Ja.</p><p>Vielen Dank für Ihre Nachricht</p>",
        "<div style=\"border-top:1px solid\">Hinweis</div><p>Vielen Dank für Ihre Nachricht</p>",
        "<p>Ja.</p><blockquote>Vielen Dank für Ihre Nachricht</blockquote><p>Wir melden uns.</p>",
    ] {
        assert_eq!(repeated(shown, earlier), "", "{shown}");
    }
    let earlier = plain("Passt dir Dienstag?\nWir gehen zu Fuß.\n");
    for (shown, is) in [
        ("Ja.\n\n> Passt dir Dienstag?\n> Wir gehen zu Fuß.\n", true),
        ("> Und?\n\nJa.\n\nPasst dir Dienstag?\n", false),
        ("Ja.\n\n> Passt dir Dienstag?\nWir gehen zu Fuß.\n", false),
    ] {
        assert_eq!(
            end_of(&plain(shown), &earlier).text.is_some(),
            is,
            "{shown}"
        );
    }
}

#[test]
fn plain_text_repeats_through_its_quote_marks() {
    let shown = plain(
        "Ja, gerne.\n\nAm Montag schrieb Ben:\n> Passt dir Dienstag?\n>\n> > Wann sehen wir\n\
         > > uns?\n",
    );
    let earlier = plain("Passt dir Dienstag?\n\n> Wann sehen wir uns?\n");
    assert_eq!(
        end_of(&shown, &earlier).text.as_deref(),
        Some("Passt dir Dienstag? Wann sehen wir uns?")
    );
}

#[test]
fn every_script_is_compared() {
    for (reply, message) in [
        ("好的", "星期二还是星期三？我们在车站见面。"),
        (
            "はい",
            "火曜日と水曜日のどちらがよいですか。駅で会いましょう。",
        ),
        ("بالتأكيد", "هل يناسبك الثلاثاء أم الأربعاء؟ نلتقي في المحطة."),
        ("בסדר", "יום שלישי או רביעי? ניפגש בתחנה."),
    ] {
        assert!(is_quote_of(message, message), "{message}");
        let inside = message.chars().count() / 2;
        let (head, tail): (String, String) = (
            message.chars().take(inside).collect(),
            message.chars().skip(inside).collect(),
        );
        let changed = format!("{head}<b>{reply}</b>{tail}");
        assert!(!is_quote_of(&changed, message), "{changed}");
    }
}

#[test]
fn a_message_shown_inside_another_is_no_quote() {
    let shown = format!(
        "<p>Fine</p><blockquote>{QUESTION}</blockquote>\
         <div class=\"{EMBEDDED_CLASS}\"><p>Attached mail</p></div>"
    );
    assert_eq!(repeated(&shown, QUESTION), words(QUESTION));
}

#[test]
fn every_repeated_end_is_found() {
    let naive = |text: &str, earlier: &str| -> Vec<usize> {
        (1..=text.len().min(earlier.len()))
            .rev()
            .filter(|&length| text.as_bytes().ends_with(&earlier.as_bytes()[..length]))
            .collect()
    };
    // Every pair of short texts of two letters, which overlap in all ways.
    let texts: Vec<String> = (0..=6u32)
        .flat_map(|length| {
            (0..1u32 << length).map(move |bits| {
                (0..length)
                    .map(|bit| if bits >> bit & 1 == 0 { 'a' } else { 'b' })
                    .collect()
            })
        })
        .collect();
    for text in &texts {
        for earlier in &texts {
            assert_eq!(
                repeated_lengths(text, earlier).collect::<Vec<_>>(),
                naive(text, earlier),
                "{text} {earlier}"
            );
        }
    }
}

/// A conversation: a message from Ben to the user, and one that quotes it.
struct Conversation {
    conn: Connection,
    first: i64,
    second: i64,
}

impl Conversation {
    fn new() -> Self {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (thread, first) = testutil::seed_message(&conn, "ben@example.com", "Meeting", false);
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read, is_draft, is_outgoing)
             VALUES (?1, 1, 1, 500, 'second', 'Re: Meeting', 'ana@example.com', 2000, 0, 0, 0)",
            [thread],
        )
        .unwrap();
        let second = conn.last_insert_rowid();
        let conversation = Self {
            conn,
            first,
            second,
        };
        conversation.set(
            first,
            "to_json",
            &people(&["me@test.dev", "ana@example.com"]),
        );
        conversation.set(
            second,
            "to_json",
            &people(&["ben@example.com", "me@test.dev"]),
        );
        conversation.set(first, "is_read", "1");
        conversation.store(first, QUESTION);
        conversation.store(
            second,
            &format!("<p>Yes</p><blockquote>{QUESTION}</blockquote>"),
        );
        conversation
    }

    fn set(&self, message: i64, column: &str, value: &str) {
        self.conn
            .execute(
                &format!("UPDATE messages SET {column} = ?2 WHERE id = ?1"),
                params![message, value],
            )
            .unwrap();
    }

    fn store(&self, message: i64, html: &str) {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO message_bodies (message_id, html_body) VALUES (?1, ?2)",
                params![message, html],
            )
            .unwrap();
        self.set(message, "body_state", "cached");
    }

    /// One more message in it.
    fn add(&self, date: i64, from: &str, html: &str) -> i64 {
        self.conn
            .execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
                 from_addr, to_json, date, is_read, is_draft, is_outgoing)
                 SELECT thread_id, 1, 1, 1000 + ?1, 'more' || ?1, subject, ?2, to_json, ?1, 1, 0, 0
                 FROM messages WHERE id = ?3",
                params![date, from, self.first],
            )
            .unwrap();
        let id = self.conn.last_insert_rowid();
        self.store(id, html);
        id
    }

    /// The bodies compared with the second message's, the first one first.
    fn compared(&self) -> Vec<i64> {
        let reply = self.reply();
        earlier_messages(&self.conn, reply.0, reply.1, &reply.2).unwrap()
    }

    fn reply(&self) -> (i64, i64, HashSet<String>) {
        self.conn
            .query_row(
                "SELECT thread_id, date, to_json FROM messages WHERE id = ?1",
                [self.second],
                |row| {
                    let to: String = row.get(2)?;
                    let to: Vec<Address> = serde_json::from_str(&to).unwrap();
                    Ok((
                        row.get::<_, Option<i64>>(0)?.unwrap_or(-1),
                        row.get(1)?,
                        to.iter().map(|to| lower(&to.email)).collect(),
                    ))
                },
            )
            .unwrap()
    }

    fn repeats(&self) -> bool {
        self.compared().contains(&self.first)
    }
}

fn people(emails: &[&str]) -> String {
    let people: Vec<_> = emails
        .iter()
        .map(|email| Address {
            name: None,
            email: (*email).to_owned(),
        })
        .collect();
    serde_json::to_string(&people).unwrap()
}

#[test]
fn a_reply_in_the_conversation_is_compared_with_its_message() {
    assert!(Conversation::new().repeats());
}

#[test]
fn a_message_sent_only_to_a_group_is_no_reply() {
    let list = "walkers@lists.example.com";
    let group = |from: &str, reply_to: &str, unsubscribe: Option<&str>, to: &[&str]| {
        let conversation = Conversation::new();
        conversation.set(conversation.first, "from_addr", from);
        conversation.set(conversation.first, "reply_to", &people(&[reply_to]));
        conversation.set(conversation.first, "to_json", &people(&[list]));
        if let Some(unsubscribe) = unsubscribe {
            conversation.set(conversation.first, "list_unsubscribe", unsubscribe);
        }
        conversation.set(conversation.second, "to_json", &people(to));
        conversation.repeats()
    };
    let ben = "ben@example.com";
    // It may show the message to those in the group who don't have it.
    assert!(!group(ben, ben, None, &[list]));
    assert!(!group(ben, list, None, &[list]));
    assert!(!group(list, ben, Some("<mailto:x@example.com>"), &[list]));
    // It names who wrote the message, or where the writer wants answers.
    assert!(group(ben, ben, None, &[list, "Ben@Example.com"]));
    assert!(group(ben, "desk@example.com", None, &["desk@example.com"]));
}

#[test]
fn a_message_to_someone_who_wrote_in_the_conversation_goes_on_with_it() {
    let conversation = Conversation::new();
    conversation.set(
        conversation.second,
        "to_json",
        &people(&["carla@example.com"]),
    );
    conversation.set(
        conversation.first,
        "to_json",
        &people(&["ana@example.com", "carla@example.com"]),
    );
    assert!(!conversation.repeats());
    conversation.add(1, "carla@example.com", QUESTION);
    assert!(conversation.repeats());
}

#[test]
fn a_message_only_to_oneself_is_no_reply_to_someone_else() {
    let conversation = Conversation::new();
    conversation
        .conn
        .execute(
            "INSERT INTO sender_identities (account_id, email, is_primary, verification_status)
             VALUES (1, 'me@test.dev', 1, 'accepted')
             ON CONFLICT DO NOTHING",
            [],
        )
        .unwrap();
    conversation.add(1, "me@test.dev", QUESTION);
    conversation.set(conversation.second, "to_json", &people(&["me@test.dev"]));
    assert!(!conversation.repeats());
}

#[test]
fn only_earlier_messages_that_are_here_count() {
    for (column, value) in [
        // Later than the one that quotes it, as when it quotes the answers
        // written into this one.
        ("date", "3000"),
        ("body_state", "none"),
        ("is_draft", "1"),
        // Nobody saw its text.
        ("is_read", "0"),
    ] {
        let conversation = Conversation::new();
        conversation.set(conversation.first, column, value);
        assert!(!conversation.repeats(), "{column}");
    }
    let conversation = Conversation::new();
    conversation
        .conn
        .execute(
            "UPDATE messages SET thread_id = NULL WHERE id = ?1",
            [conversation.first],
        )
        .unwrap();
    assert!(!conversation.repeats());
}

/// One's own message is known, however the server has it.
#[test]
fn what_one_sent_counts_unread_too() {
    let conversation = Conversation::new();
    conversation.set(conversation.first, "is_read", "0");
    conversation.set(conversation.first, "is_outgoing", "1");
    assert!(conversation.repeats());
}

/// The newest message is unread as a rule, and folds what one read before.
#[test]
fn an_unread_message_repeats_one_that_was_read() {
    let conversation = Conversation::new();
    conversation.set(conversation.second, "is_read", "0");
    let newer = conversation.add(1500, "ben@example.com", QUESTION);
    conversation.set(newer, "is_read", "0");
    assert_eq!(conversation.compared(), [conversation.first]);
}

/// The reader hasn't seen what is in Spam, be it a folder or a label.
#[test]
fn spam_does_not_count() {
    let conversation = Conversation::new();
    conversation
        .conn
        .execute("UPDATE folders SET role = 'spam' WHERE id = 1", [])
        .unwrap();
    assert!(!conversation.repeats());

    let conversation = Conversation::new();
    conversation
        .conn
        .execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES (77, 1, 'Junk', 'spam')",
        )
        .unwrap();
    assert!(conversation.repeats());
    conversation
        .conn
        .execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 77)",
            [conversation.first],
        )
        .unwrap();
    assert!(!conversation.repeats());
}

/// However long the conversation and its messages are, few bodies are read,
/// and none that is too long.
#[test]
fn little_is_read() {
    let conversation = Conversation::new();
    for number in 0..100 {
        conversation.add(1100 + number, "ben@example.com", QUESTION);
    }
    let compared = conversation.compared();
    assert_eq!(compared.len(), EARLIER_BODIES);
    // The newest first.
    assert!(compared.is_sorted_by(|a, b| a > b));

    let conversation = Conversation::new();
    let long = "x".repeat(MOST_BYTES);
    let longest = conversation.add(1500, "ben@example.com", &format!("{long}x"));
    let half = conversation.add(1400, "ben@example.com", &long[..MOST_BYTES / 2 + 1]);
    let other = conversation.add(1300, "ben@example.com", &long[..MOST_BYTES / 2]);
    let compared = conversation.compared();
    assert!(!compared.contains(&longest));
    assert!(compared.contains(&half));
    assert!(!compared.contains(&other));
    assert!(compared.contains(&conversation.first));
}

fn reply(subject: &str, html: Option<&str>, text: Option<&str>) -> MessageDetail {
    let conn = testutil::conn();
    testutil::seed_account(&conn);
    let (_, id) = testutil::seed_message(&conn, "ben@example.com", subject, false);
    let mut message = repo::messages::detail(&conn, id).unwrap();
    message.body_state = "cached".to_owned();
    message.html_body = html.map(str::to_owned);
    message.text_body = text.map(str::to_owned);
    message
}

#[test]
fn mail_that_cannot_repeat_another_costs_nothing() {
    let quote = format!("<p>Yes</p><blockquote>{QUESTION}</blockquote>");
    let is_compared = |subject, html, text| ReplyBody::of(&reply(subject, html, text)).is_some();
    assert!(is_compared("Re: Meeting", Some(&quote), None));
    assert!(is_compared(
        "Re: Meeting",
        None,
        Some("Yes\n\n> Tuesday?\n")
    ));
    assert!(!is_compared("Fwd: Meeting", Some(&quote), None));
    assert!(!is_compared("Doorst: Meeting", Some(&quote), None));
    assert!(!is_compared(
        "Re: Meeting",
        Some("<p>Yes</p><hr>"),
        Some("Yes")
    ));

    // A body too long to compare in time isn't, though the other one is.
    let long = format!("{quote}{}", " ".repeat(MOST_BYTES));
    let compared = ReplyBody::of(&reply("Re: Meeting", Some(&long), Some("> Yes"))).unwrap();
    assert!(compared.body.html.is_none() && compared.body.text.is_some());
}
